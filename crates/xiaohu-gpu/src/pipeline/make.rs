//! Host pipelines are made by workers, from the start on: every pipeline
//! the list of an earlier run names ([`listed`], `super::created`) and
//! every one the title creates is queued at once. With the render-phase
//! barrier installed the menu can take input during warmup, with the count
//! across the top of the picture ([`progress`]). Translating a shader and
//! the host driver's compile take from milliseconds to seconds each, and
//! the title draws with any of its 84,000 pipelines with no word before:
//! made at the first draw, each held the title's thread for its making
//! (one run: 1,050 first uses in 19 minutes of driving, 809 made by
//! title threads).
//!
//! A draw or dispatch whose pipeline is still not made (a first run has no
//! list, and the title creates its second batch 23 s before its world)
//! asks for it ahead of the queue and waits ([`ready`]).
//!
//! By default, a graphics pipeline made before any draw asked for it is released as
//! soon as it is made ([`Pending::make`]): what its making leaves is its
//! cached blob on disk (`super::blobs`), compiled if the host had none or
//! refused the one it had, and the first draw with it makes it again from
//! that blob, in milliseconds, on the thread that asks ([`claim`]). Kept
//! alive, each of the 95,000 held its own cache of the driver's code and
//! its SPIR-V in the host's memory for the whole run (11.7 GB resident in
//! one run, the size of the blobs on disk), for the few thousand a
//! session draws with. Set `keep_graphics_pipelines = on` or
//! `XIAOHU_KEEP_GRAPHICS_PIPELINES=1` to retain those pipelines through first use.
//!
//! A compute pipeline is kept from its making on, as the title holds its
//! own: it creates each of its few thousand before its world. They are the
//! slowest to make again from a blob, a thread that dispatches with one not
//! made makes it itself, and a dispatch dropped meanwhile loses what later
//! passes and frames read ([`Pending::lasting`]).

use std::cell::RefCell;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use blake3::hazmat::{
    ChainingValue, HasherExt, Mode, left_subtree_len, merge_subtrees_non_root, merge_subtrees_root,
};

#[cfg(all(windows, target_arch = "x86_64"))]
use crate::affinity;

use super::Shader;
use super::host::{GraphicsState, HostPipeline, HostPipelineRef};

/// Sentinel for [`Pending::dropped_frame`] when no budgeted wait has missed yet.
const NO_DROPPED_FRAME: u64 = u64::MAX;

/// Built-in list of 1,970 early gameplay pipeline keys for build b99f876b74d4a77f
/// (loading screen through opening gameplay). Kept resident in RAM up to
/// [`warm_graphics_cap`] so world entry avoids `pipeline: load` bursts.
const BUILTIN_EARLY_KEYS: &str =
    include_str!("../../../xiaohu-game/src/early_pipelines/b99f876b74d4a77f.txt");

const CITY_GRAPHICS_KEYS: &str =
    include_str!("../../../xiaohu-game/src/early_pipelines/city-graphics.txt");

/// Shipped common graphics/mesh and quad-mask pipeline keys collected from
/// normal gameplay sessions (Series S and Series X), keyed strictly by shader
/// hashes and graphics state (card- and driver-independent, no paths or names).
const BUILTIN_COMMON_KEYS: &str =
    include_str!("../../../../shaders/common-pipelines.txt");

/// Relative path of the shipped common-pipelines list inside a release folder.
const COMMON_PIPELINES_REL: &str = "shaders/common-pipelines.txt";

/// Disk filename beside `created-pipelines.bin` storing additional gameplay
/// graphics/mesh pipeline keys learned from prior runs.
const EARLY_FILE: &str = "early-pipelines.txt";
const EARLY_MORE_FILE: &str = "early-pipelines-more.txt";

/// Maximum keys kept in `early-pipelines.txt` on disk (at least 16,000, or up to
/// [`warm_graphics_cap`] when a higher cap is explicitly configured).
fn early_disk_max() -> usize {
    (warm_graphics_cap() as usize).max(16_000)
}

fn is_hex32(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_early_keys(text: &str, out: &mut HashSet<String>) {
    for line in text.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with('#') {
            continue;
        }
        if is_hex32(s) {
            out.insert(s.to_ascii_lowercase());
        }
    }
}

/// Parses `shaders/common-pipelines.txt`: plain 32-hex lines go into `keys` and
/// `quad <32-hex>` lines go into `quads`. Comments, blank lines, and malformed
/// entries are ignored.
fn parse_common_list(text: &str, keys: &mut HashSet<String>, quads: &mut HashSet<String>) {
    for line in text.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with('#') {
            continue;
        }
        if is_hex32(s) {
            keys.insert(s.to_ascii_lowercase());
        } else if let Some(rest) = s.strip_prefix("quad ") {
            let k = rest.trim();
            if is_hex32(k) {
                quads.insert(k.to_ascii_lowercase());
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CommonSource {
    Default,
    Off,
    File(std::path::PathBuf),
}

fn parse_common_source(raw: Option<&str>) -> CommonSource {
    let Some(v) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return CommonSource::Default;
    };
    match v.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" | "none" => CommonSource::Off,
        "1" | "on" | "true" | "yes" | "default" => CommonSource::Default,
        _ => CommonSource::File(std::path::PathBuf::from(v)),
    }
}

fn find_external_common_file() -> Option<std::path::PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join(COMMON_PIPELINES_REL));
        candidates.push(dir.join("common-pipelines.txt"));
        if let Some(p1) = dir.parent() {
            candidates.push(p1.join(COMMON_PIPELINES_REL));
            if let Some(p2) = p1.parent() {
                candidates.push(p2.join(COMMON_PIPELINES_REL));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join(COMMON_PIPELINES_REL));
    }
    candidates.into_iter().find(|p| p.is_file())
}

struct CommonLists {
    graphics: HashSet<String>,
    quads: HashSet<String>,
}

fn common_lists() -> &'static CommonLists {
    static COMMON: OnceLock<CommonLists> = OnceLock::new();
    COMMON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_COMMON_PIPELINES")
            .or_else(|_| std::env::var("VICTORY_COMMON_PIPELINES"))
            .ok();
        let mut graphics = HashSet::new();
        let mut quads = HashSet::new();
        match parse_common_source(raw.as_deref()) {
            CommonSource::Off => {
                tracing::info!(
                    "pipelines: shipped common-pipelines list disabled (XIAOHU_COMMON_PIPELINES=off)"
                );
            }
            CommonSource::File(path) => {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    parse_common_list(&text, &mut graphics, &mut quads);
                    tracing::info!(
                        path = %path.display(),
                        graphics = graphics.len(),
                        quads = quads.len(),
                        "pipelines: loaded common-pipelines list from explicit path"
                    );
                } else {
                    tracing::warn!(
                        path = %path.display(),
                        "pipelines: explicit XIAOHU_COMMON_PIPELINES file not readable; falling back to built-in list"
                    );
                    parse_common_list(BUILTIN_COMMON_KEYS, &mut graphics, &mut quads);
                }
            }
            CommonSource::Default => {
                parse_common_list(BUILTIN_COMMON_KEYS, &mut graphics, &mut quads);
                if let Some(ext) = find_external_common_file()
                    && let Ok(text) = std::fs::read_to_string(&ext)
                {
                    parse_common_list(&text, &mut graphics, &mut quads);
                }
            }
        }
        CommonLists { graphics, quads }
    })
}

/// Number of graphics/mesh + quad keys in the active shipped common list.
pub fn common_key_count() -> usize {
    let c = common_lists();
    c.graphics.len() + c.quads.len()
}

/// Exports a clean, sorted, deduplicated `common-pipelines.txt` from one or more
/// cache directories (reading `drawn-pipelines.txt`, `early-pipelines.txt`,
/// `early-pipelines-more.txt`, and `quad-pipelines.txt`) merged with any
/// additional key files. Returns `(graphics_count, quad_count, bytes_written)`.
pub fn export_common_pipelines(
    cache_dirs: &[std::path::PathBuf],
    include_files: &[std::path::PathBuf],
    out: &std::path::Path,
) -> Result<(usize, usize, usize), String> {
    let mut graphics: HashSet<String> = HashSet::new();
    let mut quads: HashSet<String> = HashSet::new();

    for f in include_files {
        let text = std::fs::read_to_string(f)
            .map_err(|e| format!("could not read {}: {e}", f.display()))?;
        parse_common_list(&text, &mut graphics, &mut quads);
    }

    for root in cache_dirs {
        let pdir = if root.join("pipelines").is_dir() {
            root.join("pipelines")
        } else {
            root.clone()
        };
        for name in ["drawn-pipelines.txt", "early-pipelines.txt", "early-pipelines-more.txt"] {
            if let Ok(text) = std::fs::read_to_string(pdir.join(name)) {
                parse_early_keys(&text, &mut graphics);
            }
        }
        if let Ok(text) = std::fs::read_to_string(pdir.join("quad-pipelines.txt")) {
            parse_early_keys(&text, &mut quads);
        }
    }

    let mut sorted_g: Vec<String> = graphics.into_iter().collect();
    sorted_g.sort_unstable();
    let mut sorted_q: Vec<String> = quads.into_iter().collect();
    sorted_q.sort_unstable();

    let mut body = String::with_capacity(
        512 + sorted_g.len() * 33 + sorted_q.len() * 38,
    );
    body.push_str("# Common graphics and mesh pipelines drawn in normal gameplay sessions.\n");
    body.push_str("# Format: one 32-hex lowercase pipeline key per line (BLAKE3 of shader stage +\n");
    body.push_str("# container hash + graphics state; independent of GPU card, driver, or version),\n");
    body.push_str("# plus `quad <32-hex>` lines for quad-mask variants. No paths or names.\n");
    body.push_str("# Regenerate from a cache folder: victory.exe export-common --cache <cache-dir> --out shaders/common-pipelines.txt\n");
    body.push_str(&format!(
        "# Entries: {} graphics/mesh keys, {} quad-mask keys.\n",
        sorted_g.len(),
        sorted_q.len()
    ));
    for k in &sorted_g {
        body.push_str(k);
        body.push('\n');
    }
    for q in &sorted_q {
        body.push_str("quad ");
        body.push_str(q);
        body.push('\n');
    }

    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    }
    std::fs::write(out, body.as_bytes())
        .map_err(|e| format!("could not write {}: {e}", out.display()))?;
    Ok((sorted_g.len(), sorted_q.len(), body.len()))
}

/// Built-in opening-gameplay pipeline keys (menu through first world area).
fn builtin_early_keys() -> &'static HashSet<String> {
    static KEYS: OnceLock<HashSet<String>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let mut keys = HashSet::with_capacity(2048);
        parse_early_keys(BUILTIN_EARLY_KEYS, &mut keys);
        keys
    })
}

fn is_builtin_early_key(key: &str) -> bool {
    builtin_early_keys().contains(key)
}

fn parse_seen_compute_only(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "on" | "yes")
    )
}

/// Opt-in switch (`XIAOHU_PRELOAD_SEEN_COMPUTE_ONLY=1` /
/// `VICTORY_PRELOAD_SEEN_COMPUTE_ONLY=1`, default OFF): limits Tier-1 /
/// `preload --used` compute pipelines to those recorded in gameplay history
/// (`early_keys()`), skipping ~1,489 never-seen compute permutations.
///
/// Risk (why OFF by default): compute pipelines are `lasting()` and are never
/// compile-dropped; if a session dispatches a previously unseen compute
/// pipeline (for example after toggling ray tracing or entering an uncovered
/// effect), the title thread compiles it synchronously on first dispatch
/// (a one-time 0.5-3s hitch), after which it is cached on disk and learned into
/// `early-pipelines.txt`.
fn seen_compute_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_PRELOAD_SEEN_COMPUTE_ONLY")
            .or_else(|_| std::env::var("VICTORY_PRELOAD_SEEN_COMPUTE_ONLY"))
            .ok();
        let on = parse_seen_compute_only(raw.as_deref());
        if on {
            tracing::info!(
                "pipelines: XIAOHU_PRELOAD_SEEN_COMPUTE_ONLY=1 active (unseen compute pipelines deferred to first dispatch)"
            );
        }
        on
    })
}

// Published by early_keys() only when city prewarm is enabled.
static CITY_KEYS_ADDED: OnceLock<usize> = OnceLock::new();

fn warm_early_keys() {
    let _ = early_keys();
    if let Some(&added) = CITY_KEYS_ADDED.get() {
        static LOG: std::sync::Once = std::sync::Once::new();
        LOG.call_once(|| tracing::info!(added, "pipelines: city graphics keys selected for warmup"));
    }
}

/// Set of early gameplay graphics/mesh pipeline keys kept resident in RAM during
/// menu warmup so Boat/Prison world entry hits `p.made` directly (0 ns).
/// Unions the player's own learned history with the shipped common-pipelines
/// list and built-in early keys.
fn early_keys() -> &'static HashSet<String> {
    static KEYS: OnceLock<HashSet<String>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let mut keys = HashSet::with_capacity(8192);
        if let Some(dir) = super::blobs::dir() {
            if let Ok(text) = std::fs::read_to_string(dir.join(EARLY_FILE)) {
                parse_early_keys(&text, &mut keys);
            }
            if let Ok(text) = std::fs::read_to_string(dir.join(EARLY_MORE_FILE)) {
                parse_early_keys(&text, &mut keys);
            }
        }
        keys.extend(builtin_early_keys().iter().cloned());
        keys.extend(common_lists().graphics.iter().cloned());
        if let Some(m) = super::first_use::active() {
            keys.extend(m.draw_order.iter().cloned());
        }
        if xiaohu_core::switch::prewarm_opt_in("XIAOHU_CITY_PSO_PREWARM") {
            let before = keys.len();
            parse_early_keys(CITY_GRAPHICS_KEYS, &mut keys);
            let _ = CITY_KEYS_ADDED.set(keys.len() - before);
        }
        keys
    })
}

/// Load the shared key sets before gameplay workers and title threads can
/// contend on their first lookup. Requires the configured pipeline cache.
pub fn prewarm_pipeline_keys() {
    let _ = early_keys();
}

/// What this PC's own lists may name a pipeline by: its key, and the one it had
/// before keys named the title's own depth format, which only a card that makes
/// 16-bit depth 32 bits wide has (`GraphicsState::earlier_key_str`). Every look
/// into those lists takes both, so an update forgets nothing drawn before it.
#[derive(Clone, Copy, Debug)]
struct Names<'a> {
    key: &'a str,
    earlier: Option<&'a str>,
}

impl<'a> Names<'a> {
    fn any(self, named: impl Fn(&str) -> bool) -> bool {
        named(self.key) || self.earlier.is_some_and(named)
    }

    /// The name with the better place in `ranks`; the key where neither has one.
    fn placed_in(self, ranks: &HashMap<String, usize>) -> &'a str {
        let place = |name: &str| ranks.get(name).copied().unwrap_or(usize::MAX);
        match self.earlier {
            Some(earlier) if place(earlier) < place(self.key) => earlier,
            _ => self.key,
        }
    }
}

fn is_early_key(names: Names<'_>) -> bool {
    names.any(|key| early_keys().contains(key))
}

/// Physical-RAM safety ceiling for [`warm_graphics_cap`]: prevents oversized
/// explicit settings (e.g. `VICTORY_WARM_GRAPHICS_CAP=90000`) from OOM-thrashing
/// 16–32 GB systems unless `VICTORY_WARM_GRAPHICS_CAP_FORCE=1` is set.
fn warm_graphics_ram_ceiling(total_phys: Option<u64>) -> u64 {
    match total_phys {
        Some(total) if total > 0 && total < (20 << 30) => 4_000,
        Some(total) if total >= (44 << 30) => 120_000,
        Some(total) if total >= (24 << 30) => 24_000,
        _ => 8_000,
    }
}

/// Resolves `(cap, clamped_from)` for [`warm_graphics_cap`] from an optional
/// env override, force escape hatch, and total host physical RAM in bytes.
///
/// Defaults scale with physical RAM (`2,000` on `<20 GiB`, `5,000` on
/// `20-24 GiB`, `8,000` on `24-44 GiB`, `16,000` on `>=44 GiB`). Even explicit
/// values clamp against the physical-RAM safety ceiling (`4,000` / `8,000` /
/// `24,000` / `120,000`) unless `force == true` (`VICTORY_WARM_GRAPHICS_CAP_FORCE=1`,
/// which still clamps at `120,000`).
fn resolve_warm_graphics_cap_with_force(
    env_raw: Option<&str>,
    force: bool,
    total_phys: Option<u64>,
) -> (u64, Option<u64>) {
    match env_raw.and_then(|s| s.trim().parse::<u64>().ok()) {
        Some(v) => {
            let ceiling = if force {
                120_000
            } else {
                warm_graphics_ram_ceiling(total_phys)
            };
            let clamped = v.min(ceiling);
            let clamped_from = (clamped < v).then_some(v);
            (clamped, clamped_from)
        }
        None => {
            let default = match total_phys {
                Some(total) if total > 0 && total < (20 << 30) => 2_000,
                Some(total) if total >= (44 << 30) => 16_000,
                Some(total) if total >= (24 << 30) => 8_000,
                _ => 5_000,
            };
            (default, None)
        }
    }
}

/// Resolves [`warm_graphics_cap`] from an optional env override and total host
/// physical RAM in bytes (applying the physical-RAM safety ceiling).
#[cfg_attr(not(test), allow(dead_code))]
fn resolve_warm_graphics_cap(env_raw: Option<&str>, total_phys: Option<u64>) -> u64 {
    resolve_warm_graphics_cap_with_force(env_raw, false, total_phys).0
}

/// Maximum default warm graphics pipeline count under the 12 GB Series X
/// profile: the general default (`8,000`), so the profile does not lower it.
/// A cap of `4,000` was measured on a 12 GB card to save no card memory
/// (resident graphics pipelines stayed below it) while the early known set is
/// larger than `4,000`, which risks pipelines being dropped and made again in
/// long sessions: a stutter risk for no gain.
const CARD12_WARM_GRAPHICS_CAP: u64 = 8_000;

fn resolve_warm_graphics_cap_for_profile(
    env_raw: Option<&str>,
    force: bool,
    total_phys: Option<u64>,
    card12: bool,
) -> (u64, Option<u64>) {
    let (cap, clamped_from) = resolve_warm_graphics_cap_with_force(env_raw, force, total_phys);
    if env_raw.and_then(|s| s.trim().parse::<u64>().ok()).is_none() && card12 {
        (cap.min(CARD12_WARM_GRAPHICS_CAP), clamped_from)
    } else {
        (cap, clamped_from)
    }
}

/// Maximum count of early graphics/mesh pipelines kept resident in RAM at menu
/// warmup (`VICTORY_WARM_GRAPHICS_CAP` / `XIAOHU_WARM_GRAPHICS_CAP`; `0` off).
/// Default: 16,000 on >=44 GiB hosts, 8,000 (~160 MB RAM) on 24-44 GiB hosts,
/// 5,000 on 20-24 GiB hosts, 2,000 (~40 MB) on <20 GiB hosts (capped at 4,000
/// under the 12 GB Series X profile unless explicitly overridden). Explicit
/// values are clamped to the physical-RAM safety ceiling unless
/// `VICTORY_WARM_GRAPHICS_CAP_FORCE=1` is set.
fn warm_graphics_cap() -> u64 {
    static CAP: OnceLock<u64> = OnceLock::new();
    *CAP.get_or_init(|| {
        let env = std::env::var("XIAOHU_WARM_GRAPHICS_CAP")
            .or_else(|_| std::env::var("VICTORY_WARM_GRAPHICS_CAP"))
            .ok();
        let force = std::env::var("XIAOHU_WARM_GRAPHICS_CAP_FORCE")
            .or_else(|_| std::env::var("VICTORY_WARM_GRAPHICS_CAP_FORCE"))
            .ok()
            .is_some_and(|v| v.trim() == "1");
        let total_phys = host_memory_status().map(|(total, _, _)| total);
        let card12 = crate::cardmem::card12_profile();
        let (cap, clamped_from) =
            resolve_warm_graphics_cap_for_profile(env.as_deref(), force, total_phys, card12);
        if let Some(requested) = clamped_from {
            tracing::info!(
                requested,
                clamped = cap,
                ram_gib = format_args!(
                    "{:.1}",
                    total_phys.unwrap_or(0) as f64 / (1024.0 * 1024.0 * 1024.0)
                ),
                "pipelines: clamped VICTORY_WARM_GRAPHICS_CAP to physical-RAM safety ceiling \
                 (set VICTORY_WARM_GRAPHICS_CAP_FORCE=1 to override)"
            );
        }
        tracing::info!(
            cap,
            low_ram = is_low_ram_host(),
            card12,
            early_known = early_keys().len(),
            "pipelines: bounded warm graphics working-set cap (VICTORY_WARM_GRAPHICS_CAP)"
        );
        cap
    })
}

/// Newly drawn gameplay graphics/mesh pipeline keys not already in `early_keys()`,
/// persisted to `early-pipelines.txt` so subsequent runs warm them before world entry.
struct LearnedEarly {
    seen: HashSet<String>,
    fresh: Vec<String>,
}

static LEARNED_EARLY: Mutex<Option<LearnedEarly>> = Mutex::new(None);

fn note_early(key: &str) {
    if super::blobs::dir().is_none() || key.len() != 32 {
        return;
    }
    let mut guard = LEARNED_EARLY.lock().unwrap_or_else(|e| e.into_inner());
    let learned = guard.get_or_insert_with(|| LearnedEarly {
        seen: HashSet::new(),
        fresh: Vec::new(),
    });
    if learned.seen.len() < early_disk_max() && learned.seen.insert(key.to_owned()) {
        learned.fresh.push(key.to_owned());
    }
}

pub(crate) fn early_waiting() -> bool {
    LEARNED_EARLY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|l| !l.fresh.is_empty())
}

pub(crate) fn save_early() {
    let Some(dir) = super::blobs::dir() else {
        return;
    };
    let fresh = {
        let mut guard = LEARNED_EARLY.lock().unwrap_or_else(|e| e.into_inner());
        let Some(learned) = guard.as_mut() else {
            return;
        };
        if learned.fresh.is_empty() {
            return;
        }
        std::mem::take(&mut learned.fresh)
    };
    let path = dir.join(EARLY_FILE);
    let mut existing = HashSet::new();
    if let Ok(text) = std::fs::read_to_string(&path) {
        parse_early_keys(&text, &mut existing);
    }
    let remaining = early_disk_max().saturating_sub(existing.len());
    if remaining == 0 {
        return;
    }
    let to_write: Vec<String> = fresh
        .into_iter()
        .filter(|k| existing.insert(k.clone()))
        .take(remaining)
        .collect();
    if to_write.is_empty() {
        return;
    }
    use std::io::Write;
    let body: String = to_write.iter().map(|k| format!("{k}\n")).collect();
    if let Err(e) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut f| f.write_all(body.as_bytes()))
    {
        tracing::warn!(error = %e, "pipeline early list: failed to append early-pipelines.txt");
    }
}

/// Early graphics/mesh pipelines kept resident in RAM during menu warmup.
static KEPT_WARM_GRAPHICS: AtomicU64 = AtomicU64::new(0);

/// Who gets the places of [`warm_graphics_cap`] when the list names more
/// graphics pipelines than there are places (`XIAOHU_WARM_DRAWN_FIRST`, on):
/// PCs with less than 24 GiB. Without it the first ones made get them, and
/// they are made by the size of their shaders.
struct WarmPlaces {
    keys: HashSet<[u8; 16]>,
    places: u64,
}

static WARM_PLACES: OnceLock<WarmPlaces> = OnceLock::new();

/// Chooses among `listed` (key, place in the order of first draws of earlier
/// runs, whether the opening of the game draws it): those drawn before in
/// that order, then the opening's, then the rest. `cap` places, up to `most`
/// while more than `cap` were drawn. `None` when all fit.
fn choose_warm_places(
    listed: impl Iterator<Item = ([u8; 16], Option<usize>, bool)>,
    cap: u64,
    most: u64,
) -> Option<WarmPlaces> {
    let mut wanted: Vec<(u8, usize, [u8; 16])> = listed
        .map(|(key, drawn, opening)| match drawn {
            Some(rank) => (0, rank, key),
            None => (if opening { 1 } else { 2 }, 0, key),
        })
        .collect();
    wanted.sort_unstable();
    wanted.dedup_by_key(|w| w.2);
    if cap == 0 || wanted.len() as u64 <= cap {
        return None;
    }
    let drawn = wanted.iter().take_while(|w| w.0 == 0).count() as u64;
    let places = drawn.clamp(cap, most.max(cap));
    wanted.truncate(usize::try_from(places).unwrap_or(usize::MAX));
    Some(WarmPlaces { keys: wanted.into_iter().map(|w| w.2).collect(), places })
}

/// The most places [`choose_warm_places`] gives: half as many again as `cap`,
/// within the ceiling for the PC's memory; `cap` itself where a player named it.
fn warm_places_most(cap: u64, named: bool, total_phys: Option<u64>) -> u64 {
    if named { cap } else { (cap + cap / 2).min(warm_graphics_ram_ceiling(total_phys)).max(cap) }
}

/// [`choose_warm_places`] for the startup list, before its pipelines are queued.
fn give_warm_places(listed: &[Arc<Pending>]) {
    if !crate::perf_flags::warm_drawn_first()
        || lru_enabled()
        || keep_graphics_pipelines()
        || preload_env_enabled()
    {
        return;
    }
    let cap = warm_graphics_cap();
    let named = ["XIAOHU_WARM_GRAPHICS_CAP", "VICTORY_WARM_GRAPHICS_CAP"]
        .iter()
        .any(|v| std::env::var(v).is_ok_and(|v| v.trim().parse::<u64>().is_ok()));
    let most = warm_places_most(cap, named, host_memory_status().map(|(total, _, _)| total));
    let ranks = drawn_order_ranks();
    let candidates = listed
        .iter()
        .filter(|p| !p.computes() && p.base.is_none() && (p.early || drawn_before(p.names())))
        .filter_map(|p| {
            let drawn = drawn_before(p.names())
                .then(|| ranks.get(p.names().placed_in(ranks)).copied().unwrap_or(usize::MAX));
            Some((super::created::parse_hex16(&p.key)?, drawn, is_builtin_early_key(&p.key)))
        });
    let chosen = choose_warm_places(candidates, cap, most);
    tracing::info!(
        cap,
        places = chosen.as_ref().map_or(cap, |c| c.places),
        all_fit = chosen.is_none(),
        drawn_before = drawn_set().len(),
        "pipelines: the ones earlier runs drew are kept ready first (XIAOHU_WARM_DRAWN_FIRST=1)"
    );
    if let Some(chosen) = chosen {
        let _ = WARM_PLACES.set(chosen);
    }
}

/// Whether an early or drawn graphics pipeline may take a warm place, and how
/// many places there are.
fn warm_place(key: &str, cap: u64) -> (bool, u64) {
    match WARM_PLACES.get() {
        None => (true, cap),
        Some(w) => (
            super::created::parse_hex16(key).is_some_and(|k| w.keys.contains(&k)),
            w.places,
        ),
    }
}

/// Whether an `early` pipeline (or one drawn before) that was `placed` takes a
/// warm place of the graphics pipelines. Not a quad mask variant, which has
/// its base's `early`: it has places of its own, and past those (only under
/// `XIAOHU_PIPELINE_LRU_CAP`) it is let go.
fn takes_warm_place(early: bool, quad_variant: bool, placed: bool) -> bool {
    early && !quad_variant && placed
}

/// Unasked quad-mask variants kept resident during menu warmup (bounded under LRU).
static KEPT_WARM_QUAD: AtomicU64 = AtomicU64::new(0);

/// Evictable pipeline slot used when `XIAOHU_PIPELINE_LRU_CAP > 0`.
enum EvictSlot {
    Empty,
    Live(Arc<HostPipeline>),
    Failed,
}

const KIND_UNKNOWN: u8 = 0;
const KIND_COMPUTE: u8 = 1;
const KIND_GRAPHICS: u8 = 2;
const KIND_MESH: u8 = 3;
const KIND_QUAD: u8 = 4;

/// Live resident host pipelines by kind (`1=compute, 2=graphics, 3=mesh, 4=quad`).
static RESIDENT_BY_KIND: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// Distinct pipelines ever asked for by a live draw or dispatch in this session.
static DISTINCT_DRAWN: AtomicU64 = AtomicU64::new(0);
/// Pipelines evicted by the LRU sweeper and pipelines reloaded after eviction.
static LRU_EVICTED: AtomicU64 = AtomicU64::new(0);
static LRU_RELOADED: AtomicU64 = AtomicU64::new(0);
static LRU_RELOAD_STATS: crate::latency::LatencyStats = crate::latency::LatencyStats::new();
/// Resident `Pending` entries eligible for cost-aware LRU eviction (populated
/// only when `XIAOHU_PIPELINE_LRU_CAP > 0`).
static RESIDENT_LRU: Mutex<Vec<Arc<Pending>>> = Mutex::new(Vec::new());

/// Safety floor for explicit non-zero `XIAOHU_PIPELINE_LRU_CAP`.
const LRU_CAP_MIN: usize = 256;
/// Minimum idle frame age before a previously drawn pipeline may be evicted
/// (~30-60 seconds at 30-60 fps) so the active scene working set never thrashes
/// across camera turns or short movement loops.
const LRU_COOLDOWN_FRAMES: u64 = 1800;
/// Maximum pipelines evicted in one background sweep pass.
const LRU_SWEEP_BATCH_MAX: usize = 256;
/// Physical-RAM headroom floor (`2 GiB`) checked alongside the 4 GiB commit
/// headroom guard when `XIAOHU_PIPELINE_LRU_CAP > 0`, so 16 GB PCs with large
/// pagefiles stop speculative warm retention before heavy paging starts.
const DRAWN_LOW_PHYS_HEADROOM_BYTES: u64 = 2 << 30;

fn parse_lru_cap(raw: Option<&str>) -> usize {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0;
    };
    let lower = s.to_ascii_lowercase();
    if matches!(lower.as_str(), "0" | "off" | "false" | "no" | "none") {
        return 0;
    }
    match lower.parse::<usize>() {
        Ok(0) => 0,
        Ok(n) => n.max(LRU_CAP_MIN),
        Err(_) => 0,
    }
}

fn parse_opt_bool(raw: Option<&str>, default: bool) -> bool {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return default;
    };
    match s.to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => true,
        "0" | "false" | "off" | "no" => false,
        _ => default,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LruPolicy {
    effective_cap: usize,
    requested_cap: usize,
    gated_off_by_drive: bool,
    drive: super::drive::CacheDriveKind,
    any_drive: bool,
    summary: String,
}

fn resolve_lru_policy(
    raw_cap: Option<&str>,
    source: &str,
    drive: super::drive::CacheDriveKind,
    any_drive: bool,
) -> LruPolicy {
    let requested_cap = parse_lru_cap(raw_cap);
    if requested_cap == 0 {
        let summary = if raw_cap.map(str::trim).is_some_and(|s| !s.is_empty()) {
            format!("off ({source})")
        } else {
            "off (default)".to_owned()
        };
        return LruPolicy {
            effective_cap: 0,
            requested_cap: 0,
            gated_off_by_drive: false,
            drive,
            any_drive,
            summary,
        };
    }
    if drive.is_ssd() {
        return LruPolicy {
            effective_cap: requested_cap,
            requested_cap,
            gated_off_by_drive: false,
            drive,
            any_drive,
            summary: format!("on ({requested_cap}, SSD, {source})"),
        };
    }
    if any_drive {
        return LruPolicy {
            effective_cap: requested_cap,
            requested_cap,
            gated_off_by_drive: false,
            drive,
            any_drive,
            summary: format!(
                "on ({requested_cap}, forced by XIAOHU_PIPELINE_LRU_CAP_ANY_DRIVE=1 on {}, {source})",
                drive.reason()
            ),
        };
    }
    LruPolicy {
        effective_cap: 0,
        requested_cap,
        gated_off_by_drive: true,
        drive,
        any_drive,
        summary: format!(
            "off (cache on {}, not SSD, requested {requested_cap} from {source})",
            drive.reason()
        ),
    }
}

fn lru_policy() -> &'static LruPolicy {
    static POLICY: OnceLock<LruPolicy> = OnceLock::new();
    POLICY.get_or_init(|| {
        let (raw_cap, source) = match std::env::var("XIAOHU_PIPELINE_LRU_CAP") {
            Ok(v) if !v.trim().is_empty() => (Some(v), "XIAOHU_PIPELINE_LRU_CAP"),
            _ => match std::env::var("VICTORY_PIPELINE_LRU_CAP") {
                Ok(v) if !v.trim().is_empty() => (Some(v), "VICTORY_PIPELINE_LRU_CAP"),
                _ => (None, "default"),
            },
        };
        let raw_any = std::env::var("XIAOHU_PIPELINE_LRU_CAP_ANY_DRIVE")
            .or_else(|_| std::env::var("VICTORY_PIPELINE_LRU_CAP_ANY_DRIVE"))
            .ok();
        let any_drive = parse_opt_bool(raw_any.as_deref(), false);
        let requested_cap = parse_lru_cap(raw_cap.as_deref());
        // Only probe the OS storage drive when a non-zero cap was requested.
        let drive = if requested_cap > 0 {
            let cache_path = super::blobs::dir().map(std::path::PathBuf::as_path);
            super::drive::detect_cache_drive(cache_path)
        } else {
            super::drive::CacheDriveKind::NotSsd("unprobed")
        };
        let policy = resolve_lru_policy(raw_cap.as_deref(), source, drive, any_drive);
        if policy.gated_off_by_drive {
            tracing::info!(
                requested_cap = policy.requested_cap,
                drive_reason = policy.drive.reason(),
                "pipeline cap off: cache on a drive with seek penalty (hard disk) or unknown"
            );
        } else if policy.effective_cap > 0 {
            tracing::info!(
                cap = policy.effective_cap,
                drive = policy.drive.reason(),
                any_drive = policy.any_drive,
                cooldown_frames = LRU_COOLDOWN_FRAMES,
                "pipelines: resident pipeline LRU cap active (XIAOHU_PIPELINE_LRU_CAP)"
            );
        }
        policy
    })
}

/// Formats the effective `XIAOHU_PIPELINE_LRU_CAP` state for the startup
/// `in effect: memory:` line and diagnostic reports, using the resolved
/// config `source` (`"launcher"`, `"settings.ini"`, `"environment"`, etc.).
pub(crate) fn lru_cap_status_with_source(source: &str) -> (usize, String) {
    let p = lru_policy();
    let label = if p.effective_cap > 0 {
        if p.any_drive && !p.drive.is_ssd() {
            format!(
                "on ({source}, {}, forced by XIAOHU_PIPELINE_LRU_CAP_ANY_DRIVE=1 on {})",
                p.effective_cap,
                p.drive.reason()
            )
        } else {
            format!("on ({source}, {}, SSD)", p.effective_cap)
        }
    } else if p.gated_off_by_drive {
        format!(
            "off (cache on {}, not SSD, requested {} from {source})",
            p.drive.reason(),
            p.requested_cap
        )
    } else if source == "default" {
        "off".to_owned()
    } else {
        format!("off ({source})")
    };
    (p.effective_cap, label)
}

/// Opt-in cap on simultaneously resident host pipelines
/// (`XIAOHU_PIPELINE_LRU_CAP` / `VICTORY_PIPELINE_LRU_CAP`, default `0` = OFF).
/// Only takes effect when the pipeline cache folder resides on an SSD without
/// a seek penalty unless `XIAOHU_PIPELINE_LRU_CAP_ANY_DRIVE=1` is set.
pub(crate) fn pipeline_lru_cap() -> usize {
    lru_policy().effective_cap
}

#[inline]
fn lru_enabled() -> bool {
    pipeline_lru_cap() > 0
}

/// Opt-in `blob_key` deduplication of live `ID3D12PipelineState` objects across
/// distinct `Pending` keys (`XIAOHU_PIPELINE_DEDUP` / `VICTORY_PIPELINE_DEDUP`,
/// default OFF; defaults ON when `XIAOHU_PIPELINE_LRU_CAP > 0`).
pub(super) fn pipeline_dedup() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_PIPELINE_DEDUP")
            .or_else(|_| std::env::var("VICTORY_PIPELINE_DEDUP"))
            .ok();
        let on = parse_opt_bool(raw.as_deref(), lru_enabled());
        if on {
            tracing::info!(
                on,
                "pipelines: live ID3D12PipelineState blob_key deduplication active (XIAOHU_PIPELINE_DEDUP)"
            );
        }
        on
    })
}

/// Free-physical-RAM guard on speculative warm retention
/// (`XIAOHU_PIPELINE_RAM_GUARD` / `VICTORY_PIPELINE_RAM_GUARD`, default OFF; defaults ON
/// when `XIAOHU_PIPELINE_LRU_CAP > 0`, and the 16 GB profile turns it on). Below 2 GiB
/// of available physical RAM no further pipelines are kept ahead of use; nothing in
/// use is released. The commit-limit check alone misses PCs with large pagefiles.
fn pipeline_ram_guard() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_PIPELINE_RAM_GUARD")
            .or_else(|_| std::env::var("VICTORY_PIPELINE_RAM_GUARD"))
            .ok();
        parse_opt_bool(raw.as_deref(), lru_enabled())
    })
}

/// Opt-in lazy residency for unasked compute pipelines
/// (`XIAOHU_LAZY_COMPUTE_PIPELINES` / `VICTORY_LAZY_COMPUTE_PIPELINES`, default
/// OFF; defaults ON when `XIAOHU_PIPELINE_LRU_CAP > 0`). Unasked compute
/// pipelines with blobs on disk are skipped at startup and loaded on first
/// dispatch from their cached blob (~0.5 ms on NVIDIA) instead of pinning
/// ~1 GB of unused compute PSOs at minute 0.
fn lazy_compute_pipelines() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_LAZY_COMPUTE_PIPELINES")
            .or_else(|_| std::env::var("VICTORY_LAZY_COMPUTE_PIPELINES"))
            .ok();
        let on = parse_opt_bool(raw.as_deref(), lru_enabled());
        if on {
            tracing::info!(
                on,
                "pipelines: lazy compute residency active (XIAOHU_LAZY_COMPUTE_PIPELINES)"
            );
        }
        on
    })
}

fn pipeline_kind_of(p: &Pending, host_pso: &HostPipeline) -> u8 {
    if host_pso.compute {
        KIND_COMPUTE
    } else if p.base.is_some() {
        KIND_QUAD
    } else if host_pso.mesh {
        KIND_MESH
    } else {
        KIND_GRAPHICS
    }
}

fn note_resident_added(kind: u8) {
    if let Some(c) = RESIDENT_BY_KIND.get(usize::from(kind)) {
        c.fetch_add(1, Ordering::Relaxed);
    }
}

fn note_resident_removed(kind: u8) {
    if let Some(c) = RESIDENT_BY_KIND.get(usize::from(kind)) {
        let _ = c.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| Some(n.saturating_sub(1)));
    }
}

fn resident_total() -> u64 {
    RESIDENT_BY_KIND[KIND_COMPUTE as usize].load(Ordering::Relaxed)
        + RESIDENT_BY_KIND[KIND_GRAPHICS as usize].load(Ordering::Relaxed)
        + RESIDENT_BY_KIND[KIND_MESH as usize].load(Ordering::Relaxed)
        + RESIDENT_BY_KIND[KIND_QUAD as usize].load(Ordering::Relaxed)
}

/// Logs one concise residency & memory summary line (called at menu-hold end,
/// periodically on the background progress thread, and at shutdown).
pub(crate) fn log_residency_summary(when: &str) {
    let rc = RESIDENT_BY_KIND[KIND_COMPUTE as usize].load(Ordering::Relaxed);
    let rg = RESIDENT_BY_KIND[KIND_GRAPHICS as usize].load(Ordering::Relaxed);
    let rm = RESIDENT_BY_KIND[KIND_MESH as usize].load(Ordering::Relaxed);
    let rq = RESIDENT_BY_KIND[KIND_QUAD as usize].load(Ordering::Relaxed);
    let total = rc + rg + rm + rq;
    let reload = LRU_RELOAD_STATS.snapshot();
    tracing::info!(
        when,
        lru_cap = pipeline_lru_cap(),
        dedup = pipeline_dedup(),
        lazy_compute = lazy_compute_pipelines(),
        resident_total = total,
        resident_compute = rc,
        resident_graphics = rg,
        resident_mesh = rm,
        resident_quad = rq,
        distinct_drawn = DISTINCT_DRAWN.load(Ordering::Relaxed),
        dedup_hits = super::host::pso_dedup_hits(),
        evicted = LRU_EVICTED.load(Ordering::Relaxed),
        reloaded = LRU_RELOADED.load(Ordering::Relaxed),
        reload_mean_us = format_args!("{:.1}", reload.mean_us),
        reload_p99_us = format_args!("{:.1}", reload.p99_us),
        reload_max_us = format_args!("{:.1}", reload.max_us),
        wait_compile_drop = WAIT_COMPILE_DROP_CALLS.load(Ordering::Relaxed),
        compile_dropped = COMPILE_DROPPED.load(Ordering::Relaxed),
        priv_commit_mb = crate::host::private_bytes() >> 20,
        priv_ws_mb = crate::host::private_resident().unwrap_or(0) >> 20,
        "pipelines: residency summary"
    );
    if when == "exit" {
        refused::end();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LruCandidate {
    idx: usize,
    last_used: u64,
    kind: u8,
    has_disk_blob: bool,
    /// On the shipped common list (programs seen across hours of play: shadows, sky,
    /// characters, cars, post, UI): never evicted, only rarely used programs swap.
    protected: bool,
}

/// Eviction weight multiplier per pipeline kind reflecting measured NVIDIA RAM
/// saved per ms of blob reload cost: compute (~400 KB / 0.46 ms) and graphics
/// (~235 KB / 0.42 ms) are preferred ahead of mesh (~200 KB / 2.52 ms).
fn lru_kind_weight(kind: u8) -> u64 {
    match kind {
        KIND_COMPUTE => 4,
        KIND_GRAPHICS | KIND_QUAD => 3,
        KIND_MESH => 1,
        _ => 2,
    }
}

/// Selects indices from `candidates` to evict so resident count drops toward
/// `cap * 9 / 10` (10% hysteresis, capped at `batch_max` per pass).
/// Never evicts a pipeline without a verified on-disk blob or used within the
/// last `cooldown_frames` frames. Unasked startup-warmed pipelines (`last_used == 0`)
/// are evicted ahead of previously drawn pipelines.
fn select_lru_evictions(
    candidates: &[LruCandidate],
    resident_count: usize,
    cap: usize,
    now_frame: u64,
    cooldown_frames: u64,
    batch_max: usize,
) -> Vec<usize> {
    if cap == 0 || resident_count <= cap {
        return Vec::new();
    }
    let target = (cap * 9) / 10;
    let want = resident_count.saturating_sub(target).min(batch_max);
    if want == 0 {
        return Vec::new();
    }
    // Tuple: (tier: 0=unasked, 1=idle drawn; priority_score descending; idx ascending)
    let mut eligible: Vec<(u8, u64, usize)> = Vec::new();
    for c in candidates {
        if !c.has_disk_blob || c.protected {
            continue;
        }
        let w = lru_kind_weight(c.kind);
        if c.last_used == 0 {
            eligible.push((0, w, c.idx));
        } else {
            let idle = now_frame.saturating_sub(c.last_used);
            if idle >= cooldown_frames {
                eligible.push((1, idle.saturating_mul(w), c.idx));
            }
        }
    }
    eligible.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)).then_with(|| a.2.cmp(&b.2)));
    eligible.into_iter().take(want).map(|(_, _, idx)| idx).collect()
}

/// The LRU cap never evicts pipelines on the shipped common list
/// (`XIAOHU_PIPELINE_LRU_PROTECT_COMMON`, default ON; `0` restores the plain cap).
fn lru_protects_common() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_PIPELINE_LRU_PROTECT_COMMON")
            .or_else(|_| std::env::var("VICTORY_PIPELINE_LRU_PROTECT_COMMON"))
            .ok();
        parse_opt_bool(raw.as_deref(), true)
    })
}

/// Whether the LRU cap must keep `key` resident: common graphics/mesh keys and the
/// quad-mask variants (`quad_key(base)`) of common quad bases.
fn lru_protected_key(key: &str) -> bool {
    static KEYS: OnceLock<HashSet<String>> = OnceLock::new();
    if !lru_protects_common() {
        return false;
    }
    KEYS.get_or_init(|| {
        let c = common_lists();
        let mut keys: HashSet<String> = c.graphics.iter().cloned().collect();
        keys.extend(c.quads.iter().map(|b| quad_key(b)));
        keys
    })
    .contains(key)
}

/// Runs one background cost-aware LRU eviction pass when resident count exceeds
/// `XIAOHU_PIPELINE_LRU_CAP`, dropping evicted `Arc<HostPipeline>`s outside all
/// locks.
fn evict_lru_pass() {
    let cap = pipeline_lru_cap();
    if cap == 0 || HOLD.load(Ordering::Relaxed) || AT_PHASES.load(Ordering::Relaxed) {
        return;
    }
    let now_resident = resident_total() as usize;
    if now_resident <= cap {
        return;
    }
    let now_frame = crate::frame::current();
    let snapshot: Vec<Arc<Pending>> = {
        let mut list = RESIDENT_LRU.lock().unwrap_or_else(|e| e.into_inner());
        // Drop any entries that are no longer live before scoring.
        list.retain(|p| p.is_live_evictable());
        list.clone()
    };
    let candidates: Vec<LruCandidate> = snapshot
        .iter()
        .enumerate()
        .map(|(idx, p)| LruCandidate {
            idx,
            last_used: p.last_used_frame.load(Ordering::Acquire),
            kind: p.evict_kind.load(Ordering::Relaxed),
            has_disk_blob: super::blobs::warm_map_hit(&p.key),
            protected: lru_protected_key(&p.key),
        })
        .collect();
    let victims = select_lru_evictions(
        &candidates,
        now_resident,
        cap,
        now_frame,
        LRU_COOLDOWN_FRAMES,
        LRU_SWEEP_BATCH_MAX,
    );
    if victims.is_empty() {
        return;
    }
    let mut dropped_psos: Vec<Arc<HostPipeline>> = Vec::with_capacity(victims.len());
    let mut evicted_ptrs: HashSet<usize> = HashSet::with_capacity(victims.len());
    for idx in victims {
        let p = &snapshot[idx];
        // Serialize with `start()` / `release_if_unasked()` via `QUEUE` so a
        // racing draw either observes the live PSO before eviction or sees
        // `Empty` + `NOT_QUEUED` after eviction and cleanly re-queues it.
        let taken = {
            let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            let last = p.last_used_frame.load(Ordering::Acquire);
            if last != 0 && now_frame.saturating_sub(last) < LRU_COOLDOWN_FRAMES {
                None
            } else if p.queue_state.load(Ordering::Acquire) != MAKING {
                None
            } else {
                let mut slot = p.evictable.write().unwrap_or_else(|e| e.into_inner());
                match std::mem::replace(&mut *slot, EvictSlot::Empty) {
                    EvictSlot::Live(arc) => {
                        p.compiling.store(false, Ordering::Release);
                        p.warmed.store(true, Ordering::Release);
                        p.evicted_once.store(true, Ordering::Release);
                        p.asked_queued.store(false, Ordering::Release);
                        p.queue_state.store(NOT_QUEUED, Ordering::Release);
                        Some(arc)
                    }
                    other => {
                        *slot = other;
                        None
                    }
                }
            }
        };
        if let Some(arc) = taken {
            let kind = p.evict_kind.load(Ordering::Relaxed);
            note_resident_removed(kind);
            LRU_EVICTED.fetch_add(1, Ordering::Relaxed);
            evicted_ptrs.insert(Arc::as_ptr(p) as usize);
            dropped_psos.push(arc);
        }
    }
    if !evicted_ptrs.is_empty() {
        let mut list = RESIDENT_LRU.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|p| !evicted_ptrs.contains(&(Arc::as_ptr(p) as usize)));
    }
    // Release COM `ID3D12PipelineState` objects outside all locks (`HostList::keep`
    // retains its own COM reference for any in-flight GPU command list).
    if crate::host::is_intel() {
        for arc in dropped_psos {
            crate::host::retire(arc);
        }
    } else {
        drop(dropped_psos);
    }
}

/// What a host pipeline is made from, and the host pipeline once made.
#[repr(C)]
pub(crate) struct Pending {
    /// The frame a draw or dispatch first asked for it in ([`first_ask`]).
    /// Packed on cache line 0 alongside `made_ptr` for single-line `ready()` hits.
    asked: AtomicU64,
    /// Stable pointer to the compiled `Box<HostPipeline>` stored inside `self.made`
    /// (or `self.again`) when `lru_enabled()` is false (`null` until made or if compilation failed).
    made_ptr: std::sync::atomic::AtomicPtr<HostPipeline>,
    /// Most recent title frame that bound/used this pipeline (`0` = never drawn yet).
    last_used_frame: AtomicU64,
    /// First frame that waited (or saw budget exhausted) for this pipeline under
    /// `VICTORY_PIPELINE_WAIT_ONCE`.
    waited_frame: AtomicU64,
    /// Background worker currently making this pipeline (its index plus one,
    /// [`worker_id`]); `0` when none. Set under `QUEUE` on pop and cleared
    /// by [`Making`] only if it still holds the departing worker's id.
    maker: AtomicU32,
    queue_state: AtomicU8,
    /// Kind tag (`KIND_*`) recorded when made, for cost-aware LRU eviction & telemetry.
    evict_kind: AtomicU8,
    /// True once `start(p, REQUESTED)` has observed `p.asked != u64::MAX` under
    /// `QUEUE.lock()`, enabling a lock-free fast-path on subsequent draws.
    asked_queued: AtomicBool,
    /// First frame that waited (or saw budget exhausted) for this pipeline under
    /// `VICTORY_PIPELINE_WAIT_ONCE`.
    /// Latest title frame in which a budgeted wait (`VICTORY_PIPELINE_WAIT_MS`)
    /// dropped a draw with this pipeline (`NO_DROPPED_FRAME` while never
    /// dropped). Tracking the latest missed frame instead of a boolean
    /// keeps same-frame repeats (including zero-budget returns and
    /// out-of-order concurrent misses) from escalating into an unbounded
    /// `wait_for` / inline `claim()` while a worker is building the PSO, while
    /// a strictly later frame still waits in full, so an unknown one-time
    /// draw is lost at most in one frame.
    dropped_frame: AtomicU64,
    /// Set once evicted by the LRU sweeper so reloads are timed and guaranteed
    /// to wait cleanly for `lasting()` pipelines.
    evicted_once: AtomicBool,
    /// Whether this pipeline is in the early gameplay set kept warm in RAM.
    early: bool,
    /// Whether this is a fullscreen/screen/postprocess graphics pass
    /// (wait-protected under [`compile_drop`] so screen-wide passes never drop).
    screen: bool,
    /// True while a worker is actively running a cold driver compile
    /// (`Create*PipelineState(None)`) for this pipeline ([`compile_begins`]).
    compiling: AtomicBool,
    /// It was made with nothing asking for it and released
    /// ([`Pending::make`]): the title's creation of it queues it no more
    /// ([`queue`]), the first draw or dispatch with it does.
    warmed: AtomicBool,
    /// Owns a world-load retention place. Set and cleared under QUEUE.
    world: AtomicBool,
    /// Marked for ahead-of-first-use worker building and residency under
    /// `XIAOHU_PIPELINE_AHEAD` (fits in existing trailing padding before `shaders`).
    ahead: AtomicBool,
    // --- Cold fields (past cache line 0) ---
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Arc<GraphicsState>>,
    made: OnceLock<Option<Box<HostPipeline>>>,
    /// Per-pipeline completion waiter state so waking one completed pipeline
    /// does not wake title threads waiting on unrelated pipelines.
    done: (Mutex<()>, Condvar),
    /// Evictable host-pipeline slot used only when `XIAOHU_PIPELINE_LRU_CAP > 0`.
    evictable: RwLock<EvictSlot>,
    /// What identifies it across runs (shader containers and state).
    key: String,
    /// Draws and dispatches dropped while it was being made: how many, the
    /// first and the last frame ([`note_dropped`]).
    #[cfg(feature = "diagnostics")]
    dropped: Mutex<Option<(u64, u64, u64)>>,
    /// Drops observed when `XIAOHU_LOG_DROPS=1` (0 when off).
    drop_seen: AtomicU64,
    /// A title thread waited for it ([`waiting_for`]): its creation counts
    /// towards the in-play split, whichever thread made it
    /// ([`super::blobs::in_play`]).
    waited: AtomicBool,
    /// Sibling warm-up state (`SIBLING_NONE`..=`SIBLING_HIT`) under
    /// `XIAOHU_WARM_SIBLINGS` (fits in cold padding before `base`).
    sibling: AtomicU8,
    /// Warm-map carry-over hint role (`CARRY_NONE`..=`CARRY_TIER2_RESIDENT`)
    /// under `XIAOHU_WARM_MAP_CARRY` (fits in cold padding before `base`).
    carry_kind: AtomicU8,
    /// Title threads that stand still for it now ([`DoneWaiterGuard`]; fits in
    /// cold padding before `base`).
    blocked: AtomicU32,
    /// The quad mask variant of this one's pipeline ([`Pending::quad_of`]),
    /// made with its graphics state.
    base: Option<Arc<Pending>>,
    /// The key this PC's own lists may still name it by ([`Names`]).
    earlier: Option<String>,
    /// How many of its shaders no pipeline queued before it had, for the
    /// progress bar ([`progress_filled`]): added to when it is queued
    /// ([`Queue::push`]), taken when it is made ([`finished`]). Added to, not
    /// set: released and asked for again, it can be queued anew before the
    /// worker that made it counts it.
    new_shaders: AtomicU64,
    /// The pipeline of one whose `made` holds `None` because memory was short,
    /// made later ([`refused`]). Read only where `made` holds `None`; draws
    /// take it from `made_ptr` like every other.
    again: OnceLock<Box<HostPipeline>>,
    /// Queued for that ([`Queue::push_again`]).
    try_again: AtomicBool,
    /// Its blob did not make it on a title thread under AMD's guard ([`make_here`]):
    /// from then on it is a worker's, never taken for a load again.
    load_missed: AtomicBool,
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Arc<GraphicsState>>) -> Pending {
        let key = key_of_described(
            shaders.iter().map(|s| (s.stage, s.hash.as_str())),
            graphics.as_deref().map_or("", GraphicsState::key_str),
        );
        Self::new_with_key(shaders, graphics, key)
    }

    #[allow(dead_code)]
    pub(crate) fn new_described(
        shaders: Vec<Arc<Shader>>,
        graphics: Option<Arc<GraphicsState>>,
        described: &str,
    ) -> Pending {
        let key = key_of_described(shaders.iter().map(|s| (s.stage, s.hash.as_str())), described);
        Self::new_with_key(shaders, graphics, key)
    }

    fn new_with_key(
        shaders: Vec<Arc<Shader>>,
        graphics: Option<Arc<GraphicsState>>,
        key: String,
    ) -> Pending {
        let earlier = graphics.as_deref().and_then(GraphicsState::earlier_key_str).map(|described| {
            key_of_described(shaders.iter().map(|s| (s.stage, s.hash.as_str())), described)
        });
        let names = Names { key: &key, earlier: earlier.as_deref() };
        let early = graphics.is_some() && is_early_key(names);
        let screen = is_screen_pass(&shaders, graphics.as_deref());
        Pending {
            asked: AtomicU64::new(u64::MAX),
            made_ptr: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            last_used_frame: AtomicU64::new(0),
            waited_frame: AtomicU64::new(u64::MAX),
            maker: AtomicU32::new(0),
            queue_state: AtomicU8::new(NOT_QUEUED),
            evict_kind: AtomicU8::new(KIND_UNKNOWN),
            asked_queued: AtomicBool::new(false),
            dropped_frame: AtomicU64::new(NO_DROPPED_FRAME),
            evicted_once: AtomicBool::new(false),
            early,
            screen,
            compiling: AtomicBool::new(false),
            warmed: AtomicBool::new(false),
            world: AtomicBool::new(false),
            ahead: AtomicBool::new(false),
            shaders,
            graphics,
            made: OnceLock::new(),
            done: (Mutex::new(()), Condvar::new()),
            evictable: RwLock::new(EvictSlot::Empty),
            key,
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            drop_seen: AtomicU64::new(0),
            waited: AtomicBool::new(false),
            sibling: AtomicU8::new(SIBLING_NONE),
            carry_kind: AtomicU8::new(CARRY_NONE),
            blocked: AtomicU32::new(0),
            base: None,
            earlier,
            new_shaders: AtomicU64::new(0),
            again: OnceLock::new(),
            try_again: AtomicBool::new(false),
            load_missed: AtomicBool::new(false),
        }
    }

    /// What the quad mask variant of `base`'s host pipeline is made from
    /// (`super::quad_pipeline`): the same shaders and graphics state, and a key
    /// of its own.
    pub(crate) fn quad_of(base: &Arc<Pending>) -> Pending {
        Pending {
            asked: AtomicU64::new(u64::MAX),
            made_ptr: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
            last_used_frame: AtomicU64::new(0),
            waited_frame: AtomicU64::new(u64::MAX),
            maker: AtomicU32::new(0),
            queue_state: AtomicU8::new(NOT_QUEUED),
            evict_kind: AtomicU8::new(KIND_QUAD),
            asked_queued: AtomicBool::new(false),
            dropped_frame: AtomicU64::new(NO_DROPPED_FRAME),
            evicted_once: AtomicBool::new(false),
            early: base.early,
            screen: base.screen,
            compiling: AtomicBool::new(false),
            warmed: AtomicBool::new(false),
            world: AtomicBool::new(false),
            ahead: AtomicBool::new(false),
            shaders: base.shaders.clone(),
            graphics: None,
            made: OnceLock::new(),
            done: (Mutex::new(()), Condvar::new()),
            evictable: RwLock::new(EvictSlot::Empty),
            key: quad_key(&base.key),
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            drop_seen: AtomicU64::new(0),
            waited: AtomicBool::new(false),
            sibling: AtomicU8::new(SIBLING_NONE),
            carry_kind: AtomicU8::new(CARRY_NONE),
            blocked: AtomicU32::new(0),
            base: Some(base.clone()),
            // No state that takes the quad mask has 16-bit depth (`GraphicsState::takes_quad_mask`).
            earlier: None,
            new_shaders: AtomicU64::new(0),
            again: OnceLock::new(),
            try_again: AtomicBool::new(false),
            load_missed: AtomicBool::new(false),
        }
    }

    /// What identifies it across runs ([`key_of`]).
    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    /// What this PC's own lists may name it by.
    fn names(&self) -> Names<'_> {
        Names { key: &self.key, earlier: self.earlier.as_deref() }
    }

    #[inline]
    fn is_resolved(&self) -> bool {
        if !lru_enabled() {
            self.made.get().is_some()
        } else {
            !matches!(
                *self.evictable.read().unwrap_or_else(|e| e.into_inner()),
                EvictSlot::Empty
            )
        }
    }

    #[inline]
    fn is_live_evictable(&self) -> bool {
        matches!(
            *self.evictable.read().unwrap_or_else(|e| e.into_inner()),
            EvictSlot::Live(_)
        )
    }

    #[inline]
    fn get_live(&self) -> Option<HostPipelineRef<'_>> {
        if !lru_enabled() {
            return match self.made.get() {
                Some(Some(made)) => Some(HostPipelineRef::Borrowed(made)),
                Some(None) => self.again.get().map(|made| HostPipelineRef::Borrowed(made)),
                None => None,
            };
        }
        let guard = self.evictable.read().unwrap_or_else(|e| e.into_inner());
        match &*guard {
            EvictSlot::Live(arc) => Some(HostPipelineRef::Owned(Arc::clone(arc))),
            EvictSlot::Empty | EvictSlot::Failed => None,
        }
    }

    #[inline]
    fn record_use(&self, frame: u64) {
        let f = frame.max(1);
        if self.last_used_frame.load(Ordering::Relaxed) != f {
            self.last_used_frame.store(f, Ordering::Relaxed);
        }
    }

    /// Where something asked for it, being made counts as a use, or the next
    /// sweep ([`evict_lru_pass`]) takes it from the thread that waits for it: one
    /// used never, or long ago, goes first. Asked after it stands in its slot: who
    /// asks later finds it there.
    fn use_if_asked(&self, frame: u64) {
        if self.asked.load(Ordering::Acquire) != u64::MAX {
            self.record_use(frame);
        }
    }

    fn finish_world_publish(&self, available: bool) {
        if self.computes() {
            return;
        }
        // New admissions now see the terminal result. Finish accounting for any
        // admission that saw an unfinished pipeline while it held QUEUE.
        let queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if !available {
            queue.return_world_place(self);
        } else if self.world.load(Ordering::Relaxed) {
            WORLD_LOAD_KEPT.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn set_failed(&self) {
        let transitioned = if !lru_enabled() {
            self.made.set(None).is_ok()
        } else {
            let mut slot = self.evictable.write().unwrap_or_else(|e| e.into_inner());
            if matches!(*slot, EvictSlot::Empty) {
                *slot = EvictSlot::Failed;
                true
            } else {
                false
            }
        };
        if transitioned {
            self.finish_world_publish(false);
        }
    }

    /// Makes the host pipeline, and keeps it if it is a compute pipeline,
    /// if a draw has asked for it or if it cannot be made (which is kept
    /// as the answer); a graphics pipeline nothing has asked for is
    /// released, its blob on disk, and stands as not queued again. That
    /// choice is made under the queue's lock, where a first ask queues it
    /// ([`start`]): an ask before the choice is seen by it, and one after
    /// finds the pipeline not queued.
    fn make(self: &Arc<Self>, worker_cpu: Option<usize>) {
        self.catch_make(|| self.make_inner(worker_cpu));
    }

    /// A translator panic must not kill a worker or leave WAITING permanently elevated.
    /// The caller still accounts for this pipeline after this returns.
    fn catch_make(&self, make: impl FnOnce()) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(make)).is_ok() {
            return;
        }
        if self.take_carry_kind() != CARRY_NONE {
            CARRY_MISSED.fetch_add(1, Ordering::Relaxed);
        }
        if !self.is_resolved() {
            self.set_failed();
        }
        let unavailable = self.get_live().is_none();
        self.notify_done();
        tracing::error!(pipeline = %self.key, unavailable, "pipeline: making panicked");
    }

    fn notify_done(&self) {
        fence(Ordering::SeqCst);
        let (lock, done) = &self.done;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }

    fn take_carry_kind(&self) -> u8 {
        self.carry_kind.swap(CARRY_NONE, Ordering::AcqRel)
    }

    fn is_carry_resident(&self) -> bool {
        self.carry_kind.load(Ordering::Acquire) == CARRY_TIER2_RESIDENT
    }

    fn make_inner(self: &Arc<Self>, worker_cpu: Option<usize>) {
        if self.is_resolved() {
            if self.try_again.swap(false, Ordering::AcqRel) {
                self.make_again(|| self.host_pipeline(worker_cpu));
                return;
            }
            if self.take_carry_kind() != CARRY_NONE {
                if self.get_live().is_some() && super::blobs::warm_map_hit(&self.key) {
                    CARRY_RESOLVED.fetch_add(1, Ordering::Relaxed);
                } else {
                    CARRY_MISSED.fetch_add(1, Ordering::Relaxed);
                }
            }
            return;
        }
        let started = log_drops().then(Instant::now);
        let reload_started = self.evicted_once.load(Ordering::Acquire).then(Instant::now);
        if let Some(why) = left_out(&self.shaders) {
            if self.take_carry_kind() != CARRY_NONE {
                CARRY_MISSED.fetch_add(1, Ordering::Relaxed);
            }
            tracing::info!(pipeline = %self.key, reason = why, "pipeline: left out");
            self.set_failed();
            self.notify_done();
            return;
        }
        if amd_guard::is_quarantined(&self.key) {
            if self.take_carry_kind() != CARRY_NONE {
                CARRY_MISSED.fetch_add(1, Ordering::Relaxed);
            }
            tracing::warn!(
                pipeline = %self.key,
                "pipeline: skipped (listed in warm-bad.txt after two amdxc64 crashes; XIAOHU_AMD_COMPILER_GUARD=0 disables)"
            );
            self.set_failed();
            self.notify_done();
            return;
        }
        let prev_making = MAKING_HERE.with(|m| m.replace(Arc::as_ptr(self)));
        let _making_over = MakingOver {
            current: Arc::as_ptr(self),
            prev: prev_making,
        };
        self.make_with(|| self.host_pipeline(worker_cpu), started, reload_started);
    }

    /// The host's making of it. Whether the host refused it for want of
    /// memory is known to [`refused::memory_was_short`] afterwards.
    fn host_pipeline(&self, worker_cpu: Option<usize>) -> Option<HostPipeline> {
        refused::forget();
        if refused::test_refuses(self.asked.load(Ordering::Relaxed) != u64::MAX) {
            return None;
        }
        // A released manifest hit never comes here. A draw can ask
        // during lookup, so check urgency again just before host work.
        #[cfg(all(windows, target_arch = "x86_64"))]
        let _affinity = worker_cpu.and_then(|cpu| {
            affinity::pin(cpu, warming_up(), self.asked.load(Ordering::Relaxed))
        });
        #[cfg(not(all(windows, target_arch = "x86_64")))]
        let _ = worker_cpu;
        match &self.base {
            None => HostPipeline::new_for_pending(&self.shaders, self.graphics.as_deref(), false, &self.key),
            Some(base) => {
                let made = HostPipeline::new_for_pending(&self.shaders, base.graphics.as_deref(), true, &self.key);
                if let Some(p) = &made {
                    tracing::debug!(shaders = ?self.shaders, pixel_stage_added = p.quad_stage, "quad mask variant: made");
                    #[cfg(feature = "diagnostics")]
                    crate::draw::quad_variant_made(p.quad_stage);
                }
                made
            }
        }
    }

    /// A new try of one refused for want of memory ([`refused`]), on the
    /// worker that took it from the queue. "None" stays its answer until the
    /// pipeline is there: no draw waits for this.
    fn make_again(self: &Arc<Self>, host: impl FnOnce() -> Option<HostPipeline>) {
        let mut trying = refused::Trying::begin(self);
        if amd_guard::is_quarantined(&self.key) {
            return;
        }
        let prev = MAKING_HERE.with(|m| m.replace(Arc::as_ptr(self)));
        let _making_over = MakingOver {
            current: Arc::as_ptr(self),
            prev,
        };
        refused::forget();
        let (made, _) = super::blobs::in_play(
            || false,
            || super::blobs::run_with_mode(false, false, false, false, host),
        );
        trying.outcome = match made {
            Some(host_pso) => {
                self.publish_again(host_pso);
                refused::Outcome::Made
            }
            None if refused::memory_was_short() => refused::Outcome::NoMemory,
            None => refused::Outcome::Cannot,
        };
    }

    /// Gives draws the pipeline a new try made, in place of the "none" kept
    /// for it. Nothing took that "none" for good: every draw asks anew.
    fn publish_again(self: &Arc<Self>, host_pso: HostPipeline) {
        if crate::hitch::enabled() {
            host_pso.mark_first_mesh_bind_pending();
        }
        let kind = pipeline_kind_of(self, &host_pso);
        self.evict_kind.store(kind, Ordering::Relaxed);
        if !lru_enabled() {
            let boxed = Box::new(host_pso);
            let ptr = std::ptr::from_ref::<HostPipeline>(&boxed).cast_mut();
            if self.again.set(boxed).is_err() {
                return;
            }
            self.made_ptr.store(ptr, Ordering::Release);
        } else {
            // Its first frame counts as a use, or the next sweep takes it.
            self.record_use(crate::frame::current());
            {
                let mut slot = self.evictable.write().unwrap_or_else(|e| e.into_inner());
                if !matches!(*slot, EvictSlot::Failed) {
                    return;
                }
                *slot = EvictSlot::Live(Arc::new(host_pso));
            }
            RESIDENT_LRU
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(Arc::clone(self));
        }
        note_resident_added(kind);
        let kept = if self.computes() { &KEPT_COMPUTE } else { &KEPT_FOR_DRAWS };
        kept.fetch_add(1, Ordering::Relaxed);
    }

    fn make_with(
        self: &Arc<Self>,
        host: impl Fn() -> Option<HostPipeline> + Copy,
        started: Option<Instant>,
        reload_started: Option<Instant>,
    ) {
        // A non-early, non-drawn graphics pipeline nothing has asked for is
        // made only for its blob (released below), so not at all when its blob
        // is there already (`super::blobs::unless_on_disk`). Early gameplay
        // graphics/mesh pipelines and previously drawn graphics pipelines
        // (`drawn-pipelines.txt`) share ONE bounded resident working set capped
        // by BOTH `warm_graphics_cap()` AND the 4 GiB Windows commit-headroom
        // guard (`DRAWN_COMMIT_LOW`), unless opt-in `keep_graphics_pipelines()`
        // is enabled.
        let compute = self.computes();
        let lru_cap = pipeline_lru_cap();
        let lazy_compute = lazy_compute_pipelines();
        let keep_compute = compute_is_kept(compute, lazy_compute, || keep_compute(&self.key));
        let keep_all_graphics = !compute && keep_graphics_pipelines() && lru_cap == 0;
        let cap = if lru_cap > 0 {
            warm_graphics_cap().min((lru_cap / 2) as u64)
        } else {
            warm_graphics_cap()
        };
        let quad_warm_cap = if lru_cap > 0 {
            ((lru_cap / 8) as u64).min(256)
        } else {
            u64::MAX
        };
        let keep_drawn = !compute && !keep_all_graphics && keep_drawn_pipeline(self.names());
        let (placed, cap) = if compute { (false, cap) } else { warm_place(&self.key, cap) };
        refused::forget();
        // Loading draw history for the first time can publish a commit pause.
        let commit_low = DRAWN_COMMIT_LOW.load(Ordering::Relaxed);
        // A quad mask variant is kept once made, under the same commit guard
        // as drawn pipelines (bounded under `XIAOHU_PIPELINE_LRU_CAP` so
        // startup quad variants do not exceed the LRU working set).
        let keep_quad = !compute
            && keeps_quad_variant(self.base.is_some(), commit_low)
            && KEPT_WARM_QUAD.load(Ordering::Relaxed) < quad_warm_cap;
        // One the title created during its world's load (`XIAOHU_KEEP_LOAD_PIPELINES`,
        // legacy `XIAOHU_KEEP_WORLD_LOAD`, or `XIAOHU_PIPELINE_AHEAD`) or ahead of
        // first draw during play (`XIAOHU_PIPELINE_AHEAD`) is made and kept too,
        // under the same commit guard as the drawn ones and the quad mask variants.
        let ahead_on = crate::perf_flags::pipeline_ahead();
        let world = !compute && kept_under_commit_guard(self.world.load(Ordering::Relaxed), commit_low);
        let ahead = !compute && kept_under_commit_guard(self.ahead.load(Ordering::Relaxed), commit_low);
        let sibling = !compute
            && kept_under_commit_guard(
                self.sibling.load(Ordering::Relaxed) == SIBLING_MARKED,
                commit_low,
            );
        let loads_only = LOADS_ONLY.get();
        let carry_kind = self.carry_kind.load(Ordering::Acquire);
        let is_carry_resident = carry_kind == CARRY_TIER2_RESIDENT;
        let carry_blob_only = is_carry_resident && self.asked.load(Ordering::Acquire) == u64::MAX;
        let keep_warm = !compute
            && !keep_all_graphics
            && !keep_quad
            && !world
            && !ahead
            && !sibling
            && (takes_warm_place(self.early || keep_drawn, self.base.is_some(), placed)
                || (ahead_on && self.lasting())
                || is_carry_resident)
            && !commit_low
            && KEPT_WARM_GRAPHICS.load(Ordering::Relaxed) < cap;
        let always_keep = keep_compute || keep_all_graphics;
        let guarded = keep_quad || keep_warm || world || ahead || sibling;
        let keep_resident = always_keep || kept_under_commit_guard(guarded, commit_low);
        let warming = self.needs_blob_only(keep_resident);
        // Counted in play when a title thread waited for it ([`waiting_for`]).
        let waited = || self.waited.load(Ordering::Relaxed);
        let warm_skipped = warming && super::blobs::warm_map_hit(&self.key);
        let (mut made, outcome) = if warm_skipped {
            (
                None,
                super::blobs::BlobMakeOutcome {
                    passed: true,
                    blob_missed: false,
                    from_blob: false,
                },
            )
        } else if carry_blob_only {
            let verify_began = Instant::now();
            let res = super::blobs::in_play(waited, || {
                super::blobs::run_with_mode(warming, true, true, true, host)
            });
            CARRY_VERIFY_US.fetch_add(
                u64::try_from(verify_began.elapsed().as_micros()).unwrap_or(u64::MAX),
                Ordering::Relaxed,
            );
            res
        } else if compute && !keep_compute {
            // Passed over where its blob is on disk, not loaded to be dropped.
            super::blobs::in_play(waited, || {
                super::blobs::run_with_mode(warming, true, loads_only, false, host)
            })
        } else {
            super::blobs::in_play(waited, || {
                super::blobs::run_with_mode(warming, false, loads_only, false, host)
            })
        };
        if loads_only && outcome.blob_missed && made.is_none() {
            // No answer yet: [`make_here`] gives it back to the queue.
            self.load_missed.store(true, Ordering::Release);
            return;
        }
        if carry_blob_only && (outcome.blob_missed || (!outcome.passed && made.is_none())) {
            if self.take_carry_kind() != CARRY_NONE {
                CARRY_MISSED.fetch_add(1, Ordering::Relaxed);
            }
            if self.release_unwarmed_if_unasked() {
                self.notify_done();
                return;
            }
            made = super::blobs::in_play(waited, host);
        }
        let passed = outcome.passed;
        let mut count_carry_resident_kept = false;
        if passed {
            let taken = self.take_carry_kind();
            if taken != CARRY_NONE {
                if super::blobs::warm_map_hit(&self.key) {
                    CARRY_RESOLVED.fetch_add(1, Ordering::Relaxed);
                } else {
                    CARRY_MISSED.fetch_add(1, Ordering::Relaxed);
                }
            }
            if self.release_if_unasked(keep_resident) {
                if warm_skipped {
                    super::blobs::PASSED_OVER.fetch_add(1, Ordering::Relaxed);
                }
                self.notify_done();
                return;
            }
            let (m, retry_outcome) = super::blobs::in_play(waited, || {
                super::blobs::run_with_mode(false, false, false, false, host)
            });
            made = m;
            if taken == CARRY_TIER2_RESIDENT && made.is_some() && retry_outcome.from_blob {
                count_carry_resident_kept = true;
            }
        } else if carry_kind != CARRY_NONE {
            let taken = self.take_carry_kind();
            if taken != CARRY_NONE {
                if made.is_some() && outcome.from_blob {
                    CARRY_RESOLVED.fetch_add(1, Ordering::Relaxed);
                    if taken == CARRY_TIER2_RESIDENT {
                        count_carry_resident_kept = true;
                    }
                } else {
                    CARRY_MISSED.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        // Refused for want of memory: "none" is kept as the answer only if
        // something asked for it, and it is made later then ([`refused`]).
        // One nothing asked for goes back to those not queued.
        let no_memory = made.is_none() && refused::memory_was_short();
        if no_memory && self.release_unwarmed_if_unasked() {
            refused::note_left_to_first_draw(self);
            self.notify_done();
            return;
        }
        // A worker or the progress thread can pause retention while the driver builds.
        // Check world retention under QUEUE even if it qualified for this sample:
        // a creation or commit pause can arrive between sampling and release.
        let guarded_ok = !always_keep
            && made.is_some()
            && retain_built_graphics(
                keep_quad || keep_warm || self.world.load(Ordering::Relaxed) || ahead || sibling,
                &GUARDED_BUILDS,
                &DRAWN_COMMIT_LOW,
                refresh_drawn_commit_guard,
            );
        let keep_warm_now = guarded_ok
            && keep_warm
            && KEPT_WARM_GRAPHICS
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                    (n < cap && !DRAWN_COMMIT_LOW.load(Ordering::Relaxed)).then_some(n + 1)
                })
                .is_ok();
        let keep_quad_now = guarded_ok
            && keep_quad
            && if lru_cap > 0 {
                KEPT_WARM_QUAD
                    .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                        (n < quad_warm_cap && !DRAWN_COMMIT_LOW.load(Ordering::Relaxed)).then_some(n + 1)
                    })
                    .is_ok()
            } else {
                true
            };
        let keep_ahead_now = guarded_ok && ahead;
        let keep_sibling_now = guarded_ok && sibling;
        let keep_finished = always_keep
            || keep_quad_now
            || keep_warm_now
            || keep_ahead_now
            || keep_sibling_now;
        if made.is_none() || !self.release_if_unasked(keep_finished) {
            if let Some(ref host_pso) = made {
                let on_worker = is_pipeline_worker();
                let holding = warming_up();
                let offline = preload_env_enabled();
                if !holding && on_worker {
                    release_hold_warm_list();
                }
                if host_pso.mesh && !offline {
                    if holding {
                        let hold_warm_on = crate::perf_flags::mesh_warm_hold();
                        if should_mark_first_mesh_bind_hold(
                            host_pso.mesh,
                            holding,
                            offline,
                            crate::hitch::enabled(),
                            hold_warm_on,
                        ) {
                            host_pso.mark_first_mesh_bind_pending();
                        }
                        if should_warm_mesh_hold(
                            hold_warm_on,
                            host_pso.mesh,
                            on_worker,
                            holding,
                            offline,
                        ) {
                            warm_mesh_hold(host_pso);
                        } else if should_collect_early_mesh(
                            crate::perf_flags::early_mesh_cap() > 0,
                            host_pso.mesh,
                            self.base.is_none(),
                            on_worker,
                            holding,
                            offline,
                        ) {
                            collect_early_mesh_candidate(self.names(), host_pso);
                        }
                    } else if on_worker {
                        WORKER_IN_PLAY_MESH.fetch_add(1, Ordering::Relaxed);
                        host_pso.mark_first_mesh_pending();
                        if should_warm_mesh(
                            crate::perf_flags::mesh_warm() || ahead_on,
                            host_pso.mesh,
                            on_worker,
                            holding,
                            offline,
                        ) {
                            warm_mesh(host_pso);
                        }
                    } else {
                        TITLE_IN_PLAY_MESH.fetch_add(1, Ordering::Relaxed);
                        if crate::hitch::enabled() {
                            host_pso.mark_first_mesh_bind_pending();
                        }
                    }
                } else if !offline {
                    if crate::hitch::enabled() {
                        host_pso.mark_first_mesh_bind_pending();
                    }
                    if host_pso.compute && holding && crate::perf_flags::entry_binds_compute() {
                        collect_entry_compute(&self.key, host_pso);
                    }
                }
            }
            if ahead && keep_finished && made.is_some() {
                IN_PLAY_AHEAD_KEPT.fetch_add(1, Ordering::Relaxed);
            }
            if count_carry_resident_kept && made.is_some() {
                CARRY_LOADED_RESIDENT.fetch_add(1, Ordering::Relaxed);
            }
            if keep_sibling_now
                && made.is_some()
                && self
                    .sibling
                    .compare_exchange(
                        SIBLING_MARKED,
                        SIBLING_MADE,
                        Ordering::Release,
                        Ordering::Relaxed,
                    )
                    .is_ok()
            {
                SIBLING_MADE_COUNT.fetch_add(1, Ordering::Relaxed);
            }
            let available = made.is_some();
            let kept = if compute { &KEPT_COMPUTE } else { &KEPT_FOR_DRAWS };
            kept.fetch_add(u64::from(available), Ordering::Relaxed);
            let kind = made.as_ref().map_or(KIND_UNKNOWN, |hp| pipeline_kind_of(self, hp));
            if kind != KIND_UNKNOWN {
                self.evict_kind.store(kind, Ordering::Relaxed);
            }
            if !lru_enabled() {
                let boxed = made.map(Box::new);
                let ptr = boxed
                    .as_deref()
                    .map_or(std::ptr::null_mut(), |hp| hp as *const HostPipeline as *mut HostPipeline);
                if self.made.set(boxed).is_ok() {
                    if !ptr.is_null() {
                        self.made_ptr.store(ptr, Ordering::Release);
                        note_resident_added(kind);
                    }
                    self.finish_world_publish(available);
                }
            } else {
                let transitioned = {
                    let mut slot = self.evictable.write().unwrap_or_else(|e| e.into_inner());
                    if matches!(*slot, EvictSlot::Empty) {
                        match made {
                            Some(hp) => {
                                *slot = EvictSlot::Live(Arc::new(hp));
                                self.use_if_asked(crate::frame::current());
                            }
                            None => {
                                *slot = EvictSlot::Failed;
                            }
                        }
                        true
                    } else {
                        false
                    }
                };
                if transitioned {
                    if available {
                        note_resident_added(kind);
                        RESIDENT_LRU
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(Arc::clone(self));
                        if let Some(t0) = reload_started
                            && self.evicted_once.swap(false, Ordering::AcqRel)
                        {
                            LRU_RELOADED.fetch_add(1, Ordering::Relaxed);
                            LRU_RELOAD_STATS.record_ns(t0.elapsed().as_nanos() as u64);
                        }
                    }
                    self.finish_world_publish(available);
                }
            }
            if no_memory && self.get_live().is_none() {
                refused::remember(self);
            }
            self.compile_ended();
        } else {
            RELEASED.fetch_add(1, Ordering::Relaxed);
            // On an Intel card under Windows an untaken pipeline is retired after the
            // submissions running now have finished; on every other host dropped immediately.
            if crate::host::is_intel() {
                crate::host::retire(made);
            } else {
                crate::host::release_warm_pipeline(made);
            }
        }
        self.notify_done();
        if let Some(started) = started {
            let drops = self.drop_seen.load(Ordering::Relaxed);
            if drops > 0 {
                tracing::info!(
                    drops,
                    compile_ms = started.elapsed().as_millis() as u64,
                    compute = self.computes(),
                    key = %self.key,
                    shaders = %self.named(),
                    "pipeline: made after draws or dispatches were dropped"
                );
            }
        }
        #[cfg(feature = "diagnostics")]
        if let Some((count, first, last)) = self.dropped.lock().unwrap_or_else(|e| e.into_inner()).take() {
            tracing::debug!(
                count,
                first,
                last,
                shaders = %self.named(),
                "pipeline: made after draws or dispatches with it were dropped while it was being made"
            );
        }
    }

    /// Clears the mark [`compile_begins`] made, once for this making: from here
    /// on `compiling` is whoever's makes the pipeline next, and [`MakingOver`]
    /// leaves it alone.
    fn compile_ended(&self) {
        self.compiling.store(false, Ordering::Release);
        MAKING_HERE.with(|m| {
            if std::ptr::eq(m.get(), self) {
                m.set(std::ptr::null());
            }
        });
    }

    /// Leaves a disk-warmed pipeline available to be queued again. Draws and
    /// world-load creations racing the warmup observe the decision under QUEUE.
    pub(super) fn release_if_unasked(&self, keep_resident: bool) -> bool {
        if keep_resident {
            return false;
        }
        let queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if self.asked.load(Ordering::Acquire) != u64::MAX
            || kept_under_commit_guard(
                self.world.load(Ordering::Relaxed),
                DRAWN_COMMIT_LOW.load(Ordering::Relaxed),
            )
        {
            return false;
        }
        queue.return_world_place(self);
        self.compile_ended();
        self.warmed.store(true, Ordering::Release);
        self.queue_state.store(NOT_QUEUED, Ordering::Release);
        true
    }

    /// Releases a `CARRY_TIER2_RESIDENT` pipeline that missed `blobs-*.pak`
    /// back to `NOT_QUEUED` without marking it `warmed`, so a later draw
    /// compiles it normally on demand.
    fn release_unwarmed_if_unasked(&self) -> bool {
        let queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if self.asked.load(Ordering::Acquire) != u64::MAX
            || kept_under_commit_guard(
                self.world.load(Ordering::Relaxed),
                DRAWN_COMMIT_LOW.load(Ordering::Relaxed),
            )
        {
            return false;
        }
        queue.return_world_place(self);
        self.compile_ended();
        self.queue_state.store(NOT_QUEUED, Ordering::Release);
        true
    }

    pub(super) fn needs_blob_only(&self, keep_resident: bool) -> bool {
        !keep_resident && self.asked.load(Ordering::Acquire) == u64::MAX
    }

    /// Whether it is a compute pipeline.
    fn computes(&self) -> bool {
        matches!(self.shaders.as_slice(), [only] if only.stage == "compute")
    }

    /// Whether this pipeline includes a mesh shader stage.
    fn has_mesh_shader(&self) -> bool {
        self.shaders.iter().any(|s| s.stage == "mesh")
    }

    /// Whether it is a mesh pipeline and no quad mask variant, made or not
    /// (`evict_kind` says so only once it is made).
    fn is_base_mesh(&self) -> bool {
        self.base.is_none() && self.has_mesh_shader()
    }

    /// Whether every shader stage this pipeline compiles has already been
    /// translated in memory (lock-free `OnceLock::get` check).
    fn all_shaders_translated(&self) -> bool {
        let quad = self.base.is_some();
        self.shaders.iter().all(|s| {
            if quad && s.stage == "pixel" {
                s.quad.get().is_some()
            } else {
                s.translated.get().is_some()
            }
        })
    }

    /// What the host driver compiles for it, one key per shader ([`Queue::pop`]):
    /// the shared container (never freed), and the low bit for a quad mask
    /// variant's pixel stage, which is a program of its own.
    fn stage_keys(&self) -> impl Iterator<Item = usize> + '_ {
        let quad = self.base.is_some();
        self.shaders
            .iter()
            .map(move |s| Arc::as_ptr(s) as usize | usize::from(quad && s.stage == "pixel"))
    }

    /// Whether what a draw or dispatch with it would have written can be
    /// lost for good when it is dropped ([`wait_lasting`]): a dispatch's
    /// results are read by later passes and frames, and the title's
    /// decoration bake draws its characters' skin once, while it loads.
    fn lasting(&self) -> bool {
        self.computes()
            || self.shaders.iter().any(|s| crate::draw::BAKE_PIXEL_SHADERS.contains(&s.hash.as_str()))
    }

    /// Whether this pipeline belongs to Tier-1 (active working set warmed at
    /// startup and by `preload --used`): all compute pipelines, early gameplay
    /// graphics/mesh pipelines, quad-mask variants, and decoration-bake shaders.
    fn is_tier1(&self) -> bool {
        self.computes()
            || self.early
            || self.base.is_some()
            || self.lasting()
            || keep_drawn_pipeline(self.names())
    }

    /// Whether this pipeline is eligible for compile-drop (a non-lasting,
    /// non-screen world graphics/mesh pipeline when [`compile_drop`] is on,
    /// excluding already-warmed pipelines when [`compile_drop_safe`] is on).
    fn can_compile_drop(&self) -> bool {
        can_compile_drop_with_safe(self, compile_drop(), compile_drop_safe())
    }

    /// Whether draws with this pipeline should drop immediately while a
    /// background worker is compiling it from scratch ([`compile_begins`]).
    fn dropped_while_compiled(&self) -> bool {
        self.compiling.load(Ordering::Acquire) && !self.is_resolved() && self.can_compile_drop()
    }

    /// Its shaders with the title's names for them, from their containers.
    pub(crate) fn named(&self) -> String {
        let named: Vec<String> = self
            .shaders
            .iter()
            .map(|s| {
                format!(
                    "{} {} {}",
                    s.stage,
                    s.hash,
                    super::entry_name(&s.container).unwrap_or("?"),
                )
            })
            .collect();
        named.join(", ")
    }
}

/// Verbose per-pipeline drop and mid-frame heap-buffer skip logging
/// (`XIAOHU_LOG_DROPS=1` / `VICTORY_LOG_DROPS=1`, default OFF).
pub(crate) fn log_drops() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("XIAOHU_LOG_DROPS")
            .or_else(|_| std::env::var("VICTORY_LOG_DROPS"))
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
    })
}

/// Whether a graphics pipeline is a fullscreen/screen/postprocess pass:
/// non-mesh, no vertex input layout, at least one render target, triangle or
/// console rectangle topology, and no depth/stencil test (or no DSV format).
/// Wait-protected under [`compile_drop`] so screen-wide passes never drop.
fn is_screen_pass(shaders: &[Arc<Shader>], graphics: Option<&GraphicsState>) -> bool {
    let Some(g) = graphics else {
        return false;
    };
    if shaders.iter().any(|s| s.stage == "mesh") {
        return false;
    }
    if g.targets.NumRenderTargets == 0 {
        return false;
    }
    const CONSOLE_RECTANGLES: i32 = 19;
    let topo = g.topology.0;
    if topo != windows::Win32::Graphics::Direct3D12::D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE.0
        && topo != CONSOLE_RECTANGLES
    {
        return false;
    }
    let desc = g.describe_str();
    if !desc.contains(" [] ") {
        return false;
    }
    let no_dsv = desc.contains("} 0 DXGI_SAMPLE_DESC");
    let no_depth_stencil =
        desc.contains("DepthEnable: BOOL(0)") && desc.contains("StencilEnable: BOOL(0)");
    no_dsv || no_depth_stencil
}

fn parse_compile_drop(raw: Option<&str>) -> bool {
    !matches!(
        raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false")
    )
}

/// Drop draws for cold unknown non-lasting world graphics pipelines while
/// the driver compiles them in the background (`XIAOHU_COMPILE_DROP` /
/// `VICTORY_COMPILE_DROP`, default ON; `0`/`off`/`false` disables).
/// Fast disk blob hits still wait synchronously; compute, decoration-bake,
/// one-time LUT, and fullscreen/postprocess passes remain wait-protected.
fn compile_drop() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_COMPILE_DROP")
            .or_else(|_| std::env::var("VICTORY_COMPILE_DROP"))
            .ok();
        let on = parse_compile_drop(raw.as_deref());
        tracing::info!(
            on,
            "pipelines: compile-drop for cold unknown world graphics pipelines \
             (XIAOHU_COMPILE_DROP=0 / VICTORY_COMPILE_DROP=0 disables)"
        );
        on
    })
}

#[cfg(test)]
fn can_compile_drop_with(p: &Pending, enabled: bool) -> bool {
    can_compile_drop_with_safe(p, enabled, false)
}

fn can_compile_drop_with_safe(p: &Pending, enabled: bool, safe: bool) -> bool {
    enabled
        && !p.computes()
        && !p.lasting()
        && !p.screen
        && !(p.base.is_none() && super::requires_cull_wait(&p.shaders))
        && !(safe && p.warmed.load(Ordering::Acquire))
}

fn parse_compile_drop_safe(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true")
    )
}

/// Opt-in safer compile-drop mode (`XIAOHU_COMPILE_DROP_SAFE` /
/// `VICTORY_COMPILE_DROP_SAFE`, default OFF; `1`/`on`/`true` enables):
/// - Never compile-drops pipelines that were already warmed/verified once
///   (`p.warmed`), waiting synchronously for their disk-blob load instead.
/// - Gives unknown / Tier-2 pipelines a bounded 50 ms per-frame grace wait on
///   their first frame (without aborting at 0 ms on `compile_begins()` or busy
///   urgent workers) so cached Tier-2 blobs and fast compiles finish with zero
///   dropped draws, while truly slow cold compiles (>50 ms) still drop after
///   the first frame without stalling subsequent frames.
fn compile_drop_safe() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_COMPILE_DROP_SAFE")
            .or_else(|_| std::env::var("VICTORY_COMPILE_DROP_SAFE"))
            .ok();
        let on = parse_compile_drop_safe(raw.as_deref());
        if on {
            tracing::info!(
                "pipelines: safe compile-drop active (XIAOHU_COMPILE_DROP_SAFE=1: warmed PSOs wait in full, \
                 unknown/Tier-2 PSOs wait up to 50 ms on first frame before dropping)"
            );
        }
        on
    })
}

/// Whether a cold pipeline in safe compile-drop mode has already spent its
/// first-frame grace wait and should drop immediately on `frame`: while it is
/// compiled, and while it waits behind others for a worker. One on disk is
/// waited for, not dropped.
fn safe_skip_compiling(p: &Pending, frame: u64) -> bool {
    safe_skip_with(p, frame, || known_on_disk(p))
}

fn safe_skip_with(p: &Pending, frame: u64, on_disk: impl FnOnce() -> bool) -> bool {
    if p.is_resolved() || !p.can_compile_drop() {
        return false;
    }
    let first = p.waited_frame.load(Ordering::Acquire);
    first != u64::MAX
        && first != frame
        && (p.compiling.load(Ordering::Acquire) || !on_disk())
}

thread_local! {
    /// Pipeline currently being built on this thread inside [`Pending::make`].
    static MAKING_HERE: std::cell::Cell<*const Pending> =
        const { std::cell::Cell::new(std::ptr::null()) };
}

/// Restores [`MAKING_HERE`] when [`Pending::make`] exits, and clears `compiling`
/// where that was not done before ([`Pending::compile_ended`]).
struct MakingOver {
    current: *const Pending,
    prev: *const Pending,
}

impl Drop for MakingOver {
    fn drop(&mut self) {
        // Given back already, the pipeline can be another worker's by now.
        let still_ours = MAKING_HERE.with(|m| m.replace(self.prev)) == self.current;
        if still_ours && !self.current.is_null() {
            // SAFETY: `self.current` borrows `&Pending` for the entire lifetime
            // of `Pending::make`, which outlives this guard.
            unsafe { (*self.current).compiling.store(false, Ordering::Release) };
        }
    }
}

/// Cold graphics pipelines whose draws were dropped while the driver compiled them.
static COMPILE_DROPPED: AtomicU64 = AtomicU64::new(0);
/// Number of draw calls that entered `wait_compile_drop` / `wait_compile_drop_safe`.
static WAIT_COMPILE_DROP_CALLS: AtomicU64 = AtomicU64::new(0);

/// Warm-map carry-over hint roles stored in [`Pending::carry_kind`].
const CARRY_NONE: u8 = 0;
const CARRY_TIER1: u8 = 1;
const CARRY_TIER2_RESIDENT: u8 = 2;

/// Telemetry counters for `XIAOHU_WARM_MAP_CARRY=1` (all zero when switch is
/// off or when the current fingerprint's warm map was already present).
static CARRY_ENTRIES: AtomicU64 = AtomicU64::new(0);
static CARRY_RESOLVED: AtomicU64 = AtomicU64::new(0);
static CARRY_MISSED: AtomicU64 = AtomicU64::new(0);
static CARRY_LOADED_RESIDENT: AtomicU64 = AtomicU64::new(0);
static CARRY_VERIFY_US: AtomicU64 = AtomicU64::new(0);
static CARRY_BG_QUEUED: AtomicU64 = AtomicU64::new(0);
static CARRY_BG_VERIFIED: AtomicU64 = AtomicU64::new(0);
static CARRY_BG_DROPPED: AtomicU64 = AtomicU64::new(0);
static CARRY_SUMMARY_LOGGED: AtomicBool = AtomicBool::new(false);
static CARRY_SOURCE: OnceLock<String> = OnceLock::new();

/// Partitions carried Tier-2 candidates into how many may be promoted to
/// resident loading-hold PSOs (bounded by remaining `warm_graphics_cap()`
/// headroom and commit guard); the rest are warm-map-only re-verified in the
/// background after startup hold ends.
fn split_carry_tier2_budget(
    carry_tier2_len: usize,
    warm_cap: u64,
    tier1_graphics_est: u64,
    commit_low: bool,
) -> usize {
    if commit_low {
        return 0;
    }
    let headroom = usize::try_from(warm_cap.saturating_sub(tier1_graphics_est)).unwrap_or(usize::MAX);
    carry_tier2_len.min(headroom)
}

/// Logs one INFO line per run when `XIAOHU_WARM_MAP_CARRY` is enabled,
/// reporting carried, verified, dropped, and active milliseconds spent.
fn emit_carry_verify_summary_once(status: &str) {
    if !crate::perf_flags::warm_map_carry() {
        return;
    }
    if CARRY_SUMMARY_LOGGED.swap(true, Ordering::AcqRel) {
        return;
    }
    let carried = CARRY_ENTRIES.load(Ordering::Relaxed);
    let verified = CARRY_RESOLVED.load(Ordering::Relaxed);
    let bg_queued = CARRY_BG_QUEUED.load(Ordering::Relaxed);
    let bg_verified = CARRY_BG_VERIFIED.load(Ordering::Relaxed);
    let mut bg_dropped = CARRY_BG_DROPPED.load(Ordering::Relaxed);
    let mut dropped = CARRY_MISSED.load(Ordering::Relaxed);
    if !CARRY_VERIFY_DONE.load(Ordering::Acquire) {
        let unaccounted = bg_queued.saturating_sub(bg_verified.saturating_add(bg_dropped));
        bg_dropped = bg_dropped.saturating_add(unaccounted);
        dropped = dropped.saturating_add(unaccounted);
    }
    let ms = CARRY_VERIFY_US.load(Ordering::Relaxed) / 1000;
    let loaded_resident = CARRY_LOADED_RESIDENT.load(Ordering::Relaxed);
    let source = CARRY_SOURCE.get().map_or("none", String::as_str);
    tracing::info!(
        source,
        carried,
        verified,
        dropped,
        ms,
        loaded_resident,
        bg_queued,
        bg_verified,
        bg_dropped,
        status,
        "pipelines (XIAOHU_WARM_MAP_CARRY): warm-map carry-over verification summary"
    );
}

/// Called by `super::blobs::pipeline` right before invoking the driver's cold
/// `Create*PipelineState(None)` compiler. Wakes title threads waiting on a
/// compile-droppable graphics pipeline so their draw drops cleanly instead of
/// freezing for 0.5-4.7 s.
pub(super) fn compile_begins() {
    if crate::perf_flags::warm_workers_scale()
        && WARM_SCALE_ADDED.load(Ordering::Relaxed) > 0
        && super::blobs::uncached_creations() > WARM_SCALE_UNCACHED_LIMIT
        && !WARM_SCALE_COLD_WOKE.swap(true, Ordering::Relaxed)
    {
        AVAILABLE.notify_all();
    }
    let ptr = MAKING_HERE.with(std::cell::Cell::get);
    if ptr.is_null() {
        return;
    }
    // SAFETY: set by `Pending::make` on this thread for the duration of the
    // build and cleared on drop (`MakingOver`).
    let p = unsafe { &*ptr };
    p.compiling.store(true, Ordering::Release);
    if p.dropped_while_compiled() {
        let n = COMPILE_DROPPED.fetch_add(1, Ordering::Relaxed) + 1;
        if log_drops() || n <= 8 || n.is_power_of_two() {
            tracing::info!(
                n,
                frame = crate::frame::current(),
                key = %p.key,
                shaders = %p.named(),
                "pipeline: cold unknown graphics pipeline compiling in background; draws dropped until ready \
                 (XIAOHU_COMPILE_DROP=0 disables)"
            );
        }
        p.notify_done();
    }
}

/// Short per-frame probe budget for unknown graphics PSOs absent from
/// `warm_map`: lets an urgent worker finish a legacy disk-blob hit (~1-5 ms)
/// with zero pop-in while cold misses wake immediately via [`compile_begins`].
const COMPILE_DROP_PROBE: Duration = Duration::from_millis(16);

/// [`COMPILE_DROP_PROBE`], or the shorter budget an Intel card has for all such waits of a
/// frame ([`WaitBudget::ByCard`]).
fn compile_drop_probe(budget: WaitBudget) -> Duration {
    match budget {
        WaitBudget::ByCard(most) => COMPILE_DROP_PROBE.min(most),
        WaitBudget::None | WaitBudget::Asked(_) => COMPILE_DROP_PROBE,
    }
}

/// Bounded per-frame grace wait for unknown/Tier-2 graphics PSOs under
/// `XIAOHU_COMPILE_DROP_SAFE=1`: lets cached Tier-2 disk blobs and fast
/// compiles (<50 ms) complete with zero dropped draws while capping slow cold
/// compiles to one bounded wait on their first frame.
const COMPILE_DROP_SAFE_PROBE: Duration = Duration::from_millis(50);

/// Unknown/Tier-2 pipelines whose draws dropped after exhausting the safe probe
/// budget without entering a cold compile (e.g. slow Tier-2 translation or
/// urgent worker queue backlog).
static SAFE_PROBE_DROPPED: AtomicU64 = AtomicU64::new(0);

/// Number of earliest chronologically drawn pipelines prioritized ahead of
/// heavy compute warmup under `XIAOHU_COLD_SMOOTH=1` (covers splash, Bink,
/// menu UI, and loading screen shaders).
const BOOT_DRAWN_HEAD: usize = 64;

/// Telemetry counters for `XIAOHU_COLD_SMOOTH=1` (all zero when switch is off).
static COLD_BOOT_PRIORITIZED: AtomicU64 = AtomicU64::new(0);
static COLD_FIRST_USE_ORDERED: AtomicU64 = AtomicU64::new(0);
static COLD_DISPATCHED_COMPUTE_FIRST: AtomicU64 = AtomicU64::new(0);
static COLD_COMMON_QUADS_QUEUED: AtomicU64 = AtomicU64::new(0);
static COLD_PROBES_SKIPPED: AtomicU64 = AtomicU64::new(0);
static COLD_BLOCKING_ROUTED: AtomicU64 = AtomicU64::new(0);
static COLD_BLOCKING_BUMPED: AtomicU64 = AtomicU64::new(0);
static COLD_RESERVED_URGENT_HOLDS: AtomicU64 = AtomicU64::new(0);

/// Urgent workers currently compiling compile-droppable cold pipelines in live
/// play (tracked under `QUEUE` when `XIAOHU_COLD_SMOOTH=1` so one urgent
/// worker always stays free for blocking waits).
static URGENT_DROPPABLE_BUSY: AtomicU64 = AtomicU64::new(0);

/// First-draw chronological rank map (`key -> 0..N`) from `drawn-pipelines.txt`,
/// merged with the shipped `first-use-pipelines.txt` manifest when
/// `XIAOHU_FIRST_USE_MANIFEST` is enabled (so fresh installs without local
/// history still get full chronological ranks).
fn drawn_order_ranks() -> &'static HashMap<String, usize> {
    static RANKS: OnceLock<HashMap<String, usize>> = OnceLock::new();
    RANKS.get_or_init(|| {
        let local = super::created::drawn_ordered();
        if let Some(shipped) = super::first_use::active() {
            super::first_use::merge_draw_ranks(&local, shipped)
        } else {
            let mut map = HashMap::with_capacity(local.len());
            for (idx, key) in local.into_iter().enumerate() {
                map.entry(key).or_insert(idx);
            }
            map
        }
    })
}

/// First-use queue placement for a `QUEUED` pipeline under
/// `XIAOHU_FIRST_USE_MANIFEST=1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FirstUsePlacement {
    None,
    Boot(usize),
    Compute,
    Draw(usize),
}

fn first_use_placement_for(
    key: &str,
    is_compute: bool,
    is_quad: bool,
    draw_ranks: &HashMap<String, usize>,
    compute_ranks: &HashMap<String, usize>,
) -> FirstUsePlacement {
    if is_quad {
        return FirstUsePlacement::None;
    }
    if is_compute {
        if compute_ranks.contains_key(key) {
            return FirstUsePlacement::Compute;
        }
        return FirstUsePlacement::None;
    }
    if let Some(&rank) = draw_ranks.get(key) {
        if rank < BOOT_DRAWN_HEAD {
            FirstUsePlacement::Boot(rank)
        } else {
            FirstUsePlacement::Draw(rank)
        }
    } else {
        FirstUsePlacement::None
    }
}

fn classify_first_use_pending(p: &Pending) -> FirstUsePlacement {
    if PHASES_DONE.load(Ordering::Relaxed) {
        return FirstUsePlacement::None;
    }
    let Some(m) = super::first_use::active() else {
        return FirstUsePlacement::None;
    };
    first_use_placement_for(
        p.names().placed_in(drawn_order_ranks()),
        p.computes(),
        p.base.is_some(),
        drawn_order_ranks(),
        &m.compute_ranks,
    )
}

/// Returns the estimated DXIL IR bytes of the pipeline currently being built
/// on this thread (fallback for `XIAOHU_COMPILE_PERMITS` when a caller passes
/// `ir_bytes == 0`).
pub(super) fn current_making_ir_bytes() -> usize {
    let ptr = MAKING_HERE.with(std::cell::Cell::get);
    if ptr.is_null() {
        return 0;
    }
    // SAFETY: set by `Pending::make` on this thread and cleared on drop.
    pipeline_weight(unsafe { &*ptr })
}

/// Returns whether the cold compile running on this thread should take the
/// urgent/inline permit lane (`make_here` on a title thread or an urgent worker
/// servicing a drawn/waited pipeline).
pub(super) fn current_compile_is_urgent() -> bool {
    if !IS_PIPELINE_WORKER.with(std::cell::Cell::get) {
        return true;
    }
    let ptr = MAKING_HERE.with(std::cell::Cell::get);
    if ptr.is_null() {
        return false;
    }
    // SAFETY: set by `Pending::make` on this thread and cleared on drop.
    let p = unsafe { &*ptr };
    p.waited.load(Ordering::Relaxed) || p.asked.load(Ordering::Relaxed) != u64::MAX
}

/// Whether a title thread stands still for the pipeline this thread makes: it
/// makes it itself, or waits for it now ([`DoneWaiterGuard`]).
///
/// A new try of a refused pipeline says so too: it is tried once more later,
/// and leaves the long waits (`super::host`) to the first makings.
pub(super) fn holds_up_the_title() -> bool {
    if !is_pipeline_worker() || refused::trying() {
        return true;
    }
    let ptr = MAKING_HERE.with(std::cell::Cell::get);
    // SAFETY: set by `Pending::make` on this thread and cleared on drop.
    !ptr.is_null() && unsafe { &*ptr }.blocked.load(Ordering::Relaxed) > 0
}

/// Effective worker pool count for `XIAOHU_COMPILE_PERMITS`.
pub(super) fn permit_worker_budget() -> usize {
    let live = WORKERS.load(Ordering::Relaxed) as usize;
    if live > 0 { live } else { worker_count() }
}

/// Whether startup warmup, render-phase barrier, or offline preload is active
/// (used by `XIAOHU_COMPILE_PERMITS` to distinguish warmup throughput mode from
/// live-play background capping).
pub(super) fn is_hold_or_phases_for_permits() -> bool {
    HOLD.load(Ordering::Relaxed) || AT_PHASES.load(Ordering::Relaxed) || preload_env_enabled()
}

/// Whether the current run is a cold start (empty blob cache on disk, or
/// rebuild making more new pipelines without blobs than it loaded).
fn is_cold_session_counts(indexed_at_start: u64, loaded: u64, made: u64) -> bool {
    indexed_at_start == 0 || (made >= 16 && made > loaded)
}

fn is_cold_session() -> bool {
    is_cold_session_counts(
        super::blobs::INDEXED_AT_START.load(Ordering::Relaxed),
        super::blobs::LOADED.load(Ordering::Relaxed),
        super::blobs::MADE.load(Ordering::Relaxed),
    )
}

/// Whether `wait_compile_drop` should skip its 16 ms blocking probe and drop
/// immediately (0 us frame stall): only when `XIAOHU_COLD_SMOOTH=1` is on and
/// either a shader is not yet translated in memory or this is a cold session.
fn should_skip_compile_drop_probe(
    cold_smooth: bool,
    shaders_translated: bool,
    cold_session: bool,
) -> bool {
    cold_smooth && (!shaders_translated || cold_session)
}

/// Whether a pipeline belongs in the startup boot lane (ahead of heavy compute
/// warmup) under `XIAOHU_COLD_SMOOTH=1`: the first [`BOOT_DRAWN_HEAD`]
/// chronologically drawn graphics pipelines when history exists, or built-in
/// early non-mesh vertex+pixel pipelines on a fresh install.
fn is_boot_priority_key(
    key: &str,
    is_compute: bool,
    is_quad: bool,
    is_mesh: bool,
    drawn_ranks: &HashMap<String, usize>,
    is_builtin_early: bool,
) -> bool {
    if is_compute || is_quad {
        return false;
    }
    if !drawn_ranks.is_empty() {
        drawn_ranks.get(key).is_some_and(|&rank| rank < BOOT_DRAWN_HEAD)
    } else {
        !is_mesh && is_builtin_early
    }
}

fn is_boot_priority_pending(p: &Pending) -> bool {
    if !crate::perf_flags::cold_smooth() || PHASES_DONE.load(Ordering::Relaxed) {
        return false;
    }
    is_boot_priority_key(
        p.names().placed_in(drawn_order_ranks()),
        p.computes(),
        p.base.is_some(),
        p.has_mesh_shader(),
        drawn_order_ranks(),
        is_builtin_early_key(&p.key),
    )
}

/// Whether an urgent worker may pop a compile-droppable cold pipeline now.
/// Under `XIAOHU_COLD_SMOOTH=1` during live play (`!hold_or_phases`) with at
/// least 2 urgent workers, reserves 1 urgent worker strictly for blocking waits
/// (`requested_blocking`) so cold Tier-2 driving bursts never head-of-line
/// block wait-protected or blob-hit pipelines.
fn urgent_may_pop_droppable(
    cold_smooth: bool,
    urgent_total: u64,
    droppable_busy: u64,
    hold_or_phases: bool,
) -> bool {
    if !cold_smooth || hold_or_phases || urgent_total <= 1 {
        return true;
    }
    droppable_busy.saturating_add(1) < urgent_total
}

/// Logs one INFO summary line proving `XIAOHU_COLD_SMOOTH` ran and reporting
/// its live counts (silent when `XIAOHU_COLD_SMOOTH` is off).
pub(crate) fn cold_smooth_summary_line(when: &str) {
    if !crate::perf_flags::cold_smooth() {
        return;
    }
    tracing::info!(
        when,
        boot_prioritized = COLD_BOOT_PRIORITIZED.load(Ordering::Relaxed),
        first_use_ordered = COLD_FIRST_USE_ORDERED.load(Ordering::Relaxed),
        dispatched_compute_first = COLD_DISPATCHED_COMPUTE_FIRST.load(Ordering::Relaxed),
        common_quads_queued = COLD_COMMON_QUADS_QUEUED.load(Ordering::Relaxed),
        cold_probes_skipped = COLD_PROBES_SKIPPED.load(Ordering::Relaxed),
        blocking_routed = COLD_BLOCKING_ROUTED.load(Ordering::Relaxed),
        blocking_bumped = COLD_BLOCKING_BUMPED.load(Ordering::Relaxed),
        reserved_urgent_holds = COLD_RESERVED_URGENT_HOLDS.load(Ordering::Relaxed),
        "pipelines (XIAOHU_COLD_SMOOTH): summary"
    );
}

/// Whether nobody is free to make a pipeline a draw asks for now; both are
/// (busy, there are). Without urgent workers (Intel cards make one pipeline at a
/// time) that is so while all the others work: until then a draw waited its
/// whole budget in every frame for a pipeline nobody could begin.
fn all_who_could_are_busy(urgent: (u64, u64), all: (u64, u64)) -> bool {
    let (busy, there) = if urgent.1 > 0 { urgent } else { all };
    there > 0 && busy >= there
}

/// `urgent` for [`all_who_could_are_busy`]: none where the background workers
/// help the one there is (`one_urgent`), so that all of them count.
fn urgent_alone(urgent: (u64, u64), one_urgent: bool) -> (u64, u64) {
    if one_urgent { (0, 0) } else { urgent }
}

#[cfg(test)]
#[test]
fn a_draw_waits_for_a_background_worker_that_helps_the_one_urgent() {
    // The urgent one works, the two others sleep: one of them takes it.
    let busy = |one_urgent, all| all_who_could_are_busy(urgent_alone((1, 1), one_urgent), all);
    assert!(!busy(true, (1, 3)));
    assert!(busy(true, (3, 3)));
    // Without the switch the urgent ones alone count, as before.
    assert!(busy(false, (1, 3)));
}

#[cfg(test)]
#[test]
fn a_draw_waits_for_a_pipeline_only_while_somebody_could_make_it() {
    // One worker for all, as on Intel cards.
    assert!(all_who_could_are_busy((0, 0), (1, 1)));
    assert!(!all_who_could_are_busy((0, 0), (0, 1)));
    // None yet: the draw itself starts them.
    assert!(!all_who_could_are_busy((0, 0), (0, 0)));
    // With urgent workers they alone count.
    assert!(!all_who_could_are_busy((1, 2), (12, 12)));
    assert!(all_who_could_are_busy((2, 2), (3, 12)));
}

fn wait_compile_drop(p: &Arc<Pending>, frame: u64) {
    WAIT_COMPILE_DROP_CALLS.fetch_add(1, Ordering::Relaxed);
    if p.dropped_while_compiled() {
        return;
    }
    notify_urgent();
    if INTEL_SERIALIZED.load(Ordering::Acquire) {
        bump(p);
    }
    let cold_smooth = crate::perf_flags::cold_smooth();
    if should_skip_compile_drop_probe(cold_smooth, p.all_shaders_translated(), is_cold_session()) {
        COLD_PROBES_SKIPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    // If all workers that could take `p` are already busy compiling other cold
    // PSOs and none has picked it up yet, drop immediately rather than stalling
    // behind them.
    let urgent = (URGENT_BUSY.load(Ordering::Relaxed), URGENT_WORKERS.load(Ordering::Relaxed));
    let all = (BUSY.load(Ordering::Relaxed), WORKERS.load(Ordering::Relaxed));
    if (all_who_could_are_busy(urgent_alone(urgent, STAY.one_urgent()), all)
        || (cold_smooth
            && urgent.1 >= 2
            && URGENT_DROPPABLE_BUSY.load(Ordering::Relaxed).saturating_add(1) >= urgent.1))
        && p.queue_state.load(Ordering::Acquire) != MAKING
    {
        return;
    }
    static PROBE_SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(&PROBE_SPENT, compile_drop_probe(pipeline_wait_budget()), frame, |left| {
        until_made(p, left);
    });
}

fn wait_compile_drop_safe(p: &Arc<Pending>, frame: u64) {
    WAIT_COMPILE_DROP_CALLS.fetch_add(1, Ordering::Relaxed);
    if safe_skip_compiling(p, frame) {
        return;
    }
    let _ = p
        .waited_frame
        .compare_exchange(u64::MAX, frame, Ordering::AcqRel, Ordering::Acquire);
    notify_urgent();
    if INTEL_SERIALIZED.load(Ordering::Acquire) {
        bump(p);
    }
    static SAFE_PROBE_SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(&SAFE_PROBE_SPENT, COMPILE_DROP_SAFE_PROBE, frame, |left| {
        until_made_bounded(p, left);
    });
    if !p.is_resolved() && !p.compiling.load(Ordering::Acquire) {
        let n = SAFE_PROBE_DROPPED.fetch_add(1, Ordering::Relaxed) + 1;
        if log_drops() || n <= 8 || n.is_power_of_two() {
            tracing::info!(
                n,
                frame,
                key = %p.key,
                shaders = %p.named(),
                "pipeline: Tier-2/unknown graphics pipeline exceeded 50 ms safe wait; draw dropped until ready"
            );
        }
    }
}

/// What identifies a title pipeline across runs: its shaders, by stage and
/// container hash, and a preformatted `GraphicsState::key_str()` string.
pub(crate) fn key_of_described<'a>(
    shaders: impl Iterator<Item = (&'a str, &'a str)>,
    described: &str,
) -> String {
    let mut key = blake3::Hasher::new();
    for (stage, hash) in shaders {
        key.update(stage.as_bytes());
        key.update(hash.as_bytes());
    }
    key.update(described.as_bytes());
    key.finalize().to_hex()[..32].to_owned()
}

/// A `GraphicsState::key_str()` text many pipelines share, with what of
/// [`key_of_described`]'s hash the text alone decides.
///
/// The key hashes the shaders' names and then the text. BLAKE3 hashes its
/// input as a tree of 1024-byte chunks, so every chunk but the first holds
/// text only, and what it and the subtrees above it hash to depends on the
/// text and on how many bytes of names precede it, not on the names. Those
/// subtree values are kept per length of names; a key then hashes its first
/// chunk and joins it with them. The keys are the ones `key_of_described`
/// gives, byte for byte.
pub(crate) struct Described {
    text: String,
    /// By length of the names before the text: the chaining values of the
    /// right subtrees on the way from the root to the first chunk, root first.
    tails: RefCell<Vec<(usize, Vec<ChainingValue>)>>,
}

impl Described {
    pub(crate) fn new(text: String) -> Described {
        Described { text, tails: RefCell::new(Vec::new()) }
    }

    /// [`key_of_described`] of `shaders` and this text.
    pub(crate) fn key<'a>(&self, shaders: impl Iterator<Item = (&'a str, &'a str)> + Clone) -> String {
        let text = self.text.as_bytes();
        let names: usize = shaders.clone().map(|(stage, hash)| stage.len() + hash.len()).sum();
        // One chunk in all, or names that fill the first: nothing to share.
        if names >= blake3::CHUNK_LEN || names + text.len() <= blake3::CHUNK_LEN {
            return key_of_described(shaders, &self.text);
        }
        let mut tails = self.tails.borrow_mut();
        let at = tails.iter().position(|(n, _)| *n == names).unwrap_or_else(|| {
            tails.push((names, right_subtrees(names, text)));
            tails.len() - 1
        });
        let mut first = blake3::Hasher::new();
        for (stage, hash) in shaders {
            first.update(stage.as_bytes());
            first.update(hash.as_bytes());
        }
        first.update(&text[..blake3::CHUNK_LEN - names]);
        let mut left = first.finalize_non_root();
        let (root, below) = tails[at].1.split_first().expect("more than one chunk");
        for right in below.iter().rev() {
            left = merge_subtrees_non_root(&left, right, Mode::Hash);
        }
        merge_subtrees_root(&left, root, Mode::Hash).to_hex()[..32].to_owned()
    }
}

/// For an input of `names` bytes and then `text`, longer than one chunk: the
/// chaining value of each right subtree met going from the root down to the
/// first chunk, root first. None of them holds a byte of the names.
fn right_subtrees(names: usize, text: &[u8]) -> Vec<ChainingValue> {
    let mut rights = Vec::new();
    let mut len = names + text.len();
    while len > blake3::CHUNK_LEN {
        let left = left_subtree_len(len as u64) as usize;
        let mut right = blake3::Hasher::new();
        right.set_input_offset(left as u64);
        right.update(&text[left - names..len - names]);
        rights.push(right.finalize_non_root());
        len = left;
    }
    rights
}

/// What identifies a title pipeline across runs: its shaders, by stage and
/// container hash, and all its graphics state holds.
#[allow(dead_code)]
pub(crate) fn key_of<'a>(shaders: impl Iterator<Item = (&'a str, &'a str)>, graphics: Option<&GraphicsState>) -> String {
    key_of_described(shaders, graphics.map_or("", GraphicsState::key_str))
}

/// A draw or dispatch with `p` was dropped while it was being made
/// (diagnostics): its first such drop is said at once, with the shaders'
/// names; how many there were, and in which frames, when it is made. (The
/// frame lines' counts of drops by reason cover one second in five.)
#[cfg(feature = "diagnostics")]
pub(crate) fn note_dropped(p: &Pending) {
    let frame = crate::frame::current();
    let mut dropped = p.dropped.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((count, _, last)) = dropped.as_mut() {
        *count += 1;
        *last = frame;
        return;
    }
    *dropped = Some((1, frame, frame));
    drop(dropped);
    tracing::debug!(
        frame,
        lasting = p.lasting(),
        shaders = %p.named(),
        "pipeline: a draw or dispatch dropped while it is being made (the first with this pipeline)"
    );
}

/// Why a pipeline has no host pipeline (diagnostics): its shaders that do
/// not translate, else "refused" or "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    if p.get_live().is_some() {
        return None;
    }
    if !p.is_resolved() {
        return Some("being made".into());
    }
    let failed: Vec<String> = p
        .shaders
        .iter()
        .filter(|s| matches!(s.translated.get(), Some(None)))
        .map(|s| format!("{} {}", s.stage, s.hash))
        .collect();
    Some(if failed.is_empty() {
        format!("refused {:?}", p.shaders)
    } else {
        failed.join(" + ")
    })
}

static KEEP_GRAPHICS_PIPELINES: OnceLock<bool> = OnceLock::new();

// The resident gameplay run reached about 65 GiB of process private commit.
// Warn about comparable workloads at startup without imposing a hard limit.
const STARTUP_COMMIT_HEADROOM_BYTES: u64 = 64 << 30;
const LOW_COMMIT_HEADROOM_BYTES: u64 = 8 << 30;
/// Stop retaining additional warmed/previously-drawn graphics pipelines once
/// Windows commit headroom drops below 4 GiB so 16-32 GiB PCs cannot OOM.
const DRAWN_LOW_COMMIT_HEADROOM_BYTES: u64 = 4 << 30;
/// Resume that retention once the headroom is back to 6 GiB or more: 2 GiB
/// above the floor, so a reading near it does not switch the pause on and
/// off every sample (#2446).
const DRAWN_RESUME_COMMIT_HEADROOM_BYTES: u64 = 6 << 30;
const DRAWN_COMMIT_CHECK_STRIDE: u64 = 64;
const COMMIT_SAMPLE_INTERVAL: Duration = Duration::from_secs(30);
/// How often the progress thread reads system commit for `crate::commit_pressure`
/// when enabled (`XIAOHU_COMMIT_PRESSURE`, off by default under Wine).
const PRESSURE_SAMPLE_INTERVAL: Duration = Duration::from_secs(5);

static GUARDED_BUILDS: AtomicU64 = AtomicU64::new(0);
static DRAWN_COMMIT_LOW: AtomicBool = AtomicBool::new(false);
static DRAWN_COMMIT_WARNED: AtomicBool = AtomicBool::new(false);
/// Set when the commit guard enters pause so the caller runs `super::evict_dxil()`
/// outside [`GUARD_REFRESH`].
static DXIL_EVICTION_ASKED: AtomicBool = AtomicBool::new(false);

fn parse_keep_drawn_pipelines(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
    })
}

fn keep_drawn_pipelines_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let raw = std::env::var("XIAOHU_KEEP_DRAWN_PIPELINES")
            .or_else(|_| std::env::var("VICTORY_KEEP_DRAWN_PIPELINES"))
            .ok();
        !preload_env_enabled() && parse_keep_drawn_pipelines(raw.as_deref())
    })
}

fn drawn_commit_headroom_low(headroom_bytes: u64) -> bool {
    headroom_bytes < DRAWN_LOW_COMMIT_HEADROOM_BYTES
}

/// Whether the progress thread samples the system commit: for the
/// warnings of full graphics retention, for drawn-pipeline retention's
/// guard, and while the guard is paused whatever the settings (a quad mask
/// variant's worker pauses it with both off, and only a sample resumes it).
fn commit_sample_wanted(keep_graphics: bool, keep_drawn: bool, paused: bool) -> bool {
    keep_graphics || keep_drawn || paused
}

/// Whether the drawn-pipeline retention is paused after a reading of
/// `headroom_bytes`, given whether it was (`paused`): it pauses below the
/// floor, and resumes only from [`DRAWN_RESUME_COMMIT_HEADROOM_BYTES`] up.
/// A pause used to last the rest of the run, so one low reading (a browser
/// opening, or a page file Windows had not grown yet) stopped retention for
/// the whole session (#2446).
fn drawn_commit_paused(paused: bool, headroom_bytes: u64) -> bool {
    match paused {
        true => headroom_bytes < DRAWN_RESUME_COMMIT_HEADROOM_BYTES,
        false => drawn_commit_headroom_low(headroom_bytes),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn drawn_headroom_low(commit_headroom: Option<u64>, avail_phys: Option<u64>, phys_guard: bool) -> bool {
    let commit_low = commit_headroom.is_some_and(drawn_commit_headroom_low);
    let phys_low = phys_guard && avail_phys.is_some_and(|p| p < DRAWN_LOW_PHYS_HEADROOM_BYTES);
    commit_low || phys_low
}

/// Count only candidates subject to the commit guard. An ordinary draw on every
/// stride boundary of the overall graphics counter used to suppress every sample.
fn retain_built_graphics(
    guarded: bool,
    builds: &AtomicU64,
    low: &AtomicBool,
    refresh: impl FnOnce(),
) -> bool {
    if !guarded || low.load(Ordering::Relaxed) {
        return false;
    }
    let previous = builds.fetch_add(1, Ordering::Relaxed);
    if previous % DRAWN_COMMIT_CHECK_STRIDE == DRAWN_COMMIT_CHECK_STRIDE - 1 {
        refresh();
    }
    !low.load(Ordering::Relaxed)
}

#[cfg(test)]
thread_local! {
    /// Refreshes of the commit guard on this thread.
    static GUARD_REFRESHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Serializes [`refresh_drawn_commit_guard`].
static GUARD_REFRESH: Mutex<()> = Mutex::new(());

/// Reads the system commit (and optional physical RAM guard) and pauses or
/// resumes the drawn-pipeline and quad mask variant retention ([`drawn_commit_paused`]).
fn refresh_drawn_commit_guard() {
    #[cfg(test)]
    GUARD_REFRESHES.with(|n| n.set(n.get() + 1));
    // One refresh at a time, the sample taken under the lock: two callers
    // (workers, the progress thread) could otherwise store readings of
    // different moments out of order, and an older one clear a newer pause.
    {
        let _one = GUARD_REFRESH.lock().unwrap_or_else(|e| e.into_inner());
        let Some(commit) = SystemCommit::sample() else {
            if pipeline_ram_guard()
                && host_memory_status()
                    .map(|(_, avail, _)| avail)
                    .is_some_and(|p| p < DRAWN_LOW_PHYS_HEADROOM_BYTES)
            {
                DRAWN_COMMIT_LOW.store(true, Ordering::Relaxed);
            }
            return;
        };
        apply_drawn_commit_guard(&commit, false);
    }
    if DXIL_EVICTION_ASKED.swap(false, Ordering::AcqRel) {
        let _ = super::evict_dxil();
    }
}

/// Applies `headroom_bytes` (and optional physical RAM low flag `phys_low`) to
/// the drawn-pipeline commit guard (`low`), setting `evict_asked` on a rising
/// pause edge and, when `retry_while_paused` is set (the progress thread's
/// 30-second sample), also when the guard remains paused. Returns `Some(paused)`
/// only when the guard state changed.
fn update_drawn_commit_guard_state(
    headroom_bytes: u64,
    phys_low: bool,
    low: &AtomicBool,
    evict_asked: &AtomicBool,
    retry_while_paused: bool,
) -> Option<bool> {
    let was = low.load(Ordering::Relaxed);
    let paused = drawn_commit_paused(was, headroom_bytes) || phys_low;
    if paused == was {
        if paused && retry_while_paused {
            evict_asked.store(true, Ordering::Release);
        }
        return None;
    }
    low.store(paused, Ordering::Relaxed);
    if paused {
        evict_asked.store(true, Ordering::Release);
    }
    Some(paused)
}

/// The pause or resume [`drawn_commit_paused`] gives for `commit` (and the
/// optional physical RAM guard), said in the log when it changes. Called
/// with [`GUARD_REFRESH`] held.
fn apply_drawn_commit_guard(commit: &SystemCommit, retry_while_paused: bool) {
    let phys_guard = pipeline_ram_guard();
    let avail_phys = phys_guard
        .then(host_memory_status)
        .flatten()
        .map(|(_, avail, _)| avail);
    let phys_low = phys_guard && avail_phys.is_some_and(|p| p < DRAWN_LOW_PHYS_HEADROOM_BYTES);
    let Some(paused) = update_drawn_commit_guard_state(
        commit.growable_headroom(),
        phys_low,
        &DRAWN_COMMIT_LOW,
        &DXIL_EVICTION_ASKED,
        retry_while_paused,
    ) else {
        return;
    };
    if paused && !DRAWN_COMMIT_WARNED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            used_mib = commit.used >> 20,
            limit_mib = commit.limit >> 20,
            page_file_can_grow_mib = commit.growable() >> 20,
            live_headroom_mib = commit.live_headroom() >> 20,
            growable_headroom_mib = commit.growable_headroom() >> 20,
            avail_phys_mib = avail_phys.unwrap_or(0) >> 20,
            floor_mib = DRAWN_LOW_COMMIT_HEADROOM_BYTES >> 20,
            resume_mib = DRAWN_RESUME_COMMIT_HEADROOM_BYTES >> 20,
            phys_floor_mib = DRAWN_LOW_PHYS_HEADROOM_BYTES >> 20,
            "pipelines: Windows memory headroom fell below guard threshold; pausing drawn-pipeline and quad mask variant retention to avoid OOM/paging until headroom recovers"
        );
    } else {
        tracing::info!(
            used_mib = commit.used >> 20,
            limit_mib = commit.limit >> 20,
            page_file_can_grow_mib = commit.growable() >> 20,
            live_headroom_mib = commit.live_headroom() >> 20,
            growable_headroom_mib = commit.growable_headroom() >> 20,
            avail_phys_mib = avail_phys.unwrap_or(0) >> 20,
            "pipelines: drawn-pipeline and quad mask variant retention {}",
            if paused { "paused again" } else { "resumed" }
        );
    }
}

/// The keys of the graphics pipelines draws of earlier runs asked for
/// (`super::created::drawn`), read once, the commit guard sampled first.
fn drawn_set() -> &'static HashSet<String> {
    static DRAWN: OnceLock<HashSet<String>> = OnceLock::new();
    DRAWN.get_or_init(|| {
        refresh_drawn_commit_guard();
        let drawn = super::created::drawn();
        super::created::cache_scanned_drawn(&drawn);
        tracing::info!(
            count = drawn.len(),
            paused_by_commit_guard = DRAWN_COMMIT_LOW.load(Ordering::Relaxed),
            "pipelines: graphics pipelines draws asked for in earlier runs are kept resident within cap and commit guard (XIAOHU_KEEP_DRAWN_PIPELINES=0 to disable)"
        );
        drawn
    })
}

fn drawn_before(names: Names<'_>) -> bool {
    names.any(|key| drawn_set().contains(key))
}

/// Whether a quad mask variant is kept resident once made: yes, unless the
/// Windows commit headroom fell below the drawn-pipeline floor
/// ([`refresh_drawn_commit_guard`]), which pauses this retention as it does
/// the drawn pipelines'.
fn keeps_quad_variant(is_quad_variant: bool, commit_low: bool) -> bool {
    kept_under_commit_guard(is_quad_variant, commit_low)
}

/// Whether a pipeline `wanted` resident is kept: not while the Windows
/// commit headroom is below the drawn-pipeline floor
/// ([`refresh_drawn_commit_guard`]). The one guard of the quad mask variants
/// ([`keeps_quad_variant`]) and of the world's load (`XIAOHU_KEEP_LOAD_PIPELINES`,
/// [`world_load_may_mark`]).
fn kept_under_commit_guard(wanted: bool, commit_low: bool) -> bool {
    wanted && !commit_low
}

fn keep_drawn_pipeline(names: Names<'_>) -> bool {
    keep_drawn_pipelines_enabled() && !DRAWN_COMMIT_LOW.load(Ordering::Relaxed) && drawn_before(names)
}

/// The pipeline worker count asked for in the settings file's `[layer]`
/// `preload_threads`, set once at startup (`xiaohu run` reads it there, as it
/// reads `keep_graphics_pipelines`). A worker variable that names a count
/// (`XIAOHU_PRELOAD_THREADS` and the others [`worker_env_val`] reads) still
/// wins over it.
static PRELOAD_THREADS: OnceLock<Option<String>> = OnceLock::new();

/// Sets the settings file's pipeline worker count before any host pipelines
/// are created, as [`configure_graphics_pipeline_residency`] sets residency.
pub fn configure_preload_threads(value: Option<String>) {
    let _ = PRELOAD_THREADS.set(value);
}

fn configured_preload_threads() -> Option<&'static str> {
    PRELOAD_THREADS.get().and_then(|v| v.as_deref())
}

/// Sets the startup policy before any host pipelines are created.
pub fn configure_graphics_pipeline_residency(keep: bool) {
    if KEEP_GRAPHICS_PIPELINES.set(keep).is_ok() {
        tracing::info!(keep_graphics_pipelines = keep, "pipelines: graphics pipeline residency");
        if keep {
            if let Some(commit) = SystemCommit::sample() {
                commit.report(STARTUP_COMMIT_HEADROOM_BYTES, "startup");
            } else {
                tracing::warn!("resident graphics pipelines: could not read Windows system commit");
            }
        }
    }
}

fn keep_graphics_pipelines() -> bool {
    KEEP_GRAPHICS_PIPELINES.get().copied().unwrap_or(false)
}

use crate::commit_pressure::Reading as SystemCommit;

/// [`SystemCommit::ceiling`], `limit` (read now) and `xiaohu_core::commit::page_file_growth`
/// added (reserving 2 GiB on page-file drives), read at most once every
/// [`COMMIT_SAMPLE_INTERVAL`]: the guard is refreshed from pipeline workers
/// every [`DRAWN_COMMIT_CHECK_STRIDE`] pipelines kept, and the page files'
/// query with a free-space query per volume is not for every one of those.
/// The sum, not the growth, is kept: a page file that grows after the reading
/// moves commit from the growth to the limit, and a kept growth added to the
/// fresh limit would count it twice.
fn commit_ceiling_cached(limit: u64) -> u64 {
    static LAST: Mutex<Option<(Instant, u64)>> = Mutex::new(None);
    cached(&LAST, Instant::now(), COMMIT_SAMPLE_INTERVAL, || {
        limit.saturating_add(xiaohu_core::commit::page_file_growth(
            xiaohu_core::commit::PAGE_FILE_DRIVE_RESERVE,
        ))
    })
}

/// The value in `cell` if it was read less than `every` before `now`, else
/// `read()`, kept with `now`. Readers that find it due at once wait on the
/// lock and take the one fresh reading.
fn cached<T: Copy>(
    cell: &Mutex<Option<(Instant, T)>>,
    now: Instant,
    every: Duration,
    read: impl FnOnce() -> T,
) -> T {
    let mut last = cell.lock().unwrap_or_else(|e| e.into_inner());
    match *last {
        Some((at, value)) if now.saturating_duration_since(at) < every => value,
        _ => {
            let value = read();
            *last = Some((now, value));
            value
        }
    }
}

impl SystemCommit {
    /// Reads the system's commit charge and limit via `xiaohu_core::commit::system_commit`
    /// (`GlobalMemoryStatusEx`).
    fn sample() -> Option<Self> {
        let c = xiaohu_core::commit::system_commit()?;
        Some(Self {
            used: c.used,
            limit: c.limit,
            ceiling: commit_ceiling_cached(c.limit),
        })
    }

    fn report(&self, threshold: u64, phase: &str) {
        let used_mib = self.used >> 20;
        let limit_mib = self.limit >> 20;
        let page_file_can_grow_mib = self.growable() >> 20;
        let live_headroom_mib = self.live_headroom() >> 20;
        let growable_headroom_mib = self.growable_headroom() >> 20;
        if self.growable_headroom() < threshold {
            tracing::warn!(
                phase, used_mib, limit_mib, page_file_can_grow_mib, live_headroom_mib, growable_headroom_mib,
                warning_below_mib = threshold >> 20,
                "resident graphics pipelines: Windows commit headroom is low. Close other apps, check the Windows page file, or disable pipeline retention and restart."
            );
        } else {
            tracing::info!(
                phase, used_mib, limit_mib, page_file_can_grow_mib, live_headroom_mib, growable_headroom_mib,
                "resident graphics pipelines: Windows system commit"
            );
        }
    }
}

/// Graphics pipelines kept for draws, including those retained at warmup, compute
/// pipelines (all kept), and the graphics pipelines released as soon as
/// made because nothing had asked ([`Pending::make`]).
static KEPT_FOR_DRAWS: AtomicU64 = AtomicU64::new(0);
static KEPT_COMPUTE: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);

/// Active title threads waiting on a pipeline's completion condvar. Allows
/// background pacing to defer while a title thread is actively waiting.
static DONE_WAITERS: AtomicU64 = AtomicU64::new(0);

/// RAII guard tracking an active pipeline completion waiter; must be
/// constructed BEFORE locking `p.done` and checking `p.is_resolved()`.
struct DoneWaiterGuard<'a>(&'a Pending);

impl<'a> DoneWaiterGuard<'a> {
    fn enter(p: &'a Pending) -> Self {
        DONE_WAITERS.fetch_add(1, Ordering::SeqCst);
        // SeqCst: a worker that takes `p` stores itself as its maker and then
        // looks here, the waiter looks for the maker after this
        // ([`boost_maker`]). One of the two sees the other.
        p.blocked.fetch_add(1, Ordering::SeqCst);
        Self(p)
    }
}

impl Drop for DoneWaiterGuard<'_> {
    fn drop(&mut self) {
        self.0.blocked.fetch_sub(1, Ordering::Relaxed);
        DONE_WAITERS.fetch_sub(1, Ordering::Release);
    }
}

// Independently updated worker state must not share a cache line.
#[repr(align(64))]
struct Aligned<T>(T);

impl<T> std::ops::Deref for Aligned<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

/// Waiting allowed per title frame, over all threads.
const WAIT_BUDGET: Duration = Duration::from_millis(500);

/// Pipelines queued and not made yet.
static WAITING: Aligned<AtomicU64> = Aligned(AtomicU64::new(0));

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// Returns the per-frame wait budget to use for `p`, or `None` when `p` must
/// wait in full (lasting pipelines, unconfigured budget, or once already
/// dropped under a wait budget).
#[cfg(test)]
fn budget_for_ready(p: &Pending, configured: Option<Duration>) -> Option<Duration> {
    if p.lasting() || p.dropped_frame.load(Ordering::Relaxed) != NO_DROPPED_FRAME {
        return None;
    }
    configured
}

/// Non-blocking peek of `p`'s host pipeline: returns `Some` only if already
/// made (and live), without queuing, waiting, recording a use or updating
/// drop state.
pub(crate) fn peek(p: &Pending) -> Option<HostPipelineRef<'_>> {
    p.get_live()
}

// Select the unbudgeted first-use wait only for a base culling pipeline.
fn run_first_use_wait<R>(
    pending: &Pending,
    wait_for: impl FnOnce() -> R,
    budgeted_wait: impl FnOnce() -> R,
) -> R {
    // Derive the base/quad relationship here so tests exercise the same decision
    // that `ready` makes, rather than passing a precomputed boolean.
    if pending.base.is_none() && super::requires_cull_wait(&pending.shaders) {
        wait_for()
    } else {
        budgeted_wait()
    }
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<HostPipelineRef<'_>> {
    if crate::perf_flags::pipeline_ready_fast() {
        let lru = lru_enabled();
        if p.asked.load(Ordering::Relaxed) != u64::MAX && !lru {
            let ptr = p.made_ptr.load(Ordering::Acquire);
            if !ptr.is_null() {
                // SAFETY: `ptr` points to the heap-allocated `Box<HostPipeline>` owned by
                // `p.made` or `p.again` for the lifetime of `p`.
                return Some(HostPipelineRef::Borrowed(unsafe { &*ptr }));
            }
        }
    }
    if p.asked.load(Ordering::Relaxed) == u64::MAX {
        let frame = crate::frame::current();
        if p.asked
            .compare_exchange(u64::MAX, frame, Ordering::Release, Ordering::Relaxed)
            .is_ok()
        {
            DISTINCT_DRAWN.fetch_add(1, Ordering::Relaxed);
            if !p.computes() {
                super::created::note_drawn(&p.key);
                if crate::perf_flags::early_mesh_cap() > 0 && p.is_base_mesh() {
                    super::created::note_early_mesh(&p.key);
                }
            } else {
                // The next start keeps it resident under `XIAOHU_KEEP_COMPUTE=dispatched` ([`keep_compute`]).
                super::created::note_dispatched(&p.key);
                if first_start::on() {
                    first_start::asked(p);
                }
            }
            if crate::perf_flags::warm_siblings() {
                if p.sibling
                    .compare_exchange(
                        SIBLING_MADE,
                        SIBLING_HIT,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    )
                    .is_ok()
                {
                    SIBLING_DRAWN_HITS.fetch_add(1, Ordering::Relaxed);
                }
                if p.graphics.is_some() && PHASES_DONE.load(Ordering::Relaxed) {
                    warm_siblings_for(p);
                }
            }
            if let Some(base) = &p.base {
                // The next start makes the variant with its pipeline ([`listed`]).
                super::created::note_quad(&base.key);
            } else if !p.computes() && !p.early {
                note_early(&p.key);
            } else if p.computes() && seen_compute_only() && !is_early_key(p.names()) {
                note_early(&p.key);
            }
        }
    }
    if let Some(live) = p.get_live() {
        if lru_enabled() {
            p.record_use(crate::frame::current());
        }
        return Some(live);
    }
    ready_after_miss(p)
}

// The worker may have published success since the first lookup. Even if
// resolved, read the result again before deciding to drop this dispatch.
fn ready_after_miss(p: &Arc<Pending>) -> Option<HostPipelineRef<'_>> {
    let frame = crate::frame::current();
    let mut skipped_quad = false;
    if !p.is_resolved() {
        start(p, REQUESTED);
        // When worker spawning failed (`!workers()`), `start` already built `p`
        // synchronously; re-check before applying any budget/wait path.
        if !p.is_resolved() {
            skipped_quad = run_first_use_wait(
                p,
                || {
                    // The title's indirect draws consume this chain's counters; stale
                    // results from a prior frame make visibility flicker.
                    wait_for(p, frame);
                    false
                },
                || {
                    let dropped_frame = p.dropped_frame.load(Ordering::Acquire);
                    // A budgeted wait missed in an earlier frame: this (later) frame
                    // waits in full ([`budgeted_wait`] gives `DefaultPath` for it).
                    let must_wait = dropped_frame != NO_DROPPED_FRAME;
                    let bw = budgeted_wait(
                        p.lasting(),
                        p.base.is_some(),
                        dropped_frame,
                        frame,
                        pipeline_wait_budget().for_draw(p.screen),
                        quad_variant_waits(),
                    );
                    if matches!(bw, BudgetedWait::SkipQuadVariant) {
                        // `quad_mask` variant: `draw::State::quad_pipeline` seamlessly falls
                        // back to the already-compiled `base` pipeline while workers compile
                        // this variant in the background. Never hold the title's frame (even
                        // for compile-drop's probe) and spend 0 ms of the frame's wait budget.
                        return true;
                    }
                    let safe = compile_drop_safe();
                    let skip_now = if safe {
                        safe_skip_compiling(p, frame)
                    } else {
                        p.dropped_while_compiled()
                    };
                    if !skip_now {
                        if p.can_compile_drop() && !known_on_disk(p) {
                            if safe {
                                wait_compile_drop_safe(p, frame);
                            } else {
                                wait_compile_drop(p, frame);
                            }
                        } else {
                            match bw {
                                BudgetedWait::SkipQuadVariant => unreachable!(),
                                BudgetedWait::SkipInFlight => {
                                    // Already queued and dropped earlier in this frame:
                                    // return at once (0 us) without spending more frame
                                    // budget or escalating into a same-frame `wait_for` /
                                    // inline `claim()`.
                                }
                                BudgetedWait::Wait(budget) => {
                                    wait_budgeted(p, frame, budget);
                                    if !p.is_resolved() && !p.dropped_while_compiled() {
                                        // This pipeline has now lost a draw to the budget;
                                        // repeats in this frame skip, a later frame waits
                                        // in full (below), so an unknown one-time draw can
                                        // only be lost in one frame, never forever.
                                        record_budget_miss(&p.dropped_frame, frame);
                                    }
                                }
                                BudgetedWait::DefaultPath => {
                                    if must_wait || waits_for_all() {
                                        wait_for(p, frame);
                                    } else {
                                        wait(p, frame);
                                        if !p.is_resolved()
                                            && p.lasting()
                                            && (p.asked.load(Ordering::Relaxed) == frame
                                                || p.evicted_once.load(Ordering::Relaxed))
                                        {
                                            wait_lasting(p, frame);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    false
                },
            );
        }
    }
    let out = p.get_live();
    if out.is_some() {
        p.record_use(frame);
    } else if !skipped_quad && log_drops() {
        if p.drop_seen.fetch_add(1, Ordering::Relaxed) == 0 {
            tracing::info!(
                frame,
                compute = p.computes(),
                lasting = p.lasting(),
                can_drop = p.can_compile_drop(),
                compiling = p.compiling.load(Ordering::Acquire),
                failed = p.is_resolved(),
                quad = p.base.is_some(),
                key = %p.key,
                shaders = %p.named(),
                "pipeline: first drop without host pipeline"
            );
        }
    }
    out
}

/// Whether `wait_budgeted` gives each pipeline at most one wait-eligible frame
/// (`VICTORY_PIPELINE_WAIT_ONCE` / `XIAOHU_PIPELINE_WAIT_ONCE`, on by default
/// when a per-frame wait budget is set; `0` disables).
fn pipeline_wait_once() -> bool {
    static ONCE: OnceLock<bool> = OnceLock::new();
    *ONCE.get_or_init(|| {
        let raw = std::env::var("XIAOHU_PIPELINE_WAIT_ONCE")
            .or_else(|_| std::env::var("VICTORY_PIPELINE_WAIT_ONCE"))
            .ok();
        let on = parse_opt_bool(raw.as_deref(), true);
        tracing::info!(
            on,
            "pipelines: budgeted waits wait at most one frame per pipeline (VICTORY_PIPELINE_WAIT_ONCE=0 disables)"
        );
        on
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BudgetedWait {
    SkipQuadVariant,
    SkipInFlight,
    Wait(Duration),
    DefaultPath,
}

/// Wait policy for pipelines not yet ready in [`ready`]:
///
/// - `lasting` pipelines (compute and baking pixel programs, including lasting
///   quad mask variants) always use `DefaultPath`.
/// - Non-lasting quad mask variants are never waited for unless
///   `XIAOHU_QUAD_VARIANT_WAIT=1` ([`quad_variant_waits`]), and even then skip
///   the budget under `XIAOHU_PIPELINE_WAIT_MS`, because
///   `draw::State::quad_pipeline` falls back to the base pipeline.
/// - Without `XIAOHU_PIPELINE_WAIT_MS` (unset or `0`), all other pipelines use
///   `DefaultPath`.
/// - Under `XIAOHU_PIPELINE_WAIT_MS > 0`:
///   - first miss (`dropped_frame == NO_DROPPED_FRAME`) spends up to `budget`
///     so fast PSOs still complete in-frame;
///   - same-frame repeats (`frame <= dropped_frame`, also covering an earlier
///     concurrent frame when a newer frame already missed) take `SkipInFlight`
///     instead of escalating to a same-frame `wait_for` / inline `claim()`;
///   - strictly later frames (`frame > dropped_frame`) fall back to
///     `DefaultPath` (a full wait), so an unknown one-time pass is not lost
///     forever.
fn budgeted_wait(
    lasting: bool,
    is_quad_variant: bool,
    dropped_frame: u64,
    frame: u64,
    budget: Option<Duration>,
    quad_variant_waits: bool,
) -> BudgetedWait {
    if lasting {
        return BudgetedWait::DefaultPath;
    }
    if is_quad_variant && !quad_variant_waits {
        return BudgetedWait::SkipQuadVariant;
    }
    match budget {
        Some(_) if is_quad_variant => BudgetedWait::SkipQuadVariant,
        Some(d) if dropped_frame == NO_DROPPED_FRAME => BudgetedWait::Wait(d),
        Some(_) if frame <= dropped_frame => BudgetedWait::SkipInFlight,
        _ => BudgetedWait::DefaultPath,
    }
}

/// Records the latest frame in which a pipeline missed its budgeted wait.
/// Uses a monotonic CAS (`fetch_update`) from `NO_DROPPED_FRAME` to the
/// highest missed frame so out-of-order concurrent misses cannot move the
/// marker back to an earlier frame and re-expose a later already-dropped
/// frame to same-frame `DefaultPath` escalation. Because [`budgeted_wait`]
/// only returns `Wait` while `dropped_frame == NO_DROPPED_FRAME`, only
/// threads already inside a budgeted wait before the first miss publishes can
/// call this; once those in-flight misses settle at `F_max`, every strictly
/// later frame (`frame > F_max`) escalates to `DefaultPath`.
fn record_budget_miss(dropped_frame: &AtomicU64, frame: u64) {
    // Clamp below the sentinel so a pathological `u64::MAX` frame can never
    // re-open `BudgetedWait::Wait`.
    let recorded = frame.min(NO_DROPPED_FRAME - 1);
    let _ = dropped_frame.fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
        if cur == NO_DROPPED_FRAME || recorded > cur {
            Some(recorded)
        } else {
            None
        }
    });
}

/// Evaluates [`budgeted_wait`] against a pipeline's `dropped_frame` atomic,
/// invokes `wait_fn` on `BudgetedWait::Wait`, and records the miss via
/// [`record_budget_miss`] if `is_ready()` is still false afterward (the
/// budget part of [`ready`]'s decision, as one testable unit).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn run_budgeted_wait(
    lasting: bool,
    is_quad_variant: bool,
    dropped_frame: &AtomicU64,
    frame: u64,
    budget: Option<Duration>,
    quad_variant_waits: bool,
    wait_fn: impl FnOnce(Duration),
    is_ready: impl FnOnce() -> bool,
) -> BudgetedWait {
    let action = budgeted_wait(
        lasting,
        is_quad_variant,
        dropped_frame.load(Ordering::Acquire),
        frame,
        budget,
        quad_variant_waits,
    );
    if let BudgetedWait::Wait(d) = action {
        wait_fn(d);
        if !is_ready() {
            record_budget_miss(dropped_frame, frame);
        }
    }
    action
}
/// Whether a draw waits for its quad mask variant (`Pending::quad_of`)
/// being made, `XIAOHU_QUAD_VARIANT_WAIT=1` / `VICTORY_QUAD_VARIANT_WAIT=1`
/// (the earlier behaviour). By default it does not: a variant not made yet is
/// made on the thread that waits for it, the title's, a graphics compile of up
/// to 2.7 s in one run at sea with the whole frame held. Drawn with its base
/// pipeline meanwhile, the draw covers the pixels the mask would leave out, for
/// the frames until the workers have made the variant.
fn quad_variant_waits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("XIAOHU_QUAD_VARIANT_WAIT")
            .or_else(|_| std::env::var("VICTORY_QUAD_VARIANT_WAIT"))
            .is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("pipelines: draws wait for their quad mask variant being made (XIAOHU_QUAD_VARIANT_WAIT)");
        }
        on
    })
}
fn parse_wait_budget(raw: Option<&str>) -> Option<Duration> {
    let ms = raw?.trim().parse::<u64>().ok()?;
    (ms > 0).then(|| Duration::from_millis(ms))
}

/// How long a frame waits for pipelines whose draw may be left out once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitBudget {
    /// No budget: the default wait path.
    None,
    /// Set by hand.
    Asked(Duration),
    /// Nothing was set, and the card is Intel's.
    ByCard(Duration),
}

impl WaitBudget {
    /// The budget for one draw. A pass over the whole picture (`screen`) is left out of the
    /// card's own budget and waited for in full, as on other cards: one that runs once, a
    /// colour table, would be lost for good with the first frame. A budget set by hand holds
    /// for all.
    fn for_draw(self, screen: bool) -> Option<Duration> {
        match self {
            WaitBudget::None => None,
            WaitBudget::Asked(budget) => Some(budget),
            WaitBudget::ByCard(budget) => (!screen).then_some(budget),
        }
    }
}

/// `VICTORY_PIPELINE_WAIT_MS` / `XIAOHU_PIPELINE_WAIT_MS` with the default for an
/// Intel card under Windows: unset, 8 ms there and none elsewhere; a value set wins,
/// `0` keeps the unbounded wait.
fn parse_wait_budget_for(raw: Option<&str>, intel: bool) -> WaitBudget {
    match raw.map(str::trim) {
        Some(v) if !v.is_empty() => parse_wait_budget(Some(v)).map_or(WaitBudget::None, WaitBudget::Asked),
        _ if intel => WaitBudget::ByCard(Duration::from_millis(8)),
        _ => WaitBudget::None,
    }
}

/// Per-frame wait budget (`VICTORY_PIPELINE_WAIT_MS` / `XIAOHU_PIPELINE_WAIT_MS=<ms>`)
/// for non-lasting graphics pipelines: 8 ms by default on Intel cards under
/// Windows, opt-in elsewhere. Unset or 0 elsewhere keeps the default wait path.
fn pipeline_wait_budget() -> WaitBudget {
    static BUDGET: OnceLock<WaitBudget> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let raw = std::env::var("XIAOHU_PIPELINE_WAIT_MS")
            .or_else(|_| std::env::var("VICTORY_PIPELINE_WAIT_MS"))
            .ok();
        let budget = parse_wait_budget_for(raw.as_deref(), crate::intelgen::is_intel_host());
        if let Some(d) = budget.for_draw(false) {
            tracing::info!(
                budget_ms = d.as_millis() as u64,
                "pipelines: graphics pipelines use per-frame wait budget (VICTORY_PIPELINE_WAIT_MS/XIAOHU_PIPELINE_WAIT_MS)"
            );
        }
        budget
    })
}

#[cfg(test)]
#[test]
fn an_intel_cards_wait_budget_applies_only_when_unset() {
    let ms = Duration::from_millis;
    assert_eq!(parse_wait_budget_for(None, false), WaitBudget::None);
    assert_eq!(parse_wait_budget_for(None, true), WaitBudget::ByCard(ms(8)));
    assert_eq!(parse_wait_budget_for(Some(" "), true), WaitBudget::ByCard(ms(8)));
    assert_eq!(parse_wait_budget_for(Some("0"), true), WaitBudget::None);
    assert_eq!(parse_wait_budget_for(Some("12"), true), WaitBudget::Asked(ms(12)));
    assert_eq!(parse_wait_budget_for(Some("12"), false), WaitBudget::Asked(ms(12)));
}

#[cfg(test)]
#[test]
fn a_whole_picture_pass_is_not_left_out_by_the_cards_own_budget() {
    let ms = Duration::from_millis;
    assert_eq!(WaitBudget::ByCard(ms(8)).for_draw(false), Some(ms(8)));
    assert_eq!(WaitBudget::ByCard(ms(8)).for_draw(true), None);
    for screen in [false, true] {
        assert_eq!(WaitBudget::Asked(ms(12)).for_draw(screen), Some(ms(12)));
        assert_eq!(WaitBudget::None.for_draw(screen), None, "other makers' cards");
    }
    // The probe for a pipeline nothing is known of: within the same 8 ms there, 16 elsewhere.
    assert_eq!(compile_drop_probe(WaitBudget::ByCard(ms(8))), ms(8));
    assert_eq!(compile_drop_probe(WaitBudget::None), COMPILE_DROP_PROBE);
    assert_eq!(compile_drop_probe(WaitBudget::Asked(ms(4))), COMPILE_DROP_PROBE);
}

/// Two-tier startup pipeline compilation (`VICTORY_TWO_TIER` / `XIAOHU_TWO_TIER`,
/// on by default; `0` disables and restores eager queueing of all ~84k pipelines).
/// Tier-1 covers compute, early gameplay, quad variants, and bake shaders;
/// Tier-2 compiles lazily on first draw (auto-promoting to Tier-1 via `note_early`).
fn two_tier() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_TWO_TIER")
            .or_else(|_| std::env::var("VICTORY_TWO_TIER"))
            .ok();
        let on = parse_opt_bool(raw.as_deref(), true);
        tracing::info!(
            on,
            "pipelines: two-tier compilation mode (VICTORY_TWO_TIER=0 disables)"
        );
        on
    })
}

/// Whether two-tier startup compilation is active (`false` when `VICTORY_TWO_TIER=0`
/// / `XIAOHU_TWO_TIER=0`, meaning startup warmup builds all listed pipelines).
pub fn is_two_tier_enabled() -> bool {
    two_tier()
}

/// Queries `(total_phys, avail_phys, avail_page_file)` in bytes via `GlobalMemoryStatusEx`.
pub(crate) fn host_memory_status() -> Option<(u64, u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut ms = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        dwMemoryLoad: 0,
        ullTotalPhys: 0,
        ullAvailPhys: 0,
        ullTotalPageFile: 0,
        ullAvailPageFile: 0,
        ullTotalVirtual: 0,
        ullAvailVirtual: 0,
        ullAvailExtendedVirtual: 0,
    };
    // SAFETY: properly sized `MEMORYSTATUSEX`.
    if unsafe { GlobalMemoryStatusEx(&mut ms) } != 0 {
        Some((xiaohu_core::sim_pc::total_ram(ms.ullTotalPhys), ms.ullAvailPhys, ms.ullAvailPageFile))
    } else {
        None
    }
}

fn is_low_ram_host() -> bool {
    static LOW: OnceLock<bool> = OnceLock::new();
    *LOW.get_or_init(|| host_memory_status().is_some_and(|(total, _, _)| total > 0 && total < (20 << 30)))
}

/// Safe compile-memory pacing (`VICTORY_COMPILE_MEMORY` / `XIAOHU_COMPILE_MEMORY`):
/// enabled explicitly via `=1`, or automatically on `<20 GB` RAM hosts unless `=0`.
fn compile_memory_pacing() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let env = std::env::var("XIAOHU_COMPILE_MEMORY")
            .or_else(|_| std::env::var("VICTORY_COMPILE_MEMORY"))
            .ok();
        let on = parse_opt_bool(env.as_deref(), is_low_ram_host());
        if on {
            tracing::info!(
                low_ram = is_low_ram_host(),
                "pipelines: compile-memory concurrency pacing active (VICTORY_COMPILE_MEMORY)"
            );
        }
        on
    })
}

/// Paces background parallel driver compiles when free commit `< 1.5 GiB` or
/// free physical RAM `< 1 GiB` while at least one other worker is already
/// compiling (always lets 1 worker make forward progress, never deadlocks or
/// refuses a pipeline).
fn pace_worker_compile() {
    if !compile_memory_pacing() {
        return;
    }
    const MIN_AVAIL_PHYS: u64 = 1 << 30;
    const MIN_AVAIL_COMMIT: u64 = 1536 << 20;
    const MAX_WAIT: Duration = Duration::from_secs(2);
    let started = Instant::now();
    while BUSY.load(Ordering::Relaxed) >= 1 && started.elapsed() < MAX_WAIT {
        let Some((_, avail_phys, avail_commit)) = host_memory_status() else {
            break;
        };
        if avail_phys >= MIN_AVAIL_PHYS && avail_commit >= MIN_AVAIL_COMMIT {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// How compute pipelines are retained after being made (`XIAOHU_KEEP_COMPUTE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeepCompute {
    /// Keep every compute pipeline resident once made (the default).
    All,
    /// Keep only compute pipelines dispatched in earlier runs (`created::dispatched`).
    Dispatched,
}

/// The words `XIAOHU_KEEP_COMPUTE` takes.
const KEEP_COMPUTE_WORDS: [&str; 2] = ["all", "dispatched"];

/// Parses `XIAOHU_KEEP_COMPUTE`: `dispatched` selects selective retention;
/// unset, empty, `all`, or any unknown value (with a warning via
/// `xiaohu_core::switch::word_in`) keeps every compute pipeline.
fn parse_keep_compute(value: Option<&std::ffi::OsStr>) -> KeepCompute {
    match xiaohu_core::switch::word_in("XIAOHU_KEEP_COMPUTE", value, &KEEP_COMPUTE_WORDS) {
        Some("dispatched") => KeepCompute::Dispatched,
        _ => KeepCompute::All,
    }
}

/// Whether a compute pipeline with `key` is kept resident once made, given the
/// parsed `XIAOHU_KEEP_COMPUTE` mode, whether dispatches wait in full
/// ([`waits_for_all`]), and the keys of compute pipelines dispatched in earlier
/// runs (`listed`).
///
/// Falls back to keeping every compute pipeline when `mode` is `All`, when
/// full waits are disabled, or when `listed` is empty (first run, or missing,
/// unreadable, or corrupt history).
fn keep_compute_for(mode: KeepCompute, waits_for_all: bool, listed: &HashSet<String>, key: &str) -> bool {
    match mode {
        KeepCompute::All => true,
        KeepCompute::Dispatched => !waits_for_all || listed.is_empty() || listed.contains(key),
    }
}

/// Whether a pipeline is a compute one that is kept from its making on, by
/// [`lazy_compute_pipelines`] (`lazy`) and [`keep_compute`] (`listed`).
fn compute_is_kept(compute: bool, lazy: bool, listed: impl FnOnce() -> bool) -> bool {
    compute && !lazy && listed()
}

/// Whether a compute pipeline is kept from its making on. Every one, unless
/// `XIAOHU_KEEP_COMPUTE=dispatched`: then only the ones dispatches of earlier
/// runs asked for (`created::dispatched`), every one while none is listed, and
/// only while a dispatch waits for a pipeline being made ([`waits_for_all`]).
/// The rest are made for their blob and released, or passed over where the blob
/// is on disk; a dispatch that asks for one waits while it is made again from
/// its blob (dispatches are [`Pending::lasting`]) and lists it for the next
/// start.
fn keep_compute(key: &str) -> bool {
    static MODE: OnceLock<KeepCompute> = OnceLock::new();
    static LISTED: OnceLock<HashSet<String>> = OnceLock::new();
    let mode = *MODE.get_or_init(|| {
        let env = std::env::var_os("XIAOHU_KEEP_COMPUTE")
            .or_else(|| std::env::var_os("VICTORY_KEEP_COMPUTE"));
        let mode = parse_keep_compute(env.as_deref());
        if mode == KeepCompute::Dispatched {
            tracing::info!(
                waits = waits_for_all(),
                "pipelines: only compute pipelines dispatched in earlier runs are kept once made, while dispatches wait \
                 for theirs (XIAOHU_KEEP_COMPUTE=dispatched)"
            );
        }
        mode
    });
    if mode == KeepCompute::All || !waits_for_all() {
        return true;
    }
    let listed = LISTED.get_or_init(|| {
        let listed = super::created::dispatched();
        tracing::info!(
            count = listed.len(),
            "pipelines: compute pipelines dispatched in earlier runs (XIAOHU_KEEP_COMPUTE)"
        );
        listed
    });
    keep_compute_for(mode, true, listed, key)
}

/// Whether a draw or dispatch whose pipeline is being made waits for it,
/// however long that takes: nothing is dropped for a pipeline that is
/// being made. On where the title's watchdog can be fed
/// ([`feed_watchdog_at`]: this build of the title); otherwise the frame's
/// budget ([`wait`]) and the waits past it ([`wait_lasting`]).
///
/// Two cold runs dropped the first frames of work the title
/// sets up once and then carries from frame to frame (hair strands, the
/// sky's and the lights' caches), and stayed wrong minutes after every
/// pipeline was made (hair broken, the scene darker); a warm run,
/// same build, dropped almost nothing and was right. A warm run's late
/// pipeline is rare (18 first drops in all of it) and costs one load or
/// compile (a tenth of a second mostly; graphics ones are made on the
/// waiting thread), so it is waited for too.
fn waits_for_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = HEARTBEAT.load(Ordering::Relaxed) != 0;
        tracing::info!(
            on,
            "pipelines: draws and dispatches wait for every pipeline being made, however long (where the title's \
             watchdog is fed)"
        );
        on
    })
}

/// The title's watchdog heartbeat (0: not known for this build).
static HEARTBEAT: AtomicUsize = AtomicUsize::new(0);

/// The title's watchdog heartbeat is at `at` (`xiaohu_loader::watchdog_heartbeat`).
pub(crate) fn feed_watchdog_at(at: usize) {
    HEARTBEAT.store(at, Ordering::Relaxed);
    feeder();
}

/// Answers to window messages under way that last as long as the player holds
/// the window or its menu ([`window_holds_title`]).
static IN_WINDOW: AtomicU64 = AtomicU64::new(0);

pub(crate) fn window_holds_title(holds: bool) {
    if holds {
        IN_WINDOW.fetch_add(1, Ordering::Relaxed);
    } else {
        IN_WINDOW.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(crate) fn window_held() -> bool {
    IN_WINDOW.load(Ordering::Relaxed) != 0
}

/// Whether the watchdog is fed for the whole run and not only while a title
/// thread waits for a pipeline: with GPU-based validation on
/// (`XIAOHU_D3D12_GBV` with the debug layer; [`crate::host::d3d12_gbv_on`]). Validation
/// patches every shader, a pipeline's first use then takes a third of a
/// second to a second with no title thread in [`wait_for`], and the
/// world's first frame outlasts the watchdog's 30 seconds (one run
/// was ended by the watchdog). A frame's time under validation
/// says nothing the watchdog should judge.
fn feeds_always() -> bool {
    crate::host::d3d12_gbv_on()
}

/// Title threads waiting in [`wait_for`] now.
static IN_WAIT: AtomicU64 = AtomicU64::new(0);

/// Long waits for the card that hold the title's watchdog off now
/// ([`card_wait_feed`]).
static CARD_WAITS: AtomicU64 = AtomicU64::new(0);

/// While it lives, the title's watchdog is fed ([`feeder`]).
pub(crate) struct CardWaitFeed(());

impl CardWaitFeed {
    fn begin() -> Self {
        CARD_WAITS.fetch_add(1, Ordering::Relaxed);
        Self(())
    }
}

impl Drop for CardWaitFeed {
    fn drop(&mut self) {
        CARD_WAITS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Feeds the title's watchdog for a long wait for the card, until what it
/// gives is dropped. The title may wait on such a wait in no call of ours: a
/// fence it reads is signalled only after the card's. `None` where the
/// heartbeat is not known, or with `XIAOHU_CARD_WAIT_FEED=0`. The caller
/// bounds how long it is held: a card that never answers must still end the
/// run.
pub(crate) fn card_wait_feed() -> Option<CardWaitFeed> {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| xiaohu_core::switch::asked("XIAOHU_CARD_WAIT_FEED").unwrap_or(true));
    card_wait_feed_of(on, HEARTBEAT.load(Ordering::Relaxed))
}

/// How long long waits for the card feed the watchdog while the title begins
/// no frame: as long as one wait may ([`card_wait_feed`]'s caller).
const CARD_FEED_MOST: Duration = Duration::from_secs(55);

/// The limit all long waits for the card share: the title has one heartbeat,
/// and waits that overlap or follow one another would feed it for good. A
/// frame begun is what shows that the title goes on; a wait that ended is not.
#[derive(Default)]
struct CardFeedLimit {
    /// The frame it stands at, and when it was first fed for the card there.
    frame: u64,
    since: Option<Instant>,
}

impl CardFeedLimit {
    /// Whether to feed at `now` for the card, with a wait under way or not
    /// (`waits`) and the title at `frame`.
    fn due(&mut self, waits: bool, frame: u64, now: Instant) -> bool {
        if self.frame != frame {
            *self = Self { frame, since: None };
        }
        waits && now.saturating_duration_since(*self.since.get_or_insert(now)) < CARD_FEED_MOST
    }
}

fn card_wait_feed_of(on: bool, heartbeat: usize) -> Option<CardWaitFeed> {
    (on && heartbeat != 0).then(CardWaitFeed::begin)
}

/// A stretch of time in which title threads waited for pipelines
/// ([`wait_for`]), from the first wait to the last one's end with less
/// than a second between waits.
struct Episode {
    began: Instant,
    frame: u64,
    /// Library loads and compiles so far when it began, and those made by
    /// title threads ([`MADE_HERE`]).
    made: u64,
    here: u64,
    waits: u64,
    longest: Duration,
    /// When the last wait ended (`None` while one is under way).
    ended: Option<Instant>,
    /// When it was last said while under way ([`tell_episode`]).
    told: Option<Instant>,
}

static EPISODE: Mutex<Option<Episode>> = Mutex::new(None);

/// Library loads and compiles so far.
fn made_so_far() -> u64 {
    super::blobs::MADE.load(Ordering::Relaxed) + super::blobs::LOADED.load(Ordering::Relaxed)
}

/// Episodes under a second, and their milliseconds (said in the
/// "host pipelines: all made" line).
static SHORT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The in-play creations (`super::blobs::in_play_counts`) at the last
/// [`in_play_since_report`].
static IN_PLAY_AT_REPORT: Mutex<InPlaySplit> = Mutex::new(InPlaySplit::ZERO);

/// The creations a title thread waited for (`super::blobs::in_play`), from
/// their blob and compiled without one, and the microseconds in the driver's
/// creation call of each kind.
///
/// The count and the microseconds are two running totals read one after the
/// other, not as a pair: a creation that ends during the read can have its
/// count in one stretch and its time in the next. Summed over stretches both
/// are exact.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct InPlaySplit {
    pub(crate) from_blob: u64,
    pub(crate) from_blob_us: u64,
    pub(crate) compiled: u64,
    pub(crate) compiled_us: u64,
}

impl InPlaySplit {
    const ZERO: InPlaySplit = InPlaySplit { from_blob: 0, from_blob_us: 0, compiled: 0, compiled_us: 0 };

    /// The counts as `super::blobs::in_play_counts` gives them. Its
    /// milliseconds are whole microseconds divided by 1000; rounding gives
    /// the microseconds back for the totals a run reaches (hours of them).
    fn of((from_blob, compiled): (super::blobs::InPlay, super::blobs::InPlay)) -> Self {
        let us = |ms: f64| (ms * 1e3).round() as u64;
        Self {
            from_blob: from_blob.n,
            from_blob_us: us(from_blob.total_ms),
            compiled: compiled.n,
            compiled_us: us(compiled.total_ms),
        }
    }

    /// What was added between `before` and `self`, two readings of running
    /// totals.
    fn since(self, before: Self) -> Self {
        Self {
            from_blob: self.from_blob.saturating_sub(before.from_blob),
            from_blob_us: self.from_blob_us.saturating_sub(before.from_blob_us),
            compiled: self.compiled.saturating_sub(before.compiled),
            compiled_us: self.compiled_us.saturating_sub(before.compiled_us),
        }
    }
}

/// The in-play pipeline creations (from blob vs compiled) since the last call.
pub(crate) fn in_play_since_report() -> InPlaySplit {
    let now = InPlaySplit::of(super::blobs::in_play_counts());
    let mut at = IN_PLAY_AT_REPORT.lock().unwrap_or_else(|e| e.into_inner());
    now.since(std::mem::replace(&mut *at, now))
}

/// Wakes the dedicated NORMAL-priority urgent worker pool immediately
/// (or the background pool if no urgent workers are running).
fn notify_urgent() {
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if URGENT_WORKERS.load(Ordering::Relaxed) > 0 {
        URGENT_AVAILABLE.notify_all();
        wake_helpers();
    } else {
        AVAILABLE.notify_all();
    }
}

/// Wakes the background workers where they help the one urgent worker
/// ([`Stay::one_urgent`]). Under the queue's lock. Those that find nothing of
/// theirs sleep on.
fn wake_helpers() {
    if STAY.one_urgent() {
        AVAILABLE.notify_all();
    }
}

/// Every microsecond a title thread spent in a pipeline wait scope, sampled
/// or not, including time in a compile past the frame's budget. Sequential
/// waits for one draw add up; the scopes do not nest.
static BLOCKED_US: AtomicU64 = AtomicU64::new(0);

/// [`BLOCKED_US`] in ms, for the log.
fn blocked_ms() -> f64 {
    BLOCKED_US.load(Ordering::Relaxed) as f64 / 1e3
}

/// In-play pipeline creations waited for by title threads and total blocked wait
/// microseconds since the start (`crate::hitch_light`).
pub(crate) fn waited_so_far() -> (u64, u64) {
    let (from_blob, compiled) = super::blobs::in_play_counts();
    (from_blob.n.saturating_add(compiled.n), BLOCKED_US.load(Ordering::Relaxed))
}
/// Waits for `p` until it is made: on this thread if no worker has taken
/// it, else until the worker is done. The watchdog is fed meanwhile
/// ([`feeder`]).
///
/// A compute pipeline is made here too, not put at the front of the queue
/// for a worker: in one cold run a thread that waited hid the title's next
/// dispatch, so one pipeline was made at a time (240 compute
/// pipelines, one or two in flight, 7 of the 8 workers idle). With every
/// pipeline queued at creation ([`created`]) the workers are all busy, and
/// a pipeline put at the front waited for one of them to come free; made
/// here, the title's next need is a compiler of its own beside the
/// workers. (The budgeted waits leave compute to the workers: a compile
/// can take many seconds, and those waits can end.)
fn wait_for(p: &Arc<Pending>, frame: u64) {
    let _zone = xiaohu_tracy::zone!("pipeline: wait until made");
    let _hitch_wait = super::hitch_detail::enter_draw_wait();
    waiting_for(p);
    feeder();
    if IN_WAIT.fetch_add(1, Ordering::Relaxed) == 0 {
        let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
        match episode.as_mut() {
            Some(e) => e.ended = None,
            None => {
                *episode = Some(Episode {
                    began: Instant::now(),
                    frame,
                    made: made_so_far(),
                    here: MADE_HERE.load(Ordering::Relaxed),
                    waits: 0,
                    longest: Duration::ZERO,
                    ended: None,
                    told: None,
                })
            }
        }
    }
    let started = Instant::now();
    let look = WaitLook::begin();
    // Ensure dedicated NORMAL-priority urgent workers are immediately awake
    // whenever a title thread waits for any pipeline.
    notify_urgent();
    let allow_here = (!p.can_compile_drop() || super::blobs::warm_map_hit(&p.key))
        && !first_start::left_to_a_worker(p);
    let here = allow_here && claim(p) && {
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineMake, frame);
        make_here(p)
    };
    if !here {
        let _handed = IntelWaited::hand_over(p);
        if crate::perf_flags::cold_smooth() {
            bump_blocking(p);
        } else if INTEL_SERIALIZED.load(Ordering::Acquire) {
            bump(p);
        }
        let _noted = crate::stall::doing(crate::stall::Doing::PipelineWait, frame);
        let _waiter = DoneWaiterGuard::enter(p);
        let (lock, done) = &p.done;
        let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut said = Duration::from_secs(60);
        while !p.is_resolved() && !p.dropped_while_compiled() {
            boost_for_wait(p);
            first_start::hurry(p);
            let state = p.queue_state.load(Ordering::Acquire);
            if nobody_would_make_it(guard_takes_waits(), WORKERS.load(Ordering::Relaxed), state) {
                // (Not with the lock its end is told under.)
                drop(held);
                if claim(p) {
                    make_here(p);
                }
                held = lock.lock().unwrap_or_else(|e| e.into_inner());
                continue;
            }
            held = done.wait_timeout(held, Duration::from_secs(1)).unwrap_or_else(|e| e.into_inner()).0;
            if started.elapsed() >= said {
                said *= 2;
                tracing::warn!(
                    s = started.elapsed().as_secs(),
                    being_made = waiting(),
                    shaders = ?p.shaders,
                    "pipeline: a draw or dispatch is still waiting for it"
                );
            }
        }
    }
    let waited = started.elapsed();
    if super::pso_first::enabled() {
        super::pso_first::record(frame, super::pso_first::Event::Wait, waited);
    }
    BLOCKED_US.fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
    look.say(p, frame, waited, here, "until it is made");
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = episode.as_mut() {
        e.waits += 1;
        e.longest = e.longest.max(waited);
        if IN_WAIT.fetch_sub(1, Ordering::Relaxed) == 1 {
            e.ended = Some(Instant::now());
        }
    } else {
        IN_WAIT.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A wait for a pipeline that is said in the log: a quarter of a usual frame.
const LONG_WAIT: Duration = Duration::from_millis(5);

/// A wait for a pipeline long enough to be seen as a hitch by itself.
const HITCH_WAIT: Duration = Duration::from_millis(250);

/// Whether a wait of `waited` is said in the log ([`WaitLook::say`]): a long
/// one once the title has its input (while it is held at its menu every draw
/// waits for the pipelines being made, and the count across the top says so).
fn long_in_play(waited: Duration, holding: bool) -> bool {
    !holding && waited >= LONG_WAIT
}

/// Which of the long waits, and of the long first binds, get a line. Those
/// of [`HITCH_WAIT`] or more: the first 16, then each at a power of two. The
/// shorter ones: eight in ten seconds and 200 in a run, so that a start which
/// still compiles does not fill the log.
struct WaitLines {
    window: u64,
    in_window: u32,
    short: u32,
    hitches: u64,
    /// Left out since the last line.
    left_out: u64,
}

impl WaitLines {
    const EACH_WINDOW: u32 = 8;
    const EACH_RUN: u32 = 200;
    const WINDOW_S: u64 = 10;

    const fn new() -> Self {
        Self { window: 0, in_window: 0, short: 0, hitches: 0, left_out: 0 }
    }

    /// One of `waited`, `s` seconds into the run: the number left out before
    /// it, if it gets a line.
    fn says(&mut self, waited: Duration, s: u64) -> Option<u64> {
        let said = if waited >= HITCH_WAIT {
            self.hitches += 1;
            self.hitches <= 16 || self.hitches.is_power_of_two()
        } else {
            let window = s / Self::WINDOW_S;
            if self.window != window {
                (self.window, self.in_window) = (window, 0);
            }
            let room = self.in_window < Self::EACH_WINDOW && self.short < Self::EACH_RUN;
            if room {
                self.in_window += 1;
                self.short += 1;
            }
            room
        };
        if said {
            Some(std::mem::take(&mut self.left_out))
        } else {
            self.left_out += 1;
            None
        }
    }
}

/// Seconds since the first call, for [`WaitLines`].
fn lines_clock() -> u64 {
    static FROM: OnceLock<Instant> = OnceLock::new();
    FROM.get_or_init(Instant::now).elapsed().as_secs()
}

/// What a title thread notes when it begins to wait for a pipeline, so that
/// the line about it can say what went on meanwhile.
struct WaitLook {
    translating: u64,
}

impl WaitLook {
    fn begin() -> Self {
        Self { translating: super::TRANSLATION_NS[0].load(Ordering::Relaxed) }
    }

    /// Names the pipeline a frame of the world stood for, if `waited` was long.
    /// `here`: the waiting thread made it. `how`: which wait it was.
    fn say(&self, p: &Pending, frame: u64, waited: Duration, here: bool, how: &'static str) {
        static LINES: Mutex<WaitLines> = Mutex::new(WaitLines::new());
        if !long_in_play(waited, holding_input()) {
            return;
        }
        let says = LINES.lock().unwrap_or_else(|e| e.into_inner()).says(waited, lines_clock());
        let Some(left_out) = says else { return };
        let (from_blob, compiled) = super::blobs::in_play_counts();
        tracing::info!(
            ms = format_args!("{:.1}", waited.as_secs_f64() * 1e3),
            // By all threads meanwhile: reading or making translations, beside the driver's part.
            translating_ms = super::TRANSLATION_NS[0].load(Ordering::Relaxed).saturating_sub(self.translating) / 1_000_000,
            made_by_this_thread = here,
            how,
            compute = p.computes(),
            lasting = p.lasting(),
            shaders = ?p.shaders,
            left_out,
            frame,
            pso = %p.key(),
            quad = p.base.is_some(),
            base_pso = p.base.as_ref().map(|base| base.key()),
            created_in_play = from_blob.n + compiled.n,
            created_in_play_from_blob = from_blob.n,
            from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
            from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
            created_in_play_compiled = compiled.n,
            compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
            compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
            blocked_ms_total = format_args!("{:.3}", blocked_ms()),
            "pipeline: a draw or dispatch waited for its pipeline in play"
        );
    }
}

/// Ends the episode if no wait is under way and the last ended a second
/// ago or more: logged at `info` for `>= 250 ms` and `warn` for `>= 1 s`.
fn end_episode() {
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_ref() else { return };
    let Some(ended) = e.ended else { return };
    if IN_WAIT.load(Ordering::Relaxed) != 0 || ended.elapsed() < Duration::from_secs(1) {
        return;
    }
    let took = ended.duration_since(e.began);
    if took >= Duration::from_secs(1) {
        let (from_blob, compiled) = super::blobs::in_play_counts();
        tracing::warn!(
            frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
            first_frame = e.frame,
            s = format_args!("{:.1}", took.as_secs_f64()),
            pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
            created_in_play = from_blob.n + compiled.n,
            created_in_play_from_blob = from_blob.n,
            from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
            from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
            created_in_play_compiled = compiled.n,
            compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
            compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
            blocked_ms_total = format_args!("{:.3}", blocked_ms()),
            waits = e.waits,
            longest_s = format_args!("{:.1}", e.longest.as_secs_f64()),
            still_being_made = waiting(),
            "pipelines: title threads waited for pipelines being made"
        );
    } else if took >= Duration::from_millis(250) {
        tracing::info!(
            frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
            first_frame = e.frame,
            s = format_args!("{:.2}", took.as_secs_f64()),
            pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
            waits = e.waits,
            longest_s = format_args!("{:.2}", e.longest.as_secs_f64()),
            still_being_made = waiting(),
            "pipelines: title threads waited for pipelines being made"
        );
        SHORT[0].fetch_add(1, Ordering::Relaxed);
        SHORT[1].fetch_add(took.as_millis() as u64, Ordering::Relaxed);
    } else {
        SHORT[0].fetch_add(1, Ordering::Relaxed);
        SHORT[1].fetch_add(took.as_millis() as u64, Ordering::Relaxed);
    }
    *episode = None;
}

/// Says an episode under way every 30 s (its end is said by
/// [`end_episode`]; in one run it never ended, and no single wait reached
/// the minute that [`wait_for`] warns at): how long so far, the pipelines
/// made meanwhile (by anyone: loaded or compiled), and who is making what.
fn tell_episode() {
    const EVERY: Duration = Duration::from_secs(30);
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_mut() else { return };
    if e.told.unwrap_or(e.began).elapsed() < EVERY {
        return;
    }
    e.told = Some(Instant::now());
    let workers = WORKERS.load(Ordering::Relaxed);
    let busy = BUSY.load(Ordering::Relaxed);
    tracing::debug!(
        s = e.began.elapsed().as_secs(),
        first_frame = e.frame,
        frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
        pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
        made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
        waits_ended = e.waits,
        title_threads_waiting = IN_WAIT.load(Ordering::Relaxed),
        title_threads_making = HERE_NOW.load(Ordering::Relaxed),
        workers_making = busy,
        workers_idle = workers.saturating_sub(busy),
        being_made = waiting(),
        "pipelines: title threads are waiting for pipelines being made (every 30 s while it lasts)"
    );
}

/// Starts, once, the thread that feeds the title's watchdog twice a second
/// while pipelines are queued or being made ([`WAITING`]) or a title thread
/// waits for one, or the player holds the window ([`IN_WINDOW`]), or all the
/// time ([`feeds_always`]) (its heartbeat changes,
/// as when the title advances: the watchdog ends the title after 30 seconds
/// without a change), and ends the wait episodes ([`end_episode`]).
///
/// While the queue is not empty, and not only while a title thread waits
/// in here: at its start the title maps its memory pool for some hundred
/// frames' worth of time without ending a frame, in no call of ours, and
/// that stretch grows with what the workers compile beside it (2.3 s with
/// every pipeline loaded from its blob in one run; with the blobs refused
/// and compiled anew, 88 s in another, and three more were ended by
/// the watchdog 30 s into it with no wait of ours under way).
fn feeder() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("xiaohu-watchdog-feed".into()).spawn(|| {
            xiaohu_core::threads::hint_background();
            let (mut fed, mut fed_for_window) = (false, false);
            let (mut card, mut card_fed) = (CardFeedLimit::default(), false);
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let at = HEARTBEAT.load(Ordering::Relaxed);
                let made = WAITING.load(Ordering::Relaxed) != 0
                    || IN_WAIT.load(Ordering::Relaxed) != 0
                    || HOLD.load(Ordering::Relaxed)
                    || AT_PHASES.load(Ordering::Relaxed)
                    || feeds_always();
                let window = IN_WINDOW.load(Ordering::Relaxed) != 0;
                let waits = CARD_WAITS.load(Ordering::Relaxed) != 0;
                let for_card = card.due(waits, crate::frame::current(), Instant::now());
                if waits && card_fed && !for_card {
                    tracing::warn!(
                        limit_s = CARD_FEED_MOST.as_secs(),
                        "card wait: the title's watchdog is no longer fed for the card until the title begins a frame"
                    );
                }
                card_fed = for_card;
                if at != 0 && (made || window || for_card) {
                    // SAFETY: the heartbeat of this build of the title
                    // (`xiaohu_loader::watchdog_heartbeat`), an aligned
                    // 8-byte value in its mapped data; the title only
                    // stores times there and compares them.
                    unsafe { (*(at as *const AtomicU64)).fetch_add(1, Ordering::Relaxed) };
                    FEEDS.fetch_add(1, Ordering::Relaxed);
                    if window && !fed_for_window {
                        fed_for_window = true;
                        tracing::info!(
                            "title's watchdog: fed while the window is held or its menu is open (said once)"
                        );
                    }
                    if (made || for_card) && !fed {
                        fed = true;
                        if feeds_always() {
                            tracing::info!("title's watchdog: fed for the whole run (GPU-based validation is on)");
                        } else {
                            tracing::info!(
                                "title's watchdog: fed while pipelines are being made or a long wait for the card lasts"
                            );
                        }
                    }
                }
                end_episode();
                tell_episode();
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "title's watchdog: no thread to feed it");
        }
    });
}

/// Times the watchdog was fed ([`feeder`]).
static FEEDS: AtomicU64 = AtomicU64::new(0);

/// The waits past the frame's budget ([`wait_lasting`]) go only to work
/// the title asks for once (as first made they did not):
///
/// - Only in the frame a pipeline is first asked for. A program the title
///   runs every frame asks again in the next one and loses one frame's
///   output; one it runs once has no next frame. At world entry in one cold run
///   753 pipelines' lasting work and 562 others
///   were dropped in one frame; "made after drops" showed most of them
///   running every frame (CS_ComputeImposterTransform: 16,294 dispatches
///   dropped over 54 frames), and 15 of the 17 waits were lost, at
///   4 s a frame, until the 60 s the run had were gone.
/// - The pipeline waited for goes to the front of the queue: it waited
///   behind the 1,145 asked for before it, which a 4 s wait cannot outlast.
/// - In place of 60 s per run: waits bank a quarter of the time that
///   passes, up to this, so later once-work (a character baked as it
///   streams in) still finds some, and frames are held for no more than a
///   quarter of any long stretch.
const LASTING_BANK: Duration = Duration::from_secs(8);

/// Puts `p`, asked for and not taken by a worker yet, at the front of the queue.
fn bump(p: &Arc<Pending>) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if queue.promote(p) {
        if URGENT_WORKERS.load(Ordering::Relaxed) > 0 {
            URGENT_AVAILABLE.notify_one();
            wake_helpers();
        } else {
            AVAILABLE.notify_one();
        }
    }
}

/// Puts `p`, waited on by a blocked title thread under `XIAOHU_COLD_SMOOTH=1`,
/// at the very front of the blocking urgent lane so it never waits behind
/// compile-droppable cold Tier-2 pipelines.
fn bump_blocking(p: &Arc<Pending>) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.queue_state.load(Ordering::Relaxed) == REQUESTED {
        queue.requested_blocking.push_front(p.clone());
        COLD_BLOCKING_BUMPED.fetch_add(1, Ordering::Relaxed);
        if URGENT_WORKERS.load(Ordering::Relaxed) > 0 {
            URGENT_AVAILABLE.notify_all();
            wake_helpers();
        } else {
            AVAILABLE.notify_one();
        }
    }
}

/// A draw or dispatch keeps what it would write when its pipeline is still
/// being made:
///
/// - A graphics pipeline no worker has taken yet is made by the title's
///   thread that waits for it, within the frame's wait ([`wait`]), not
///   behind the queued ones. In one run the workers were
///   at the compute programs a change had made new (1,757 queued), and the
///   decoration bake's first draw (`PS_BakeDecorations`) waited
///   its 500 ms for one of them to come free and was dropped: its pipeline
///   was made 0.8 s after its first bind, the driver's part in 11 ms.
///   Graphics pipelines took a driver at most 2.1 s in those runs
///   (90% under 0.45 s); compute pipelines up to 14 s (90% under 2.6 s),
///   and are left to the workers.
/// - A draw or dispatch whose loss lasts ([`Pending::lasting`]) waits on
///   past the frame's wait ([`wait_lasting`]).
///
/// Takes `p` from the queue for the calling thread to make, if it is queued
/// and no worker has taken it ([`Queue::pop`] passes it over then); whether
/// it did.
///
/// On an AMD card under Windows never one the driver may have to compile
/// ([`left_to_the_guard`]).
fn claim(p: &Pending) -> bool {
    if INTEL_SERIALIZED.load(Ordering::Acquire) && WORKERS.load(Ordering::Relaxed) > 0 {
        return false;
    }
    if left_to_the_guard(p) {
        return false;
    }
    // Asked before the queue is locked: the disk's index, and the PC's memory.
    let held_to = (intel_compiles() > 0 && !known_on_disk(p))
        .then(|| (intel_compiles(), room_for_a_compile(host_memory_status())));
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let state = p.queue_state.load(Ordering::Relaxed);
    if state != SIBLING_QUEUED && state != QUEUED && state != REQUESTED {
        return false;
    }
    if let Some((most, room)) = held_to {
        let compiles = Compiles {
            by_workers: BUSY.load(Ordering::Relaxed),
            by_frames: INTEL_FRAME_COMPILES.load(Ordering::Relaxed),
            most,
        };
        if !frame_thread_compiles(p.can_compile_drop(), compiles, room) {
            return false;
        }
        INTEL_FRAME_COMPILES.fetch_add(1, Ordering::Relaxed);
        COUNTED_AS_FRAME_COMPILE.set(true);
    }
    p.queue_state.store(MAKING, Ordering::Relaxed);
    true
}

/// How many pipelines Intel's compiler may be at together on this PC
/// ([`intel_ram_worker_cap`]): the workers keep to it by their number, the title's threads by
/// [`claim`]. 0 on every other maker's card, and where the count was set by hand.
static INTEL_COMPILES: AtomicU64 = AtomicU64::new(0);
/// Title threads that compile now under that rule. Changed under the queue's lock when one
/// begins.
static INTEL_FRAME_COMPILES: AtomicU64 = AtomicU64::new(0);
/// Title threads that wait for a worker under it, or under AMD's guard ([`IntelWaited`]).
static INTEL_WAITED: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// This thread is one of [`INTEL_FRAME_COMPILES`], until [`make_here`] is done.
    static COUNTED_AS_FRAME_COMPILE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn intel_compiles() -> u64 {
    INTEL_COMPILES.load(Ordering::Acquire)
}

/// Whether making `p` is a load from the disk, milliseconds without the compiler. On an Intel
/// card not once the driver refused a blob in this run: then any may end in a compile.
fn known_on_disk(p: &Pending) -> bool {
    super::blobs::warm_map_hit(&p.key) && !(intel_compiles() > 0 && super::blobs::any_refused())
}

/// Whether the PC can take one compile more than its workers were counted for: 3 GiB free,
/// where one takes up to 2 (`(total, free, free with the page file)`).
fn room_for_a_compile(memory: Option<(u64, u64, u64)>) -> bool {
    memory.is_some_and(|(_, free, commit)| free.min(commit) >= 3 << 30)
}

/// Pipelines in Intel's compiler now, and how many may be.
#[derive(Clone, Copy, Debug)]
struct Compiles {
    by_workers: u64,
    by_frames: u64,
    most: u64,
}

/// Whether a title thread that needs a pipeline compiles it itself on an Intel card.
///
/// - Never one whose draw may be left out (`droppable`): a worker makes it, and the frame goes
///   on without it.
/// - One that has to be waited for (compute, a pass over the whole picture) while there is a
///   place among the compiles, and one such beside them where the PC has `room`: the frame
///   stands either way, and behind the workers' own compiles it would stand longer.
/// - Else a worker makes it next. Each compile can take 2 GiB, and with every waiting thread at
///   one of its own a PC with 16 GB runs out of memory.
fn frame_thread_compiles(droppable: bool, now: Compiles, room: bool) -> bool {
    if droppable {
        return false;
    }
    now.by_workers + now.by_frames < now.most || (now.by_frames == 0 && room)
}

/// Whether `p` is made by a worker because AMD's compiler may come to it: a
/// crash inside it is caught on the workers alone ([`amd_guard`]) and ended the
/// game on a title thread, which cannot be parked there either: nothing would
/// ever wake it. A load from the disk stays with the thread that waits, which
/// then does nothing but load ([`make_here`]).
/// Only with `XIAOHU_AMD_GUARD_WAITS`; else, as before, the waiting thread compiles.
fn left_to_the_guard(p: &Pending) -> bool {
    guard_takes_waits()
        && first_start::needs_a_guarded_thread(true, WORKERS.load(Ordering::Relaxed), || {
            loads_without_compiler(known_to_load(p), super::blobs::any_refused())
        })
}

/// Whether AMD's guard is in place and title threads leave their compiles to it.
fn guard_takes_waits() -> bool {
    amd_guard::installed() && crate::amdgen::amd_guard_waits()
}

/// Whether `p` has a blob, as far as the index says: it does not look into it. Not once
/// a load found it damaged, gone or refused.
fn known_to_load(p: &Pending) -> bool {
    !p.load_missed.load(Ordering::Acquire)
        && (p.warmed.load(Ordering::Acquire) || super::blobs::warm_map_hit(&p.key))
}

/// Whether a thread that waits under AMD's guard has to make the pipeline itself after
/// all: it is asked for, taken by nobody, and the last worker is gone (one lost in the
/// driver whose replacement could not start).
fn nobody_would_make_it(guarded: bool, workers: u64, state: u8) -> bool {
    guarded && workers == 0 && state == REQUESTED
}

thread_local! {
    /// What this thread makes now it only loads: without a usable blob it is left as it
    /// was, not compiled ([`make_here`]).
    static LOADS_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `make` with [`LOADS_ONLY`] set to `only`.
fn loading_only<R>(only: bool, make: impl FnOnce() -> R) -> R {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            LOADS_ONLY.set(self.0);
        }
    }
    let _back = Back(LOADS_ONLY.replace(only));
    make()
}

/// Gives `p`, taken by this thread for a load that found no usable blob, back to the
/// queue as asked for, in front. Once for each pipeline: from then on it is no load
/// ([`known_to_load`]), so a worker makes it, or this thread in full if none is left
/// ([`nobody_would_make_it`]). False if it needs no other: made, or refused for good.
fn given_back(queue: &Mutex<Queue>, p: &Arc<Pending>) -> bool {
    if p.is_resolved() || !p.load_missed.load(Ordering::Acquire) {
        return false;
    }
    tracing::info!(
        key = %p.key,
        shaders = %p.named(),
        "pipeline: its blob is damaged, gone or refused; a worker makes it, where the AMD compiler guard is on"
    );
    queue.lock().unwrap_or_else(|e| e.into_inner()).put_back(p);
    true
}

/// Whether making a pipeline is a load alone: its blob is `known`, and the driver
/// has `refused` none in this run (one it refuses is compiled in the same call).
fn loads_without_compiler(known: bool, refused: bool) -> bool {
    known && !refused
}

/// How long a title thread waits for a worker's compile where the frame's budget
/// bounds the wait, but not a compile of its own ([`left_to_the_guard`]): that
/// thread was held until its pipeline was there. Short of the title's watchdog
/// ([`TITLE_WATCHDOG`]) with a wait past the budget behind it ([`wait_lasting`]).
const GUARDED_WAIT: Duration = Duration::from_secs(20);

/// The title ends itself after so long without a frame. Nothing feeds its watchdog
/// where waits have an end ([`waits_for_all`]).
#[cfg(test)]
const TITLE_WATCHDOG: Duration = Duration::from_secs(30);

/// Which of a frame's waits with an end one is: they can follow each other for the same
/// pipeline, in this order.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BoundBy {
    /// [`wait`].
    Budget,
    /// [`wait_lasting`].
    Bank,
}

/// A title thread waits for `p`, which a worker makes next: as long as this lives the
/// background workers take what is asked for too, not the urgent ones alone.
struct IntelWaited {
    /// The thread would have made `p` itself but for AMD's guard.
    in_its_place: bool,
}

impl IntelWaited {
    /// `None` where no rule is on: Intel's, or AMD's for one nobody makes yet.
    fn hand_over(p: &Arc<Pending>) -> Option<Self> {
        let in_its_place = intel_compiles() == 0;
        if in_its_place && !left_to_the_guard(p) {
            return None;
        }
        let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if in_its_place && p.queue_state.load(Ordering::Relaxed) != REQUESTED {
            return None;
        }
        // Under the queue's lock, where the workers read it.
        INTEL_WAITED.fetch_add(1, Ordering::Relaxed);
        let waited = IntelWaited { in_its_place };
        queue.promote(p);
        URGENT_AVAILABLE.notify_one();
        AVAILABLE.notify_one();
        Some(waited)
    }
}

/// The time a wait with an end takes: what is `left`, but [`GUARDED_WAIT`] where a worker
/// makes a graphics pipeline in the thread's place, once a frame: the wait behind that
/// one keeps to its own bound.
fn bounded_wait(by: BoundBy, left: Duration, handed: Option<&IntelWaited>, computes: bool) -> Duration {
    if by == BoundBy::Budget && !computes && handed.is_some_and(|h| h.in_its_place) {
        left.max(GUARDED_WAIT)
    } else {
        left
    }
}

impl Drop for IntelWaited {
    fn drop(&mut self) {
        INTEL_WAITED.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Whether a background worker leaves what a draw asks for to the urgent workers.
fn left_to_urgent_workers(urgent_workers: u64, hold_or_phases: bool, intel_waited: u64) -> bool {
    urgent_workers > 0 && !hold_or_phases && intel_waited == 0
}

#[cfg(test)]
#[test]
fn an_intel_pcs_frame_threads_keep_to_the_number_of_compiles() {
    let now = |by_workers, by_frames| Compiles { by_workers, by_frames, most: 3 };
    for room in [false, true] {
        for by_workers in 0..=3 {
            assert!(!frame_thread_compiles(true, now(by_workers, 0), room), "its draw is left out instead");
        }
        // One that must be waited for: a free place.
        assert!(frame_thread_compiles(false, now(2, 0), room));
        assert!(frame_thread_compiles(false, now(1, 1), room));
        assert!(!frame_thread_compiles(false, now(2, 1), room));
    }
    // All at work: one thread beside them, where there is memory for it.
    assert!(frame_thread_compiles(false, now(3, 0), true));
    assert!(!frame_thread_compiles(false, now(3, 0), false));
    assert!(!frame_thread_compiles(false, now(3, 1), true));
    const GIB: u64 = 1 << 30;
    assert!(room_for_a_compile(Some((16 * GIB, 3 * GIB, 8 * GIB))));
    assert!(!room_for_a_compile(Some((16 * GIB, 3 * GIB, 2 * GIB))));
    assert!(!room_for_a_compile(None));
}

#[cfg(test)]
#[test]
fn background_workers_help_only_while_an_intel_frame_waits() {
    // As it was on every other card: nothing ever counts there.
    assert!(left_to_urgent_workers(2, false, 0));
    assert!(!left_to_urgent_workers(0, false, 0));
    assert!(!left_to_urgent_workers(2, true, 0));
    assert!(!left_to_urgent_workers(1, false, 1));
}

#[cfg(test)]
#[test]
fn a_title_thread_compiles_nothing_where_amds_guard_is_on() {
    // What `left_to_the_guard` asks, card and switch apart.
    let left = |guarded, workers, known, refused| {
        first_start::needs_a_guarded_thread(guarded, workers, || loads_without_compiler(known, refused))
    };
    assert!(left(true, 8, false, false), "the compiler comes to it");
    assert!(left(true, 8, true, true), "the driver refused a blob: a load may end in a compile");
    assert!(!left(true, 8, true, false), "a load is quickest where it is waited for");
    assert!(!left(true, 0, false, false), "no worker would make it");
    for (known, refused) in [(false, false), (true, false), (true, true)] {
        assert!(!left(false, 8, known, refused), "NVIDIA, Intel, AMD without the guard");
    }

    // The wait for a worker is as long as the thread's own compile was, for what it made itself.
    let ms = Duration::from_millis;
    let amd = IntelWaited { in_its_place: true };
    let intel = IntelWaited { in_its_place: false };
    let first = |handed, computes| bounded_wait(BoundBy::Budget, WAIT_BUDGET, handed, computes);
    assert_eq!(first(Some(&amd), false), GUARDED_WAIT);
    assert_eq!(first(Some(&amd), true), WAIT_BUDGET, "compute never was made there");
    assert_eq!(first(Some(&intel), false), WAIT_BUDGET);
    assert_eq!(first(None, false), WAIT_BUDGET, "every other card");
    // Both waits of a frame for one that no worker comes to: the title's watchdog stays quiet.
    let second = bounded_wait(BoundBy::Bank, LASTING_FRAME, Some(&amd), false);
    assert!(first(Some(&amd), false) + second + ms(1000) < TITLE_WATCHDOG, "{second:?}");
    std::mem::forget((amd, intel)); // (Neither was counted.)
}

#[cfg(test)]
#[test]
fn a_waiting_thread_makes_it_itself_only_when_no_worker_is_left() {
    assert!(nobody_would_make_it(true, 0, REQUESTED));
    assert!(!nobody_would_make_it(true, 1, REQUESTED), "a worker comes to it");
    for state in [NOT_QUEUED, SIBLING_QUEUED, QUEUED, MAKING] {
        assert!(!nobody_would_make_it(true, 0, state));
    }
    assert!(!nobody_would_make_it(false, 0, REQUESTED), "every other card");
}

#[cfg(test)]
#[test]
fn nothing_is_handed_over_or_held_back_without_a_rule() {
    // No guard is installed in a test process, and no Intel count is set.
    let p = Arc::new(Pending::new_with_key(Vec::new(), None, "compute:no-rule".to_owned()));
    p.queue_state.store(REQUESTED, Ordering::Relaxed);
    assert!(!left_to_the_guard(&p));
    assert!(IntelWaited::hand_over(&p).is_none());
    assert!(claim(&p), "the waiting thread makes it, as before");
    assert_eq!(p.queue_state.load(Ordering::Relaxed), MAKING);
}

/// Read at worker startup so an inline compile never parses the environment.
static FRAME_PSO_BOOST: OnceLock<bool> = OnceLock::new();

fn with_frame_pso_priority<R>(enabled: bool, make: impl FnOnce() -> R) -> R {
    use windows::Win32::System::Threading::{
        GetCurrentThread, GetThreadPriority, SetThreadPriority,
        THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_NORMAL,
    };
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            // SAFETY: the guard stays on the thread it raised.
            unsafe {
                let thread = GetCurrentThread();
                if GetThreadPriority(thread) == THREAD_PRIORITY_ABOVE_NORMAL.0 {
                    let _ = SetThreadPriority(thread, THREAD_PRIORITY_NORMAL);
                }
            }
        }
    }
    if !enabled {
        return make();
    }
    // SAFETY: query and set only our own thread. Preserve non-normal
    // priorities and leave the job alone if either operation fails.
    let raised = unsafe {
        let thread = GetCurrentThread();
        GetThreadPriority(thread) == THREAD_PRIORITY_NORMAL.0
            && SetThreadPriority(thread, THREAD_PRIORITY_ABOVE_NORMAL).is_ok()
    };
    let _restore = raised.then(|| Restore);
    make()
}

/// Makes `p` on this thread ([`claim`]ed): counted as a worker counts it,
/// and the last one made says the queue ran out as a worker would (in one run
/// title threads made the last ones of world entry, and the "all
/// made" line after it never came).
///
/// Its creation counts towards the in-play split as a worker's does: the
/// wait that called it marked it waited for first ([`waiting_for`],
/// [`super::blobs::in_play`]).
///
/// Where AMD's guard is on, a thread is here only for a load ([`left_to_the_guard`]), and
/// nothing is compiled: the index that promised a blob did not look into it, and the first
/// one the driver refuses is not known before. False then: `p` is asked for again
/// ([`given_back`]), and the caller waits for a worker. True everywhere else.
fn make_here(p: &Arc<Pending>) -> bool {
    let only = guard_takes_waits() && WORKERS.load(Ordering::Relaxed) > 0;
    HERE_NOW.fetch_add(1, Ordering::Relaxed);
    let boost = (FRAME_PSO_BOOST.get() == Some(&true) || crate::perf_flags::pipeline_ahead())
        && !warming_up()
        && !AT_PHASES.load(Ordering::Relaxed);
    let began = Instant::now();
    with_frame_pso_priority(boost, || loading_only(only, || p.make(None)));
    let elapsed = began.elapsed();
    if COUNTED_AS_FRAME_COMPILE.replace(false) {
        INTEL_FRAME_COMPILES.fetch_sub(1, Ordering::Relaxed);
    }
    HERE_NOW.fetch_sub(1, Ordering::Relaxed);
    if only && given_back(&QUEUE, p) {
        return false;
    }
    MADE_HERE.fetch_add(1, Ordering::Relaxed);
    first_start::note_time(p, u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX));
    MAKE_TIMES.add_elapsed(finished(p), elapsed);
    true
}

/// Pipelines made by the title's threads that waited for them ([`claim`]).
static MADE_HERE: Aligned<AtomicU64> = Aligned(AtomicU64::new(0));
/// Title threads making a pipeline now ([`make_here`]), workers making one
/// now, and workers started ([`workers`]).
static HERE_NOW: Aligned<AtomicU64> = Aligned(AtomicU64::new(0));
static BUSY: Aligned<AtomicU64> = Aligned(AtomicU64::new(0));
static URGENT_BUSY: Aligned<AtomicU64> = Aligned(AtomicU64::new(0));
static WORKERS: Aligned<AtomicU64> = Aligned(AtomicU64::new(0));

/// Pipelines being made now, by workers and by title threads.
pub(crate) fn making_now() -> u64 {
    BUSY.load(Ordering::Relaxed) + HERE_NOW.load(Ordering::Relaxed)
}

/// Whether any pipeline warmup, queue, or compilation is currently active.
pub(crate) fn busy() -> bool {
    HOLD.load(Ordering::Acquire)
        || AT_PHASES.load(Ordering::Acquire)
        || BUSY.load(Ordering::Relaxed) > 0
        || URGENT_BUSY.load(Ordering::Relaxed) > 0
        || HERE_NOW.load(Ordering::Relaxed) > 0
        || WAITING.load(Ordering::Relaxed) > 0
}

/// Whether the title has entered the world: render-phase build completed
/// (`PHASES_DONE`), or, if that detour was not placed, warmup ended and enough
/// frames have been presented.
pub(crate) fn world_entered(presented_frames: u64) -> bool {
    if PHASES_DONE.load(Ordering::Acquire) {
        return true;
    }
    !PHASES_HOOKED.load(Ordering::Acquire)
        && !HOLD.load(Ordering::Acquire)
        && presented_frames >= 300
}

/// What all of a frame's waits past its budget may take ([`wait_lasting`]).
const LASTING_FRAME: Duration = Duration::from_secs(4);

/// Waits on for `p` after the frame's budget ([`wait`]) when what its draw
/// or dispatch writes would be lost for good: up to [`LASTING_FRAME`] for
/// all of a frame's such waits together, and what is banked
/// ([`LASTING_BANK`]), so no frame is held anywhere near the title's watchdog (about 30 s
/// without its main thread advancing, `xiaohu-loader` `hooks`). A compute
/// pipeline is waited for, not made here: one can take a driver many
/// seconds, and a wait can end.
fn wait_lasting(p: &Arc<Pending>, frame: u64) {
    let _zone = xiaohu_tracy::zone!("pipeline: wait past the frame's budget");
    let _hitch_wait = super::hitch_detail::enter_draw_wait();
    /// The frame `frame_spent` is of; what was taken of it; what is
    /// banked ([`LASTING_BANK`]) and when that was last counted.
    struct Spent {
        frame: u64,
        frame_spent: Duration,
        bank: Option<(Duration, Instant)>,
    }
    static SPENT: Mutex<Spent> = Mutex::new(Spent {
        frame: u64::MAX,
        frame_spent: Duration::ZERO,
        bank: None,
    });
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame != frame {
            (spent.frame, spent.frame_spent) = (frame, Duration::ZERO);
        }
        let now = Instant::now();
        let (banked, at) = spent.bank.unwrap_or((LASTING_BANK, now));
        let room = (banked + now.duration_since(at) / 4).min(LASTING_BANK);
        spent.bank = Some((room, now));
        let left = LASTING_FRAME.saturating_sub(spent.frame_spent).min(room);
        spent.frame_spent += left;
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = banked.saturating_sub(left);
        }
        left
    };
    if left.is_zero() {
        return;
    }
    waiting_for(p);
    let started = Instant::now();
    let look = WaitLook::begin();
    let here = !p.computes() && claim(p) && make_here(p);
    if !here {
        let handed = IntelWaited::hand_over(p);
        bump(p);
        until_made(p, bounded_wait(BoundBy::Bank, left, handed.as_ref(), p.computes()));
    }
    let whole = started.elapsed();
    look.say(p, frame, whole, here, "past the frame's budget");
    BLOCKED_US.fetch_add(whole.as_micros() as u64, Ordering::Relaxed);
    let waited = whole.min(left);
    {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame == frame {
            spent.frame_spent = spent.frame_spent.saturating_sub(left - waited);
        }
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = (*banked + (left - waited)).min(LASTING_BANK);
        }
    }
    let kept = p.is_resolved();
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::debug!(
            frame,
            ms = waited.as_millis() as u64,
            kept,
            "pipeline: a draw or dispatch whose loss would last waited for it past the frame's budget (the first)"
        );
    });
    KEPT[usize::from(!kept)].fetch_add(1, Ordering::Relaxed);
    KEPT_MS.fetch_add(waited.as_millis() as u64, Ordering::Relaxed);
}

/// Waits past the frames' budgets ([`wait_lasting`]) that ended with the
/// pipeline made, and those that did not; and their milliseconds.
static KEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static KEPT_MS: AtomicU64 = AtomicU64::new(0);

/// Waits until `p` is made or `left` has passed.
fn until_made(p: &Pending, left: Duration) {
    let started = Instant::now();
    let _waiter = DoneWaiterGuard::enter(p);
    let (lock, done) = &p.done;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while !p.is_resolved() && !p.dropped_while_compiled() {
        boost_for_wait(p);
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// Waits up to `left` until `p` is made without aborting early on
/// [`compile_begins`], used by [`wait_compile_drop_safe`] for bounded
/// first-frame grace waits.
fn until_made_bounded(p: &Pending, left: Duration) {
    let started = Instant::now();
    let _waiter = DoneWaiterGuard::enter(p);
    let (lock, done) = &p.done;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while !p.is_resolved() {
        boost_for_wait(p);
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// The key of the quad mask variant of the pipeline with `key`.
fn quad_key(key: &str) -> String {
    blake3::hash(format!("{key} quad mask").as_bytes()).to_hex()[..32].to_owned()
}

/// Title pipelines by key: the title's creation of one the list named
/// gets the one queued or made already, and so does a second creation of
/// the same.
static SHARED: Mutex<Option<HashMap<String, Arc<Pending>>>> = Mutex::new(None);

/// The one pipeline with `p`'s key.
pub(crate) fn shared(p: Pending) -> Arc<Pending> {
    let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    shared.get_or_insert_with(HashMap::new).entry(p.key.clone()).or_insert_with(|| Arc::new(p)).clone()
}

/// Ensures the saved-manifest listing runs at most once per process, whether
/// kicked early under `XIAOHU_PIPELINE_AHEAD` or on the title's first creation.
static LISTED: std::sync::Once = std::sync::Once::new();
/// True when [`start_listed_early`] kicked [`listed`] before the title started.
static LISTED_EARLY: AtomicBool = AtomicBool::new(false);
/// True once the title has invoked [`created`] at least once.
static TITLE_CREATED_FIRST: AtomicBool = AtomicBool::new(false);

/// Starts saved-manifest (or archive-backed, under `XIAOHU_ARCHIVE_PRECOMPILE`)
/// pipeline warmup before the title launches when `XIAOHU_PIPELINE_AHEAD` or
/// `XIAOHU_ARCHIVE_PRECOMPILE` is enabled. Gives warmup a head start across
/// DLSS init and title boot without changing `HOLD` / `input_given_at` release
/// semantics.
pub(crate) fn start_listed_early() {
    let archive_on = crate::perf_flags::archive_precompile();
    // `XIAOHU_FIRST_START`: with no catalog there is nothing to wait for the
    // title's first creation for; with one, the listing starts as ever.
    let fresh = first_start::on() && !super::created::has_saved_catalog();
    if (!crate::perf_flags::pipeline_ahead() && !archive_on && !fresh)
        || preload_env_enabled()
        || (!archive_on && !fresh && !super::created::has_saved_catalog())
    {
        return;
    }
    crate::descriptor::host::probe_view_limit();
    LISTED_EARLY.store(true, Ordering::Release);
    LISTED.call_once(|| {
        if crate::perf_flags::pipeline_ahead() {
            tracing::info!(
                "pipelines (XIAOHU_PIPELINE_AHEAD): started saved-manifest warmup before title launch"
            );
        }
        listed();
    });
}

/// Non-blocking urgent prefetch of `p` on first bind (`SetPipelineState`) under
/// `XIAOHU_PIPELINE_AHEAD`, starting shader translation and PSO creation on a
/// NORMAL-priority urgent worker ahead of the first draw. Never waits or drops.
pub(crate) fn prefetch(p: &Arc<Pending>) {
    if !crate::perf_flags::pipeline_ahead() || p.is_resolved() {
        return;
    }
    if !p.computes() && !p.world.load(Ordering::Relaxed) && in_play_ahead_admits(p) {
        p.ahead.store(true, Ordering::Relaxed);
    }
    if super::skipped_shader(&p.shaders).is_none() && !p.shaders.is_empty() {
        start(p, REQUESTED);
        notify_urgent();
    }
}

/// Non-blocking urgent prefetch of `base`'s quad mask variant when a non-whole
/// quad sample mask is set on a command list under `XIAOHU_PIPELINE_AHEAD`.
pub(crate) fn prefetch_quad(base: &Arc<Pending>, slot: &OnceLock<Arc<Pending>>) {
    if !crate::perf_flags::pipeline_ahead() {
        return;
    }
    let q = slot.get_or_init(|| shared(Pending::quad_of(base)));
    if !q.is_resolved() && super::skipped_shader(&q.shaders).is_none() && !q.shaders.is_empty() {
        start(q, REQUESTED);
        notify_urgent();
    }
}

/// Hands `p` to the workers unless it is queued or made, or one of its
/// shaders is skipped (`XIAOHU_SKIP_PIPELINES`).
fn queue(p: &Arc<Pending>, world_load: bool) {
    if p.shaders.is_empty() || super::skipped_shader(&p.shaders).is_some() {
        return;
    }
    if world_load {
        mark_for_world_load(p);
    }
    // One made and released already has its blob: its first draw makes it,
    // unless the title created it during its world's load or marked it for
    // ahead building: a blob on disk is not a live pipeline, so that one is
    // made and kept now.
    if queue_skips_warmed(
        p.warmed.load(Ordering::Relaxed),
        p.world.load(Ordering::Relaxed) || p.ahead.load(Ordering::Relaxed),
    ) {
        return;
    }
    start(p, QUEUED);
}

/// Whether [`queue`] leaves a pipeline to its first draw: one warmed from
/// its blob and released, unless it is kept for the world's load.
fn queue_skips_warmed(warmed: bool, world: bool) -> bool {
    warmed && !world
}

/// At the title's creation of a pipeline: the one with its key, queued for
/// the workers (under two-tier mode, only Tier-1 pipelines are eagerly queued;
/// Tier-2 compiles lazily on first draw and auto-promotes via [`note_early`]).
/// The first creation starts the listed ones ([`listed`]).
pub(crate) fn created(p: Pending) -> Arc<Pending> {
    TITLE_CREATED_FIRST.store(true, Ordering::Release);
    LISTED.call_once(listed);
    CREATED[usize::from(p.computes())].fetch_add(1, Ordering::Relaxed);
    let p = shared(p);
    let ahead_on = crate::perf_flags::pipeline_ahead();
    // The world's load (after the menu's hold, before the render phases):
    // kept once made (`XIAOHU_KEEP_LOAD_PIPELINES=1`, legacy
    // `XIAOHU_KEEP_WORLD_LOAD=1`, or `XIAOHU_PIPELINE_AHEAD=1`; all default
    // off). Otherwise these are made and let go with nothing asking, and the
    // world's first frames make them again at their draws (139 in the first
    // second of one run, a 1.6 s frame).
    let world_load = world_load_now(p.computes());
    // Under `XIAOHU_PIPELINE_AHEAD=1`, newly created in-play non-compute
    // pipelines (typically tens during play) are queued immediately to
    // background workers and retained under a bounded cap (`IN_PLAY_AHEAD_MAX`)
    // and the 4 GiB commit guard so they are ready before first draw.
    let mut marked_ahead = false;
    if ahead_on
        && !p.computes()
        && !world_load
        && !p.is_resolved()
        && PHASES_DONE.load(Ordering::Acquire)
        && in_play_ahead_admits(&p)
    {
        p.ahead.store(true, Ordering::Relaxed);
        marked_ahead = true;
    }
    if marked_ahead || !two_tier() || p.is_tier1() {
        if !first_start::put_off(&p) {
            queue(&p, world_load);
        }
    } else if world_load {
        if !p.shaders.is_empty() && super::skipped_shader(&p.shaders).is_none() {
            mark_for_world_load(&p);
        }
        if p.world.load(Ordering::Relaxed) {
            queue(&p, false);
        } else if !p.is_resolved() && super::blobs::warm_map_hit(p.key()) {
            p.warmed.store(true, Ordering::Release);
        }
    } else if !p.is_resolved() && super::blobs::warm_map_hit(p.key()) {
        p.warmed.store(true, Ordering::Release);
    }
    // `XIAOHU_QUAD_PREWARM`: a creation before the render phases (the menu's
    // set, the world's load) has its quad mask variant queued with it, so
    // that the hold and the load make both, and keep it (`keeps_quad_variant`,
    // under the commit guard). Without it, on a start with no list of
    // variants (a new install) each variant's first draw finds none: drawn
    // whole with its base pipeline until the workers have made it
    // (`BudgetedWait::SkipQuadVariant`, the dithered fade-in flickering), or
    // made on the draw thread with `XIAOHU_QUAD_VARIANT_WAIT=1`. `shared` and
    // the queue hand back the one already queued or made, so a variant is
    // never queued twice.
    let prewarm_common_quad = crate::perf_flags::cold_smooth()
        && !PHASES_DONE.load(Ordering::Relaxed)
        && p.graphics.is_some()
        && common_lists().quads.contains(&p.key);
    let prewarm_first_use_quad = !PHASES_DONE.load(Ordering::Relaxed)
        && p.graphics.is_some()
        && super::first_use::active()
            .is_some_and(|m| m.quad_ranks.contains_key(&p.key));
    if prewarm_common_quad || prewarm_first_use_quad {
        let q = shared(Pending::quad_of(&p));
        if !q.is_resolved() && q.queue_state.load(Ordering::Acquire) == NOT_QUEUED {
            queue(&q, false);
            if q.queue_state.load(Ordering::Acquire) != NOT_QUEUED {
                if prewarm_common_quad {
                    COLD_COMMON_QUADS_QUEUED.fetch_add(1, Ordering::Relaxed);
                }
                if prewarm_first_use_quad {
                    super::first_use::STAT_QUADS_QUEUED.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
    if quad_prewarm()
        && !PHASES_DONE.load(Ordering::Relaxed)
        && let Some(g) = p.graphics.as_deref()
        && g.takes_quad_mask()
    {
        let q = shared(Pending::quad_of(&p));
        if !q.is_resolved() {
            queue(&q, false);
            QUAD_AT_CREATION.fetch_add(1, Ordering::Relaxed);
        }
    }
    if crate::perf_flags::warm_siblings() && p.graphics.is_some() && p.base.is_none() {
        register_sibling_candidate(&p);
        if PHASES_DONE.load(Ordering::Acquire) {
            warm_siblings_for(&p);
        }
    }
    p
}

/// Pipelines made and kept because the title created them during its
/// world's load ([`Pending::world`]).
static WORLD_LOAD_KEPT: AtomicU64 = AtomicU64::new(0);

/// The fewest creations the world's load marks to keep, and the most when
/// the Windows commit headroom is under every one of [`WORLD_LOAD_TIERS`] or
/// unknown: the world's first second made 139 at their draws in one run, so
/// this covers the entry burst while bounding what an 8-12 GB card or a
/// 16-32 GB PC holds extra.
const WORLD_LOAD_FLOOR: usize = 256;

/// Retention tier for [`WORLD_LOAD_TIERS`]: requires Windows commit headroom
/// and, above 1024 creations, installed and available physical RAM.
struct WorldLoadTier {
    min_commit_headroom: u64,
    min_total_phys: u64,
    min_avail_phys: u64,
    cap: usize,
}

/// The larger caps, the highest first: from this much Windows commit
/// headroom and physical RAM (bytes), at most this many creations. Tiers
/// above 1024 also require physical RAM so a large page file on a 16-32 GiB
/// machine cannot unlock workstation retention caps.
const WORLD_LOAD_TIERS: [WorldLoadTier; 4] = [
    WorldLoadTier {
        min_commit_headroom: 48 << 30,
        min_total_phys: 46 << 30,
        min_avail_phys: 16 << 30,
        cap: 4096,
    },
    WorldLoadTier {
        min_commit_headroom: 32 << 30,
        min_total_phys: 30 << 30,
        min_avail_phys: 12 << 30,
        cap: 2048,
    },
    WorldLoadTier {
        min_commit_headroom: 16 << 30,
        min_total_phys: 0,
        min_avail_phys: 0,
        cap: 1024,
    },
    WorldLoadTier {
        min_commit_headroom: 8 << 30,
        min_total_phys: 0,
        min_avail_phys: 0,
        cap: 512,
    },
];

/// The most creations the world's load marks to keep, for the Windows commit
/// headroom and physical RAM when the menu's hold ended: the cap of the
/// first of [`WORLD_LOAD_TIERS`] it reaches, else [`WORLD_LOAD_FLOOR`]. When
/// commit headroom is unread, returns the floor; when physical RAM is
/// unread, tiers above 1024 stay locked while `<= 1024` tiers still apply.
fn world_load_cap(
    headroom_bytes: Option<u64>,
    phys: Option<crate::host::PhysicalMemory>,
) -> usize {
    let Some(headroom) = headroom_bytes else {
        return WORLD_LOAD_FLOOR;
    };
    let (total_phys, avail_phys) =
        phys.map_or((0, 0), |m| (m.total_bytes, m.available_bytes));
    WORLD_LOAD_TIERS
        .iter()
        .find(|tier| {
            headroom >= tier.min_commit_headroom
                && total_phys >= tier.min_total_phys
                && avail_phys >= tier.min_avail_phys
        })
        .map_or(WORLD_LOAD_FLOOR, |tier| tier.cap)
}

/// [`world_load_cap`] sampled once when the world-load window opens
/// ([`note_hold_ended`]); the floor until then.
static WORLD_LOAD_CAP: AtomicUsize = AtomicUsize::new(WORLD_LOAD_FLOOR);

/// Outstanding world-load reservations, including pipelines already retained.
static WORLD_LOAD_MARKED: AtomicU64 = AtomicU64::new(0);

/// Reserves one retention place per unfinished creation, under the same lock
/// as a worker deciding to release it.
fn mark_for_world_load(p: &Pending) {
    // While memory is short none is marked, so the count stands still: on a
    // stride every creation would read the system commit. The progress thread
    // reads it every 30 s and ends the pause.
    if p.is_resolved() || DRAWN_COMMIT_LOW.load(Ordering::Relaxed) {
        return;
    }
    // Only contenders for a sampling stride serialize here. Hold SAMPLE through
    // admission so a waiter sees the new count before deciding to poll again.
    // Lock order: SAMPLE then GUARD_REFRESH, release GUARD_REFRESH before QUEUE.
    static SAMPLE: Mutex<()> = Mutex::new(());
    let needs_sample = || {
        !p.world.load(Ordering::Relaxed)
            && world_load_reads_commit(
                WORLD_LOAD_MARKED.load(Ordering::Relaxed),
                WORLD_LOAD_CAP.load(Ordering::Relaxed),
            )
    };
    loop {
        let sample_guard = needs_sample().then(|| SAMPLE.lock().unwrap_or_else(|e| e.into_inner()));
        let sampled = sample_guard.is_some() && !p.is_resolved() && needs_sample();
        if sampled {
            refresh_drawn_commit_guard();
        }
        let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if p.is_resolved() || p.world.load(Ordering::Relaxed) {
            return;
        }
        let cap = WORLD_LOAD_CAP.load(Ordering::Relaxed);
        let marked = WORLD_LOAD_MARKED.load(Ordering::Relaxed);
        if !sampled && world_load_reads_commit(marked, cap) {
            // A reservation or refund reached a stride while we waited. Drop
            // QUEUE before taking either sampling lock or calling the OS.
            continue;
        }
        if world_load_may_mark(marked, cap, DRAWN_COMMIT_LOW.load(Ordering::Relaxed)) {
            WORLD_LOAD_MARKED.fetch_add(1, Ordering::Relaxed);
            p.world.store(true, Ordering::Relaxed);
        }
        return;
    }
}

/// Sample at every stride below the cap. At the cap the count stands still
/// and every creation would otherwise read the system commit.
fn world_load_reads_commit(marked: u64, cap: usize) -> bool {
    under_world_load_cap(marked, cap) && marked.is_multiple_of(DRAWN_COMMIT_CHECK_STRIDE)
}

/// [`mark_for_world_load`] for `marked` creations so far, the cap and the
/// commit guard.
fn world_load_may_mark(marked: u64, cap: usize, commit_low: bool) -> bool {
    kept_under_commit_guard(under_world_load_cap(marked, cap), commit_low)
}

/// Whether `marked` creations so far leave room for one more under `cap`.
fn under_world_load_cap(marked: u64, cap: usize) -> bool {
    usize::try_from(marked).is_ok_and(|marked| marked < cap)
}

/// Bounded extra resident PSO budget for in-play ahead-built pipelines under
/// `XIAOHU_PIPELINE_AHEAD` (<= 512 PSOs, guarded by the 4 GiB commit floor).
const IN_PLAY_AHEAD_MAX: u64 = 512;
static IN_PLAY_AHEAD_MARKED: AtomicU64 = AtomicU64::new(0);
static IN_PLAY_AHEAD_KEPT: AtomicU64 = AtomicU64::new(0);

fn in_play_ahead_may_mark(marked: u64, commit_low: bool) -> bool {
    kept_under_commit_guard(marked < IN_PLAY_AHEAD_MAX, commit_low)
}

fn in_play_ahead_admits(p: &Pending) -> bool {
    if p.ahead.load(Ordering::Relaxed) {
        return true;
    }
    // Only the guard's last answer: this is a title thread, at a draw or
    // creation. The workers ask Windows anew ([`retain_built_graphics`]), as
    // does the progress thread.
    let marked = IN_PLAY_AHEAD_MARKED.load(Ordering::Relaxed);
    if !in_play_ahead_may_mark(marked, DRAWN_COMMIT_LOW.load(Ordering::Relaxed)) {
        return false;
    }
    IN_PLAY_AHEAD_MARKED.fetch_add(1, Ordering::Relaxed) < IN_PLAY_AHEAD_MAX
}

/// `Pending::sibling` states under `XIAOHU_WARM_SIBLINGS`.
const SIBLING_NONE: u8 = 0;
const SIBLING_MARKED: u8 = 1;
const SIBLING_MADE: u8 = 2;
const SIBLING_HIT: u8 = 3;

/// Session-wide and per-family bounds for `XIAOHU_WARM_SIBLINGS`.
/// At ~20–50 KiB resident driver PSO overhead each, 1,536 siblings cap extra
/// host RAM at ~30–75 MiB on >= 20 GiB hosts (512 / ~10–25 MiB on < 20 GiB).
const SIBLING_TOTAL_MAX: u64 = 1_536;
const SIBLING_TOTAL_MAX_LOW_RAM: u64 = 512;
const SIBLING_MANIFEST_MAX: u64 = 1_024;
const SIBLING_MANIFEST_MAX_LOW_RAM: u64 = 256;
const SIBLING_PER_FAMILY_MAX: usize = 8;
const SIBLING_PER_FAMILY_MAX_LOW_RAM: usize = 4;
const SIBLING_INDEX_MAX_FAMILIES: usize = 16_384;
const SIBLING_INDEX_PER_FAMILY_MAX: usize = 24;

static SIBLING_MARKED_TOTAL: AtomicU64 = AtomicU64::new(0);
static SIBLING_MANIFEST_QUEUED: AtomicU64 = AtomicU64::new(0);
static SIBLING_IN_PLAY_QUEUED: AtomicU64 = AtomicU64::new(0);
static SIBLING_MADE_COUNT: AtomicU64 = AtomicU64::new(0);
static SIBLING_DRAWN_HITS: AtomicU64 = AtomicU64::new(0);
static SIBLING_SKIPPED_CAP: AtomicU64 = AtomicU64::new(0);
static SIBLING_SKIPPED_MEM: AtomicU64 = AtomicU64::new(0);
static SIBLING_YIELDED: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SiblingCaps {
    total: u64,
    manifest: u64,
    per_family: usize,
}

/// Pure cap policy for `XIAOHU_WARM_SIBLINGS`, scaling down on `< 20 GiB`
/// hosts and under an active `XIAOHU_PIPELINE_LRU_CAP`.
fn resolve_sibling_caps(low_ram: bool, lru_cap: usize) -> SiblingCaps {
    let (mut total, mut manifest, per_family) = if low_ram {
        (
            SIBLING_TOTAL_MAX_LOW_RAM,
            SIBLING_MANIFEST_MAX_LOW_RAM,
            SIBLING_PER_FAMILY_MAX_LOW_RAM,
        )
    } else {
        (
            SIBLING_TOTAL_MAX,
            SIBLING_MANIFEST_MAX,
            SIBLING_PER_FAMILY_MAX,
        )
    };
    if lru_cap > 0 {
        total = total.min((lru_cap / 4).max(1) as u64);
        manifest = manifest.min(total);
    }
    SiblingCaps {
        total,
        manifest,
        per_family,
    }
}

fn active_sibling_caps() -> SiblingCaps {
    resolve_sibling_caps(is_low_ram_host(), pipeline_lru_cap())
}

/// Exact shader-stage + geometry/MSAA family identity for `XIAOHU_WARM_SIBLINGS`.
/// Two graphics pipelines with the same key share identical shaders, topology,
/// sample count/quality, and strip cut, differing only in render-pass state
/// (blend, depth-stencil, depth format, render-target formats, rasterizer).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SiblingFamilyKey {
    stages: Vec<(&'static str, u64)>,
    invariant: (i32, u32, u32, i32),
}

impl SiblingFamilyKey {
    fn from_stages_and_graphics(
        mut stages: Vec<(&'static str, u64)>,
        graphics: &GraphicsState,
    ) -> Option<Self> {
        if stages.is_empty() {
            return None;
        }
        stages.sort_unstable();
        Some(Self {
            stages,
            invariant: graphics.sibling_invariant(),
        })
    }

    fn from_pending(p: &Pending) -> Option<Self> {
        if p.computes() || p.base.is_some() {
            return None;
        }
        let g = p.graphics.as_deref()?;
        let stages = p.shaders.iter().map(|s| (s.stage, s.hash_u64)).collect();
        Self::from_stages_and_graphics(stages, g)
    }

    fn from_listed(item: &super::created::Listed<'_>, graphics: Option<&GraphicsState>) -> Option<Self> {
        let g = graphics?;
        let raw = item.shaders();
        if raw.is_empty() || matches!(raw, [(stage, _)] if *stage == "compute") {
            return None;
        }
        Self::from_stages_and_graphics(raw.to_vec(), g)
    }
}

struct ManifestSiblingCandidate {
    body_start: usize,
    body_end: usize,
    key: String,
    family: SiblingFamilyKey,
}

/// Pure manifest sibling selector used during startup `listed()` under
/// `XIAOHU_WARM_SIBLINGS`: picks up to `caps.manifest` non-Tier-1 graphics
/// recipes (at most `caps.per_family` per family) whose exact shader-stage +
/// geometry/MSAA family matches a previously-drawn/early Tier-1 graphics
/// pipeline, skipped immediately if the Windows commit guard is active.
/// Returns `(selected, per_family_counts, skipped_cap, skipped_mem)`.
fn select_manifest_siblings(
    candidates: Vec<ManifestSiblingCandidate>,
    drawn_families: &HashSet<SiblingFamilyKey>,
    already_selected: &HashSet<String>,
    caps: SiblingCaps,
    commit_low: bool,
) -> (
    Vec<ManifestSiblingCandidate>,
    HashMap<SiblingFamilyKey, usize>,
    u64,
    u64,
) {
    let mut selected = Vec::new();
    let mut per_family: HashMap<SiblingFamilyKey, usize> = HashMap::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut skipped_cap = 0u64;
    let mut skipped_mem = 0u64;

    for cand in candidates {
        if !drawn_families.contains(&cand.family) {
            continue;
        }
        if already_selected.contains(&cand.key) || !seen_keys.insert(cand.key.clone()) {
            continue;
        }
        if commit_low {
            skipped_mem += 1;
            continue;
        }
        let fam_count = per_family.get(&cand.family).copied().unwrap_or(0);
        if fam_count >= caps.per_family || (selected.len() as u64) >= caps.manifest {
            skipped_cap += 1;
            continue;
        }
        *per_family.entry(cand.family.clone()).or_insert(0) += 1;
        selected.push(cand);
    }
    (selected, per_family, skipped_cap, skipped_mem)
}

#[derive(Default)]
struct SiblingFamilyBucket {
    /// Registered `Weak<Pending>` members of this family (capped at
    /// `SIBLING_INDEX_PER_FAMILY_MAX` to bound index RAM).
    members: Vec<std::sync::Weak<Pending>>,
    /// How many siblings in this family have already been marked/warmed.
    warmed: usize,
    /// True once at least one pipeline of this family has been drawn/created
    /// in play (or drawn in an earlier session).
    active: bool,
}

#[derive(Default)]
struct SiblingIndex {
    families: HashMap<SiblingFamilyKey, SiblingFamilyBucket>,
}

impl SiblingIndex {
    fn register(&mut self, family: SiblingFamilyKey, p: &Arc<Pending>) -> bool {
        if !self.families.contains_key(&family) && self.families.len() >= SIBLING_INDEX_MAX_FAMILIES {
            return false;
        }
        let bucket = self.families.entry(family).or_default();
        if bucket
            .members
            .iter()
            .any(|w| w.upgrade().is_some_and(|existing| existing.key == p.key))
        {
            return bucket.active;
        }
        if bucket.members.len() < SIBLING_INDEX_PER_FAMILY_MAX {
            bucket.members.push(Arc::downgrade(p));
        }
        bucket.active
    }

    fn seed_manifest_families(&mut self, counts: HashMap<SiblingFamilyKey, usize>) {
        for (family, warmed) in counts {
            if !self.families.contains_key(&family)
                && self.families.len() >= SIBLING_INDEX_MAX_FAMILIES
            {
                break;
            }
            let bucket = self.families.entry(family).or_default();
            bucket.warmed = bucket.warmed.saturating_add(warmed);
            bucket.active = true;
        }
    }

    /// Marks `family` active and collects unresolved, unqueued sibling
    /// candidates from it (including `trigger` itself if `include_trigger` is
    /// true and it has not been queued yet), respecting `per_family_cap`.
    fn collect_candidates(
        &mut self,
        family: &SiblingFamilyKey,
        trigger: &Arc<Pending>,
        include_trigger: bool,
        per_family_cap: usize,
    ) -> (Vec<Arc<Pending>>, u64) {
        let Some(bucket) = self.families.get_mut(family) else {
            return (Vec::new(), 0);
        };
        bucket.active = true;
        let mut live = Vec::new();
        let mut skipped_cap = 0u64;
        bucket.members.retain(|w| w.strong_count() > 0);
        let mut remaining = per_family_cap.saturating_sub(bucket.warmed);

        let consider = |cand: &Arc<Pending>,
                        remaining: &mut usize,
                        skipped_cap: &mut u64,
                        out: &mut Vec<Arc<Pending>>| {
            if cand.is_resolved()
                || cand.queue_state.load(Ordering::Acquire) != NOT_QUEUED
                || cand.sibling.load(Ordering::Relaxed) != SIBLING_NONE
                || super::skipped_shader(&cand.shaders).is_some()
                || cand.shaders.is_empty()
            {
                return;
            }
            if *remaining == 0 {
                *skipped_cap += 1;
                return;
            }
            *remaining -= 1;
            out.push(cand.clone());
        };

        if include_trigger {
            consider(trigger, &mut remaining, &mut skipped_cap, &mut live);
        }
        for w in &bucket.members {
            let Some(cand) = w.upgrade() else {
                continue;
            };
            if cand.key == trigger.key {
                continue;
            }
            consider(&cand, &mut remaining, &mut skipped_cap, &mut live);
        }
        (live, skipped_cap)
    }

    fn note_warmed(&mut self, family: &SiblingFamilyKey, n: usize) {
        if n > 0
            && let Some(bucket) = self.families.get_mut(family)
        {
            bucket.warmed = bucket.warmed.saturating_add(n);
        }
    }
}

static SIBLING_INDEX: OnceLock<Mutex<SiblingIndex>> = OnceLock::new();

fn sibling_index() -> &'static Mutex<SiblingIndex> {
    SIBLING_INDEX.get_or_init(|| Mutex::new(SiblingIndex::default()))
}

fn register_sibling_candidate(p: &Arc<Pending>) {
    let Some(family) = SiblingFamilyKey::from_pending(p) else {
        return;
    };
    let mut idx = sibling_index().lock().unwrap_or_else(|e| e.into_inner());
    let _ = idx.register(family, p);
}

/// Pure admission decision for marking one more sibling pipeline under the
/// session cap and 4 GiB Windows commit-headroom guard.
fn sibling_may_mark(marked_total: u64, total_cap: u64, commit_low: bool) -> Result<(), bool> {
    if commit_low {
        return Err(true);
    }
    if marked_total >= total_cap {
        return Err(false);
    }
    Ok(())
}

/// Queues unresolved sibling graphics pipelines of `trigger`'s shader family
/// at strictly lowest `SIBLING_QUEUED` priority, bounded by per-family cap,
/// session cap, and the 4 GiB Windows commit-headroom guard.
fn warm_siblings_for(trigger: &Arc<Pending>) {
    let Some(family) = SiblingFamilyKey::from_pending(trigger) else {
        return;
    };
    let caps = active_sibling_caps();
    let marked_now = SIBLING_MARKED_TOTAL.load(Ordering::Relaxed);
    // Only the guard's last answer, as in [`in_play_ahead_admits`].
    let commit_low = DRAWN_COMMIT_LOW.load(Ordering::Relaxed);
    if let Err(by_mem) = sibling_may_mark(marked_now, caps.total, commit_low) {
        if by_mem {
            SIBLING_SKIPPED_MEM.fetch_add(1, Ordering::Relaxed);
        } else {
            SIBLING_SKIPPED_CAP.fetch_add(1, Ordering::Relaxed);
        }
        return;
    }

    let (candidates, fam_skipped_cap) = {
        let mut idx = sibling_index().lock().unwrap_or_else(|e| e.into_inner());
        let was_active = idx.register(family.clone(), trigger);
        // If this family was already active in play (or drawn in an earlier
        // session), allow the newly created `trigger` itself to warm in the
        // background if it wasn't already queued as Tier-1 / ahead.
        idx.collect_candidates(&family, trigger, was_active, caps.per_family)
    };
    if fam_skipped_cap > 0 {
        SIBLING_SKIPPED_CAP.fetch_add(fam_skipped_cap, Ordering::Relaxed);
    }
    if candidates.is_empty() {
        return;
    }

    let mut queued_here = 0usize;
    for cand in candidates {
        if DRAWN_COMMIT_LOW.load(Ordering::Relaxed) {
            SIBLING_SKIPPED_MEM.fetch_add(1, Ordering::Relaxed);
            break;
        }
        let slot = SIBLING_MARKED_TOTAL.fetch_update(
            Ordering::Relaxed,
            Ordering::Relaxed,
            |n| (n < caps.total).then_some(n + 1),
        );
        if slot.is_err() {
            SIBLING_SKIPPED_CAP.fetch_add(1, Ordering::Relaxed);
            break;
        }
        if cand
            .sibling
            .compare_exchange(
                SIBLING_NONE,
                SIBLING_MARKED,
                Ordering::Release,
                Ordering::Relaxed,
            )
            .is_err()
        {
            SIBLING_MARKED_TOTAL.fetch_sub(1, Ordering::Relaxed);
            continue;
        }
        start(&cand, SIBLING_QUEUED);
        SIBLING_IN_PLAY_QUEUED.fetch_add(1, Ordering::Relaxed);
        queued_here += 1;
    }
    if queued_here > 0 {
        let mut idx = sibling_index().lock().unwrap_or_else(|e| e.into_inner());
        idx.note_warmed(&family, queued_here);
    }
}

/// Logs one summary line for `XIAOHU_WARM_SIBLINGS` bounds, warm-up counts,
/// drawn hits, cap/memory skips, and yields to urgent draw-waiting pipelines.
/// Silent when disabled and no counters are non-zero.
pub(crate) fn warm_siblings_summary_line(at_exit: bool) {
    let on = crate::perf_flags::warm_siblings();
    let manifest_queued = SIBLING_MANIFEST_QUEUED.load(Ordering::Relaxed);
    let in_play_queued = SIBLING_IN_PLAY_QUEUED.load(Ordering::Relaxed);
    let made = SIBLING_MADE_COUNT.load(Ordering::Relaxed);
    let drawn_hits = SIBLING_DRAWN_HITS.load(Ordering::Relaxed);
    let skipped_cap = SIBLING_SKIPPED_CAP.load(Ordering::Relaxed);
    let skipped_mem = SIBLING_SKIPPED_MEM.load(Ordering::Relaxed);
    let yielded = SIBLING_YIELDED.load(Ordering::Relaxed);
    if !on
        && manifest_queued == 0
        && in_play_queued == 0
        && made == 0
        && drawn_hits == 0
        && skipped_cap == 0
        && skipped_mem == 0
        && yielded == 0
    {
        return;
    }
    let caps = active_sibling_caps();
    let tag = if at_exit { "exit" } else { "periodic" };
    tracing::info!(
        when = tag,
        enabled = on,
        cap = caps.total,
        manifest_cap = caps.manifest,
        per_family_cap = caps.per_family,
        manifest_queued,
        in_play_queued,
        made,
        drawn_hits,
        skipped_cap,
        skipped_mem,
        yielded_to_urgent = yielded,
        "sibling warm-up summary (XIAOHU_WARM_SIBLINGS)"
    );
}

/// Whether `XIAOHU_KEEP_LOAD_PIPELINES` (alias `VICTORY_KEEP_LOAD_PIPELINES`,
/// legacy `XIAOHU_KEEP_WORLD_LOAD` / `VICTORY_KEEP_WORLD_LOAD`) keeps the
/// pipelines made for the world's load: opt-in, default off.
fn parse_keep_world_load(value: Option<&str>) -> bool {
    parse_opt_bool(value, false)
}

fn keep_world_load_env(lookup: impl Fn(&str) -> Option<String>) -> bool {
    for name in [
        "XIAOHU_KEEP_LOAD_PIPELINES",
        "VICTORY_KEEP_LOAD_PIPELINES",
        "XIAOHU_KEEP_WORLD_LOAD",
        "VICTORY_KEEP_WORLD_LOAD",
    ] {
        if let Some(v) = lookup(name) {
            if !v.trim().is_empty() {
                return parse_keep_world_load(Some(&v));
            }
        }
    }
    false
}

fn keep_world_load() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| keep_world_load_env(|name| std::env::var(name).ok()))
}

/// The detour of the title's render-phase build is placed
/// ([`render_phases_hooked`]): only then does [`wait_until_all_made`] run,
/// so only then can [`PHASES_DONE`] close the world-load window.
static PHASES_HOOKED: AtomicBool = AtomicBool::new(false);

/// When (host ms) the world-load window first opened ([`note_hold_ended`]);
/// 0 while it has not.
static HOLD_ENDED_MS: AtomicU64 = AtomicU64::new(0);

/// The longest the post-hold world-load window stays open while the title
/// sits at its menu before `frame_render_phases_create` runs. Entering
/// `frame_render_phases_create` (`IN_PHASES_CREATE`) always opens retention
/// until `wait_until_all_made` finishes, using the cap sampled once by
/// [`note_hold_ended`] while the commit guard keeps re-sampling every
/// [`DRAWN_COMMIT_CHECK_STRIDE`] marks.
const WORLD_LOAD_WINDOW_MS: u64 = 600_000;

/// Opens the world-load retention window once: samples [`world_load_cap`] for
/// the commit headroom and physical RAM now and publishes [`HOLD_ENDED_MS`].
/// Called both at entry to `frame_render_phases_create` ([`render_phases_begin`])
/// and when [`end_hold`] runs; `Once` serializes concurrent callers so
/// [`WORLD_LOAD_CAP`] is written strictly once before either `Release` store.
/// Neither unless `XIAOHU_KEEP_LOAD_PIPELINES` (or `XIAOHU_KEEP_WORLD_LOAD` /
/// `XIAOHU_PIPELINE_AHEAD`) is on.
fn note_hold_ended() {
    if !(keep_world_load() || crate::perf_flags::pipeline_ahead()) {
        return;
    }
    static OPEN: std::sync::Once = std::sync::Once::new();
    OPEN.call_once(|| {
        let cap = world_load_cap(
            SystemCommit::sample().map(|c| c.growable_headroom()),
            crate::host::physical_memory(),
        );
        WORLD_LOAD_CAP.store(cap, Ordering::Relaxed);
        // Release: pairs with the Acquire load in `created()` so readers see
        // `WORLD_LOAD_CAP` before `in_world_load` returns true.
        HOLD_ENDED_MS.store(crate::host::now_ms().max(1), Ordering::Release);
    });
}

/// Called when the detour of the title's render-phase build is placed.
pub(crate) fn render_phases_hooked() {
    PHASES_HOOKED.store(true, Ordering::Release);
}

/// Inside `frame_render_phases_create` ([`render_phases_begin`] until
/// [`wait_until_all_made`] finishes): opens world-load retention even when
/// early menu input let the player enter the world while `HOLD` is still true,
/// or after [`WORLD_LOAD_WINDOW_MS`] elapsed on the menu.
static IN_PHASES_CREATE: AtomicBool = AtomicBool::new(false);

/// Called at entry to `frame_render_phases_create`, before the title creates
/// its render-phase pipeline batch. Opens [`WORLD_LOAD_CAP`] if [`end_hold`]
/// has not yet run so early Play during warmup still keeps world-load
/// pipelines.
pub(crate) fn render_phases_begin() {
    note_hold_ended();
    // Release: pairs with the Acquire load in `created()` so `WORLD_LOAD_CAP`
    // written inside `note_hold_ended` is visible to every creation inside the
    // phase build.
    IN_PHASES_CREATE.store(true, Ordering::Release);
}

/// Whether a creation made now is marked for world-load retention: the switch
/// is on, it is not a compute pipeline, and [`in_world_load`] holds for the
/// current state.
fn world_load_now(computes: bool) -> bool {
    (keep_world_load() || crate::perf_flags::pipeline_ahead())
        && !computes
        && in_world_load(
            PHASES_HOOKED.load(Ordering::Relaxed),
            HOLD.load(Ordering::Relaxed),
            // Acquire: pairs with the Release stores in `render_phases_begin`
            // and `note_hold_ended` so `WORLD_LOAD_CAP` is visible before
            // world-load marking begins.
            IN_PHASES_CREATE.load(Ordering::Acquire),
            PHASES_DONE.load(Ordering::Relaxed),
            HOLD_ENDED_MS.load(Ordering::Acquire),
            crate::host::now_ms(),
        )
}

/// Whether a creation now falls in the world's load: the render-phase
/// detour is placed, the phases are not built yet, and either we are inside
/// `frame_render_phases_create` (`in_phases_create`) or the hold ended less
/// than [`WORLD_LOAD_WINDOW_MS`] ago. Without the detour nothing would close
/// the window, so it never opens.
fn in_world_load(
    hooked: bool,
    hold: bool,
    in_phases_create: bool,
    phases_done: bool,
    hold_ended_ms: u64,
    now_ms: u64,
) -> bool {
    if !hooked || phases_done {
        return false;
    }
    in_phases_create
        || (!hold && hold_ended_ms != 0 && now_ms.saturating_sub(hold_ended_ms) < WORLD_LOAD_WINDOW_MS)
}

/// Maximum number of pipelines from one shader-tuple group bundled into a single
/// worker chunk so one thread compiles the representative and immediately reuses
/// the driver's hot in-process stage cache for up to 15 state permutations with
/// zero cross-thread convoying; overflow items fan out at the tail.
const LPT_GROUP_CHUNK_MAX: usize = 16;

/// Canonical shader-tuple identity for grouping state permutations that share
/// identical shader stages (and quad-mask mode).
#[derive(Clone, PartialEq, Eq, Hash)]
struct ShaderTupleKey {
    quad: bool,
    stages: Vec<(&'static str, String)>,
}

fn shader_tuple_key(p: &Pending) -> ShaderTupleKey {
    let mut stages: Vec<(&'static str, String)> = p
        .shaders
        .iter()
        .map(|s| (s.stage, s.hash.clone()))
        .collect();
    stages.sort_unstable();
    ShaderTupleKey {
        quad: p.base.is_some(),
        stages,
    }
}

fn shader_weight(s: &Shader, quad: bool) -> usize {
    let translated = if quad && s.stage == "pixel" {
        s.quad.get().and_then(Option::as_ref)
    } else {
        s.translated.get().and_then(Option::as_ref)
    };
    translated.map_or_else(|| s.container_len(), |t| t.code.len())
}

fn pipeline_weight(p: &Pending) -> usize {
    let quad = p.base.is_some();
    p.shaders.iter().map(|s| shader_weight(s, quad)).sum()
}

/// Caps startup scan / pretranslation concurrency so it never oversubscribes
/// the CPU or starves `Host::submit` / Windows / D3D12.
fn pretranslate_worker_count(workers: usize, logical: usize) -> usize {
    workers.min((logical / 2).max(2)).clamp(1, 32)
}

/// Phase 1: collects unique `(Arc<Shader>, quad)` pairs needed by `items`
/// (excluding items where `skip(p)` is true), sorts descending by
/// `shader.container_len()` (LPT), and pre-translates in parallel across
/// `workers` BELOW_NORMAL-priority threads so PSO compilation never stalls on
/// `OnceLock` convoys without starving `Host::submit` / Windows / D3D12.
fn pretranslate_unique_shaders(
    items: &[Arc<Pending>],
    workers: usize,
    skip: impl Fn(&Pending) -> bool,
) -> usize {
    pretranslate_unique_shaders_cancellable(items, workers, skip, &|| false, false).0
}

// A scoped progress thread must be told to stop even if its parent
// unwinds or returns early while starting workers.
struct StopProgress<'a>(&'a (Mutex<bool>, Condvar));

impl Drop for StopProgress<'_> {
    fn drop(&mut self) {
        *self.0.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.0.1.notify_all();
    }
}

/// Cancellable Phase 1 pre-translation with optional 2-second stdout progress
/// reporting for offline `victory preload`. Returns `(translated_count, total_unique)`.
fn pretranslate_unique_shaders_cancellable(
    items: &[Arc<Pending>],
    workers: usize,
    skip: impl Fn(&Pending) -> bool,
    is_cancelled: &(dyn Fn() -> bool + Sync),
    report_progress: bool,
) -> (usize, usize) {
    let mut seen: HashSet<(usize, bool)> = HashSet::new();
    let mut unique: Vec<(Arc<Shader>, bool)> = Vec::new();
    for p in items {
        if skip(p) {
            continue;
        }
        let is_quad_variant = p.base.is_some();
        for s in &p.shaders {
            let quad = is_quad_variant && s.stage == "pixel";
            let already = if quad {
                s.quad.get().is_some()
            } else {
                s.translated.get().is_some()
            };
            if already {
                continue;
            }
            if seen.insert((Arc::as_ptr(s) as usize, quad)) {
                unique.push((s.clone(), quad));
            }
        }
    }
    let count = unique.len();
    if count == 0 || is_cancelled() {
        return (0, count);
    }
    unique.sort_unstable_by(|(a, aq), (b, bq)| {
        b.container_len()
            .cmp(&a.container_len())
            .then_with(|| aq.cmp(bq))
    });
    let threads = workers.clamp(1, 32).min(count);
    if report_progress {
        println!("[preload] translating {count} unique shaders with {threads} CPU worker(s)");
    }
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let phase_began = Instant::now();
    let progress_done = (Mutex::new(false), Condvar::new());
    std::thread::scope(|s| {
        let stop = StopProgress(&progress_done);
        let prog = report_progress.then(|| {
            std::thread::Builder::new().spawn_scoped(s, || {
                let mut guard = progress_done.0.lock().unwrap_or_else(|e| e.into_inner());
                while !*guard {
                    let (g, _) = progress_done
                        .1
                        .wait_timeout(guard, Duration::from_secs(2))
                        .unwrap_or_else(|e| e.into_inner());
                    guard = g;
                    if *guard {
                        break;
                    }
                    let d = done.load(Ordering::Relaxed);
                    let elapsed = phase_began.elapsed().as_secs_f64().max(0.001);
                    let pct = (d as f64 / count as f64) * 100.0;
                    let rate = d as f64 / elapsed;
                    println!(
                        "[preload] phase=translate {d} / {count} ({pct:.1}%) | {rate:.1}/s | {elapsed:.0}s"
                    );
                }
            }).ok()
        }).flatten();
        let mut handles = Vec::with_capacity(threads);
        for _ in 0..threads {
            // Translation is optional here. Any remaining shaders translate on demand.
            let Ok(handle) = std::thread::Builder::new().spawn_scoped(s, || {
                // THREAD_PRIORITY_BELOW_NORMAL (-1) + E-core hint so shader
                // translation never starves live D3D12 submission or title threads.
                xiaohu_core::threads::hint_background();
                set_current_thread_priority(-1);
                loop {
                    if is_cancelled() {
                        break;
                    }
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some((shader, quad)) = unique.get(i) else {
                        break;
                    };
                    if *quad {
                        if shader.quad.get().is_none() {
                            let _ = shader.quad_translated();
                        }
                    } else if shader.translated.get().is_none() {
                        let _ = shader.translated();
                    }
                    done.fetch_add(1, Ordering::Relaxed);
                }
            }) else {
                break;
            };
            handles.push(handle);
        }
        for h in handles {
            let _ = h.join();
        }
        drop(stop);
        if let Some(p) = prog {
            let _ = p.join();
        }
    });
    (done.load(Ordering::Relaxed), count)
}

/// Manifest residency priority tier under `XIAOHU_PIPELINE_AHEAD`:
/// compute (3) > previously drawn in prior runs (2) > other early/common graphics (1) > quad variants (0).
fn manifest_warm_priority(is_compute: bool, is_drawn_before: bool, is_quad: bool) -> u8 {
    if is_compute {
        3
    } else if is_quad {
        0
    } else if is_drawn_before {
        2
    } else {
        1
    }
}

/// Phase 2: groups pipelines by canonical shader tuple, sorts groups descending
/// by `(priority, sum_dxil_len, group_len)` (LPT), and builds a chunk queue:
/// `group[..min(max_inline, len)]` as one inline chunk in LPT order, with any
/// overflow `group[max_inline..]` appended as individual 1-item chunks at the tail.
fn build_grouped_lpt_chunks(
    items: Vec<Arc<Pending>>,
    max_inline: usize,
) -> Vec<Vec<Arc<Pending>>> {
    build_grouped_lpt_chunks_prioritized(items, max_inline, false)
}

fn build_grouped_lpt_chunks_prioritized(
    items: Vec<Arc<Pending>>,
    max_inline: usize,
    prioritize_drawn: bool,
) -> Vec<Vec<Arc<Pending>>> {
    let max_inline = max_inline.max(1);
    let mut groups: HashMap<ShaderTupleKey, Vec<Arc<Pending>>> = HashMap::new();
    for p in items {
        groups.entry(shader_tuple_key(&p)).or_default().push(p);
    }
    let mut ranked: Vec<(u8, usize, usize, String, Vec<Arc<Pending>>)> = groups
        .into_values()
        .map(|g| {
            let rep = &g[0];
            let is_compute = rep.computes();
            let priority = if prioritize_drawn {
                let any_drawn = !is_compute
                    && rep.base.is_none()
                    && g.iter().any(|p| keep_drawn_pipeline(p.names()));
                manifest_warm_priority(is_compute, any_drawn, rep.base.is_some())
            } else {
                u8::from(is_compute)
            };
            let weight = pipeline_weight(rep);
            let len = g.len();
            let tie = rep.key.clone();
            (priority, weight, len, tie, g)
        })
        .collect();
    ranked.sort_unstable_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| a.3.cmp(&b.3))
    });

    let mut chunks: Vec<Vec<Arc<Pending>>> = Vec::with_capacity(ranked.len());
    let mut overflow: Vec<Vec<Arc<Pending>>> = Vec::new();
    for (_, _, _, _, mut g) in ranked {
        if g.len() <= max_inline {
            chunks.push(g);
        } else {
            let rest = g.split_off(max_inline);
            chunks.push(g);
            for p in rest {
                overflow.push(vec![p]);
            }
        }
    }
    chunks.extend(overflow);
    chunks
}

/// Cold-start startup ordering under `XIAOHU_COLD_SMOOTH=1`:
/// - Compute groups previously dispatched in earlier runs (`dispatched`) sort
///   ahead of never-dispatched compute groups.
/// - Graphics groups sort by earliest chronological first-draw rank from
///   `drawn_ranks` (so boot/menu -> world-entry -> roaming pipelines warm in
///   first-use order, with unranked groups falling back to descending LPT).
/// - Quad-mask variants stay in the lowest graphics priority tier.
fn build_grouped_lpt_chunks_cold_smooth(
    items: Vec<Arc<Pending>>,
    max_inline: usize,
    drawn_ranks: &HashMap<String, usize>,
    dispatched_compute: &HashSet<String>,
) -> (Vec<Vec<Arc<Pending>>>, u64, u64) {
    let max_inline = max_inline.max(1);
    let mut groups: HashMap<ShaderTupleKey, Vec<Arc<Pending>>> = HashMap::new();
    for p in items {
        groups.entry(shader_tuple_key(&p)).or_default().push(p);
    }
    let mut first_use_ordered = 0u64;
    let mut dispatched_first = 0u64;
    let mut ranked: Vec<(u8, usize, usize, usize, String, Vec<Arc<Pending>>)> = groups
        .into_values()
        .map(|mut g| {
            let rep = &g[0];
            let is_compute = rep.computes();
            let is_quad = rep.base.is_some();
            if !is_compute && !is_quad && !drawn_ranks.is_empty() {
                g.sort_unstable_by_key(|p| {
                    let place = drawn_ranks.get(p.names().placed_in(drawn_ranks));
                    (place.copied().unwrap_or(usize::MAX), p.key.clone())
                });
            }
            let min_rank = if !is_compute && !is_quad {
                g.iter()
                    .filter_map(|p| drawn_ranks.get(p.names().placed_in(drawn_ranks)).copied())
                    .min()
                    .unwrap_or(usize::MAX)
            } else {
                usize::MAX
            };
            let priority = if is_compute {
                let any_dispatched = g.iter().any(|p| dispatched_compute.contains(&p.key));
                if any_dispatched {
                    dispatched_first += g.len() as u64;
                    4
                } else {
                    3
                }
            } else if is_quad {
                0
            } else if min_rank != usize::MAX {
                first_use_ordered += g.len() as u64;
                2
            } else {
                1
            };
            let rep = &g[0];
            let weight = pipeline_weight(rep);
            let len = g.len();
            let tie = rep.key.clone();
            (priority, min_rank, weight, len, tie, g)
        })
        .collect();
    ranked.sort_unstable_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| b.3.cmp(&a.3))
            .then_with(|| a.4.cmp(&b.4))
    });

    let mut chunks: Vec<Vec<Arc<Pending>>> = Vec::with_capacity(ranked.len());
    let mut overflow: Vec<Vec<Arc<Pending>>> = Vec::new();
    for (_, _, _, _, _, mut g) in ranked {
        if g.len() <= max_inline {
            chunks.push(g);
        } else {
            let rest = g.split_off(max_inline);
            chunks.push(g);
            for p in rest {
                overflow.push(vec![p]);
            }
        }
    }
    chunks.extend(overflow);
    (chunks, first_use_ordered, dispatched_first)
}

fn parse_tier2_trickle(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "on")
    )
}

/// Background Tier-2 trickle toggle (`VICTORY_TIER2_TRICKLE` /
/// `XIAOHU_TIER2_TRICKLE`, default OFF to avoid driver compiler lock and `.pak`
/// flush contention during live play; `1`/`true`/`on` opts in when `two_tier()` is active).
fn tier2_trickle_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_TIER2_TRICKLE")
            .or_else(|_| std::env::var("VICTORY_TIER2_TRICKLE"))
            .ok();
        let on = parse_tier2_trickle(raw.as_deref());
        tracing::info!(
            on,
            "pipelines: background Tier-2 trickle compiler (opt-in; VICTORY_TIER2_TRICKLE=1 / XIAOHU_TIER2_TRICKLE=1 enables)"
        );
        on
    })
}

/// Minimum free physical RAM (`1.5 GiB`) and free commit (`2.0 GiB`) required
/// for the background Tier-2 trickle thread to compile another pipeline.
const TRICKLE_MIN_AVAIL_PHYS: u64 = 1536 << 20;
const TRICKLE_MIN_AVAIL_COMMIT: u64 = 2 << 30;

/// Returns `true` when the opt-in Tier-2 trickle thread must pause immediately
/// (any live title wait, any requested PSO, active menu/phase hold, active
/// Tier-1 queue work, or memory pressure `< 1.5 GiB` phys / `< 2.0 GiB` commit).
fn trickle_should_pause(
    in_wait: u64,
    has_requested: bool,
    hold_or_phases: bool,
    waiting_tier1: u64,
    mem_status: Option<(u64, u64, u64)>,
) -> bool {
    if in_wait > 0 || has_requested || hold_or_phases || waiting_tier1 > 0 {
        return true;
    }
    if let Some((_, avail_phys, avail_commit)) = mem_status
        && (avail_phys < TRICKLE_MIN_AVAIL_PHYS || avail_commit < TRICKLE_MIN_AVAIL_COMMIT)
    {
        return true;
    }
    false
}

/// Inter-PSO yield duration for the opt-in Tier-2 trickle thread: `50 ms` on
/// `<20 GiB` RAM or `<= 8` logical cores, `25 ms` otherwise.
fn trickle_yield_duration(total_phys: Option<u64>, logical_cores: usize) -> Duration {
    let low_ram = total_phys.is_some_and(|total| total > 0 && total < (20 << 30));
    if low_ram || logical_cores <= 8 {
        Duration::from_millis(50)
    } else {
        Duration::from_millis(25)
    }
}

fn queue_has_requested() -> bool {
    let queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    queue
        .requested_blocking
        .iter()
        .chain(queue.requested.iter())
        .any(|p| p.queue_state.load(Ordering::Relaxed) == REQUESTED)
}

struct TrickleItem {
    key: String,
    body_offset: u64,
    body_len: u32,
}

struct TricklePlan {
    items: Vec<TrickleItem>,
    shader_index: Arc<super::created::ShaderDiskIndex>,
}

static TIER2_TRICKLE_PLAN: Mutex<Option<TricklePlan>> = Mutex::new(None);
static PHASES_DONE: AtomicBool = AtomicBool::new(false);
static TRICKLE_STARTED: AtomicBool = AtomicBool::new(false);

struct CarryVerifyItem {
    key: String,
    body_offset: u64,
    body_len: u32,
    is_quad: bool,
}

struct CarryVerifyPlan {
    items: Vec<CarryVerifyItem>,
    shader_index: Arc<super::created::ShaderDiskIndex>,
}

static CARRY_VERIFY_PLAN: Mutex<Option<CarryVerifyPlan>> = Mutex::new(None);
static CARRY_VERIFY_STARTED: AtomicBool = AtomicBool::new(false);
static CARRY_VERIFY_STOP: AtomicBool = AtomicBool::new(false);
static CARRY_VERIFY_DONE: AtomicBool = AtomicBool::new(false);

/// Minimum free physical RAM (`1.5 GiB`) and free commit (`2.0 GiB`) required
/// for background warm-map carry verification to continue verifying items.
const CARRY_VERIFY_MIN_AVAIL_PHYS: u64 = 1536 << 20;
const CARRY_VERIFY_MIN_AVAIL_COMMIT: u64 = 2 << 30;

/// Bounded per-slice and total pacing configuration for background warm-map
/// carry-over verification (`XIAOHU_WARM_MAP_CARRY=1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CarryVerifyConfig {
    /// Maximum carried items verified in one uninterrupted slice.
    slice_max_items: usize,
    /// Maximum active wall time spent in one uninterrupted slice before yielding.
    slice_budget: Duration,
    /// Cooperative yield duration between slices so the background worker never
    /// competes with the render or main thread.
    yield_duration: Duration,
    /// Sleep duration while paused for live title waits, urgent requests,
    /// startup/phase holds, or memory pressure.
    pause_sleep: Duration,
    /// Maximum total active verification time across the run before remaining
    /// unverified hints are dropped so background CPU stays strictly bounded.
    max_active_time: Duration,
    /// Periodic warm-map save cadence (in newly verified items).
    save_every: u64,
    /// Maximum ephemeral shader containers retained in the worker-local cache
    /// before clearing, bounding background RAM overhead.
    local_shader_cap: usize,
}

const CARRY_VERIFY_DEFAULT_CONFIG: CarryVerifyConfig = CarryVerifyConfig {
    slice_max_items: 32,
    slice_budget: Duration::from_millis(4),
    yield_duration: Duration::from_millis(16),
    pause_sleep: Duration::from_millis(50),
    max_active_time: Duration::from_secs(15),
    save_every: 1024,
    local_shader_cap: 2048,
};

/// Returns `true` when background carry-over verification must pause
/// immediately so it never contends with rendering, startup, or live compiles.
fn carry_verify_should_pause(
    in_wait: u64,
    has_requested: bool,
    hold_or_phases: bool,
    waiting_tier1: u64,
    commit_low: bool,
    mem_status: Option<(u64, u64, u64)>,
) -> bool {
    if in_wait > 0 || has_requested || hold_or_phases || waiting_tier1 > 0 || commit_low {
        return true;
    }
    if let Some((_, avail_phys, avail_commit)) = mem_status
        && (avail_phys < CARRY_VERIFY_MIN_AVAIL_PHYS || avail_commit < CARRY_VERIFY_MIN_AVAIL_COMMIT)
    {
        return true;
    }
    false
}

/// Outcome of verifying one carried `pending_key` hint against content-keyed
/// `blobs-*.pak`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CarryVerifyOutcome {
    /// Passed content-addressed blob verification and is live in `WarmMap`.
    Verified,
    /// Failed verification (stale blob, missing shader/record, driver changed,
    /// or run-own sampler) and was dropped without entering `WarmMap`.
    Dropped,
}

fn classify_carry_verify_outcome(
    ok: bool,
    outcome: super::blobs::BlobMakeOutcome,
    in_warm_map: bool,
) -> CarryVerifyOutcome {
    if !outcome.blob_missed && (outcome.passed || (ok && outcome.from_blob)) && in_warm_map {
        CarryVerifyOutcome::Verified
    } else {
        CarryVerifyOutcome::Dropped
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CarryVerifyStopReason {
    Complete,
    BudgetCapped,
    DriverChanged,
    Stopped,
}

impl CarryVerifyStopReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::BudgetCapped => "budget_capped",
            Self::DriverChanged => "driver_changed",
            Self::Stopped => "stopped",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CarryVerifyRunStats {
    verified: u64,
    dropped: u64,
    slices: u64,
    active_us: u64,
    saves: u64,
    reason: CarryVerifyStopReason,
}

/// Executes paced, bounded, pause-aware carry-over verification over `items`.
/// Every item that fails verification — and any unverified remainder when the
/// active budget expires, the driver changes, or shutdown is requested — is
/// dropped and never trusted or inserted into `WarmMap`.
#[allow(clippy::too_many_arguments)]
fn run_carry_verify_loop_with_clock<T, FNow, FStop, FDriver, FPause, FVerify, FSave, FSleep>(
    items: &[T],
    cfg: CarryVerifyConfig,
    active_us_counter: Option<&AtomicU64>,
    mut now: FNow,
    mut should_stop: FStop,
    mut driver_changed: FDriver,
    mut should_pause: FPause,
    mut verify_one: FVerify,
    mut on_save: FSave,
    mut sleep: FSleep,
) -> CarryVerifyRunStats
where
    FNow: FnMut() -> Duration,
    FStop: FnMut() -> bool,
    FDriver: FnMut() -> bool,
    FPause: FnMut() -> bool,
    FVerify: FnMut(&T) -> CarryVerifyOutcome,
    FSave: FnMut(),
    FSleep: FnMut(Duration),
{
    let mut verified = 0u64;
    let mut dropped = 0u64;
    let mut slices = 0u64;
    let mut active_us = 0u64;
    let mut saves = 0u64;
    let mut since_save = 0u64;
    let mut idx = 0usize;
    let max_active_us = u64::try_from(cfg.max_active_time.as_micros()).unwrap_or(u64::MAX);
    let mut reason = CarryVerifyStopReason::Complete;

    while idx < items.len() {
        if should_stop() {
            dropped = dropped.saturating_add((items.len() - idx) as u64);
            reason = CarryVerifyStopReason::Stopped;
            break;
        }
        if driver_changed() {
            dropped = dropped.saturating_add((items.len() - idx) as u64);
            reason = CarryVerifyStopReason::DriverChanged;
            break;
        }
        if active_us >= max_active_us {
            dropped = dropped.saturating_add((items.len() - idx) as u64);
            reason = CarryVerifyStopReason::BudgetCapped;
            break;
        }
        let mut aborted_while_paused = false;
        while should_pause() {
            if should_stop() {
                dropped = dropped.saturating_add((items.len() - idx) as u64);
                reason = CarryVerifyStopReason::Stopped;
                aborted_while_paused = true;
                break;
            }
            if driver_changed() {
                dropped = dropped.saturating_add((items.len() - idx) as u64);
                reason = CarryVerifyStopReason::DriverChanged;
                aborted_while_paused = true;
                break;
            }
            sleep(cfg.pause_sleep);
        }
        if aborted_while_paused {
            break;
        }

        let slice_start = now();
        let mut slice_items = 0usize;
        let mut paused_mid_slice = false;
        slices += 1;

        while idx < items.len() && slice_items < cfg.slice_max_items.max(1) {
            if should_stop() {
                dropped = dropped.saturating_add((items.len() - idx) as u64);
                reason = CarryVerifyStopReason::Stopped;
                idx = items.len();
                break;
            }
            if driver_changed() {
                dropped = dropped.saturating_add((items.len() - idx) as u64);
                reason = CarryVerifyStopReason::DriverChanged;
                idx = items.len();
                break;
            }
            if slice_items > 0 && should_pause() {
                paused_mid_slice = true;
                break;
            }
            match verify_one(&items[idx]) {
                CarryVerifyOutcome::Verified => {
                    verified += 1;
                    since_save += 1;
                }
                CarryVerifyOutcome::Dropped => {
                    dropped += 1;
                }
            }
            idx += 1;
            slice_items += 1;

            let slice_elapsed = now().saturating_sub(slice_start);
            let slice_us = u64::try_from(slice_elapsed.as_micros()).unwrap_or(u64::MAX);
            if slice_elapsed >= cfg.slice_budget
                || active_us.saturating_add(slice_us) >= max_active_us
            {
                break;
            }
        }

        let elapsed_us = u64::try_from(now().saturating_sub(slice_start).as_micros()).unwrap_or(u64::MAX);
        active_us = active_us.saturating_add(elapsed_us);
        if let Some(counter) = active_us_counter {
            counter.fetch_add(elapsed_us, Ordering::Relaxed);
        }

        if cfg.save_every > 0 && since_save >= cfg.save_every && reason != CarryVerifyStopReason::DriverChanged {
            on_save();
            saves += 1;
            since_save = 0;
        }

        if idx < items.len() && reason == CarryVerifyStopReason::Complete {
            if active_us >= max_active_us {
                dropped = dropped.saturating_add((items.len() - idx) as u64);
                reason = CarryVerifyStopReason::BudgetCapped;
                break;
            }
            if !paused_mid_slice && !cfg.yield_duration.is_zero() {
                sleep(cfg.yield_duration);
            }
        }
    }

    if since_save > 0 && reason != CarryVerifyStopReason::DriverChanged {
        on_save();
        saves += 1;
    }

    CarryVerifyRunStats {
        verified,
        dropped,
        slices,
        active_us,
        saves,
        reason,
    }
}

/// Spawns the single `THREAD_PRIORITY_BELOW_NORMAL` (`-1`) background worker
/// that verifies overflow carried warm-map hints (`XIAOHU_WARM_MAP_CARRY=1`)
/// once startup `HOLD` has ended and `LISTED_QUEUED` is set. Returns `true`
/// when the worker is running (or was already started) so callers defer the
/// summary INFO line until background verification finishes or stops.
fn maybe_start_carry_verify() -> bool {
    if !crate::perf_flags::warm_map_carry() {
        return false;
    }
    if CARRY_VERIFY_STARTED.load(Ordering::Acquire) {
        return true;
    }
    if HOLD.load(Ordering::Acquire) || !LISTED_QUEUED.load(Ordering::Acquire) {
        return false;
    }
    let plan = {
        let mut guard = CARRY_VERIFY_PLAN.lock().unwrap_or_else(|e| e.into_inner());
        if CARRY_VERIFY_STARTED.load(Ordering::Acquire) {
            return true;
        }
        let Some(plan) = guard.take() else {
            return false;
        };
        if plan.items.is_empty() {
            return false;
        }
        if CARRY_VERIFY_STOP.load(Ordering::Acquire) || super::blobs::driver_changed() {
            drop(guard);
            let driver = super::blobs::driver_changed();
            let dropped = plan.items.len() as u64;
            CARRY_MISSED.fetch_add(dropped, Ordering::Relaxed);
            CARRY_BG_DROPPED.fetch_add(dropped, Ordering::Relaxed);
            CARRY_VERIFY_DONE.store(true, Ordering::Release);
            emit_carry_verify_summary_once(if driver { "driver_changed" } else { "stopped" });
            return false;
        }
        CARRY_VERIFY_STARTED.store(true, Ordering::Release);
        plan
    };
    let item_count = plan.items.len();
    let spawned = std::thread::Builder::new()
        .name("xiaohu-pipelines-carry-verify".into())
        .spawn(move || {
            xiaohu_core::threads::hint_background();
            set_current_thread_priority(-1);
            let Some(mut pipelines_file) = super::created::open_pipelines_file() else {
                let dropped = plan.items.len() as u64;
                CARRY_MISSED.fetch_add(dropped, Ordering::Relaxed);
                CARRY_BG_DROPPED.fetch_add(dropped, Ordering::Relaxed);
                CARRY_VERIFY_DONE.store(true, Ordering::Release);
                emit_carry_verify_summary_once("open_failed");
                return;
            };
            let mut shaders_file: Option<std::fs::File> = None;
            let mut local_shaders: HashMap<u64, Arc<Shader>> = HashMap::new();
            let cfg = CARRY_VERIFY_DEFAULT_CONFIG;
            let origin = Instant::now();
            let mut live_dropped = 0u64;

            let stats = run_carry_verify_loop_with_clock(
                &plan.items,
                cfg,
                Some(&CARRY_VERIFY_US),
                || origin.elapsed(),
                || CARRY_VERIFY_STOP.load(Ordering::Acquire),
                super::blobs::driver_changed,
                || {
                    carry_verify_should_pause(
                        IN_WAIT.load(Ordering::Relaxed),
                        queue_has_requested(),
                        HOLD.load(Ordering::Relaxed) || AT_PHASES.load(Ordering::Relaxed),
                        WAITING.load(Ordering::Relaxed),
                        DRAWN_COMMIT_LOW.load(Ordering::Relaxed),
                        host_memory_status(),
                    )
                },
                |item| {
                    if super::blobs::warm_map_hit(&item.key) {
                        CARRY_RESOLVED.fetch_add(1, Ordering::Relaxed);
                        CARRY_BG_VERIFIED.fetch_add(1, Ordering::Relaxed);
                        return CarryVerifyOutcome::Verified;
                    }
                    if local_shaders.len() >= cfg.local_shader_cap {
                        local_shaders.clear();
                    }
                    let outcome = (|| {
                        let record_bytes = super::created::read_record_bytes_at(
                            &mut pipelines_file,
                            item.body_offset,
                            item.body_len,
                        )?;
                        let listed_rec = super::created::decode_body(&record_bytes)?;
                        let graphics = listed_rec.graphics();
                        let shaders: Vec<Arc<Shader>> = listed_rec
                            .shaders()
                            .iter()
                            .map(|&(stage, hash)| {
                                plan.shader_index.resolve_ephemeral(
                                    &mut shaders_file,
                                    stage,
                                    hash,
                                    &mut local_shaders,
                                )
                            })
                            .collect::<Option<Vec<_>>>()?;
                        if shaders.is_empty()
                            || left_out(&shaders).is_some()
                            || super::skipped_shader(&shaders).is_some()
                        {
                            return None;
                        }
                        let (ok, blob_outcome) = super::blobs::run_with_mode(
                            true,
                            true,
                            true,
                            true,
                            || {
                                super::host::with_programs_let_go(|| {
                                    HostPipeline::preload_one(
                                        &shaders,
                                        graphics.as_deref(),
                                        item.is_quad,
                                        &item.key,
                                    )
                                })
                            },
                        );
                        Some(classify_carry_verify_outcome(
                            ok,
                            blob_outcome,
                            super::blobs::warm_map_hit(&item.key),
                        ))
                    })()
                    .unwrap_or(CarryVerifyOutcome::Dropped);

                    match outcome {
                        CarryVerifyOutcome::Verified => {
                            CARRY_RESOLVED.fetch_add(1, Ordering::Relaxed);
                            CARRY_BG_VERIFIED.fetch_add(1, Ordering::Relaxed);
                        }
                        CarryVerifyOutcome::Dropped => {
                            live_dropped += 1;
                            CARRY_MISSED.fetch_add(1, Ordering::Relaxed);
                            CARRY_BG_DROPPED.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    outcome
                },
                super::blobs::save_warm_map,
                std::thread::sleep,
            );

            let remainder_dropped = stats.dropped.saturating_sub(live_dropped);
            if remainder_dropped > 0 {
                CARRY_MISSED.fetch_add(remainder_dropped, Ordering::Relaxed);
                CARRY_BG_DROPPED.fetch_add(remainder_dropped, Ordering::Relaxed);
            }
            drop(local_shaders);
            CARRY_VERIFY_DONE.store(true, Ordering::Release);
            emit_carry_verify_summary_once(stats.reason.as_str());
        });
    if let Err(e) = spawned {
        CARRY_VERIFY_STARTED.store(false, Ordering::Release);
        CARRY_VERIFY_DONE.store(true, Ordering::Release);
        let dropped = item_count as u64;
        CARRY_MISSED.fetch_add(dropped, Ordering::Relaxed);
        CARRY_BG_DROPPED.fetch_add(dropped, Ordering::Relaxed);
        tracing::warn!(error = %e, "pipelines: failed to start carry-verify background thread");
        emit_carry_verify_summary_once("spawn_failed");
        return false;
    }
    true
}

/// Signals background warm-map carry verification to stop cleanly at shutdown
/// (never blocking longer than 250 ms) and ensures the summary INFO line is
/// logged once before caches flush.
pub(super) fn stop_carry_verify() {
    if !crate::perf_flags::warm_map_carry() {
        return;
    }
    CARRY_VERIFY_STOP.store(true, Ordering::Release);
    if let Some(plan) = CARRY_VERIFY_PLAN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        let unstarted = plan.items.len() as u64;
        if unstarted > 0 {
            CARRY_MISSED.fetch_add(unstarted, Ordering::Relaxed);
            CARRY_BG_DROPPED.fetch_add(unstarted, Ordering::Relaxed);
        }
    }
    if CARRY_VERIFY_STARTED.load(Ordering::Acquire) {
        let deadline = Instant::now() + Duration::from_millis(250);
        while !CARRY_VERIFY_DONE.load(Ordering::Acquire) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    } else {
        CARRY_VERIFY_DONE.store(true, Ordering::Release);
    }
    let carried = CARRY_ENTRIES.load(Ordering::Relaxed);
    let status = if carried == 0 { "no_carry" } else { "stopped" };
    emit_carry_verify_summary_once(status);
}

/// Spawns the single `THREAD_PRIORITY_BELOW_NORMAL` (`-1`) Tier-2 trickle thread
/// when opted in (`VICTORY_TIER2_TRICKLE=1` / `XIAOHU_TIER2_TRICKLE=1`) once
/// menu `HOLD`, `LISTED_QUEUED`, and render-phase `AT_PHASES` have finished
/// (world running) and unwarmed Tier-2 graphics candidates exist.
fn maybe_start_tier2_trickle() {
    if !two_tier() || !tier2_trickle_enabled() {
        return;
    }
    if HOLD.load(Ordering::Acquire)
        || AT_PHASES.load(Ordering::Acquire)
        || !PHASES_DONE.load(Ordering::Acquire)
        || !LISTED_QUEUED.load(Ordering::Acquire)
    {
        return;
    }
    let plan = {
        let mut guard = TIER2_TRICKLE_PLAN.lock().unwrap_or_else(|e| e.into_inner());
        guard.take()
    };
    let Some(plan) = plan else {
        return;
    };
    if plan.items.is_empty() || plan.shader_index.is_empty() {
        return;
    }
    if TRICKLE_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let total = plan.items.len();
    let spawned = std::thread::Builder::new()
        .name("xiaohu-pipelines-trickle".into())
        .spawn(move || {
            // THREAD_PRIORITY_BELOW_NORMAL (-1) + E-core hint: avoids Windows
            // priority inversion on the D3D12 compiler lock and `.pak` flushes
            // that THREAD_PRIORITY_IDLE (-15) can trigger under contention.
            xiaohu_core::threads::hint_background();
            set_current_thread_priority(-1);
            let logical = xiaohu_core::sim_pc::logical_processors(4);
            let total_phys = host_memory_status().map(|(total, _, _)| total);
            let yield_dur = trickle_yield_duration(total_phys, logical);
            let began = Instant::now();

            let Some(mut pipelines_file) = super::created::open_pipelines_file() else {
                tracing::debug!(
                    "pipelines: tier-2 trickle skipped (could not open created-pipelines.bin)"
                );
                return;
            };
            let mut shaders_file: Option<std::fs::File> = None;

            tracing::info!(
                candidates = total,
                yield_ms = yield_dur.as_millis() as u64,
                "pipelines: background Tier-2 trickle compiler started (BELOW_NORMAL)"
            );

            let mut compiled_or_loaded = 0u64;
            let mut skipped_warm = 0u64;
            let mut skipped_other = 0u64;
            let mut failed = 0u64;

            for item in plan.items {
                if super::blobs::warm_map_hit(&item.key) {
                    skipped_warm += 1;
                    continue;
                }

                while trickle_should_pause(
                    IN_WAIT.load(Ordering::Relaxed),
                    queue_has_requested(),
                    HOLD.load(Ordering::Relaxed) || AT_PHASES.load(Ordering::Relaxed),
                    WAITING.load(Ordering::Relaxed),
                    host_memory_status(),
                ) {
                    std::thread::sleep(Duration::from_millis(50));
                }

                if super::blobs::warm_map_hit(&item.key) {
                    skipped_warm += 1;
                    continue;
                }

                let Some(record_bytes) = super::created::read_record_bytes_at(
                    &mut pipelines_file,
                    item.body_offset,
                    item.body_len,
                ) else {
                    skipped_other += 1;
                    continue;
                };
                let Some(listed_rec) = super::created::decode_body(&record_bytes) else {
                    skipped_other += 1;
                    continue;
                };
                let Some(graphics) = listed_rec.graphics() else {
                    skipped_other += 1;
                    continue;
                };
                let shaders: Option<Vec<Arc<Shader>>> = listed_rec
                    .shaders()
                    .iter()
                    .map(|&(stage, hash)| {
                        plan.shader_index
                            .resolve_lazy(&mut shaders_file, stage, hash)
                    })
                    .collect();
                let Some(shaders) = shaders else {
                    skipped_other += 1;
                    continue;
                };
                if shaders.is_empty()
                    || left_out(&shaders).is_some()
                    || super::skipped_shader(&shaders).is_some()
                {
                    skipped_other += 1;
                    continue;
                }

                // Compile with `warming = true` via `HostPipeline::preload_one`:
                // writes `.pak` blob + updates `warm_map` + immediately drops
                // `ID3D12PipelineState` without inserting into `SHARED`.
                let (ok, passed) = super::blobs::unless_on_disk(true, || {
                    HostPipeline::preload_one(&shaders, Some(graphics.as_ref()), false, &item.key)
                });
                if passed {
                    skipped_warm += 1;
                } else if ok {
                    compiled_or_loaded += 1;
                } else {
                    failed += 1;
                }
                drop(graphics);
                drop(shaders);
                drop(record_bytes);

                std::thread::sleep(yield_dur);
            }

            tracing::info!(
                candidates = total,
                compiled_or_loaded,
                skipped_warm,
                skipped_other,
                failed,
                s = format_args!("{:.1}", began.elapsed().as_secs_f64()),
                "pipelines: background Tier-2 trickle compiler finished"
            );
        });
    if let Err(e) = spawned {
        TRICKLE_STARTED.store(false, Ordering::Release);
        tracing::warn!(error = %e, "pipelines: failed to start Tier-2 trickle thread");
    }
}

/// Whether the keys of an older warm map (`super::blobs::warm_map_carry_hints`)
/// name the pipeline.
fn carried_in(names: Names<'_>, hints: &HashSet<[u8; 16]>) -> bool {
    names.any(|key| super::created::parse_hex16(key).is_some_and(|k| hints.contains(&k)))
}

/// Checks whether a lightweight `Listed` record belongs to Tier-1 (compute,
/// early gameplay graphics, or decoration-bake shaders) BEFORE resolving its
/// shader containers from `created-shaders.bin` into permanent `SHADERS`.
fn listed_is_tier1(item: &super::created::Listed<'_>, has_graphics: bool, names: Names<'_>) -> bool {
    listed_is_tier1_with(item, has_graphics, names, seen_compute_only())
}

fn listed_is_tier1_with(
    item: &super::created::Listed<'_>,
    has_graphics: bool,
    names: Names<'_>,
    only_seen_compute: bool,
) -> bool {
    if matches!(item.shaders(), [(stage, _)] if *stage == "compute") {
        return (!only_seen_compute || is_early_key(names)) && !first_start::waits_for_nobody(names.key);
    }
    if has_graphics && (is_early_key(names) || keep_drawn_pipeline(names)) {
        return true;
    }
    item.shaders().iter().any(|&(_, hash)| {
        let hex = super::created::hex_u64(hash);
        std::str::from_utf8(&hex)
            .is_ok_and(|s| crate::draw::BAKE_PIXEL_SHADERS.contains(&s))
    })
}

/// Queues the pipelines the list of earlier runs names (`super::created`) on a
/// thread of its own, and starts the progress ([`progress`]). Under two-tier
/// mode (default on), only Tier-1 pipelines (compute, early gameplay, quad-mask
/// variants, decoration bake) are resolved and queued at startup; unwarmed
/// Tier-2 graphics pipelines are recorded by lightweight disk offset for the
/// opt-in background Tier-2 trickle compiler once the world is running.
///
/// Prewarm quad mask variants ([`Pending::quad_of`]) only for pipeline
/// keys a previous draw requested. Many pipelines share render targets
/// with fading draws but never use the mask. A first request for a new
/// variant is handled by [`ready`], including its usual cache lookup.
/// `XIAOHU_QUAD_PREWARM=1` ([`quad_prewarm`]) adds the variant of every
/// pipeline that can take the mask.
/// The process's peak committed private memory and peak working set so far,
/// for the startup listing's line (`XIAOHU_CATALOG_MMAP` A/B): two counters,
/// no walk of the working set. `None` where the system does not report them.
fn peak_memory() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    let filled = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) } != 0;
    filled.then_some((c.PeakPagefileUsage as u64, c.PeakWorkingSetSize as u64))
}

// Keep listing alive to publish LISTED_QUEUED even if Windows refuses
// another scan worker. Keep each slice in its original position.
fn scan_or_inline<T, F: FnOnce() -> T + Copy, H>(
    scan: F,
    spawn: impl FnOnce(F) -> std::io::Result<H>,
) -> Result<H, T> {
    spawn(scan).map_err(|_| scan())
}

/// Selects archive-backed pipelines (`XIAOHU_ARCHIVE_PRECOMPILE`) whose keys
/// are not already in `existing_keys` (all Tier-1/first-use/common/compute
/// recipes on a fresh cold cache; only missing recipes on a partial cache),
/// extracts their needed DXBC containers from `shaders.rpf` (plus embedded
/// title binaries), and builds ready-to-queue `Pending` pipelines linked under
/// exact runtime keys. With `only`, just the recipes that list names.
fn collect_archive_listed(
    existing_keys: &HashSet<[u8; 16]>,
    with_variant: &HashSet<String>,
    use_two_tier: bool,
    prewarm_quads: bool,
    scan_threads: usize,
    only: Option<&super::first_use::FirstUseManifest>,
) -> (Vec<(Arc<Pending>, bool, u8)>, Option<super::archive::ArchiveRunStats>) {
    let started = Instant::now();
    let Some(table) = super::archive::load_recipes() else {
        return (Vec::new(), None);
    };
    let mut stats = super::archive::ArchiveRunStats {
        source: table.source,
        recipes_total: table.recipes.len() as u64,
        ..Default::default()
    };
    if table.recipes.is_empty() {
        stats.scan_ms = started.elapsed().as_millis() as u64;
        return (Vec::new(), Some(stats));
    }

    struct ArchiveCand {
        recipe_idx: usize,
        key: String,
        keep_base: bool,
        has_quad: bool,
    }

    let threads = scan_threads.min(table.recipes.len()).max(1);
    let chunk_size = table.recipes.len().div_ceil(threads);
    let results: Vec<(u64, Vec<ArchiveCand>)> = std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(threads);
        let mut offset = 0usize;
        while offset < table.recipes.len() {
            let end = (offset + chunk_size).min(table.recipes.len());
            let table_ref = &table;
            let scan = move || {
                xiaohu_core::threads::hint_background();
                set_current_thread_priority(-1);
                let mut missing_catalog = 0u64;
                let mut cands = Vec::new();
                let mut states = super::created::GraphicsStates::default();
                for recipe_idx in offset..end {
                    let Some(item) = table_ref.listed(recipe_idx) else {
                        continue;
                    };
                    let has_graphics = item.has_graphics();
                    let (graphics, described) = item.graphics_cached(&mut states);
                    let takes_quad = prewarm_quads
                        && graphics.as_deref().is_some_and(|g| g.takes_quad_mask());
                    let key = item.key_with(described.ok_or(""));
                    let earlier = item.earlier_key(graphics.as_deref());
                    let names = Names { key: &key, earlier: earlier.as_deref() };
                    drop(graphics);
                    let Some(k16) = super::created::parse_hex16(&key) else {
                        continue;
                    };
                    if existing_keys.contains(&k16) {
                        continue;
                    }
                    missing_catalog += 1;
                    let (keep_base, has_quad) = if let Some(m) = only {
                        // `XIAOHU_FIRST_START`: what real sessions used, and
                        // no more; the rest comes as the title creates it.
                        (
                            m.draw_ranks.contains_key(&key) || m.compute_ranks.contains_key(&key),
                            has_graphics && m.quad_ranks.contains_key(&key),
                        )
                    } else {
                        (
                            !use_two_tier || listed_is_tier1(&item, has_graphics, names),
                            has_graphics && (with_variant.contains(&key) || takes_quad),
                        )
                    };
                    if keep_base || has_quad {
                        cands.push(ArchiveCand {
                            recipe_idx,
                            key,
                            keep_base,
                            has_quad,
                        });
                    }
                }
                (missing_catalog, cands)
            };
            handles.push(scan_or_inline(scan, |job| {
                std::thread::Builder::new().spawn_scoped(s, job)
            }));
            offset = end;
        }
        handles
            .into_iter()
            .map(|h| match h {
                Ok(handle) => handle.join().unwrap_or_default(),
                Err(inline) => inline,
            })
            .collect()
    });

    let mut selected_cands = Vec::new();
    for (miss, cands) in results {
        stats.recipes_missing_catalog += miss;
        selected_cands.extend(cands);
    }
    stats.recipes_selected = selected_cands.len() as u64;
    if selected_cands.is_empty() {
        stats.scan_ms = started.elapsed().as_millis() as u64;
        return (Vec::new(), Some(stats));
    }

    let mut wanted: HashSet<u64> = HashSet::new();
    for cand in &selected_cands {
        if let Some(item) = table.listed(cand.recipe_idx) {
            for &(_, short) in item.shaders() {
                wanted.insert(short);
            }
        }
    }
    stats.shaders_wanted = wanted.len() as u64;

    let Some(game_dir) = super::archive::resolve_game_dir() else {
        tracing::warn!(
            "pipelines (XIAOHU_ARCHIVE_PRECOMPILE): game directory with shaders.rpf not found; skipping archive extraction"
        );
        stats.shaders_missing = stats.shaders_wanted;
        stats.scan_ms = started.elapsed().as_millis() as u64;
        return (Vec::new(), Some(stats));
    };

    let mut extracted =
        super::archive::ExtractedArchiveShaders::extract(&game_dir, &wanted, scan_threads);
    stats.shaders_from_rpf = extracted.from_rpf as u64;
    stats.shaders_from_bins = extracted.from_bins as u64;
    stats.shaders_missing = stats
        .shaders_wanted
        .saturating_sub(stats.shaders_from_rpf + stats.shaders_from_bins);

    let mut out: Vec<(Arc<Pending>, bool, u8)> = Vec::with_capacity(selected_cands.len());
    let mut states = super::created::GraphicsStates::default();
    for cand in selected_cands {
        let Some(item) = table.listed(cand.recipe_idx) else {
            continue;
        };
        let shaders: Option<Vec<Arc<Shader>>> = item
            .shaders()
            .iter()
            .map(|&(stage, short)| extracted.resolve(stage, short))
            .collect();
        let Some(shaders) = shaders else {
            continue;
        };
        let (graphics, _) = item.graphics_cached(&mut states);
        let arc = Arc::new(Pending::new_with_key(shaders, graphics, cand.key));
        if cand.keep_base {
            out.push((arc.clone(), false, CARRY_NONE));
            stats.queued += 1;
        }
        if cand.has_quad {
            out.push((Arc::new(Pending::quad_of(&arc)), true, CARRY_NONE));
            stats.quad_variants += 1;
            stats.queued += 1;
        }
    }
    stats.scan_ms = started.elapsed().as_millis() as u64;
    (out, Some(stats))
}

fn listed() {
    // Release builds also need the counter warning, after device and heap selection.
    if xiaohu_shader::emit::hw_rt() && crate::shader_replace::rt_counters_enabled() {
        crate::descriptor::host::probe_view_limit();
        let _ = crate::shader_replace::rt_counters_active();
    }
    HOLD.store(true, Ordering::Relaxed);
    super::blobs::set_preload_priority(true);
    let spawned = std::thread::Builder::new().name("xiaohu-pipelines-listed".into()).spawn(|| {
        xiaohu_core::threads::hint_background();
        let began = Instant::now();
        // `XIAOHU_CATALOG_MMAP=1`: the catalogs are read through a mapping
        // instead of being copied into private memory (`super::catalog`).
        let mut catalog_file = super::created::list_catalog();
        let (ranges, whole) = super::created::scan_record_ranges(catalog_file.bytes());
        if catalog_file.mapped() {
            // A torn tail: no view of the file may outlive the scan, as the
            // next save truncates it there (the catalog becomes a copy of
            // the valid prefix). A copy is left exactly as before.
            catalog_file.cut(whole as usize);
        }
        let mut catalog_bytes = catalog_file.len() as u64;
        let mut catalogs_mapped = u8::from(catalog_file.mapped());
        let catalog: &[u8] = catalog_file.bytes();
        let mut with_variant = super::created::quads();
        super::created::cache_scanned_quads(&with_variant);
        with_variant.extend(common_lists().quads.iter().cloned());
        if let Some(m) = super::first_use::active() {
            with_variant.extend(m.quad_order.iter().cloned());
        }
        let use_two_tier = two_tier();
        let collect_trickle = use_two_tier && tier2_trickle_enabled();
        let prewarm_quads = quad_prewarm();
        let warm_siblings_on = crate::perf_flags::warm_siblings();
        let carry_hints = if crate::perf_flags::warm_map_carry() {
            let hints = super::blobs::warm_map_carry_hints();
            if let Some(h) = hints {
                CARRY_ENTRIES.store(h.keys.len() as u64, Ordering::Relaxed);
                let name = h
                    .source
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("unknown")
                    .to_owned();
                let _ = CARRY_SOURCE.set(name);
            }
            hints
        } else {
            None
        };
        let carry_keys = carry_hints.map(|h| &h.keys);

        warm_early_keys();
        let count_drawn = keep_drawn_pipelines_enabled();
        if count_drawn {
            let _ = drawn_set();
        } else {
            refresh_drawn_commit_guard();
        }
        if (collect_trickle || first_start::on()) && carry_hints.is_none() {
            // Initialize warm-map + driver stamp once before parallel lookup.
            let _ = super::blobs::warm_map_hit("00000000000000000000000000000000");
        }

        let logical = xiaohu_core::sim_pc::logical_processors(4);
        let scan_threads = pretranslate_worker_count(worker_count(), logical);

        struct Tier1Candidate {
            body_start: usize,
            body_end: usize,
            key: String,
            k16: Option<[u8; 16]>,
            q16: Option<[u8; 16]>,
            keep_base: bool,
            has_quad: bool,
            has_graphics: bool,
            carry_base: bool,
            carry_quad: bool,
        }

        struct CarryTier2Candidate {
            body_start: usize,
            body_end: usize,
            body_offset: u64,
            body_len: u32,
            base_key: String,
            key: String,
            k16: [u8; 16],
            is_quad: bool,
        }

        // Step 1: Decode one cached recipe at a time per scan thread to compute
        // pipeline keys and identify Tier-1 vs unwarmed Tier-2 without holding
        // the full decoded `Vec<Listed>` catalog in RAM or copying ~197 MB of
        // `created-shaders.bin` containers into permanent `SHADERS`.
        let mut all_keys: HashSet<[u8; 16]> = HashSet::with_capacity(ranges.len());
        let mut tier1_candidates: Vec<Tier1Candidate> = Vec::new();
        let mut raw_tier2: Vec<((usize, usize), TrickleItem)> = Vec::new();
        let mut drawn_families: HashSet<SiblingFamilyKey> = HashSet::new();
        let mut raw_sibling_cands: Vec<ManifestSiblingCandidate> = Vec::new();
        let mut raw_carry_tier2: Vec<CarryTier2Candidate> = Vec::new();

        if !ranges.is_empty() {
            let threads = scan_threads.min(ranges.len()).max(1);
            let chunk_size = ranges.len().div_ceil(threads);
            type ScanChunkResult = (
                Vec<[u8; 16]>,
                Vec<Tier1Candidate>,
                Vec<((usize, usize), TrickleItem)>,
                HashSet<SiblingFamilyKey>,
                Vec<ManifestSiblingCandidate>,
                Vec<CarryTier2Candidate>,
            );
            let results: Vec<ScanChunkResult> =
                std::thread::scope(|s| {
                    let mut handles = Vec::with_capacity(threads);
                    let mut offset = 0usize;
                    while offset < ranges.len() {
                        let end = (offset + chunk_size).min(ranges.len());
                        let slice = &ranges[offset..end];
                        let catalog = &catalog;
                        let with_variant = &with_variant;
                        let scan = move || {
                            xiaohu_core::threads::hint_background();
                            set_current_thread_priority(-1);
                            let mut local_keys = Vec::with_capacity(slice.len());
                            let mut local_tier1 = Vec::new();
                            let mut local_tier2 = Vec::new();
                            let mut local_drawn_families = HashSet::new();
                            let mut local_sibling_cands = Vec::new();
                            let mut local_carry_tier2 = Vec::new();
                            let mut states = super::created::GraphicsStates::default();
                            for &(body_start, body_end) in slice {
                                let Some(item) = super::created::decode_record(catalog, body_start, body_end) else {
                                    continue;
                                };
                                let has_graphics = item.has_graphics();
                                let (graphics, described) = item.graphics_cached(&mut states);
                                let takes_quad = prewarm_quads
                                    && graphics.as_deref().is_some_and(|g| g.takes_quad_mask());
                                let sibling_family = if warm_siblings_on && use_two_tier && has_graphics {
                                    SiblingFamilyKey::from_listed(&item, graphics.as_deref())
                                } else {
                                    None
                                };
                                let key = item.key_with(described.ok_or(""));
                                let earlier = item.earlier_key(graphics.as_deref());
                                let names = Names { key: &key, earlier: earlier.as_deref() };
                                drop(graphics);
                                let k16 = super::created::parse_hex16(&key);
                                if let Some(k16) = k16 {
                                    local_keys.push(k16);
                                }
                                let has_quad = has_graphics && (with_variant.contains(&key) || takes_quad);
                                let is_tier1 = listed_is_tier1(&item, has_graphics, names);
                                let keep_base = !use_two_tier || is_tier1;
                                let base_carried = carry_keys.is_some_and(|m| carried_in(names, m));
                                let (quad_key_str, q16, quad_carried) =
                                    if has_graphics && carry_keys.is_some() {
                                        let qk = quad_key(&key);
                                        let q16 = super::created::parse_hex16(&qk);
                                        let hit = q16.is_some_and(|q| {
                                            carry_keys.is_some_and(|m| m.contains(&q))
                                        });
                                        (Some(qk), q16, hit)
                                    } else {
                                        (None, None, false)
                                    };
                                if let Some(family) = sibling_family {
                                    if is_early_key(names) || keep_drawn_pipeline(names) {
                                        local_drawn_families.insert(family);
                                    } else if !keep_base {
                                        local_sibling_cands.push(ManifestSiblingCandidate {
                                            body_start,
                                            body_end,
                                            key: key.clone(),
                                            family,
                                        });
                                    }
                                }
                                if keep_base || has_quad {
                                    local_tier1.push(Tier1Candidate {
                                        body_start,
                                        body_end,
                                        key: key.clone(),
                                        k16,
                                        q16,
                                        keep_base,
                                        has_quad,
                                        has_graphics,
                                        carry_base: keep_base && base_carried,
                                        carry_quad: has_quad && quad_carried,
                                    });
                                }
                                if !keep_base && base_carried && !item.shaders().is_empty()
                                    && let Some(k16) = k16
                                {
                                    local_carry_tier2.push(CarryTier2Candidate {
                                        body_start,
                                        body_end,
                                        body_offset: item.body_offset,
                                        body_len: item.body_len,
                                        base_key: key.clone(),
                                        key: key.clone(),
                                        k16,
                                        is_quad: false,
                                    });
                                }
                                if !has_quad && quad_carried && !item.shaders().is_empty()
                                    && let (Some(qk), Some(q16)) = (quad_key_str, q16)
                                {
                                    local_carry_tier2.push(CarryTier2Candidate {
                                        body_start,
                                        body_end,
                                        body_offset: item.body_offset,
                                        body_len: item.body_len,
                                        base_key: key.clone(),
                                        key: qk,
                                        k16: q16,
                                        is_quad: true,
                                    });
                                }
                                if collect_trickle
                                    && !keep_base
                                    && has_graphics
                                    && !item.shaders().is_empty()
                                    && !super::blobs::warm_map_hit(&key)
                                {
                                    local_tier2.push((
                                        (body_start, body_end),
                                        TrickleItem {
                                            key,
                                            body_offset: item.body_offset,
                                            body_len: item.body_len,
                                        },
                                    ));
                                }
                            }
                            drop(states);
                            (
                                local_keys,
                                local_tier1,
                                local_tier2,
                                local_drawn_families,
                                local_sibling_cands,
                                local_carry_tier2,
                            )
                        };
                        handles.push(scan_or_inline(scan, |job| {
                            std::thread::Builder::new().spawn_scoped(s, job)
                        }));
                        offset = end;
                    }
                    handles
                        .into_iter()
                        .map(|h| match h {
                            Ok(handle) => handle.join().unwrap_or_default(),
                            Err(inline) => inline,
                        })
                        .collect()
                });
            for (lk, lt1, lt2, ldf, lsc, lct2) in results {
                all_keys.extend(lk);
                tier1_candidates.extend(lt1);
                raw_tier2.extend(lt2);
                drawn_families.extend(ldf);
                raw_sibling_cands.extend(lsc);
                raw_carry_tier2.extend(lct2);
            }
        }

        let (carry_resident_cands, carry_verify_cands) = if let Some(hints) = carry_hints {
            let mut matched_carry: HashSet<[u8; 16]> = HashSet::with_capacity(hints.keys.len());
            let mut tier1_graphics_est = 0u64;
            for cand in &mut tier1_candidates {
                if cand.keep_base && cand.has_graphics {
                    tier1_graphics_est += 1;
                }
                if cand.carry_base {
                    if let Some(k16) = cand.k16 {
                        if !matched_carry.insert(k16) {
                            cand.carry_base = false;
                        }
                    } else {
                        cand.carry_base = false;
                    }
                }
                if cand.carry_quad {
                    if let Some(q16) = cand.q16 {
                        if !matched_carry.insert(q16) {
                            cand.carry_quad = false;
                        }
                    } else {
                        cand.carry_quad = false;
                    }
                }
            }
            let mut dedup_carry_t2: Vec<CarryTier2Candidate> = Vec::with_capacity(raw_carry_tier2.len());
            for cand in raw_carry_tier2 {
                if matched_carry.insert(cand.k16) {
                    dedup_carry_t2.push(cand);
                }
            }
            let unmatched = hints.keys.len().saturating_sub(matched_carry.len()) as u64;
            if unmatched > 0 {
                CARRY_MISSED.fetch_add(unmatched, Ordering::Relaxed);
            }
            let cap = if lru_enabled() {
                warm_graphics_cap().min((pipeline_lru_cap() / 2) as u64)
            } else {
                warm_graphics_cap()
            };
            let resident_n = split_carry_tier2_budget(
                dedup_carry_t2.len(),
                cap,
                tier1_graphics_est,
                DRAWN_COMMIT_LOW.load(Ordering::Relaxed),
            );
            let verify_cands = dedup_carry_t2.split_off(resident_n);
            (dedup_carry_t2, verify_cands)
        } else {
            (Vec::new(), Vec::new())
        };

        let (selected_siblings, manifest_sibling_families) = if warm_siblings_on
            && use_two_tier
            && !raw_sibling_cands.is_empty()
            && !drawn_families.is_empty()
        {
            let already: HashSet<String> =
                tier1_candidates.iter().map(|c| c.key.clone()).collect();
            let (picked, fam_counts, skipped_cap, skipped_mem) = select_manifest_siblings(
                raw_sibling_cands,
                &drawn_families,
                &already,
                active_sibling_caps(),
                DRAWN_COMMIT_LOW.load(Ordering::Relaxed),
            );
            if skipped_cap > 0 {
                SIBLING_SKIPPED_CAP.fetch_add(skipped_cap, Ordering::Relaxed);
            }
            if skipped_mem > 0 {
                SIBLING_SKIPPED_MEM.fetch_add(skipped_mem, Ordering::Relaxed);
            }
            (picked, fam_counts)
        } else {
            (Vec::new(), HashMap::new())
        };
        if warm_siblings_on && (!drawn_families.is_empty() || !manifest_sibling_families.is_empty()) {
            let mut seed = manifest_sibling_families;
            for fam in drawn_families {
                seed.entry(fam).or_insert(0);
            }
            sibling_index()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .seed_manifest_families(seed);
        }

        let listed_drawn = if count_drawn {
            drawn_set()
                .iter()
                .filter(|k| super::created::parse_hex16(k).is_some_and(|k16| all_keys.contains(&k16)))
                .count() as u64
        } else {
            0
        };
        let archive_on = crate::perf_flags::archive_precompile();
        let (archive_selected, archive_stats) = if archive_on
            || (use_two_tier && first_start::catalog_lacks_first_use(&all_keys))
        {
            collect_archive_listed(
                &all_keys,
                &with_variant,
                use_two_tier,
                prewarm_quads,
                scan_threads,
                if archive_on { None } else { super::first_use::active() },
            )
        } else {
            (Vec::new(), None)
        };
        super::created::cache_scanned_pipeline_keys(all_keys, whole, catalog);

        // Step 2: Open `created-shaders.bin` ONCE, seed `created` disk shader
        // set, decode ONE Tier-1 recipe at a time to resolve its containers into
        // permanent `SHADERS`, and build the compact disk-offset index for lazy
        // Tier-2 trickle before immediately releasing the ~197 MB shader buffer
        // and `catalog`.
        let mut raw_selected: Vec<(Arc<Pending>, bool, u8)> =
            Vec::with_capacity(tier1_candidates.len() + carry_resident_cands.len());
        let mut raw_siblings: Vec<Arc<Pending>> = Vec::with_capacity(selected_siblings.len());
        let mut without_shader = 0u64;
        let mut tier2_items: Vec<TrickleItem> = Vec::new();
        let mut carry_verify_items: Vec<CarryVerifyItem> = Vec::new();
        let disk_shader_index = if !ranges.is_empty() {
            let opened = super::created::container_catalog();
            // Kept for the run, with `XIAOHU_CONTAINERS_MAPPED`, before the
            // first container is taken from it; else let go of below.
            let mut for_the_listing = None;
            let bytes_file: &super::catalog::Catalog =
                if opened.mapped() && super::catalog::containers_stay_mapped() {
                    super::catalog::stay_mapped(opened)
                } else {
                    for_the_listing.insert(opened)
                };
            catalog_bytes += bytes_file.len() as u64;
            catalogs_mapped += u8::from(bytes_file.mapped());
            let bytes: &[u8] = bytes_file.bytes();
            let mut stored = super::created::ListedShaders::new_and_cache_disk(bytes);
            let mut states = super::created::GraphicsStates::default();

            for cand in tier1_candidates {
                let Some(item) = super::created::decode_record(catalog, cand.body_start, cand.body_end) else {
                    let dropped = u64::from(cand.carry_base) + u64::from(cand.carry_quad);
                    if dropped > 0 {
                        CARRY_MISSED.fetch_add(dropped, Ordering::Relaxed);
                    }
                    continue;
                };
                let shaders: Option<Vec<Arc<Shader>>> = item
                    .shaders()
                    .iter()
                    .map(|&(stage, hash)| stored.resolve(stage, hash))
                    .collect();
                let Some(shaders) = shaders else {
                    without_shader += 1;
                    let dropped = u64::from(cand.carry_base) + u64::from(cand.carry_quad);
                    if dropped > 0 {
                        CARRY_MISSED.fetch_add(dropped, Ordering::Relaxed);
                    }
                    continue;
                };
                let (graphics, _) = item.graphics_cached(&mut states);
                let arc = Arc::new(Pending::new_with_key(shaders, graphics, cand.key));
                if cand.keep_base {
                    let ck = if cand.carry_base { CARRY_TIER1 } else { CARRY_NONE };
                    raw_selected.push((arc.clone(), false, ck));
                }
                if cand.has_quad {
                    let ck = if cand.carry_quad { CARRY_TIER1 } else { CARRY_NONE };
                    raw_selected.push((Arc::new(Pending::quad_of(&arc)), true, ck));
                }
            }
            for cand in carry_resident_cands {
                let Some(item) = super::created::decode_record(catalog, cand.body_start, cand.body_end) else {
                    CARRY_MISSED.fetch_add(1, Ordering::Relaxed);
                    continue;
                };
                let shaders: Option<Vec<Arc<Shader>>> = item
                    .shaders()
                    .iter()
                    .map(|&(stage, hash)| stored.resolve(stage, hash))
                    .collect();
                let Some(shaders) = shaders else {
                    without_shader += 1;
                    CARRY_MISSED.fetch_add(1, Ordering::Relaxed);
                    continue;
                };
                let (graphics, _) = item.graphics_cached(&mut states);
                let base_arc = Arc::new(Pending::new_with_key(shaders, graphics, cand.base_key));
                if cand.is_quad {
                    raw_selected.push((
                        Arc::new(Pending::quad_of(&base_arc)),
                        true,
                        CARRY_TIER2_RESIDENT,
                    ));
                } else {
                    raw_selected.push((base_arc, false, CARRY_TIER2_RESIDENT));
                }
            }
            for cand in selected_siblings {
                let Some(item) = super::created::decode_record(catalog, cand.body_start, cand.body_end) else {
                    continue;
                };
                let shaders: Option<Vec<Arc<Shader>>> = item
                    .shaders()
                    .iter()
                    .map(|&(stage, hash)| stored.resolve(stage, hash))
                    .collect();
                let Some(shaders) = shaders else {
                    without_shader += 1;
                    continue;
                };
                let (graphics, _) = item.graphics_cached(&mut states);
                let arc = Arc::new(Pending::new_with_key(shaders, graphics, cand.key));
                raw_siblings.push(arc);
            }
            drop(states);

            if !carry_verify_cands.is_empty() {
                let prep_began = Instant::now();
                carry_verify_items.reserve(carry_verify_cands.len());
                for cand in carry_verify_cands {
                    let Some(item) = super::created::decode_record(catalog, cand.body_start, cand.body_end) else {
                        CARRY_MISSED.fetch_add(1, Ordering::Relaxed);
                        continue;
                    };
                    if !item.shaders().iter().all(|&(_, h)| stored.contains(h)) {
                        CARRY_MISSED.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    carry_verify_items.push(CarryVerifyItem {
                        key: cand.key,
                        body_offset: cand.body_offset,
                        body_len: cand.body_len,
                        is_quad: cand.is_quad,
                    });
                }
                CARRY_VERIFY_US.fetch_add(
                    u64::try_from(prep_began.elapsed().as_micros()).unwrap_or(u64::MAX),
                    Ordering::Relaxed,
                );
            }

            if collect_trickle && !raw_tier2.is_empty() {
                let mut seen_t2: HashSet<String> = HashSet::with_capacity(raw_tier2.len());
                tier2_items.reserve(raw_tier2.len());
                for ((body_start, body_end), t2) in raw_tier2 {
                    let Some(item) = super::created::decode_record(catalog, body_start, body_end) else {
                        continue;
                    };
                    if !item.shaders().iter().all(|&(_, h)| stored.contains(h)) {
                        continue;
                    }
                    if seen_t2.insert(t2.key.clone()) {
                        tier2_items.push(t2);
                    }
                }
            }

            let idx = if !tier2_items.is_empty() || !carry_verify_items.is_empty() {
                Some(Arc::new(stored.into_disk_index()))
            } else {
                drop(stored);
                None
            };
            drop(for_the_listing);
            idx
        } else {
            None
        };
        let listed_count = ranges.len();
        drop(ranges);
        drop(catalog_file);
        drop(with_variant);
        if !archive_selected.is_empty() {
            raw_selected.extend(archive_selected);
        }
        if let Some(ref stats) = archive_stats {
            super::archive::log_once(stats);
        }

        let tier2_count = tier2_items.len();

        // Batch-insert selected Tier-1 items (and any carried Tier-2 resident
        // hints under `XIAOHU_WARM_MAP_CARRY`, plus manifest siblings under
        // `XIAOHU_WARM_SIBLINGS`) into `SHARED` under ONE lock.
        let mut queued = 0u64;
        let mut variants = 0u64;
        let (selected, selected_sibling_arcs): (Vec<Arc<Pending>>, Vec<Arc<Pending>>) = {
            let mut map_guard = SHARED.lock().unwrap_or_else(|e| e.into_inner());
            let map = map_guard.get_or_insert_with(|| {
                HashMap::with_capacity(raw_selected.len() + raw_siblings.len())
            });
            let mut deduped = Vec::with_capacity(raw_selected.len());
            let mut seen = HashSet::with_capacity(raw_selected.len() + raw_siblings.len());
            for (p, is_variant, carry_kind) in raw_selected {
                let arc = map.entry(p.key.clone()).or_insert(p).clone();
                if carry_kind != CARRY_NONE {
                    if arc.is_resolved() {
                        if arc.get_live().is_some() && super::blobs::warm_map_hit(&arc.key) {
                            CARRY_RESOLVED.fetch_add(1, Ordering::Relaxed);
                        } else {
                            CARRY_MISSED.fetch_add(1, Ordering::Relaxed);
                        }
                    } else {
                        let _ = arc.carry_kind.compare_exchange(
                            CARRY_NONE,
                            carry_kind,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        );
                    }
                }
                if seen.insert(arc.key.clone()) {
                    if is_variant {
                        variants += 1;
                    } else {
                        queued += 1;
                    }
                    deduped.push(arc);
                }
            }
            let mut sib_deduped = Vec::with_capacity(raw_siblings.len());
            for p in raw_siblings {
                let arc = map.entry(p.key.clone()).or_insert(p).clone();
                if seen.insert(arc.key.clone()) {
                    sib_deduped.push(arc);
                }
            }
            (deduped, sib_deduped)
        };

        // Group & order Tier-1 pipelines (compute first, descending container
        // size) and push into `QUEUE` IMMEDIATELY so `xiaohu-pipelines-*` and
        // urgent workers start compiling right away instead of sitting idle
        // behind a synchronous pretranslation stall.
        let cold_smooth_on = crate::perf_flags::cold_smooth();
        let first_use_manifest = super::first_use::active();
        let ordered: Vec<Arc<Pending>> = if cold_smooth_on || first_use_manifest.is_some() {
            let mut dispatched = super::created::dispatched();
            if let Some(m) = first_use_manifest {
                dispatched.extend(m.compute_order.iter().cloned());
            }
            let (chunks, first_use_n, disp_n) = build_grouped_lpt_chunks_cold_smooth(
                selected,
                LPT_GROUP_CHUNK_MAX,
                drawn_order_ranks(),
                &dispatched,
            );
            if cold_smooth_on {
                COLD_FIRST_USE_ORDERED.fetch_add(first_use_n, Ordering::Relaxed);
                COLD_DISPATCHED_COMPUTE_FIRST.fetch_add(disp_n, Ordering::Relaxed);
            }
            if first_use_manifest.is_some() {
                super::first_use::STAT_LISTED_ORDERED
                    .fetch_add(first_use_n.saturating_add(disp_n), Ordering::Relaxed);
            }
            chunks.into_iter().flatten().collect()
        } else {
            build_grouped_lpt_chunks_prioritized(
                selected,
                LPT_GROUP_CHUNK_MAX,
                crate::perf_flags::pipeline_ahead(),
            )
                .into_iter()
                .flatten()
                .collect()
        };

        give_warm_places(&ordered);
        let workers_active = workers();
        if workers_active {
            let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            let mut newly_queued = 0u64;
            let mut newly_queued_shaders = 0u64;
            let carry_on = crate::perf_flags::warm_map_carry();
            for p in &ordered {
                if p.warmed.load(Ordering::Relaxed)
                    || (carry_on && p.is_resolved())
                    || super::skipped_shader(&p.shaders).is_some()
                    || p.shaders.is_empty()
                {
                    if p.take_carry_kind() != CARRY_NONE {
                        if (p.warmed.load(Ordering::Relaxed) || p.get_live().is_some())
                            && super::blobs::warm_map_hit(&p.key)
                        {
                            CARRY_RESOLVED.fetch_add(1, Ordering::Relaxed);
                        } else {
                            CARRY_MISSED.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    continue;
                }
                let shaders_before = p.new_shaders.load(Ordering::Relaxed);
                let first_use_place = classify_first_use_pending(p);
                let boot = cold_smooth_on
                    && first_use_place == FirstUsePlacement::None
                    && is_boot_priority_pending(p);
                let pushed = queue.push_with_first_use(p, QUEUED, false, boot, first_use_place);
                if let Some(true) = pushed {
                    if boot {
                        COLD_BOOT_PRIORITIZED.fetch_add(1, Ordering::Relaxed);
                    }
                    match first_use_place {
                        FirstUsePlacement::Boot(_) => {
                            super::first_use::STAT_BOOT_QUEUED.fetch_add(1, Ordering::Relaxed);
                        }
                        FirstUsePlacement::Compute => {
                            super::first_use::STAT_COMPUTE_PRIORITIZED
                                .fetch_add(1, Ordering::Relaxed);
                        }
                        FirstUsePlacement::Draw(_) => {
                            super::first_use::STAT_DRAW_ORDERED.fetch_add(1, Ordering::Relaxed);
                        }
                        FirstUsePlacement::None => {}
                    }
                    newly_queued += 1;
                    newly_queued_shaders +=
                        p.new_shaders.load(Ordering::Relaxed).saturating_sub(shaders_before);
                }
            }
            let sibling_caps = active_sibling_caps();
            for p in &selected_sibling_arcs {
                if p.is_resolved()
                    || super::skipped_shader(&p.shaders).is_some()
                    || p.shaders.is_empty()
                {
                    continue;
                }
                if SIBLING_MARKED_TOTAL
                    .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                        (n < sibling_caps.total).then_some(n + 1)
                    })
                    .is_err()
                {
                    SIBLING_SKIPPED_CAP.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                if p.sibling
                    .compare_exchange(
                        SIBLING_NONE,
                        SIBLING_MARKED,
                        Ordering::Release,
                        Ordering::Relaxed,
                    )
                    .is_err()
                {
                    SIBLING_MARKED_TOTAL.fetch_sub(1, Ordering::Relaxed);
                    continue;
                }
                let shaders_before = p.new_shaders.load(Ordering::Relaxed);
                if let Some(true) = queue.push(p, SIBLING_QUEUED) {
                    newly_queued += 1;
                    newly_queued_shaders +=
                        p.new_shaders.load(Ordering::Relaxed).saturating_sub(shaders_before);
                    SIBLING_MANIFEST_QUEUED.fetch_add(1, Ordering::Relaxed);
                }
            }
            if newly_queued > 0 {
                if newly_queued_shaders > 0 {
                    WAITING_SHADERS.fetch_add(newly_queued_shaders, Ordering::Relaxed);
                }
                let now_waiting = WAITING.fetch_add(newly_queued, Ordering::Relaxed) + newly_queued;
                PEAK.fetch_max(now_waiting, Ordering::Relaxed);
                AVAILABLE.notify_all();
                if URGENT_WORKERS.load(Ordering::Relaxed) > 0 {
                    URGENT_AVAILABLE.notify_all();
                }
            }
        }

        let (peak_private, peak_working) = peak_memory().unwrap_or((0, 0));
        tracing::info!(
            listed = listed_count,
            two_tier = use_two_tier,
            queued,
            quad_mask_variants = variants,
            tier2_trickle_candidates = tier2_count,
            without_a_stored_shader = without_shader,
            ms = began.elapsed().as_millis() as u64,
            catalog_bytes,
            catalogs_mapped,
            peak_private_mib = peak_private >> 20,
            peak_working_mib = peak_working >> 20,
            "pipelines: those of the title's creations in earlier runs are queued"
        );
        if count_drawn {
            // Of the keys draws of earlier runs left: those the list names
            // are made by the hold, the others only if the title creates
            // them again. Whether each is then kept is the commit guard's
            // call when it is made, so this says the guard's state now, not
            // a count of kept ones.
            let drawn = u64::try_from(drawn_set().len()).unwrap_or(u64::MAX);
            tracing::info!(
                drawn,
                listed = listed_drawn,
                not_listed = drawn.saturating_sub(listed_drawn),
                paused_by_commit_guard = DRAWN_COMMIT_LOW.load(Ordering::Relaxed),
                "pipelines: of the graphics pipelines draws asked for in earlier runs, those the queued list names"
            );
        }
        // Hand off any overflow carried Tier-2 hints beyond `warm_graphics_cap()`
        // to the paced, low-priority background carry-verify worker so startup
        // (`INPUT.give_early` / `LISTED_QUEUED`) and the render/main threads are
        // never blocked.
        if !carry_verify_items.is_empty() {
            if let Some(ref shader_index) = disk_shader_index {
                CARRY_BG_QUEUED.store(carry_verify_items.len() as u64, Ordering::Relaxed);
                *CARRY_VERIFY_PLAN.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(CarryVerifyPlan {
                        items: carry_verify_items,
                        shader_index: Arc::clone(shader_index),
                    });
            } else {
                CARRY_MISSED.fetch_add(carry_verify_items.len() as u64, Ordering::Relaxed);
            }
        }
        if let Some(shader_index) = disk_shader_index
            && !tier2_items.is_empty()
        {
            *TIER2_TRICKLE_PLAN.lock().unwrap_or_else(|e| e.into_inner()) = Some(TricklePlan {
                items: tier2_items,
                shader_index,
            });
        }

        // Finish submitting the list before a button can take the title
        // to the barrier. Its wait still covers every outstanding compile.
        let preload = preload_env_enabled();
        if INPUT.give_early(PHASES_HOOKED.load(Ordering::Acquire), preload) {
            tracing::info!(
                waiting = WAITING.load(Ordering::Relaxed),
                "pipelines: the title gets its input during warmup"
            );
        }
        LISTED_QUEUED.store(true, Ordering::Release);
        maybe_start_tier2_trickle();
        let _ = maybe_start_carry_verify();

        // Overlap BELOW_NORMAL unique-shader pretranslation with active D3D12
        // workers so translation and driver compiles pipeline concurrently.
        if !ordered.is_empty() {
            set_current_thread_priority(-1);
            let cap = if lru_enabled() {
                warm_graphics_cap().min((pipeline_lru_cap() / 2) as u64)
            } else {
                warm_graphics_cap()
            };
            let ahead_on = crate::perf_flags::pipeline_ahead();
            let lazy_compute = lazy_compute_pipelines();
            let mut early_budget = 0u64;
            let mut skip_pretranslate: HashSet<String> = HashSet::new();
            for p in &ordered {
                let (placed, cap) = if p.computes() { (false, cap) } else { warm_place(p.key(), cap) };
                if left_out(&p.shaders).is_some()
                    || super::skipped_shader(&p.shaders).is_some()
                    || p.shaders.is_empty()
                {
                    skip_pretranslate.insert(p.key.clone());
                    continue;
                }
                let keep_warm = if !p.computes()
                    && (((p.early || keep_drawn_pipeline(p.names())) && placed)
                        || (ahead_on && p.lasting())
                        || p.is_carry_resident())
                    && !DRAWN_COMMIT_LOW.load(Ordering::Relaxed)
                    && early_budget < cap
                {
                    early_budget += 1;
                    true
                } else {
                    false
                };
                let keep_compute = compute_is_kept(p.computes(), lazy_compute, || keep_compute(p.key()));
                let will_warm = !keep_compute
                    && !(keep_graphics_pipelines() && !lru_enabled())
                    && !keep_warm
                    && p.asked.load(Ordering::Acquire) == u64::MAX;
                if will_warm && super::blobs::warm_map_hit(p.key()) {
                    skip_pretranslate.insert(p.key.clone());
                }
            }
            let pt_began = Instant::now();
            let pretranslated = pretranslate_unique_shaders(&ordered, scan_threads, |p| {
                skip_pretranslate.contains(p.key())
            });
            if pretranslated > 0 {
                tracing::debug!(
                    pretranslated_shaders = pretranslated,
                    threads = scan_threads,
                    ms = pt_began.elapsed().as_millis() as u64,
                    "pipelines: overlapped startup shader pretranslation finished"
                );
            }
        }

        if !workers_active {
            for p in &ordered {
                if !p.warmed.load(Ordering::Relaxed)
                    && super::skipped_shader(&p.shaders).is_none()
                    && !p.shaders.is_empty()
                    && claim_inline(p)
                {
                    p.make(None);
                }
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread to queue the listed ones");
        LISTED_QUEUED.store(true, Ordering::Release);
    }
    progress();
}

/// `XIAOHU_QUAD_PREWARM=1` / `VICTORY_QUAD_PREWARM=1`: [`listed`] and
/// [`created`] also prewarm the quad mask variant of every pipeline that can
/// take the mask (`GraphicsState::takes_quad_mask`), not only those a draw
/// asked for in an earlier run. Opt-in: guessing variants caused extra
/// creations on warm starts. Every quad mask variant made is kept resident
/// while commit headroom holds (`keeps_quad_variant`), so guessed ones cost
/// memory too; the drawn-pipeline commit guard pauses that.
fn quad_prewarm() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_quad_prewarm(
            std::env::var("XIAOHU_QUAD_PREWARM")
                .or_else(|_| std::env::var("VICTORY_QUAD_PREWARM"))
                .ok()
                .as_deref(),
        );
        if on {
            tracing::info!(
                "pipelines (XIAOHU_QUAD_PREWARM): quad mask variants of every depth-tested triangle pipeline are prewarmed"
            );
        }
        on
    })
}

/// The value of `XIAOHU_QUAD_PREWARM` / `VICTORY_QUAD_PREWARM`: on only for `1`.
fn parse_quad_prewarm(value: Option<&str>) -> bool {
    value.is_some_and(|v| v.trim() == "1")
}

/// Quad mask variants queued with their pipeline's creation before the
/// render phases (`XIAOHU_QUAD_PREWARM`).
static QUAD_AT_CREATION: AtomicU64 = AtomicU64::new(0);

/// Whether [`listed`] has queued all it had.
static LISTED_QUEUED: AtomicBool = AtomicBool::new(false);

/// Startup worker burst, independent of whether the menu takes input.
static HOLD: AtomicBool = AtomicBool::new(false);

/// Whether startup pipeline warmup is still running (independent of whether
/// menu input was released early).
pub fn warming_up() -> bool {
    HOLD.load(Ordering::Relaxed)
}

/// The script clock starts at the first input release, once per process.
struct MenuInput(OnceLock<Instant>);

impl MenuInput {
    fn blocked(&self, warming: bool) -> bool {
        warming && self.0.get().is_none()
    }

    fn give_early(&self, hooked: bool, preload: bool) -> bool {
        hooked && !preload && self.release()
    }

    fn release(&self) -> bool {
        self.0.set(Instant::now()).is_ok()
    }
}

static INPUT: MenuInput = MenuInput(OnceLock::new());

pub fn holding_input() -> bool {
    INPUT.blocked(warming_up())
}

const HOLD_EMPTY: Duration = Duration::from_secs(3);

/// End the worker burst and release input if it was still held.
fn end_hold() -> bool {
    note_hold_ended();
    HOLD.store(false, Ordering::Release);
    if STAY.some_leave() {
        // Without the detour of [`wait_until_all_made`] the start ends here: the
        // urgent ones that leave after it sleep, and would stay counted.
        wake_workers();
    }
    INPUT.release()
}

/// Once `Some`, [`holding_input`] reads `false` even during the worker burst.
pub fn input_given_at() -> Option<Instant> {
    INPUT.0.get().copied()
}

/// Whether the title stands in [`wait_until_all_made`] (its watchdog is
/// fed meanwhile, [`feeder`]).
static AT_PHASES: AtomicBool = AtomicBool::new(false);

/// Returns when no pipeline is queued or being made: called on the
/// title's thread where the title itself waits for all its pipeline jobs,
/// at the end of the routine that builds its render phases
/// (`frame_render_phases_create`).
/// That routine's constructors create the
/// title's second batch, some 23,500 pipelines, after the start is
/// pressed, and then wait with no limit for the console's compiles; here
/// a creation returns at once, so that wait is over at once and the world
/// started 23 s later with the batch still being made. In a run whose
/// list named the batch ([`listed`]) the queue is empty by then, and this
/// returns at once; in a first run the title stands on its loading screen
/// until the batch is made, the count at the top ([`progress`]).
pub fn wait_until_all_made() {
    let began = Instant::now();
    let put_off = first_start::queue_those_with_blobs();
    let waiting = WAITING.load(Ordering::Relaxed);
    feeder();
    {
        let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        AT_PHASES.store(true, Ordering::Release);
        if waiting > 0 || WAITING.load(Ordering::Acquire) > 0 {
            AVAILABLE.notify_all();
            URGENT_AVAILABLE.notify_all();
        }
    }
    while WAITING.load(Ordering::Acquire) > 0 {
        std::thread::sleep(Duration::from_millis(50));
    }
    first_start::leave_those_without(put_off);
    // Keep the render-phase hold and watchdog feeder active across the opt-in
    // startup NVIDIA DXCache probe / multi-file indirect-clamp warm.
    feeder();
    crate::drivercache::warm_at_startup(feeder, || crate::indirect::own_pipeline().is_some());
    {
        let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        AT_PHASES.store(false, Ordering::Release);
        AVAILABLE.notify_all();
    }
    IN_PHASES_CREATE.store(false, Ordering::Relaxed);
    PHASES_DONE.store(true, Ordering::Release);
    if STAY.some_leave() {
        // Those that sleep would stay counted as free ones a draw may wait for.
        wake_workers();
    }
    maybe_start_tier2_trickle();
    tracing::info!(
        queued_at_its_start = waiting,
        ms = began.elapsed().as_millis() as u64,
        "pipelines: the title's render phases are built, it was held until every queued pipeline was made"
    );
    if keep_world_load() || crate::perf_flags::pipeline_ahead() {
        tracing::info!(
            world_load_kept = WORLD_LOAD_KEPT.load(Ordering::Relaxed),
            world_load_marked = WORLD_LOAD_MARKED.load(Ordering::Relaxed),
            world_load_cap = WORLD_LOAD_CAP.load(Ordering::Relaxed),
            "pipelines: the world's load is over, no more of its pipelines are marked to keep (XIAOHU_KEEP_LOAD_PIPELINES=1 / XIAOHU_PIPELINE_AHEAD=1)"
        );
    }
}

/// Pipelines made of those ever queued (by workers and by title threads).
static FINISHED: Aligned<AtomicU64> = Aligned(AtomicU64::new(0));

/// Pipelines made since the start (`crate::loadwatch`).
pub(crate) fn finished_so_far() -> u64 {
    FINISHED.load(Ordering::Relaxed)
}

/// The new shaders ([`Pending::new_shaders`]) of the pipelines in
/// [`FINISHED`], and of those queued and not made yet ([`WAITING`]).
static FINISHED_SHADERS: Aligned<AtomicU64> = Aligned(AtomicU64::new(0));
static WAITING_SHADERS: Aligned<AtomicU64> = Aligned(AtomicU64::new(0));

/// One left the queue made. Returns how many new shaders it brought.
fn finished(p: &Pending) -> u64 {
    let new_shaders = p.new_shaders.swap(0, Ordering::Relaxed);
    first_start::note_finished(p, new_shaders);
    FINISHED_SHADERS.fetch_add(new_shaders, Ordering::Relaxed);
    WAITING_SHADERS.fetch_sub(new_shaders, Ordering::Relaxed);
    FINISHED.fetch_add(1, Ordering::Relaxed);
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
        say_drained();
    }
    new_shaders
}

/// Whether a startup is warming from the blobs on disk or rebuilding them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WarmKind {
    /// At least a quarter of all completed pipelines were created from their
    /// blobs (or none had to be made: everything asked for was loaded).
    WarmReuse,
    /// Nothing was made and nothing was loaded: every listed pipeline's entry
    /// was already on disk and the warm map passed it over. A fully warm
    /// start, though `loaded` is 0.
    ManifestSkip,
    /// Almost nothing was loaded from a blob for this build, driver or shader
    /// set: the pipelines are being made again, as after a one-time
    /// invalidation.
    ColdRebuild,
}

impl WarmKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::WarmReuse => "warm reuse",
            Self::ManifestSkip => "manifest skip",
            Self::ColdRebuild => "cold rebuild",
        }
    }
}

/// Classifies a start by `loaded` successful creations from blobs, `skipped`
/// entries passed over because their file was already on disk, and
/// `compiled` made without one. A cold rebuild makes nearly everything
/// without a blob, as after a one-time blob-identity change; a warm start
/// loads at least a quarter of all completed pipelines (`loaded + compiled`)
/// from blobs, so `3 * loaded >= compiled`. Making nothing is warm too: a
/// listed start whose entries were all on disk compiles nothing, and no load
/// is needed when nothing is drawn or prefetched.
fn warm_kind(loaded: u64, skipped: u64, compiled: u64) -> WarmKind {
    if compiled == 0 {
        return if loaded > 0 {
            WarmKind::WarmReuse
        } else if skipped > 0 {
            WarmKind::ManifestSkip
        } else {
            WarmKind::ColdRebuild
        };
    }
    if loaded > 0 && loaded.saturating_mul(3) >= compiled {
        WarmKind::WarmReuse
    } else {
        WarmKind::ColdRebuild
    }
}

/// The fields and message of the warm-start INFO line. `loaded` is successful
/// creations from a blob; `skipped` is entries found on disk and passed over
/// without being created, which is not a reuse of the blob.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WarmReport {
    loaded: u64,
    skipped: u64,
    compiled: u64,
    kind: WarmKind,
}

impl WarmReport {
    fn new(loaded: u64, skipped: u64, compiled: u64) -> Self {
        Self { loaded, skipped, compiled, kind: warm_kind(loaded, skipped, compiled) }
    }

    /// `pipelines: warm start reusing N blobs, K made without (...); S
    /// already on disk and skipped`.
    fn message(self) -> String {
        format!(
            "pipelines: warm start reusing {} blobs, {} made without ({}); {} already on disk and skipped",
            self.loaded,
            self.compiled,
            self.kind.as_str(),
            self.skipped
        )
    }
}

/// Whether the progress thread may publish the warm-start line. The listed
/// scan runs in the background while the first created pipelines can already
/// be made, so wait for it before classifying the whole start; after that,
/// say it at the first drain or at most every 30 s while a long rebuild runs.
fn should_say_warm_start(hold: bool, made: u64, listed: bool, due: bool, drained: bool, said: bool) -> bool {
    hold && made > 0 && listed && (due || (drained && !said))
}

/// Whether the menu hold may end now. When [`start_listed_early`] kicked
/// warmup before the title launched, wait until the title has also called
/// [`created`] at least once so `input_given_at()` and scripted `i<t>s` inputs
/// keep their menu-aligned timing.
fn can_end_hold(
    hold: bool,
    listed_queued: bool,
    started_early: bool,
    title_created_first: bool,
    empty_elapsed: Duration,
    hold_empty: Duration,
) -> bool {
    hold && listed_queued && (!started_early || title_created_first) && empty_elapsed >= hold_empty
}

/// Starts the thread that shows the queue's progress across the top of
/// the picture while pipelines are being made, a bar and "made / of" for
/// the batch since the queue was last empty (while the title is held, and
/// later for a batch of [`SHOWN_FROM`] or more), and that ends the hold.
fn progress() {
    /// A batch smaller than this after the hold is not shown: a handful
    /// made in play would flash the bar.
    const SHOWN_FROM: u64 = 10;
    /// How often the warm-start line may repeat while a long rebuild runs.
    const WARM_EVERY: Duration = Duration::from_secs(30);
    let spawned = std::thread::Builder::new().name("xiaohu-pipelines-progress".into()).spawn(|| {
        xiaohu_core::threads::hint_background();
        // What was finished when the batch began (the listing worker can
        // already have finished work when this thread starts, so from 0),
        // the cache counts then, and since when the queue is empty.
        let mut batch_from = 0;
        let mut batch_shaders_from = 0;
        let mut previous = CacheCounts::default();
        let mut empty_since: Option<Instant> = None;
        let mut shown = None;
        let mut first_start_line = first_start::Line::default();
        let started = Instant::now();
        let mut warm_at: Option<Instant> = None;
        let mut last_commit_sample = Instant::now();
        let mut last_pressure_sample = Instant::now();
        let mut last_lru_sweep = Instant::now();
        let mut last_residency_log = Instant::now();
        let mut commit_warning_active = false;
        loop {
            let poll = if HOLD.load(Ordering::Relaxed) {
                Duration::from_millis(100)
            } else {
                Duration::from_millis(250)
            };
            std::thread::sleep(poll);
            if crate::perf_flags::upload_heap_keep() {
                crate::heaps::sweep_kept_uploads(Instant::now());
            }
            if lru_enabled() && last_lru_sweep.elapsed() >= Duration::from_secs(2) {
                last_lru_sweep = Instant::now();
                evict_lru_pass();
            }
            if !HOLD.load(Ordering::Relaxed) && last_residency_log.elapsed() >= Duration::from_secs(30) {
                last_residency_log = Instant::now();
                log_residency_summary("periodic");
            }
            xiaohu_core::pipeline_in_flight::IN_FLIGHT.take_slow(
                crate::host::now_us(),
                xiaohu_core::pipeline_in_flight::SLOW_THRESHOLD_US,
                |entry, elapsed_us| {
                    let created = xiaohu_core::pipeline_in_flight::IN_FLIGHT.created_count();
                    let line = entry.format_crash_line(created, None);
                    tracing::info!(
                        ms = elapsed_us / 1000,
                        "pipelines: {} (running {:.1}s)",
                        line.trim_start(),
                        elapsed_us as f64 / 1_000_000.0
                    );
                },
            );
            let paused = DRAWN_COMMIT_LOW.load(Ordering::Relaxed);
            let guard_due = commit_sample_wanted(
                keep_graphics_pipelines(),
                keep_drawn_pipelines_enabled() || warm_graphics_cap() > 0,
                paused,
            ) && last_commit_sample.elapsed() >= COMMIT_SAMPLE_INTERVAL;
            let pressure_due = crate::commit_pressure::enabled()
                && last_pressure_sample.elapsed() >= PRESSURE_SAMPLE_INTERVAL;
            if guard_due || pressure_due {
                let commit = {
                    let _one = guard_due.then(|| GUARD_REFRESH.lock().unwrap_or_else(|e| e.into_inner()));
                    let commit = SystemCommit::sample();
                    if guard_due {
                        last_commit_sample = Instant::now();
                        if let Some(commit) = &commit {
                            if keep_graphics_pipelines() {
                                let low = commit.growable_headroom() < LOW_COMMIT_HEADROOM_BYTES;
                                if low && !commit_warning_active {
                                    commit.report(LOW_COMMIT_HEADROOM_BYTES, "running");
                                }
                                commit_warning_active = low;
                            }
                            if keep_drawn_pipelines_enabled()
                                || warm_graphics_cap() > 0
                                || DRAWN_COMMIT_LOW.load(Ordering::Relaxed)
                            {
                                apply_drawn_commit_guard(commit, true);
                            }
                        }
                    }
                    commit
                };
                if pressure_due {
                    last_pressure_sample = Instant::now();
                    if let Some(commit) = &commit {
                        crate::commit_pressure::note(*commit);
                    }
                }
            }
            if DXIL_EVICTION_ASKED.swap(false, Ordering::AcqRel) {
                let _ = super::evict_dxil();
            }
            let waiting = WAITING.load(Ordering::Relaxed);
            let finished = FINISHED.load(Ordering::Relaxed);
            // After the reading, so that the workers have these done by the
            // next one and they are no batch for the bar.
            if !HOLD.load(Ordering::Relaxed) && !AT_PHASES.load(Ordering::Relaxed) {
                refused::tick();
            }
            let made = finished.saturating_sub(batch_from);
            let of = made + waiting;
            let shaders_made = FINISHED_SHADERS.load(Ordering::Relaxed).saturating_sub(batch_shaders_from);
            let shaders_of = shaders_made + WAITING_SHADERS.load(Ordering::Relaxed);
            let totals = CacheCounts::read();
            let counts = totals.since(previous);
            let loading_cache = counts.loaded > 0 && counts.loaded >= counts.new;
            let hold = HOLD.load(Ordering::Relaxed);
            // Say whether this start is reusing the blobs on disk, so a long
            // queue from a one-time rebuild is not mistaken for a hang: at the
            // first drain, or every 30 s while a long rebuild runs, but only
            // once the whole listed queue has been published.
            let drained = waiting == 0 && made > 0;
            let due = warm_at.map_or(started.elapsed() >= WARM_EVERY, |at| at.elapsed() >= WARM_EVERY);
            let listed = LISTED_QUEUED.load(Ordering::Acquire);
            if should_say_warm_start(hold, made, listed, due, drained, warm_at.is_some()) {
                warm_at = Some(Instant::now());
                let report = WarmReport::new(
                    super::blobs::LOADED.load(Ordering::Relaxed),
                    super::blobs::PASSED_OVER.load(Ordering::Relaxed),
                    super::blobs::MADE.load(Ordering::Relaxed),
                );
                tracing::info!(
                    loaded_from_blob = report.loaded,
                    already_on_disk_skipped = report.skipped,
                    made_without_blob = report.compiled,
                    warm = report.kind.as_str(),
                    "{}",
                    report.message()
                );
            }
            if waiting == 0 {
                let since = *empty_since.get_or_insert_with(Instant::now);
                let hold_empty = if super::blobs::MADE.load(Ordering::Relaxed) == 0 {
                    Duration::from_millis(500)
                } else {
                    HOLD_EMPTY
                };
                if can_end_hold(
                    hold,
                    LISTED_QUEUED.load(Ordering::Acquire),
                    LISTED_EARLY.load(Ordering::Acquire),
                    TITLE_CREATED_FIRST.load(Ordering::Acquire),
                    since.elapsed(),
                    hold_empty,
                ) {
                    let released = end_hold();
                    {
                        let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                        AVAILABLE.notify_all();
                    }
                    super::blobs::set_preload_priority(false);
                    super::blobs::commit_driver_stamp();
                    maybe_start_tier2_trickle();
                    let loaded_with_blob = super::blobs::LOADED.load(Ordering::Relaxed);
                    let skipped_with_blob = super::blobs::PASSED_OVER.load(Ordering::Relaxed);
                    let created_without_blob = super::blobs::MADE.load(Ordering::Relaxed);
                    let measured = MAKE_TIMES.read().shader_weight();
                    tracing::info!(
                        made,
                        resident_graphics = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
                        loaded_with_blob,
                        skipped_with_blob,
                        created_without_blob,
                        new_shader_weight = progress_shader_weight(measured),
                        new_shader_weight_measured = measured.is_some(),
                        "pipelines: every queued one is made, {}",
                        if released { "the title gets its input" } else { "startup warmup complete" }
                    );
                    if xiaohu_shader::emit::mesh_fold_asked() {
                        tracing::info!(
                            wave32 = xiaohu_shader::emit::host_uses_wave32(),
                            folded_translations = xiaohu_shader::emit::folded_mesh_translations(),
                            "XIAOHU_MESH_FOLD: startup translations before replacement, excluding cache hits"
                        );
                    }
                    if xiaohu_shader::emit::mesh_flat_asked() {
                        let (branches, reads) = xiaohu_shader::emit::flat_mesh_branches();
                        tracing::info!(
                            branches,
                            reads,
                            "XIAOHU_MESH_FLAT: branches of mesh programs made selects by this run's translations, excluding cache hits"
                        );
                    }
                    let cold = if loaded_with_blob == 0 && skipped_with_blob == 0 && created_without_blob > 0 {
                        "yes"
                    } else if created_without_blob > (loaded_with_blob + skipped_with_blob) && created_without_blob >= 50 {
                        "yes"
                    } else {
                        "no"
                    };
                    tracing::info!(
                        "in effect: shaders_ready: cached={}; made={}; skipped={}; cold={}",
                        loaded_with_blob,
                        created_without_blob,
                        skipped_with_blob,
                        cold
                    );
                    if crate::perf_flags::warm_map_carry() {
                        if CARRY_ENTRIES.load(Ordering::Relaxed) > 0 {
                            super::blobs::save_warm_map();
                        }
                        if !maybe_start_carry_verify() {
                            CARRY_VERIFY_DONE.store(true, Ordering::Release);
                            let status = if CARRY_ENTRIES.load(Ordering::Relaxed) == 0 {
                                "no_carry"
                            } else {
                                "complete"
                            };
                            emit_carry_verify_summary_once(status);
                        }
                    }
                    log_residency_summary("hold_end");
                    last_residency_log = Instant::now();
                    if crate::perf_flags::mesh_warm_hold() {
                        log_hold_mesh_warm_summary();
                    }
                    if !preload_env_enabled() {
                        let early = crate::perf_flags::mesh_warm_early();
                        if early {
                            run_early_mesh_warm_at_hold_end();
                        }
                        let mesh = !early && crate::perf_flags::entry_binds();
                        let compute = crate::perf_flags::entry_binds_compute();
                        if mesh || compute {
                            start_entry_binds(mesh, compute);
                        }
                    }
                    cold_smooth_summary_line("hold_end");
                    super::permits::summary_line("hold_end");
                    super::first_use::summary_line("hold_end");
                    first_start::summary_line("hold_end");
                    if !preload_env_enabled() {
                        let _ = super::evict_dxil();
                    }
                    if quad_prewarm() {
                        tracing::info!(
                            quad_variants_at_creation = QUAD_AT_CREATION.load(Ordering::Relaxed),
                            "pipelines (XIAOHU_QUAD_PREWARM): quad mask variants queued with their pipeline's creation"
                        );
                    }
                    if preload_env_enabled() {
                        preload_done(made);
                    }
                }
                if !HOLD.load(Ordering::Relaxed) {
                    batch_from = finished;
                    batch_shaders_from = FINISHED_SHADERS.load(Ordering::Relaxed);
                    previous = totals;
                    if shown.take().is_some() {
                        crate::overlay::hide_top();
                    }
                    continue;
                }
            } else {
                empty_since = None;
            }
            let weight = progress_shader_weight(MAKE_TIMES.read().shader_weight());
            let filled = progress_filled(made, of, shaders_made, shaders_of, weight, loading_cache);
            let line = first_start_line.now(waiting > 0 && (hold || AT_PHASES.load(Ordering::Relaxed)));
            if (hold || of >= SHOWN_FROM) && shown != Some((made, of, counts, filled, line)) {
                shown = Some((made, of, counts, filled, line));
                let mut panel = progress_panel(made, of, counts, filled);
                if let Some(told) = line {
                    first_start::add_rows(&mut panel, told);
                }
                crate::overlay::show_at_top(panel);
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread for their progress, the title is not held at its menu");
        end_hold();
        drop_early_mesh_candidates();
        super::blobs::set_preload_priority(false);
        maybe_start_tier2_trickle();
        let _ = maybe_start_carry_verify();
    }
}

/// Reference weight from the original NVIDIA measurement, used only in tests.
#[cfg(test)]
const NVIDIA_REFERENCE_WEIGHT: u64 = 67;

/// Pipelines made by workers and title threads, and how long they took, in
/// two groups: those that brought no new shader
/// ([`Pending::new_shaders`]) and those that did.
/// The driver compiles a shader at the first pipeline with it, so on an
/// empty cache the few thousand pipelines that bring new shaders are most of
/// the work, and the tens of thousands of variants after them take seconds:
/// counted one each, the bar stays near empty for most of a cold start and
/// fills at its end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct MakeTimes {
    plain: u64,
    plain_ns: u64,
    first: u64,
    first_ns: u64,
    first_shaders: u64,
}

/// Fewer made than these in a group, and [`MakeTimes::shader_weight`] has no
/// measure yet: an average of a few pipelines is mostly the first ones' own
/// spread.
const MEASURED_FROM_PLAIN: u64 = 64;
const MEASURED_FROM_FIRST: u64 = 16;

/// Before enough host-local samples exist, do not assume any vendor's
/// shader cost.
fn progress_shader_weight(measured: Option<u64>) -> u64 {
    measured.unwrap_or(0)
}

impl MakeTimes {
    /// What one new shader costs, in pipelines that bring none: the time of
    /// the pipelines that brought new shaders, less what they would have
    /// taken without them, over their new shaders and the time of one that
    /// brings none. `None` until both groups have enough made to say.
    ///
    /// Made from blobs, both groups take about as long and this comes out
    /// near 0: the bar then follows the count, as the work does. A pipeline
    /// that a draw asked for can be made before the first one queued with
    /// its shader, so a compile can land in the other group; the estimate is
    /// of the batch as a whole, not of each pipeline.
    fn shader_weight(&self) -> Option<u64> {
        if self.plain < MEASURED_FROM_PLAIN || self.first < MEASURED_FROM_FIRST || self.first_shaders == 0 {
            return None;
        }
        let one = u128::from(self.plain_ns / self.plain).max(1);
        let extra = u128::from(self.first_ns).saturating_sub(u128::from(self.first) * one);
        let weight = (extra + u128::from(self.first_shaders) * one / 2) / (u128::from(self.first_shaders) * one);
        Some(u64::try_from(weight).unwrap_or(u64::MAX))
    }
}

/// [`MakeTimes`] as pipelines are made by workers and title threads.
#[derive(Default)]
struct MakeTimesNow {
    plain: AtomicU64,
    plain_ns: AtomicU64,
    first: AtomicU64,
    first_ns: AtomicU64,
    first_shaders: AtomicU64,
}

static MAKE_TIMES: MakeTimesNow = MakeTimesNow {
    plain: AtomicU64::new(0),
    plain_ns: AtomicU64::new(0),
    first: AtomicU64::new(0),
    first_ns: AtomicU64::new(0),
    first_shaders: AtomicU64::new(0),
};

impl MakeTimesNow {
    /// A pipeline was made with `new_shaders` new shaders in `ns` nanoseconds.
    fn add(&self, new_shaders: u64, ns: u64) {
        if new_shaders == 0 {
            self.plain.fetch_add(1, Ordering::Relaxed);
            self.plain_ns.fetch_add(ns, Ordering::Relaxed);
        } else {
            self.first.fetch_add(1, Ordering::Relaxed);
            self.first_ns.fetch_add(ns, Ordering::Relaxed);
            self.first_shaders.fetch_add(new_shaders, Ordering::Relaxed);
        }
    }

    /// Record elapsed make time from a title thread.
    fn add_elapsed(&self, new_shaders: u64, elapsed: Duration) {
        let ns = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        self.add(new_shaders, ns);
    }

    /// The sums so far. Read one by one: a pipeline added meanwhile can be
    /// in one sum and not the next, which moves the estimate by one
    /// pipeline's share.
    fn read(&self) -> MakeTimes {
        MakeTimes {
            plain: self.plain.load(Ordering::Relaxed),
            plain_ns: self.plain_ns.load(Ordering::Relaxed),
            first: self.first.load(Ordering::Relaxed),
            first_ns: self.first_ns.load(Ordering::Relaxed),
            first_shaders: self.first_shaders.load(Ordering::Relaxed),
        }
    }
}

/// How full the progress bar is, of `u16::MAX`: while pipelines are
/// compiled, the batch's work made, each pipeline counting one and each new
/// shader `weight` ([`MakeTimes::shader_weight`]); while they are loaded from
/// their blobs, where a new shader costs nothing more, the pipelines made.
fn progress_filled(made: u64, of: u64, shaders_made: u64, shaders_of: u64, weight: u64, loading_cache: bool) -> u16 {
    let work = |pipelines: u64, shaders: u64| {
        let shaders = if loading_cache { 0 } else { shaders };
        u128::from(pipelines) + u128::from(shaders) * u128::from(weight)
    };
    let (done, all) = (work(made, shaders_made), work(of, shaders_of));
    // Nothing to make is full; the quotient is at most `u16::MAX`.
    (done.min(all) * u128::from(u16::MAX)).checked_div(all).map_or(u16::MAX, |f| f as u16)
}

/// The pipeline cache's outcomes ([`super::blobs`]): loaded from a blob,
/// skipped (a graphics entry already on disk, made at first use), and made
/// new without a blob. Sampled on their own, apart from the queue's count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CacheCounts {
    loaded: u64,
    skipped: u64,
    new: u64,
}

impl CacheCounts {
    fn read() -> Self {
        Self {
            loaded: super::blobs::LOADED.load(Ordering::Relaxed),
            skipped: super::blobs::PASSED_OVER.load(Ordering::Relaxed),
            new: super::blobs::MADE.load(Ordering::Relaxed),
        }
    }

    fn since(self, previous: Self) -> Self {
        Self {
            loaded: self.loaded.saturating_sub(previous.loaded),
            skipped: self.skipped.saturating_sub(previous.skipped),
            new: self.new.saturating_sub(previous.new),
        }
    }
}

/// The progress panel: the count, the cache outcomes and a bar filled by
/// [`progress_filled`].
fn progress_panel(made: u64, of: u64, counts: CacheCounts, filled: u16) -> crate::overlay::Panel {
    use crate::overlay::{Band, Panel, Row, Span, Tone};
    use xiaohu_core::i18n::{display_width, text};
    let title = text("overlay.preparing_pipelines");
    let count = format!("{made} / {of}");
    let detail = format!(
        "{} {}  {} {}  {} {}",
        text("overlay.pipelines_loaded"),
        counts.loaded,
        text("overlay.pipelines_skipped"),
        counts.skipped,
        text("overlay.pipelines_new"),
        counts.new,
    );
    let count_w = display_width(&count) as u16;
    let columns = 40
        .max(display_width(&detail) as u16)
        .max(display_width(title) as u16 + 2 + count_w);
    Panel {
        columns,
        rows: vec![
            Row {
                band: Band::Plain,
                spans: vec![
                    Span { column: 0, text: title.into(), tone: Tone::Text },
                    Span { column: columns - count_w, text: count, tone: Tone::Value },
                ],
            },
            Row {
                band: Band::Plain,
                spans: vec![Span { column: 0, text: detail, tone: Tone::Text }],
            },
            Row { band: Band::Meter { parts: vec![(filled, [120, 170, 255])], mark: None, thick: 4 }, spans: Vec::new() },
        ],
    }
}

/// Title pipelines created (with shaders): graphics and mesh, compute.
static CREATED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` while frame `frame` has budget left ([`WAIT_BUDGET`]).
///
/// The frame's budget is one for all threads together: a thread that
/// waits takes what is left of it and gives back what it did not use.
/// Counted only when a wait had ended, the budget was one per thread: each
/// of the title's five recording threads began its first wait of a frame
/// with nothing counted yet and waited the whole half second, 2.5 s of
/// waiting in every frame in which pipelines were being made (several runs:
/// "2504 ms waiting for pipelines" in each such frame).
fn run_with_frame_budget(
    spent_lock: &Mutex<(u64, Duration)>,
    budget: Duration,
    frame: u64,
    f: impl FnOnce(Duration),
) {
    let left = {
        let mut spent = spent_lock.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = budget.saturating_sub(spent.1);
        spent.1 += left;
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    f(left);
    let whole = started.elapsed();
    BLOCKED_US.fetch_add(whole.as_micros() as u64, Ordering::Relaxed);
    let waited = whole.min(left);
    {
        let mut spent = spent_lock.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            spent.1 = spent.1.saturating_sub(left - waited);
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::PipelineWaitUs, whole.as_micros() as u64);
}

fn wait(p: &Arc<Pending>, frame: u64) {
    let _zone = xiaohu_tracy::zone!("pipeline: wait in the frame's budget");
    let _hitch_wait = super::hitch_detail::enter_draw_wait();
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now).
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(&SPENT, WAIT_BUDGET, frame, |left| {
        waiting_for(p);
        // (A graphics pipeline takes a driver well under the budget mostly;
        // one made here can take longer, and the frame's budget is spent then.)
        let allow_here = !p.can_compile_drop() || super::blobs::warm_map_hit(&p.key);
        let (started, look) = (Instant::now(), WaitLook::begin());
        let here = !p.computes() && allow_here && claim(p) && make_here(p);
        if !here {
            let handed = IntelWaited::hand_over(p);
            until_made(p, bounded_wait(BoundBy::Budget, left, handed.as_ref(), p.computes()));
        }
        look.say(p, frame, started.elapsed(), here, "in the frame's budget");
    });
}

/// Outcome of reserving per-frame wait budget in [`wait_budgeted`].
#[derive(Debug, PartialEq, Eq)]
enum ReserveWait {
    /// Proceed with waiting up to the returned duration.
    Wait(Duration),
    /// This frame's wait budget is already exhausted (when `once == true`,
    /// `p.waited_frame` has still been stamped to `frame` so batches of
    /// unready PSOs never serialize full-budget waits across consecutive frames).
    BudgetExhausted,
    /// `VICTORY_PIPELINE_WAIT_ONCE`: `p` already had its one wait-eligible frame.
    SkippedOnce,
}

fn reserve_wait_budget(
    p: &Pending,
    frame: u64,
    budget: Duration,
    once: bool,
    spent: &mut (u64, Duration),
) -> ReserveWait {
    if once {
        let first = p.waited_frame.load(Ordering::Relaxed);
        if first != u64::MAX && first != frame {
            return ReserveWait::SkippedOnce;
        }
    }
    if spent.0 != frame {
        *spent = (frame, Duration::ZERO);
    }
    let left = budget.saturating_sub(spent.1);
    if once {
        // Stamp `waited_frame` BEFORE checking `left.is_zero()`: when K unready
        // PSOs arrive in frame F, PSO #1 reserves the shared budget and PSOs
        // #2..#K record frame F as their one wait-eligible frame instead of
        // leaving `waited_frame == u64::MAX` and stealing full-budget waits on
        // consecutive frames F+1..F+K-1.
        let _ = p
            .waited_frame
            .compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed);
    }
    if left.is_zero() {
        return ReserveWait::BudgetExhausted;
    }
    spent.1 += left;
    ReserveWait::Wait(left)
}

/// Waits up to `budget` per title frame (shared across all threads) for a
/// NORMAL-priority urgent worker to finish `p`, never calling `make_here()`
/// on the title thread. Honors `VICTORY_PIPELINE_WAIT_ONCE` and uses a
/// lock-free `EXHAUSTED_FRAME` gate so subsequent draws in an exhausted frame
/// return in nanoseconds without spinning or locking `SPENT`.
fn wait_budgeted(p: &Pending, frame: u64, budget: Duration) {
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    static EXHAUSTED_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);

    let once = pipeline_wait_once();
    if once {
        let first = p.waited_frame.load(Ordering::Relaxed);
        if first != u64::MAX && first != frame {
            return;
        }
    }
    if EXHAUSTED_FRAME.load(Ordering::Relaxed) == frame {
        if once {
            let _ = p
                .waited_frame
                .compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed);
        }
        return;
    }
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        match reserve_wait_budget(p, frame, budget, once, &mut spent) {
            ReserveWait::Wait(left) => left,
            ReserveWait::BudgetExhausted | ReserveWait::SkippedOnce => return,
        }
    };
    let _zone = xiaohu_tracy::zone!("pipeline: budgeted worker wait");
    let _hitch_wait = super::hitch_detail::enter_draw_wait();
    waiting_for(p);
    let (started, look) = (Instant::now(), WaitLook::begin());
    until_made(p, left);
    let elapsed = started.elapsed();
    BLOCKED_US.fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
    look.say(p, frame, elapsed, false, "for a worker, in the frame's budget");
    let waited = elapsed.min(left);
    {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 == frame {
            spent.1 = spent.1.saturating_sub(left - waited);
            if spent.1 >= budget {
                EXHAUSTED_FRAME.store(frame, Ordering::Relaxed);
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
    if super::pso_first::enabled() {
        super::pso_first::record(frame, super::pso_first::Event::Wait, elapsed);
    }
}

/// A title thread is about to block on `p` (or make it itself): its
/// creation counts towards the in-play split, whichever thread makes it
/// ([`super::blobs::in_play`]). Set before the wait, so a worker already in
/// the driver's call counts too; not set by a wait that returns at once
/// because the frame's budget is used up ([`run_with_frame_budget`] or
/// [`reserve_wait_budget`]), which adds nothing to `BLOCKED_US` either.
fn waiting_for(p: &Pending) {
    p.waited.store(true, Ordering::Relaxed);
}

/// Where a pipeline stands with the makers.
const NOT_QUEUED: u8 = 0;
/// Speculative sibling state variant queued strictly behind normal work
/// (`XIAOHU_WARM_SIBLINGS`). Never popped while a draw-waiting pipeline is active.
const SIBLING_QUEUED: u8 = 1;
/// Listed, or created by the title, and asked for by nothing yet.
const QUEUED: u8 = 2;
/// A draw or dispatch asks for it now ([`ready`]): ahead of the queued.
const REQUESTED: u8 = 3;
const MAKING: u8 = 4;

/// How far into the graphics lane [`Queue::pop`] looks for a pipeline
/// whose new shaders no other worker is compiling: a material's variants
/// run to more than 64 in the world's load (a model of the queue over its
/// 22,882 pipelines left 441 such starts at 64, 4 at 256).
const GRAPHICS_SCAN: usize = 256;

/// How far into `first_use_queued` [`Queue::pop_first_use_graphics`] scans
/// for a low-rank pipeline with no shader currently compiling on another worker.
const FIRST_USE_SCAN: usize = 64;

/// Min-heap wrapper ordering pipelines by ascending chronological first-use
/// `rank` (tie-broken by insertion order `seq`).
struct RankedPending {
    rank: usize,
    seq: u64,
    pending: Arc<Pending>,
}

impl PartialEq for RankedPending {
    fn eq(&self, other: &Self) -> bool {
        self.rank == other.rank && self.seq == other.seq
    }
}

impl Eq for RankedPending {}

impl PartialOrd for RankedPending {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RankedPending {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Reverse comparison so `BinaryHeap` acts as a min-heap by `(rank, seq)`.
        other
            .rank
            .cmp(&self.rank)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

struct Queue {
    sibling_queued: VecDeque<Arc<Pending>>,
    queued: VecDeque<Arc<Pending>>,
    compute_queued: VecDeque<Arc<Pending>>,
    /// Dispatched compute lane (`XIAOHU_FIRST_USE_MANIFEST=1`): compute
    /// pipelines listed in the shipped first-use manifest drain ahead of
    /// never-dispatched compute permutations even on a fresh cache.
    compute_first_use: VecDeque<Arc<Pending>>,
    /// Chronological first-use graphics lane (`XIAOHU_FIRST_USE_MANIFEST=1`):
    /// min-heap by `(rank, seq)` so dynamically created graphics/mesh pipelines
    /// on a fresh cache compile in first-draw order ahead of never-dispatched
    /// computes and unranked graphics.
    first_use_queued: BinaryHeap<RankedPending>,
    /// Chronologically ranked boot graphics lane (`XIAOHU_FIRST_USE_MANIFEST=1`):
    /// first [`BOOT_DRAWN_HEAD`] draws popped strictly in ascending rank order
    /// ahead of all compute warmup.
    boot_ranked: BinaryHeap<RankedPending>,
    /// Startup boot graphics lane (`XIAOHU_COLD_SMOOTH=1`): earliest menu/splash
    /// pipelines popped ahead of bulk compute warmup so intro/menu never stalls
    /// or drops behind slow compute compiles.
    boot_queued: VecDeque<Arc<Pending>>,
    requested: VecDeque<Arc<Pending>>,
    /// Blocking urgent lane (`XIAOHU_COLD_SMOOTH=1`): wait-protected, compute,
    /// or blob-hit pipelines popped strictly ahead of compile-droppable cold
    /// `requested` pipelines so driving bursts never head-of-line block waits.
    requested_blocking: VecDeque<Arc<Pending>>,
    /// Monotonic insertion sequence for deterministic min-heap tie-breaking.
    next_seq: u64,
    /// Every shader a popped pipeline had ([`Pending::stage_keys`]): the
    /// first pipeline with one has the driver compile it.
    started: HashSet<usize>,
    /// Of those, the ones the first pipeline is still being made with, and
    /// by which worker: until that worker pops again ([`Queue::done`]).
    compiling: HashSet<usize>,
    first_by_worker: Vec<(usize, usize)>,
    /// Every shader of a pipeline ever queued: the first pipeline queued
    /// with one counts it in its [`Pending::new_shaders`].
    known: HashSet<usize>,
    /// Background workers currently compiling a speculative (`QUEUED` or
    /// `SIBLING_QUEUED`) pipeline, used to cap speculative concurrency under
    /// system commit pressure without blocking `REQUESTED` work.
    active_bg: Vec<usize>,
}

impl Queue {
    fn return_world_place(&self, p: &Pending) {
        if p.world.load(Ordering::Relaxed) {
            p.world.store(false, Ordering::Relaxed);
            WORLD_LOAD_MARKED.fetch_sub(1, Ordering::Relaxed);
        }
    }

    fn new() -> Self {
        Self {
            sibling_queued: VecDeque::new(),
            queued: VecDeque::new(),
            compute_queued: VecDeque::new(),
            compute_first_use: VecDeque::new(),
            first_use_queued: BinaryHeap::new(),
            boot_ranked: BinaryHeap::new(),
            boot_queued: VecDeque::new(),
            requested: VecDeque::new(),
            requested_blocking: VecDeque::new(),
            next_seq: 0,
            started: HashSet::new(),
            compiling: HashSet::new(),
            first_by_worker: Vec::new(),
            known: HashSet::new(),
            active_bg: Vec::new(),
        }
    }

    /// Worker `worker` made what it popped last (or leaves). Returns whether
    /// it released an active background compile slot.
    fn done(&mut self, worker: usize) -> bool {
        // Each stage has exactly one first owner, even if an urgent job
        // bypasses the graphics scan and uses that stage concurrently.
        self.first_by_worker.retain(|&(owner, key)| {
            if owner == worker {
                self.compiling.remove(&key);
            }
            owner != worker
        });
        let before = self.active_bg.len();
        self.active_bg.retain(|&w| w != worker);
        self.active_bg.len() != before
    }

    /// The worker at `place` was lost in the driver and never comes back
    /// ([`amd_guard`]): frees all it held here, also its share of
    /// `droppable_busy` ([`URGENT_DROPPABLE_BUSY`]). While the memory is short
    /// one place among the background makers may be all there is.
    fn worker_lost(&mut self, place: WorkerPlace, droppable_busy: &AtomicU64) {
        if let Some(id) = place.queue_id() {
            self.done(id);
        }
        if matches!(place, WorkerPlace::Urgent { took_droppable: true, .. }) {
            droppable_busy.fetch_sub(1, Ordering::Release);
        }
    }

    /// `p`, claimed by a title thread that could not load it ([`given_back`]), is asked
    /// for again, in front. An entry it still has here from before the claim does no harm:
    /// the first one taken marks it as being made, and the other is passed over.
    fn put_back(&mut self, p: &Arc<Pending>) {
        p.queue_state.store(REQUESTED, Ordering::Release);
        self.requested.push_front(p.clone());
    }

    fn promote(&mut self, p: &Arc<Pending>) -> bool {
        if p.queue_state.load(Ordering::Relaxed) != REQUESTED
            || self.requested.front().is_some_and(|first| Arc::ptr_eq(first, p))
        {
            return false;
        }
        let Some(at) = self.requested.iter().position(|other| Arc::ptr_eq(other, p)) else {
            return false;
        };
        let entry = self.requested.remove(at).expect("position found under queue lock");
        self.requested.push_front(entry);
        true
    }

    /// Queues a pipeline, or puts a queued one among those asked for.
    /// Compute pipelines enter a dedicated compute-first lane ahead of
    /// background graphics pipelines so slow compute compiles start immediately
    /// while all workers are free. Speculative siblings enter `sibling_queued`,
    /// strictly behind every normal and requested lane.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        self.push_with_first_use(p, priority, false, false, FirstUsePlacement::None)
    }

    #[cfg(test)]
    fn push_with_lane(
        &mut self,
        p: &Arc<Pending>,
        priority: u8,
        blocking: bool,
        boot: bool,
    ) -> Option<bool> {
        self.push_with_first_use(p, priority, blocking, boot, FirstUsePlacement::None)
    }

    fn push_with_first_use(
        &mut self,
        p: &Arc<Pending>,
        priority: u8,
        blocking: bool,
        boot: bool,
        first_use: FirstUsePlacement,
    ) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        if defer_cold(p, test_cold_share()) {
            return None;
        }
        p.queue_state.store(priority, Ordering::Release);
        if prev == NOT_QUEUED {
            let new_shaders = p.stage_keys().filter(|&k| self.known.insert(k)).count();
            p.new_shaders.fetch_add(new_shaders as u64, Ordering::Relaxed);
            first_start::note_queued(p, new_shaders as u64);
        }
        if priority == REQUESTED {
            if blocking {
                self.requested_blocking.push_back(p.clone());
            } else {
                self.requested.push_back(p.clone());
            }
        } else if priority == SIBLING_QUEUED {
            self.sibling_queued.push_back(p.clone());
        } else {
            match first_use {
                FirstUsePlacement::Boot(rank) => {
                    let seq = self.next_seq;
                    self.next_seq = self.next_seq.wrapping_add(1);
                    self.boot_ranked.push(RankedPending {
                        rank,
                        seq,
                        pending: p.clone(),
                    });
                }
                FirstUsePlacement::Compute => {
                    self.compute_first_use.push_back(p.clone());
                }
                FirstUsePlacement::Draw(rank) => {
                    let seq = self.next_seq;
                    self.next_seq = self.next_seq.wrapping_add(1);
                    self.first_use_queued.push(RankedPending {
                        rank,
                        seq,
                        pending: p.clone(),
                    });
                }
                FirstUsePlacement::None => {
                    if boot {
                        self.boot_queued.push_back(p.clone());
                    } else if p.computes() {
                        self.compute_queued.push_back(p.clone());
                    } else {
                        self.queued.push_back(p.clone());
                    }
                }
            }
        }
        Some(prev == NOT_QUEUED)
    }

    fn record_compiling(&mut self, worker: usize, p: &Pending) {
        for key in p.stage_keys() {
            if self.started.insert(key) {
                self.compiling.insert(key);
                self.first_by_worker.push((worker, key));
            }
        }
    }

    /// Queues one refused for want of memory once more, behind the others
    /// ([`refused`]). False while it is with the makers already.
    fn push_again(&mut self, p: &Arc<Pending>) -> bool {
        if p.queue_state.load(Ordering::Relaxed) != MAKING {
            return false;
        }
        p.try_again.store(true, Ordering::Release);
        p.queue_state.store(NOT_QUEUED, Ordering::Release);
        self.push(p, QUEUED).is_some()
    }

    fn pop_requested_blocking(&mut self, worker: usize) -> Option<Arc<Pending>> {
        self.done(worker);
        let p = std::iter::from_fn(|| self.requested_blocking.pop_front())
            .find(|p| p.queue_state.load(Ordering::Relaxed) == REQUESTED)?;
        self.record_compiling(worker, &p);
        p.queue_state.store(MAKING, Ordering::Release);
        Some(p)
    }

    fn pop_requested(&mut self, worker: usize) -> Option<Arc<Pending>> {
        self.done(worker);
        // A requested entry can have been claimed by a title thread ([`claim`]).
        let p = std::iter::from_fn(|| self.requested.pop_front())
            .find(|p| p.queue_state.load(Ordering::Relaxed) == REQUESTED)?;
        self.record_compiling(worker, &p);
        p.queue_state.store(MAKING, Ordering::Release);
        Some(p)
    }

    fn pop_boot_ranked(&mut self) -> Option<Arc<Pending>> {
        while let Some(entry) = self.boot_ranked.pop() {
            if entry.pending.queue_state.load(Ordering::Relaxed) == QUEUED {
                return Some(entry.pending);
            }
        }
        None
    }

    fn pop_first_use_graphics(&mut self) -> Option<Arc<Pending>> {
        if self.first_use_queued.is_empty() {
            return None;
        }
        if self.compiling.is_empty() {
            while let Some(entry) = self.first_use_queued.pop() {
                if entry.pending.queue_state.load(Ordering::Relaxed) == QUEUED {
                    return Some(entry.pending);
                }
            }
            return None;
        }
        let mut skipped: Vec<RankedPending> = Vec::new();
        let mut picked: Option<Arc<Pending>> = None;
        while skipped.len() < FIRST_USE_SCAN
            && let Some(entry) = self.first_use_queued.pop()
        {
            if entry.pending.queue_state.load(Ordering::Relaxed) != QUEUED {
                continue;
            }
            let conflicts = entry
                .pending
                .stage_keys()
                .any(|k| self.compiling.contains(&k));
            if !conflicts {
                picked = Some(entry.pending);
                break;
            }
            skipped.push(entry);
        }
        if picked.is_none() && !skipped.is_empty() {
            let first = skipped.remove(0);
            picked = Some(first.pending);
        }
        for entry in skipped {
            self.first_use_queued.push(entry);
        }
        picked
    }

    #[cfg(test)]
    fn pop_queued(&mut self, worker: usize) -> Option<Arc<Pending>> {
        self.pop_queued_capped(worker, usize::MAX)
    }

    fn pop_queued_capped(&mut self, worker: usize, bg_cap: usize) -> Option<Arc<Pending>> {
        self.done(worker);
        if self.active_bg.len() >= bg_cap {
            return None;
        }
        // Pop order:
        // 1. `boot_ranked` (`XIAOHU_FIRST_USE_MANIFEST=1`, first 64 draws in exact rank order)
        // 2. `boot_queued` (`XIAOHU_COLD_SMOOTH=1`)
        // 3. `compute_first_use` (`XIAOHU_FIRST_USE_MANIFEST=1`, actually-dispatched computes)
        // 4. `first_use_queued` (`XIAOHU_FIRST_USE_MANIFEST=1`, first-minute draws in rank order)
        // 5. `compute_queued` (other / never-dispatched computes)
        // 6. `queued` (remaining graphics)
        // When `XIAOHU_FIRST_USE_MANIFEST` is off, lanes 1, 3, and 4 stay empty.
        let p = self
            .pop_boot_ranked()
            .or_else(|| {
                std::iter::from_fn(|| self.boot_queued.pop_front())
                    .find(|p| p.queue_state.load(Ordering::Relaxed) == QUEUED)
            })
            .or_else(|| {
                std::iter::from_fn(|| self.compute_first_use.pop_front())
                    .find(|p| p.queue_state.load(Ordering::Relaxed) == QUEUED)
            })
            .or_else(|| self.pop_first_use_graphics())
            .or_else(|| {
                std::iter::from_fn(|| self.compute_queued.pop_front())
                    .find(|p| p.queue_state.load(Ordering::Relaxed) == QUEUED)
            })
            .or_else(|| self.pop_graphics())?;
        self.record_compiling(worker, &p);
        self.active_bg.push(worker);
        p.queue_state.store(MAKING, Ordering::Release);
        Some(p)
    }

    fn has_live_siblings(&mut self) -> bool {
        while self
            .sibling_queued
            .front()
            .is_some_and(|p| p.queue_state.load(Ordering::Relaxed) != SIBLING_QUEUED)
        {
            self.sibling_queued.pop_front();
        }
        !self.sibling_queued.is_empty()
    }

    #[cfg(test)]
    fn pop_sibling(&mut self, worker: usize) -> Option<Arc<Pending>> {
        self.pop_sibling_capped(worker, usize::MAX)
    }

    fn pop_sibling_capped(&mut self, worker: usize, bg_cap: usize) -> Option<Arc<Pending>> {
        self.done(worker);
        if self.active_bg.len() >= bg_cap || !self.has_live_siblings() {
            return None;
        }
        let compiling = &self.compiling;
        let at = if compiling.is_empty() {
            0
        } else {
            self.sibling_queued
                .iter()
                .take(GRAPHICS_SCAN)
                .position(|p| {
                    p.queue_state.load(Ordering::Relaxed) == SIBLING_QUEUED
                        && !p.stage_keys().any(|k| compiling.contains(&k))
                })
                .unwrap_or(0)
        };
        let p = self.sibling_queued.remove(at)?;
        self.record_compiling(worker, &p);
        self.active_bg.push(worker);
        p.queue_state.store(MAKING, Ordering::Release);
        Some(p)
    }

    #[cfg(test)]
    fn pop(&mut self, worker: usize) -> Option<(Arc<Pending>, bool)> {
        if let Some(p) = self.pop_requested_blocking(worker).or_else(|| self.pop_requested(worker)) {
            return Some((p, true));
        }
        self.pop_queued(worker)
            .or_else(|| self.pop_sibling(worker))
            .map(|p| (p, false))
    }

    /// The first queued graphics pipeline none of whose shaders another
    /// worker is compiling for the first time, within [`GRAPHICS_SCAN`] of
    /// the front; else the front one. The host driver compiles each new
    /// shader at the pipeline it first comes with and reuses it whatever
    /// the partner or state (NVIDIA, cold cache: 5.0 s for a pipeline with
    /// a new mesh and pixel shader, 37 ms with both compiled), and the title
    /// creates a material's variants one after another. Taken in order, 12
    /// workers started 5,943 of the world load's 22,882 pipelines while one
    /// of their shaders was being compiled elsewhere, and the driver compiled
    /// it again: 8,354 s of process time; 7 such starts and 7,164 s (-14 %)
    /// with this (2,000 of them: 1,151-1,177 s against 856-907 s).
    /// Only the order changes, never what is made.
    fn pop_graphics(&mut self) -> Option<Arc<Pending>> {
        // A queued entry can have been asked for since, and claimed.
        while self.queued.front().is_some_and(|p| p.queue_state.load(Ordering::Relaxed) != QUEUED) {
            self.queued.pop_front();
        }
        let compiling = &self.compiling;
        let at = if compiling.is_empty() {
            0
        } else {
            self.queued
                .iter()
                .take(GRAPHICS_SCAN)
                .position(|p| {
                    p.queue_state.load(Ordering::Relaxed) == QUEUED
                        && !p.stage_keys().any(|k| compiling.contains(&k))
                })
                .unwrap_or(0)
        };
        self.queued.remove(at)
    }
}

static QUEUE: LazyLock<Mutex<Queue>> = LazyLock::new(|| Mutex::new(Queue::new()));
static AVAILABLE: Condvar = Condvar::new();
/// Wakes dedicated NORMAL-priority urgent workers servicing live gameplay `REQUESTED` PSOs.
static URGENT_AVAILABLE: Condvar = Condvar::new();
static URGENT_WORKERS: AtomicU64 = AtomicU64::new(0);

/// `XIAOHU_TEST_COLD_PIPELINES=<N>` (test only, unset: none): of every `N`
/// graphics pipelines one is never made ahead, so that a walk through known
/// places meets pipelines nobody has made, as a player's first walk does. It is
/// made when a draw asks for it, and kept on disk from then on as any other:
/// runs that are to be compared begin with the same cache folder.
fn test_cold_share() -> Option<u8> {
    static SHARE: OnceLock<Option<u8>> = OnceLock::new();
    *SHARE.get_or_init(|| {
        let share = parse_cold_share(std::env::var("XIAOHU_TEST_COLD_PIPELINES").ok().as_deref());
        if let Some(of) = share {
            tracing::warn!(of, "test: one graphics pipeline of this many is only made when a draw asks (XIAOHU_TEST_COLD_PIPELINES)");
        }
        share
    })
}

fn parse_cold_share(value: Option<&str>) -> Option<u8> {
    value?.trim().parse::<u8>().ok().filter(|of| (2..=64).contains(of))
}

/// Whether the pipeline with this key (hexadecimal) is one of those.
fn left_cold(key: &str, share: Option<u8>) -> bool {
    share.is_some_and(|of| {
        key.get(..2).and_then(|byte| u8::from_str_radix(byte, 16).ok()).is_some_and(|byte| byte % of == 0)
    })
}

// Prefetch can be urgent without a draw. A memory retry must always
// be allowed back in, even if the original request was speculative.
fn defer_cold(p: &Pending, share: Option<u8>) -> bool {
    share.is_some() && !p.computes() && p.asked.load(Ordering::Acquire) == u64::MAX
        && !p.try_again.load(Ordering::Acquire) && left_cold(&p.key, share)
}

// With no pool, a listed maker can still be releasing this pipeline.
// Serialize with its unasked check, then make without holding QUEUE.
fn claim_inline(p: &Pending) -> bool {
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    !defer_cold(p, test_cold_share())
        && p.queue_state.compare_exchange(NOT_QUEUED, MAKING, Ordering::AcqRel, Ordering::Acquire).is_ok()
}

/// Queues `p`, or puts it ahead of the queued for a draw that asks. Queue
/// changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    // Fast-path without locking `QUEUE`:
    // - For background `QUEUED`: skip if already queued/requested/making.
    // - For `REQUESTED`: skip once `asked_queued` confirms a previous call
    //   already synchronized `p.asked != u64::MAX` under `QUEUE.lock()` (so no
    //   worker in `Pending::make` can release `p` and reset `queue_state` back
    //   to `NOT_QUEUED` anymore).
    if priority != REQUESTED {
        if p.queue_state.load(Ordering::Acquire) >= priority {
            return;
        }
    } else if p.asked_queued.load(Ordering::Acquire)
        && p.queue_state.load(Ordering::Acquire) >= REQUESTED
    {
        return;
    }
    if !workers() {
        if claim_inline(p) {
            p.make(None);
        }
        return;
    }
    let cold_smooth = crate::perf_flags::cold_smooth();
    let blocking = cold_smooth
        && priority == REQUESTED
        && (!p.can_compile_drop()
            || p.waited.load(Ordering::Relaxed)
            || super::blobs::warm_map_hit(&p.key));
    let first_use_place = if priority == QUEUED {
        classify_first_use_pending(p)
    } else {
        FirstUsePlacement::None
    };
    let boot = cold_smooth
        && priority == QUEUED
        && first_use_place == FirstUsePlacement::None
        && is_boot_priority_pending(p);
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let shaders_before = p.new_shaders.load(Ordering::Relaxed);
    let pushed = queue.push_with_first_use(p, priority, blocking, boot, first_use_place);
    if priority == REQUESTED && p.asked.load(Ordering::Relaxed) != u64::MAX {
        p.asked_queued.store(true, Ordering::Release);
    }
    if let Some(new) = pushed {
        if blocking {
            COLD_BLOCKING_ROUTED.fetch_add(1, Ordering::Relaxed);
        } else if boot && new {
            COLD_BOOT_PRIORITIZED.fetch_add(1, Ordering::Relaxed);
        }
        if new {
            match first_use_place {
                FirstUsePlacement::Boot(_) => {
                    super::first_use::STAT_BOOT_QUEUED.fetch_add(1, Ordering::Relaxed);
                }
                FirstUsePlacement::Compute => {
                    super::first_use::STAT_COMPUTE_PRIORITIZED.fetch_add(1, Ordering::Relaxed);
                }
                FirstUsePlacement::Draw(_) => {
                    super::first_use::STAT_DRAW_ORDERED.fetch_add(1, Ordering::Relaxed);
                }
                FirstUsePlacement::None => {}
            }
            let added = p.new_shaders.load(Ordering::Relaxed).saturating_sub(shaders_before);
            WAITING_SHADERS.fetch_add(added, Ordering::Relaxed);
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        if priority == REQUESTED && URGENT_WORKERS.load(Ordering::Relaxed) > 0 {
            if blocking {
                URGENT_AVAILABLE.notify_all();
            } else {
                URGENT_AVAILABLE.notify_one();
            }
            if URGENT_AT_WORK.load(Ordering::Relaxed) {
                wake_helpers();
            }
        } else {
            AVAILABLE.notify_one();
            if (HOLD.load(Ordering::Relaxed) || AT_PHASES.load(Ordering::Relaxed))
                && URGENT_WORKERS.load(Ordering::Relaxed) > 0
            {
                URGENT_AVAILABLE.notify_one();
            }
        }
    }
}

/// Hands `p`, refused for want of memory, to the workers once more
/// ([`refused::tick`]). False if it could not be.
fn try_again(p: &Arc<Pending>) -> bool {
    if !workers() {
        p.try_again.store(true, Ordering::Release);
        p.make(None);
        return true;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let shaders_before = p.new_shaders.load(Ordering::Relaxed);
    if !queue.push_again(p) {
        return false;
    }
    let added = p.new_shaders.load(Ordering::Relaxed).saturating_sub(shaders_before);
    WAITING_SHADERS.fetch_add(added, Ordering::Relaxed);
    PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
    AVAILABLE.notify_one();
    true
}

/// Where the urgent workers' ids in [`Queue::compiling`] begin (background
/// workers use `0..while_held`).
const URGENT_WORKER_BASE: usize = 1 << 16;

/// The next pipeline for urgent worker `slot`; `None`: it leaves
/// ([`Stay`]).
fn next_urgent(slot: usize) -> Option<(Arc<Pending>, bool, bool)> {
    let worker = URGENT_WORKER_BASE + slot;
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    urgent_is_back(slot);
    loop {
        if queue.done(worker)
            && crate::commit_pressure::current() != crate::commit_pressure::CommitPressure::Normal
        {
            AVAILABLE.notify_one();
        }
        if leaves(slot, STAY.urgent.load(Ordering::Relaxed), still_starting()) {
            // It may have taken the only wake for what a draw asks for.
            URGENT_AVAILABLE.notify_one();
            return None;
        }
        if let Some(p) = queue.pop_requested_blocking(worker) {
            urgent_takes(slot, &queue);
            return Some((p, true, false));
        }
        let hold_or_phases = HOLD.load(Ordering::Relaxed) || AT_PHASES.load(Ordering::Relaxed);
        let cold_smooth = crate::perf_flags::cold_smooth();
        let urgent_total = URGENT_WORKERS.load(Ordering::Relaxed);
        if urgent_may_pop_droppable(
            cold_smooth,
            urgent_total,
            URGENT_DROPPABLE_BUSY.load(Ordering::Acquire),
            hold_or_phases,
        ) {
            if let Some(p) = queue.pop_requested(worker) {
                let took_droppable = cold_smooth && !hold_or_phases && urgent_total >= 2;
                if took_droppable {
                    URGENT_DROPPABLE_BUSY.fetch_add(1, Ordering::Relaxed);
                }
                urgent_takes(slot, &queue);
                return Some((p, true, took_droppable));
            }
        } else if !queue.requested.is_empty() {
            COLD_RESERVED_URGENT_HOLDS.fetch_add(1, Ordering::Relaxed);
        }
        let others = WORKERS.load(Ordering::Relaxed) > urgent_total;
        if hold_or_phases && !leaves_the_list(hold_priority(), AT_PHASES.load(Ordering::Relaxed), others) {
            let bg_cap = background_cap_for_pressure(
                WORKERS.load(Ordering::Relaxed) as usize,
                crate::commit_pressure::current(),
            );
            if let Some(p) = queue
                .pop_queued_capped(worker, bg_cap)
                .or_else(|| queue.pop_sibling_capped(worker, bg_cap))
            {
                urgent_takes(slot, &queue);
                return Some((p, false, false));
            }
        }
        queue = URGENT_AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

/// Whether the urgent workers, always at normal priority, leave what nobody asked
/// for to the background ones: with [`HoldPriority::Menu`] until the title waits for
/// all of it ([`AT_PHASES`], which wakes them), if there are `others` to make it.
fn leaves_the_list(hold: HoldPriority, at_phases: bool, others: bool) -> bool {
    hold == HoldPriority::Menu && !at_phases && others
}

/// Pure predicate deciding whether a background worker may pop a speculative
/// sibling pipeline now: allowed during startup/phase barrier (`hold_or_phases`),
/// or in play ONLY when no draw-waiting work (`requested`, urgent worker, or
/// blocked title waiter) is active.
fn may_pop_sibling(
    hold_or_phases: bool,
    requested_non_empty: bool,
    urgent_busy: u64,
    done_waiters: u64,
) -> bool {
    hold_or_phases || (!requested_non_empty && urgent_busy == 0 && done_waiters == 0)
}

/// Maximum concurrent speculative background pipeline compiles allowed under
/// OS commit pressure. `REQUESTED` (drawn/waited) pipelines are never capped.
fn background_cap_for_pressure(
    steady: usize,
    pressure: crate::commit_pressure::CommitPressure,
) -> usize {
    match pressure {
        crate::commit_pressure::CommitPressure::Normal => usize::MAX,
        crate::commit_pressure::CommitPressure::Tight => steady.max(1).div_ceil(2),
        crate::commit_pressure::CommitPressure::Critical => 1,
    }
}

/// Wakes background pipeline workers parked under commit-pressure throttling
/// once pressure eases (`crate::commit_pressure::note`).
pub(crate) fn wake_workers() {
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    AVAILABLE.notify_all();
    URGENT_AVAILABLE.notify_all();
}

fn next_for_worker(index: usize, steady: usize, warm_extra: bool) -> Option<(Arc<Pending>, bool)> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if queue.done(index)
            && crate::commit_pressure::current() != crate::commit_pressure::CommitPressure::Normal
        {
            AVAILABLE.notify_one();
        }
        let hold_or_phases = HOLD.load(Ordering::Acquire) || AT_PHASES.load(Ordering::Acquire);
        if leaves(index, steady, warming_up() || AT_PHASES.load(Ordering::Acquire)) {
            // This retiring extra worker may have consumed the only wake for a queued job.
            AVAILABLE.notify_one();
            return None;
        }
        if leaves(index, STAY.background.load(Ordering::Relaxed), still_starting()) {
            AVAILABLE.notify_one();
            return None;
        }
        if warm_extra && super::blobs::uncached_creations() > WARM_SCALE_UNCACHED_LIMIT {
            // This retiring worker may have consumed the only wake for a queued job.
            AVAILABLE.notify_one();
            static LOGGED_COLD: AtomicBool = AtomicBool::new(false);
            if !LOGGED_COLD.swap(true, Ordering::Relaxed) {
                tracing::info!(
                    uncached = super::blobs::uncached_creations(),
                    limit = WARM_SCALE_UNCACHED_LIMIT,
                    "host pipeline workers (XIAOHU_WARM_WORKERS_SCALE): cache proved cold; retiring extra warm-start workers"
                );
            }
            return None;
        }
        let bg_cap = background_cap_for_pressure(steady, crate::commit_pressure::current());
        // During active gameplay, leave `REQUESTED` PSOs to the dedicated
        // NORMAL-priority urgent workers (2-4 threads) so 12-24 background
        // workers do not convoy on D3D12/driver PSO creation locks.
        let use_urgent_only = left_to_urgent_workers(
            URGENT_WORKERS.load(Ordering::Relaxed),
            hold_or_phases,
            INTEL_WAITED.load(Ordering::Relaxed),
        );
        let use_urgent_only =
            left_to_the_urgent_one(use_urgent_only, STAY.one_urgent(), URGENT_AT_WORK.load(Ordering::Relaxed));
        let popped = if use_urgent_only {
            queue.pop_queued_capped(index, bg_cap).map(|p| (p, false))
        } else {
            queue
                .pop_requested_blocking(index)
                .or_else(|| queue.pop_requested(index))
                .map(|p| (p, true))
                .or_else(|| queue.pop_queued_capped(index, bg_cap).map(|p| (p, false)))
        };
        if let Some((p, is_requested)) = popped {
            p.maker.store(worker_id(index), Ordering::SeqCst);
            return Some((p, is_requested));
        }
        if queue.has_live_siblings() && queue.active_bg.len() < bg_cap {
            if may_pop_sibling(
                hold_or_phases,
                !queue.requested.is_empty() || !queue.requested_blocking.is_empty(),
                URGENT_BUSY.load(Ordering::Relaxed),
                DONE_WAITERS.load(Ordering::Relaxed),
            ) {
                if let Some(p) = queue.pop_sibling_capped(index, bg_cap) {
                    p.maker.store(worker_id(index), Ordering::SeqCst);
                    return Some((p, false));
                }
            } else {
                SIBLING_YIELDED.fetch_add(1, Ordering::Relaxed);
                let (g, _) = AVAILABLE
                    .wait_timeout(queue, Duration::from_millis(25))
                    .unwrap_or_else(|e| e.into_inner());
                queue = g;
                continue;
            }
        }
        queue = AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

/// Physical-RAM ceiling on concurrent pipeline compile workers: prevents
/// 400–600 MB/worker driver compiler pagefile thrashing on 16–32 GB systems.
fn ram_worker_cap(total_phys: Option<u64>) -> usize {
    const GIB_16_5: u64 = (16 << 30) + (512 << 20);
    const GIB_24_5: u64 = (24 << 30) + (512 << 20);
    const GIB_32_5: u64 = (32 << 30) + (512 << 20);
    const GIB_64_5: u64 = (64 << 30) + (512 << 20);
    match total_phys {
        Some(total) if total > 0 && total <= GIB_16_5 => 4,
        Some(total) if total > 0 && total <= GIB_24_5 => 6,
        Some(total) if total > 0 && total <= GIB_32_5 => 12,
        Some(total) if total > 0 && total <= GIB_64_5 => 16,
        Some(total) if total > GIB_64_5 => 24,
        _ => 8,
    }
}

const WORKER_ENV_VARS: [&str; 6] = [
    "XIAOHU_PIPELINE_WORKERS",
    "VICTORY_PIPELINE_WORKERS",
    "XIAOHU_PRELOAD_THREADS",
    "VICTORY_PRELOAD_THREADS",
    "XIAOHU_PRELOAD_CPU",
    "VICTORY_PRELOAD_CPU",
];

/// Returns the first non-blank (trimmed) environment value from `vars`,
/// skipping unset, empty, or whitespace-only entries so blank overrides do not
/// block fallback aliases or settings.
fn first_non_blank_env(vars: &[&str], mut get: impl FnMut(&str) -> Option<String>) -> Option<String> {
    for var in vars {
        if let Some(val) = get(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// The asked-for worker count's text: the worker variables', else the
/// settings file's `preload_threads` ([`worker_value`]).
fn worker_env_val() -> Option<String> {
    let env = first_non_blank_env(&WORKER_ENV_VARS, |var| std::env::var(var).ok());
    worker_value(env, worker_count_is_for_play, configured_preload_threads())
}

/// [`resolve_worker_value`], but a count of the launcher's own (`ours`,
/// [`worker_count_is_for_play`]) stands back behind the player's `setting`.
fn worker_value(env: Option<String>, ours: impl FnOnce() -> bool, setting: Option<&str>) -> Option<String> {
    let players = setting.is_some_and(names_worker_count) && ours();
    resolve_worker_value(env.filter(|_| !players), setting)
}

/// Whether the player chose the worker count: by a variable that is not
/// the launcher's own (`ours`), or in the settings file.
fn chosen_by_player(env: bool, ours: impl FnOnce() -> bool, setting: Option<&str>) -> bool {
    setting.is_some_and(names_worker_count) || (env && !ours())
}

fn worker_count_by_player() -> bool {
    let env = first_non_blank_env(&WORKER_ENV_VARS, |var| std::env::var(var).ok());
    chosen_by_player(env.is_some(), worker_count_is_for_play, configured_preload_threads())
}

/// `XIAOHU_AMD_CAP_LAUNCHER` (alias `VICTORY_AMD_CAP_LAUNCHER`), off by
/// default: AMD's limit of compile threads also holds for the count the
/// launcher sets by itself.
fn amd_cap_launcher() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_AMD_CAP_LAUNCHER", "VICTORY_AMD_CAP_LAUNCHER").unwrap_or(false)
    })
}

/// Whether AMD's limit (`cap`, `XIAOHU_AMD_WORKER_CAP`) holds in the game: not
/// against a count the player chose (`by_player`) or forces, and against the
/// launcher's own (`named`, and not the player's) only with `launcher_too`.
fn amd_limit_holds(cap: bool, forced: bool, by_player: bool, named: bool, launcher_too: bool) -> bool {
    cap && !forced && !by_player && (!named || launcher_too)
}

fn amd_limit() -> bool {
    amd_limit_holds(
        crate::amdgen::amd_worker_cap(),
        worker_count_forced(),
        worker_count_by_player(),
        worker_env_val().is_some(),
        amd_cap_launcher(),
    )
}

/// Whether `value` names a worker count for [`parse_worker_env`]: a mode
/// (`low`, `medium`/`med`, `high`, `max`/`full`) or a number.
fn names_worker_count(value: &str) -> bool {
    let v = value.trim().to_ascii_lowercase();
    matches!(v.as_str(), "low" | "medium" | "med" | "high" | "max" | "full") || v.parse::<usize>().is_ok()
}

/// The environment's value where it names a count; else the settings file's
/// `preload_threads` where that names one; else the environment's value as
/// it was (an unrecognised word keeps the default count, as before).
fn resolve_worker_value(env: Option<String>, setting: Option<&str>) -> Option<String> {
    if env.as_deref().is_some_and(names_worker_count) {
        return env;
    }
    match setting.filter(|s| names_worker_count(s)) {
        Some(s) => Some(s.trim().to_owned()),
        None => env,
    }
}

fn worker_count_forced() -> bool {
    first_non_blank_env(
        &["XIAOHU_PIPELINE_WORKERS_FORCE", "VICTORY_PIPELINE_WORKERS_FORCE"],
        |var| std::env::var(var).ok(),
    )
    .is_some_and(|v| v == "1")
}

/// Opt-in override allowing concurrent PSO compilation on Intel adapters
/// (`XIAOHU_INTEL_WORKER_CAP=1`, `XIAOHU_INTEL_PARALLEL_PSO=1` /
/// `VICTORY_INTEL_PARALLEL_PSO=1`, or `XIAOHU_PIPELINE_WORKERS_FORCE=1`).
fn intel_parallel_pso_override() -> bool {
    worker_count_forced()
        || crate::intelgen::intel_worker_cap()
        || first_non_blank_env(
            &["XIAOHU_INTEL_PARALLEL_PSO", "VICTORY_INTEL_PARALLEL_PSO"],
            |var| std::env::var(var).ok(),
        )
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "on"))
}

/// Maximum concurrent PSO workers on Intel when [`crate::intelgen::intel_worker_cap`]
/// asks for several (`igc-default64.dll` can use up to ~2 GiB per concurrent compile):
/// 2 on integrated UMA GPUs, 3 on `<= 16 GiB`, 4 on `<= 24 GiB`, and 6 above
/// 24 GiB or when RAM is unknown. It also bounds a count asked for by name
/// (`XIAOHU_PRELOAD_THREADS`, which the launcher sets to 4 on a PC with 16 GB);
/// only `XIAOHU_PIPELINE_WORKERS_FORCE=1` goes past it.
fn intel_ram_worker_cap(ram_gib: Option<u64>, uma: bool) -> usize {
    if uma {
        return 2;
    }
    match ram_gib {
        Some(g) if g <= 16 => 3,
        Some(g) if g <= 24 => 4,
        _ => 6,
    }
}

/// Bounds `(bg_workers, urgent_workers)` so total live parallel Intel PSO
/// workers (`bg + urgent`) stay within `cap` when `XIAOHU_INTEL_WORKER_CAP=1`
/// is active, keeping at least 1 background worker.
fn bound_intel_parallel_pool(bg: usize, urgent: usize, cap: usize) -> (usize, usize) {
    let cap = cap.max(1);
    let urgent_cap = (if cap <= 3 { 1usize } else { 2 }).min(cap.saturating_sub(1));
    let bounded_urgent = urgent.min(urgent_cap);
    let bounded_bg = bg.min(cap.saturating_sub(bounded_urgent).max(1)).max(1);
    (bounded_bg, bounded_urgent)
}

/// True once [`workers`] has serialized live PSO compilation to a single worker
/// for Intel GPUs (prevents title threads from compiling concurrently in `claim`).
static INTEL_SERIALIZED: AtomicBool = AtomicBool::new(false);

/// Whether pipeline creations are serialized one at a time on the active host
/// (either Intel's default single-worker serialization or an explicit 1-worker config).
pub(crate) fn pipelines_serialized() -> bool {
    if INTEL_SERIALIZED.load(Ordering::Acquire) {
        return true;
    }
    if crate::intelgen::is_intel_host() && !intel_parallel_pso_override() {
        return true;
    }
    let logical = xiaohu_core::sim_pc::logical_processors(4);
    let total_phys = host_memory_status().map(|(total, _, _)| total);
    let env_val = worker_env_val();
    let force = worker_count_forced();
    let (bg, _) = resolve_worker_count_for(logical, env_val.as_deref(), total_phys, force);
    bg <= 1
}

/// Resolves `(bg_workers, urgent_workers, intel_serialized)` for [`workers`].
///
/// Intel's DXIL compiler (`igc-default64.dll`) crashes (`0xC0000409` /
/// `0xC0000005`) under concurrent PSO compilation. Unless explicitly overridden
/// by env var, Intel adapters serialize compilation to `1` background worker
/// and `0` urgent workers (with urgent `REQUESTED` PSOs routed straight to the
/// front of the single worker's queue). Explicit single-worker configs (`bg == 1`)
/// likewise spawn `0` urgent workers so serialization is honored.
fn resolve_worker_pool(
    bg_workers: usize,
    low_ram: bool,
    is_intel: bool,
    allow_intel_parallel: bool,
) -> (usize, usize, bool) {
    if is_intel && !allow_intel_parallel {
        return (1, 0, true);
    }
    let bg = bg_workers.max(1);
    let urgent = if bg <= 1 {
        0
    } else if low_ram {
        2
    } else {
        4
    };
    (bg, urgent, false)
}

fn parse_worker_env(default_workers: usize, logical: usize, env_val: Option<&str>) -> usize {
    match env_val.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("low") => (logical / 4).max(1),
        Some("medium" | "med") => (logical / 2).max(2),
        Some("high") => (logical * 3 / 4).clamp(2, 24),
        Some("max" | "full") => logical.clamp(2, 32),
        Some(n) => n
            .parse::<usize>()
            .ok()
            .map(|v| v.clamp(1, 32))
            .unwrap_or(default_workers),
        None => default_workers,
    }
}

/// Resolves `(workers, clamped_from)` for [`worker_count`] given logical CPU
/// count, optional env override, total physical RAM, and explicit force flag.
fn resolve_worker_count_for(
    logical: usize,
    env_val: Option<&str>,
    total_phys: Option<u64>,
    force: bool,
) -> (usize, Option<usize>) {
    let low_ram = total_phys.is_some_and(|total| total > 0 && total < (20 << 30));
    let default_workers = if low_ram {
        (logical / 2).clamp(2, 8)
    } else {
        (logical * 3 / 4).clamp(2, 24)
    };
    let raw = parse_worker_env(default_workers, logical, env_val);
    if force {
        return (raw, None);
    }
    let ram_cap = ram_worker_cap(total_phys);
    let capped = raw.min(ram_cap).max(1);
    let clamped_from = (capped < raw).then_some(raw);
    (capped, clamped_from)
}

/// How many background workers make pipelines: capped by physical RAM
/// (`<=16.5 GiB -> 4`, `<=24.5 GiB -> 6`, `<=32.5 GiB -> 12`,
/// `<=64.5 GiB -> 16`, `>64.5 GiB -> 24`) unless
/// `VICTORY_PIPELINE_WORKERS_FORCE=1` is set (paired with 2–4 NORMAL-priority
/// urgent workers that also help drain startup/batch-2 warmup during
/// `HOLD || AT_PHASES`), and serialized to `1` on Intel adapters unless
/// explicitly overridden.
fn worker_count() -> usize {
    static COUNT: OnceLock<usize> = OnceLock::new();
    *COUNT.get_or_init(|| {
        let logical = xiaohu_core::sim_pc::logical_processors(4);
        let total_phys = host_memory_status().map(|(total, _, _)| total);
        let env_val = worker_env_val();
        let force = worker_count_forced();
        let ram_cap = ram_worker_cap(total_phys);
        let (mut workers, clamped_from) =
            resolve_worker_count_for(logical, env_val.as_deref(), total_phys, force);
        if crate::intelgen::is_intel_host() && !intel_parallel_pso_override() {
            tracing::info!(
                requested_workers = workers,
                workers = 1,
                urgent_workers = 0,
                "host pipeline workers: Intel adapter detected; serializing PSO compilation to 1 worker / 0 urgent workers to avoid igc-default64.dll concurrent compile crashes (XIAOHU_INTEL_WORKER_CAP=1 compiles several at a time, as memory allows)"
            );
            workers = 1;
        } else if crate::intelgen::is_intel_host() && crate::intelgen::intel_worker_cap() && !force {
            let ram_gib = total_phys.map(|b| b >> 30);
            let uma = crate::host::host_is_uma();
            let cap = intel_ram_worker_cap(ram_gib, uma);
            if workers > cap {
                tracing::info!(
                    requested_workers = workers,
                    workers = cap,
                    ram_gib = ?ram_gib,
                    uma,
                    "host pipeline workers: Intel RAM/UMA parallel cap active (XIAOHU_INTEL_WORKER_CAP=1)"
                );
                workers = cap;
            }
        } else if amd_limit() && workers > 8 {
            tracing::info!(
                requested_workers = workers,
                workers = 8,
                "host pipeline workers: AMD adapter cap active (max 8 workers by default; set XIAOHU_AMD_WORKER_CAP=0 or XIAOHU_PRELOAD_THREADS to override)"
            );
            workers = 8;
        } else if env_val.is_some()
            && let Some(requested) = clamped_from
        {
            tracing::info!(
                requested,
                workers,
                ram_cap,
                "host pipeline workers: capped by physical RAM (set VICTORY_PIPELINE_WORKERS_FORCE=1 to override)"
            );
        }
        tracing::info!(
            workers,
            ram_cap,
            low_ram = is_low_ram_host(),
            "host pipeline workers: started"
        );
        workers
    })
}

/// The most offline `preload` workers on a PC with 12 to 20 GiB.
const LOW_RAM_PRELOAD_WORKERS: usize = 8;

/// Offline `preload` workers on a PC with 12 to 20 GiB: two thirds of its
/// logical processors, 8 at most. The game is not running then, and
/// [`pace_worker_compile`] holds all but one back when free memory gets short.
/// Past one worker a core a build gains little (8 cores, 16 threads: 41
/// pipelines a second with 4 workers, 74 with 8, 85 with 16).
fn low_ram_preload_workers(logical: usize, total_phys: u64) -> usize {
    let before = (logical / 2).clamp(1, ram_worker_cap(Some(total_phys)));
    if total_phys < (12 << 30) { before } else { (logical * 2 / 3).min(LOW_RAM_PRELOAD_WORKERS).max(before) }
}

/// Default worker count for offline `preload`: uses every logical CPU (up to 32)
/// on `>= 24 GiB` RAM hosts (offline preload already runs at `BELOW_NORMAL`
/// process and thread priority so Windows preempts it immediately for interactive
/// apps), scales conservatively on `20..24 GiB`, and takes
/// [`low_ram_preload_workers`] on `< 20 GiB` low-RAM hosts.
fn default_preload_workers(logical: usize, total_phys: Option<u64>) -> usize {
    if let Some(total) = total_phys.filter(|&total| total > 0 && total < (20 << 30)) {
        low_ram_preload_workers(logical, total)
    } else if total_phys.is_some_and(|total| total >= (24 << 30)) {
        logical.clamp(1, 32)
    } else {
        (logical * 3 / 4).clamp(1, 24)
    }
}

/// Worker ceiling for archive-backed offline preload (`XIAOHU_ARCHIVE_PRECOMPILE`)
/// so the standalone shader-preparation pass stays under roughly half of
/// physical RAM. Reuses [`ram_worker_cap`] and tightens hosts under 12 GiB where
/// `ram_worker_cap` floors at 4. From 12 GiB on it is at least the
/// [`LOW_RAM_PRELOAD_WORKERS`] an offline build without the archive takes there:
/// a compile was seen to take far less than the 1 GiB reckoned below (16 at once
/// stayed within about 2.5 GiB), and under 20 GiB [`pace_worker_compile`] holds
/// workers back when free memory gets short.
fn archive_preload_worker_cap(total_phys: Option<u64>) -> usize {
    let base = ram_worker_cap(total_phys);
    match total_phys {
        Some(total) if total > 0 => {
            // Budget ~1.5 GiB for D3D12 host + extracted archive shaders + pins
            // and ~1 GiB peak driver-compiler commit per worker to stay under
            // half of physical RAM.
            let half_mib = (total >> 20) / 2;
            let per_worker = half_mib.saturating_sub(1536) / 1024;
            let half_ram_workers = (per_worker as usize).max(1);
            let least = if total < (12 << 30) { 1 } else { LOW_RAM_PRELOAD_WORKERS };
            base.min(half_ram_workers).max(least)
        }
        _ => base,
    }
}

/// Resolves `(workers, clamped_from, effective_cap)` for offline `preload`.
///
/// When `archive_on` is false, preserves the stock offline preload policy
/// (only `< 20 GiB` low-RAM hosts are capped by [`ram_worker_cap`] unless
/// forced). When `archive_on` is true (`XIAOHU_ARCHIVE_PRECOMPILE`), caps all
/// hosts by [`archive_preload_worker_cap`] unless `force` is set so standalone
/// cold archive preparation stays under roughly half of physical RAM.
fn resolve_preload_workers_for(
    logical: usize,
    env_val: Option<&str>,
    total_phys: Option<u64>,
    force: bool,
    archive_on: bool,
) -> (usize, Option<usize>, usize) {
    let default_workers = default_preload_workers(logical, total_phys);
    let low_ram = total_phys.is_some_and(|total| total > 0 && total < (20 << 30));
    let ram_cap = if archive_on {
        archive_preload_worker_cap(total_phys)
    } else if low_ram {
        ram_worker_cap(total_phys).max(default_workers)
    } else {
        ram_worker_cap(total_phys)
    };
    let raw = parse_worker_env(default_workers, logical, env_val);
    let should_cap = !force && (archive_on || low_ram);
    let workers = if should_cap {
        raw.min(ram_cap).max(1)
    } else {
        raw
    };
    let clamped_from = (workers < raw).then_some(raw);
    (workers, clamped_from, ram_cap)
}

/// Whether the worker count in the environment was set by the launcher
/// (`XIAOHU_WORKERS_BY_LAUNCHER=1`) or the 16 GB profile, not by the player.
fn worker_count_is_for_play() -> bool {
    use xiaohu_core::config::{EnvSource, env_source_any};
    std::env::var("XIAOHU_WORKERS_BY_LAUNCHER").is_ok_and(|v| v.trim() == "1")
        || matches!(env_source_any(&WORKER_ENV_VARS), EnvSource::Profile)
}

/// Worker count for offline `preload`: honors a player's worker env vars
/// identically to [`worker_count`], otherwise uses [`default_preload_workers`],
/// caps `<20 GiB` low-RAM hosts by [`ram_worker_cap`] (and all hosts by
/// [`archive_preload_worker_cap`] when `archive_on`) unless forced, and
/// serializes to `1` on Intel adapters unless explicitly overridden.
fn preload_worker_counts(archive_on: bool) -> (usize, usize) {
    let logical = xiaohu_core::sim_pc::logical_processors(4);
    let total_phys = host_memory_status().map(|(total, _, _)| total);
    // The launcher's and the 16 GB profile's counts are for the running game:
    // they keep processors free for it. Here nothing else runs.
    let env_val = if worker_count_is_for_play() {
        resolve_worker_value(None, configured_preload_threads())
    } else {
        worker_env_val()
    };
    let force = worker_count_forced();
    let (mut workers, clamped_from, ram_cap) =
        resolve_preload_workers_for(logical, env_val.as_deref(), total_phys, force, archive_on);
    if archive_on
        && let Some(requested) = clamped_from
    {
        let total_ram_mb = total_phys.map_or(0, |t| t >> 20);
        tracing::info!(
            requested,
            workers,
            ram_cap,
            total_ram_mb,
            "offline preload workers (XIAOHU_ARCHIVE_PRECOMPILE): capped to stay under ~half of physical RAM (set XIAOHU_PIPELINE_WORKERS_FORCE=1 to override)"
        );
        if total_ram_mb > 0 {
            println!(
                "[preload] memory cap: using {workers} workers (capped from {requested} to stay under ~half of {:.0} GB RAM)",
                total_ram_mb as f64 / 1024.0
            );
        }
    }
    if crate::intelgen::is_intel_host() && !intel_parallel_pso_override() {
        tracing::info!(
            requested_workers = workers,
            workers = 1,
            "offline preload workers: Intel adapter detected; serializing PSO compilation to 1 worker to avoid igc-default64.dll concurrent compile crashes (XIAOHU_INTEL_WORKER_CAP=1 compiles several at a time, as memory allows)"
        );
        return offline_worker_counts(workers, true);
    } else if crate::intelgen::is_intel_host() && crate::intelgen::intel_worker_cap() && !force {
        let ram_gib = total_phys.map(|b| b >> 30);
        let uma = crate::host::host_is_uma();
        let cap = intel_ram_worker_cap(ram_gib, uma);
        if prepare_watch::quick_first() {
            // The memory of the cap is what the largest programs take: only they are held to it
            // (`prepare_watch::Watch`). Translating is no work of the driver's at all.
            let native = prepare_watch::threads_for(cap, workers);
            tracing::info!(
                translate = workers,
                workers = native,
                giants_at_a_time = cap,
                ram_gib = ?ram_gib,
                uma,
                "offline preload workers: quick programs first (XIAOHU_PREPARE_QUICK_FIRST)"
            );
            return (workers.clamp(1, 32), native);
        }
        if workers > cap {
            tracing::info!(
                requested_workers = workers,
                workers = cap,
                ram_gib = ?ram_gib,
                uma,
                "offline preload workers: Intel RAM/UMA parallel cap active (XIAOHU_INTEL_WORKER_CAP=1)"
            );
            workers = cap;
        }
    } else if env_val.is_none() && !force && crate::amdgen::amd_worker_cap() && workers > 8 {
        tracing::info!(
            requested_workers = workers,
            workers = 8,
            "offline preload workers: AMD adapter cap active (max 8 workers by default; set XIAOHU_AMD_WORKER_CAP=0 or XIAOHU_PRELOAD_THREADS to override)"
        );
        workers = 8;
    }
    tracing::info!(
        workers,
        ram_cap,
        archive_on,
        low_ram = is_low_ram_host(),
        "offline preload workers: configured"
    );
    offline_worker_counts(workers, false)
}

fn offline_worker_counts(workers: usize, serialize_native: bool) -> (usize, usize) {
    let workers = workers.clamp(1, 32);
    (workers, if serialize_native { 1 } else { workers })
}

/// Total workers desired while the title is held at its menu ([`holding_input`]):
/// one per logical processor up to 24, capped by physical RAM ([`ram_worker_cap`])
/// and never below `steady`.
fn hold_workers_for(logical: usize, total_phys: Option<u64>, steady: usize) -> usize {
    logical
        .clamp(2, 24)
        .min(ram_worker_cap(total_phys))
        .max(steady)
}

/// With `XIAOHU_FEW_CORES_COMPILERS` on a PC with few cores
/// (`xiaohu_core::few_cores`): how many urgent and how many background workers
/// stay in play. `usize::MAX`: all, as everywhere else. Written once, before
/// the first worker starts.
struct Stay {
    urgent: AtomicUsize,
    background: AtomicUsize,
}

static STAY: Stay = Stay {
    urgent: AtomicUsize::new(usize::MAX),
    background: AtomicUsize::new(usize::MAX),
};

/// The one urgent worker of such a PC makes a pipeline now. Written and read
/// under the queue's lock.
static URGENT_AT_WORK: AtomicBool = AtomicBool::new(false);

impl Stay {
    /// Whether the background workers take what a draw asks for too while the
    /// urgent one works: there is only one ([`URGENT_AT_WORK`]).
    fn one_urgent(&self) -> bool {
        self.urgent.load(Ordering::Relaxed) == 1
    }

    /// Whether some of the workers there were for the start leave after it.
    fn some_leave(&self) -> bool {
        self.urgent.load(Ordering::Relaxed) != usize::MAX
    }
}

/// Whether the title still waits, or will, until every pipeline is made: up to
/// the end of [`wait_until_all_made`], or of the hold where that detour was not
/// placed. Until then all workers stay.
fn still_starting() -> bool {
    HOLD.load(Ordering::Acquire)
        || AT_PHASES.load(Ordering::Acquire)
        || (PHASES_HOOKED.load(Ordering::Acquire) && !PHASES_DONE.load(Ordering::Acquire))
}

/// Whether the background workers leave what a draw asks for to the urgent
/// one, given that they usually do (`usually`): not while there is only one
/// (`one_urgent`) and it is `at_work`.
fn left_to_the_urgent_one(usually: bool, one_urgent: bool, at_work: bool) -> bool {
    usually && !(one_urgent && at_work)
}

/// Whether a background worker makes a pipeline with the priority of one
/// somebody asked for. Not in play on a PC whose one urgent worker it helps
/// (`helps`): two more compilers beside the frame's threads at their priority
/// are what the rule takes away. But at once where a thread stands for the
/// pipeline (`waited`); one that comes later raises the worker
/// ([`boost_maker`]).
fn makes_as_asked_for(asked: bool, helps: bool, waited: bool) -> bool {
    asked && (!helps || waited)
}

/// Said by urgent worker `slot` as it comes for its next pipeline, under the
/// queue's lock. The one that stays is number 0.
fn urgent_is_back(slot: usize) {
    if slot == 0 {
        URGENT_AT_WORK.store(false, Ordering::Relaxed);
    }
}

/// Said by urgent worker `slot` as it takes a pipeline, under the queue's lock:
/// with one urgent worker, the background ones are woken for what is left.
fn urgent_takes(slot: usize, queue: &Queue) {
    if slot == 0 {
        URGENT_AT_WORK.store(true, Ordering::Relaxed);
    }
    if !queue.requested.is_empty() || !queue.requested_blocking.is_empty() {
        wake_helpers();
    }
}

/// Whether background worker `index` leaves: one of the extra hold-only workers
/// once the hold ends.
fn leaves(index: usize, steady: usize, holding: bool) -> bool {
    index >= steady && !holding
}

/// The background workers' priority while the start's pipelines are made
/// (`XIAOHU_PIPELINE_HOLD_PRIORITY`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HoldPriority {
    /// The title's own, from the first pipeline to the last.
    Normal,
    /// Below the title's all the time.
    Below,
    /// Below everything the title's way to its menu needs, and as `Normal`
    /// from the moment it stands and waits for us ([`AT_PHASES`]). Two steps
    /// below normal, not one: the storage readers the title waits for run one
    /// below, and would have to share with the workers.
    Menu,
    /// As `Menu`, but only while the title stands in a blocking load and asks
    /// for its files over and over (`crate::loadwatch::title_stands_for_files`),
    /// else as `Normal`. A worker takes its new priority with its next
    /// pipeline: one put aside in the middle of a pipeline goes on when the
    /// readers sleep, and the title does not run before that either.
    Files,
}

fn parse_hold_priority(value: Option<&str>) -> HoldPriority {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("below" | "below_normal" | "0") => HoldPriority::Below,
        Some("menu") => HoldPriority::Menu,
        Some("files") => HoldPriority::Files,
        _ => HoldPriority::Normal,
    }
}

fn hold_priority() -> HoldPriority {
    static CHOSEN: OnceLock<HoldPriority> = OnceLock::new();
    *CHOSEN.get_or_init(|| {
        if explicit_worker_priority().is_some() {
            return HoldPriority::Normal; // That one holds all the time.
        }
        let raw = std::env::var("XIAOHU_PIPELINE_HOLD_PRIORITY")
            .or_else(|_| std::env::var("VICTORY_PIPELINE_HOLD_PRIORITY"))
            .ok();
        parse_hold_priority(raw.as_deref())
    })
}

/// Priority of background work nobody waits for. `held`: the start's pipelines
/// are being made; `at_phases`: the title stands until they are; `first_start`:
/// `XIAOHU_FIRST_START` on a cold start, minutes of compiling beside the
/// title's own start, which then goes first (the urgent workers stay);
/// `for_files`: the title stands in a blocking load.
fn idle_item_priority(
    hold: HoldPriority,
    held: bool,
    at_phases: bool,
    first_start: bool,
    for_files: bool,
) -> i32 {
    let aside = hold == HoldPriority::Menu || (hold == HoldPriority::Files && for_files);
    if aside && held && !at_phases {
        return -2;
    }
    if hold != HoldPriority::Below && (held || at_phases) && !first_start { 0 } else { -1 }
}

fn explicit_worker_priority() -> Option<i32> {
    std::env::var("XIAOHU_PIPELINE_PRIORITY")
        .or_else(|_| std::env::var("VICTORY_PIPELINE_PRIORITY"))
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .map(|p| p.clamp(-2, 2))
}

fn desired_bg_priority(explicit: Option<i32>, urgent_item: bool) -> i32 {
    if let Some(p) = explicit {
        return p;
    }
    // Full NORMAL priority when servicing an urgent requested pipeline, or
    // while the title is blocked on startup/batch-2 warmup unless opted down
    // via `XIAOHU_PIPELINE_HOLD_PRIORITY`; BELOW_NORMAL for background
    // gameplay compiles so they never contend with frame rendering.
    if urgent_item {
        return 0;
    }
    let (held, at_phases) = (HOLD.load(Ordering::Relaxed), AT_PHASES.load(Ordering::Relaxed));
    let first_start = (held || at_phases) && first_start::on() && is_cold_session();
    let hold = hold_priority();
    let for_files =
        hold == HoldPriority::Files && held && crate::loadwatch::title_stands_for_files();
    idle_item_priority(hold, held, at_phases, first_start, for_files)
}

fn set_current_thread_priority(priority: i32) {
    // SAFETY: a plain call on our own thread.
    unsafe {
        use windows::Win32::System::Threading::*;
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(priority));
    }
}

/// Maximum total workers under `XIAOHU_WARM_WORKERS_SCALE=1`.
const WARM_SCALE_CEILING_MAX: usize = 24;
/// Free memory kept per already-running worker before granting extra warm workers (1.5 GiB).
const WARM_SCALE_PHYS_PER_RUNNING: u64 = 1_536 << 20;
/// Free memory floor kept clear of the compile-memory throttle (3 GiB).
const WARM_SCALE_RESERVE_FLOOR: u64 = 3 << 30;
/// Free memory budgeted per additional warm blob-loading worker (512 MiB).
const WARM_SCALE_BYTES_PER_EXTRA: u64 = 512 << 20;
/// Cold compiles allowed before extra warm-start workers retire automatically.
const WARM_SCALE_UNCACHED_LIMIT: u64 = 8;

static WARM_SCALE_ADDED: AtomicUsize = AtomicUsize::new(0);
static WARM_SCALE_COLD_WOKE: AtomicBool = AtomicBool::new(false);

fn warm_scale_ceiling(
    logical: usize,
    explicit_env: bool,
    intel_serialized: bool,
    amd_capped: bool,
) -> Option<usize> {
    (!explicit_env && !intel_serialized && !amd_capped)
        .then(|| logical.clamp(2, WARM_SCALE_CEILING_MAX))
}

fn warm_scale_target(
    started_total: usize,
    ceiling: Option<usize>,
    holding: bool,
    spawn_failed: bool,
    uncached: u64,
    avail_headroom: Option<u64>,
) -> usize {
    let (Some(ceiling), Some(headroom)) = (ceiling, avail_headroom) else {
        return started_total;
    };
    if !holding || spawn_failed || uncached > WARM_SCALE_UNCACHED_LIMIT {
        return started_total;
    }
    let kept = (started_total as u64)
        .saturating_mul(WARM_SCALE_PHYS_PER_RUNNING)
        .saturating_add(WARM_SCALE_RESERVE_FLOOR);
    let extra = usize::try_from(headroom.saturating_sub(kept) / WARM_SCALE_BYTES_PER_EXTRA)
        .unwrap_or(usize::MAX);
    started_total
        .saturating_add(extra)
        .min(ceiling)
        .max(started_total)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WarmPoolInfo {
    steady_bg: usize,
    while_held_bg: usize,
    urgent_count: usize,
    explicit_prio: Option<i32>,
    ceiling: Option<usize>,
    spawn_failed: bool,
}

struct WarmScaleRendezvous {
    pool: Option<WarmPoolInfo>,
    manifest_entries: Option<usize>,
    triggered: bool,
}

impl WarmScaleRendezvous {
    const fn new() -> Self {
        Self { pool: None, manifest_entries: None, triggered: false }
    }

    fn set_pool(&mut self, pool: WarmPoolInfo) -> Option<(WarmPoolInfo, usize)> {
        self.pool = Some(pool);
        self.take_ready()
    }

    fn set_manifest(&mut self, entries: usize) -> Option<(WarmPoolInfo, usize)> {
        self.manifest_entries = Some(entries);
        self.take_ready()
    }

    fn take_ready(&mut self) -> Option<(WarmPoolInfo, usize)> {
        if self.triggered {
            return None;
        }
        let pool = self.pool?;
        let entries = self.manifest_entries?;
        self.triggered = true;
        Some((pool, entries))
    }
}

static WARM_SCALE: Mutex<WarmScaleRendezvous> = Mutex::new(WarmScaleRendezvous::new());

/// A worker's place: what the queue knows it by and what it is under way with.
/// The replacement of one lost in the driver ([`amd_guard`]) takes it over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerPlace {
    /// Background worker `index` ([`spawn_bg_worker`]).
    Background { index: usize, steady: usize, warm_extra: bool },
    /// Urgent worker `slot`; `took_droppable` as [`next_urgent`] gave it.
    Urgent { slot: usize, took_droppable: bool },
    /// None: work nobody waits for (`first_start::make_them`), which no counter holds.
    Spare,
}

impl WorkerPlace {
    /// Its id in the [`Queue`].
    fn queue_id(self) -> Option<usize> {
        match self {
            Self::Background { index, .. } => Some(index),
            Self::Urgent { slot, .. } => Some(URGENT_WORKER_BASE + slot),
            Self::Spare => None,
        }
    }
}

/// What background worker `i` does, until it leaves ([`leaves`]).
fn bg_worker(
    i: usize,
    steady: usize,
    explicit: Option<i32>,
    warm_extra: bool,
    planned_mask: Option<usize>,
) {
    IS_PIPELINE_WORKER.with(|c| c.set(true));
    xiaohu_core::threads::hint_background();
    if explicit.is_none() {
        if i < BOOSTABLE {
            // A replacement: the one before it may have been raised when it was lost.
            HELPER_ACTIVE[i].0.store(false, Ordering::SeqCst);
            after_made(&PRIORITY_LOCKS[i].0, &BOOSTED[i].0, None);
        }
        register_worker(i);
    }
    let init_prio = desired_bg_priority(explicit, false);
    set_current_thread_priority(init_prio);
    let mut current_prio = Some(init_prio);
    #[cfg(all(windows, target_arch = "x86_64"))]
    let mask = planned_mask.filter(|_| affinity::unrestricted_thread());
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    let mask = planned_mask;
    loop {
        let asked = Instant::now();
        let Some((p, is_requested)) = next_for_worker(i, steady, warm_extra) else {
            WORKERS.fetch_sub(1, Ordering::Relaxed);
            return;
        };
        let making = Making::new(&p.maker, worker_id(i));
        let want_prio = desired_bg_priority(
            explicit,
            makes_as_asked_for(
                is_requested || p.asked.load(Ordering::Relaxed) != u64::MAX,
                STAY.one_urgent() && !still_starting(),
                p.blocked.load(Ordering::SeqCst) > 0,
            ),
        );
        if explicit.is_none() && i < BOOSTABLE {
            HELPER_ACTIVE[i].0.store(true, Ordering::SeqCst);
            current_prio = set_own_priority(
                &PRIORITY_LOCKS[i].0,
                &BOOSTED[i].0,
                current_prio,
                want_prio,
                set_current_thread_priority,
            );
        } else if current_prio != Some(want_prio) {
            set_current_thread_priority(want_prio);
            current_prio = Some(want_prio);
        }
        if !is_requested && !super::blobs::warm_map_hit(&p.key) {
            pace_worker_compile();
        }
        let began = Instant::now();
        BUSY.fetch_add(1, Ordering::Relaxed);
        {
            let place = WorkerPlace::Background { index: i, steady, warm_extra };
            let _compile = amd_guard::Compile::begin(&p, place);
            p.make(mask);
        }
        // SeqCst, before `after_made` looks at the mark: [`boost_only_worker`]
        // marks first and then looks here, so one of the two sees the other.
        BUSY.fetch_sub(1, Ordering::SeqCst);
        drop(making);
        if explicit.is_none() && i < BOOSTABLE {
            HELPER_ACTIVE[i].0.store(false, Ordering::SeqCst);
            current_prio = after_made(&PRIORITY_LOCKS[i].0, &BOOSTED[i].0, current_prio);
        }
        let ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
        WORKER_NS[0].fetch_add(ns(began - asked), Ordering::Relaxed);
        let making = ns(began.elapsed());
        WORKER_NS[1].fetch_add(making, Ordering::Relaxed);
        first_start::note_time(&p, making);
        MAKE_TIMES.add(finished(&p), making);
    }
}

/// What urgent worker `slot` does, for as long as the game runs, or until it
/// leaves ([`Stay`]).
fn urgent_worker(slot: usize, prio: i32, planned_mask: Option<usize>) {
    IS_PIPELINE_WORKER.with(|c| c.set(true));
    if prio != 0 {
        set_current_thread_priority(prio);
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    let mask = planned_mask.filter(|_| affinity::unrestricted_thread());
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    let mask = planned_mask;
    loop {
        let asked = Instant::now();
        let Some((p, is_requested, took_droppable)) = next_urgent(slot) else {
            URGENT_WORKERS.fetch_sub(1, Ordering::Relaxed);
            WORKERS.fetch_sub(1, Ordering::Relaxed);
            return;
        };
        if !is_requested && !super::blobs::warm_map_hit(&p.key) {
            pace_worker_compile();
        }
        let began = Instant::now();
        URGENT_BUSY.fetch_add(1, Ordering::Relaxed);
        BUSY.fetch_add(1, Ordering::Relaxed);
        {
            let _compile = amd_guard::Compile::begin(&p, WorkerPlace::Urgent { slot, took_droppable });
            p.make(mask);
        }
        BUSY.fetch_sub(1, Ordering::Relaxed);
        if took_droppable {
            let queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            URGENT_DROPPABLE_BUSY.fetch_sub(1, Ordering::Release);
            if !queue.requested.is_empty() {
                URGENT_AVAILABLE.notify_one();
            }
        }
        if URGENT_BUSY.fetch_sub(1, Ordering::Release) == 1 && crate::perf_flags::warm_siblings() {
            AVAILABLE.notify_all();
        }
        let ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
        WORKER_NS[0].fetch_add(ns(began - asked), Ordering::Relaxed);
        let making = ns(began.elapsed());
        WORKER_NS[1].fetch_add(making, Ordering::Relaxed);
        first_start::note_time(&p, making);
        MAKE_TIMES.add(finished(&p), making);
    }
}

fn spawn_bg_worker(
    i: usize,
    steady: usize,
    explicit: Option<i32>,
    #[cfg(all(windows, target_arch = "x86_64"))] planned_mask: Option<usize>,
    warm_extra: bool,
) -> bool {
    let name = if warm_extra {
        format!("xiaohu-pipelines-warm-{i}")
    } else {
        format!("xiaohu-pipelines-{i}")
    };
    #[cfg(not(all(windows, target_arch = "x86_64")))]
    let planned_mask = None;
    let spawned = std::thread::Builder::new()
        .name(name)
        .spawn(move || bg_worker(i, steady, explicit, warm_extra, planned_mask));
    if let Err(e) = spawned {
        tracing::warn!(error = %e, warm_extra, "host pipeline workers: one not started");
        false
    } else {
        WORKERS.fetch_add(1, Ordering::Relaxed);
        true
    }
}

/// Called from `blobs::warm_map()` when the warm manifest loads with `entries > 0`
/// and `XIAOHU_WARM_WORKERS_SCALE=1`.
pub(super) fn on_warm_manifest_loaded(entries: usize) {
    if entries == 0 || !crate::perf_flags::warm_workers_scale() {
        return;
    }
    let ready = WARM_SCALE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_manifest(entries);
    if let Some((pool, entries)) = ready {
        add_warm_scale_workers(pool, entries);
    }
}

fn add_warm_scale_workers(pool: WarmPoolInfo, warm_map_entries: usize) {
    let holding = warming_up() || AT_PHASES.load(Ordering::Relaxed);
    let headroom = host_memory_status().map(|(_, avail_phys, avail_commit)| avail_phys.min(avail_commit));
    let uncached = super::blobs::uncached_creations();
    let started_total = pool.while_held_bg + pool.urgent_count;
    let target_total = warm_scale_target(
        started_total,
        pool.ceiling,
        holding,
        pool.spawn_failed,
        uncached,
        headroom,
    );
    let want_add = target_total
        .saturating_sub(started_total)
        .min(BOOSTABLE.saturating_sub(pool.while_held_bg));
    #[cfg(all(windows, target_arch = "x86_64"))]
    let plan = (want_add > 0).then(|| affinity::plan(started_total + want_add));
    let mut added = 0usize;
    for k in 0..want_add {
        let idx = pool.while_held_bg + k;
        #[cfg(all(windows, target_arch = "x86_64"))]
        let planned_mask = plan.as_ref().and_then(|p| p.get(started_total + k).copied());
        if !spawn_bg_worker(
            idx,
            pool.steady_bg,
            pool.explicit_prio,
            #[cfg(all(windows, target_arch = "x86_64"))]
            planned_mask,
            true,
        ) {
            break;
        }
        added += 1;
    }
    if added > 0 {
        WARM_SCALE_ADDED.fetch_add(added, Ordering::Relaxed);
        AVAILABLE.notify_all();
    }
    tracing::info!(
        added,
        base_workers = started_total,
        total_workers = started_total + added,
        ceiling = ?pool.ceiling,
        warm_map_entries,
        holding,
        uncached,
        headroom_mb = ?headroom.map(|b| b >> 20),
        "host pipeline workers (XIAOHU_WARM_WORKERS_SCALE): warm startup scaling evaluated"
    );
}

/// Starts the background workers ([`worker_count`]) and dedicated NORMAL-priority
/// urgent workers on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        let mut spawn_failed = false;
        let requested_bg = worker_count();
        crate::perf_flags::env_bool_default_off(
            &FRAME_PSO_BOOST,
            "XIAOHU_FRAME_PSO_BOOST",
            "raise normal frame threads during inline pipeline creation",
        );
        let explicit = explicit_worker_priority();
        let is_intel = crate::intelgen::is_intel_host();
        let allow_intel_parallel = intel_parallel_pso_override();
        let (workers, urgent_count, intel_serialized) =
            resolve_worker_pool(requested_bg, is_low_ram_host(), is_intel, allow_intel_parallel);
        if intel_serialized {
            INTEL_SERIALIZED.store(true, Ordering::Release);
        }
        amd_guard::start(explicit);
        let logical = xiaohu_core::sim_pc::logical_processors(4);
        let total_phys = host_memory_status().map(|(total, _, _)| total);
        // `XIAOHU_FIRST_START` with AMD and Intel cards: the launcher's own
        // count (12 on most PCs) is no player's choice and does not lift the caps.
        let chosen = worker_count_forced() || worker_count_by_player();
        let first_pool = if !first_start::on() || chosen {
            None
        } else if intel_serialized && is_intel && crate::intelgen::intel_igc_lock() {
            Some(first_start::intel_pool(logical, total_phys, crate::host::host_is_uma()))
        } else if !is_intel && crate::amdgen::amd_worker_cap() {
            Some(first_start::amd_pool(workers, urgent_count, logical, total_phys))
        } else {
            None
        };
        if let Some(pool) = first_pool {
            tracing::info!(
                ?pool,
                requested_workers = workers,
                requested_urgent = urgent_count,
                logical,
                total_ram_mb = total_phys.map(|t| t >> 20),
                one_driver_compile_at_a_time = intel_serialized,
                "pipelines (XIAOHU_FIRST_START): compile threads for this card"
            );
        }
        let amd_capped = amd_limit();
        let intel_cap = (is_intel
            && allow_intel_parallel
            && crate::intelgen::intel_worker_cap()
            && !worker_count_forced())
        .then(|| intel_ram_worker_cap(total_phys.map(|b| b >> 30), crate::host::host_is_uma()));
        if let Some(cap) = intel_cap
            && !crate::intelgen::intel_frame_compiles()
        {
            INTEL_COMPILES.store(cap as u64, Ordering::Release);
        }
        let (workers, urgent_count) = if let Some(pool) = first_pool {
            (pool.bg, pool.urgent)
        } else if let Some(cap) = intel_cap {
            bound_intel_parallel_pool(workers, urgent_count, cap)
        } else if amd_capped {
            let urgent = urgent_count.min(2);
            (workers.min(8usize.saturating_sub(urgent).max(1)), urgent)
        } else {
            (workers, urgent_count)
        };
        let extra_hold = if let Some(pool) = first_pool {
            pool.extra
        } else if intel_serialized || intel_cap.is_some() || amd_capped || worker_env_val().is_some() {
            0
        } else {
            let hold_target = hold_workers_for(logical, total_phys, workers);
            hold_target.saturating_sub(workers + urgent_count)
        };
        let while_held = workers + extra_hold;
        // A count the player named is the count, in play too.
        let few = if chosen {
            None
        } else {
            xiaohu_core::few_cores::few(xiaohu_core::few_cores::Group::Compilers)
        };
        if few.is_some() {
            let urgent_in_play = xiaohu_core::few_cores::urgent_compilers(few, urgent_count);
            let background_in_play = xiaohu_core::few_cores::background_compilers(few, workers);
            STAY.urgent.store(urgent_in_play, Ordering::Relaxed);
            STAY.background.store(background_in_play, Ordering::Relaxed);
            tracing::info!(
                urgent_workers = urgent_count,
                bg_workers = workers,
                urgent_in_play,
                background_in_play,
                "host pipeline workers: the others leave once the title's render phases are built (XIAOHU_FEW_CORES_COMPILERS)"
            );
        }
        #[cfg(all(windows, target_arch = "x86_64"))]
        let plan = affinity::plan(urgent_count + while_held);
        // Dedicated NORMAL-priority urgent workers strictly for live gameplay
        // `REQUESTED` PSOs (and helping drain startup/batch-2 warmup while
        // `HOLD || AT_PHASES` is active): never starved behind BELOW_NORMAL
        // threads, bounded to 2-4 threads during gameplay bursts, and disabled
        // (`0`) when serialized on Intel or single-worker configs so urgent
        // requests route cleanly through the single worker queue.
        let urgent_prio = explicit.map_or(0, |p| p.max(0));
        let mut started_urgent = 0usize;
        for _ in 0..urgent_count {
            let slot_idx = started_urgent;
            #[cfg(all(windows, target_arch = "x86_64"))]
            let planned_mask = plan.get(started_urgent).copied();
            #[cfg(not(all(windows, target_arch = "x86_64")))]
            let planned_mask = None;
            let spawned = std::thread::Builder::new()
                .name(format!("xiaohu-pipelines-urgent-{slot_idx}"))
                .spawn(move || urgent_worker(slot_idx, urgent_prio, planned_mask));
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "host pipeline urgent workers: one not started");
                spawn_failed = true;
            } else {
                started_urgent += 1;
                URGENT_WORKERS.fetch_add(1, Ordering::Relaxed);
                WORKERS.fetch_add(1, Ordering::Relaxed);
                running = true;
            }
        }
        let mut started_bg = 0usize;
        for _ in 0..while_held {
            #[cfg(all(windows, target_arch = "x86_64"))]
            let planned_mask = plan.get(started_urgent + started_bg).copied();
            if spawn_bg_worker(
                started_bg,
                workers,
                explicit,
                #[cfg(all(windows, target_arch = "x86_64"))]
                planned_mask,
                false,
            ) {
                started_bg += 1;
                running = true;
            } else {
                spawn_failed = true;
            }
        }
        tracing::info!(
            bg_workers = workers,
            while_held_bg = while_held,
            urgent_workers = URGENT_WORKERS.load(Ordering::Relaxed),
            intel_serialized,
            "host pipeline workers: pool ready"
        );
        if crate::perf_flags::warm_workers_scale() {
            let pool = WarmPoolInfo {
                steady_bg: workers,
                while_held_bg: started_bg,
                urgent_count: URGENT_WORKERS.load(Ordering::Relaxed) as usize,
                explicit_prio: explicit,
                ceiling: warm_scale_ceiling(
                    logical,
                    // The launcher's own count is no choice against more. (With
                    // an AMD card it is as large as it may get, limited or not.)
                    worker_count_by_player(),
                    intel_serialized,
                    amd_capped
                        || (!chosen && crate::amdgen::amd_worker_cap())
                        || intel_cap.is_some()
                        || first_pool.is_some(),
                ),
                spawn_failed,
            };
            let ready = WARM_SCALE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_pool(pool);
            if let Some((pool, entries)) = ready {
                add_warm_scale_workers(pool, entries);
            }
        }
        running
    })
}

/// Workers a waiting thread can raise ([`boost_maker`]); any past these
/// keep their own priority throughout.
const BOOSTABLE: usize = 64;

/// Each background worker's thread handle, duplicated with only the rights to
/// set and query its priority ([`register_worker`]); 0 before it starts or
/// when an explicit priority override is configured. Never closed so a waiter
/// holding a freshly read handle cannot hit a reused handle value.
static WORKER_HANDLES: [AtomicUsize; BOOSTABLE] = [const { AtomicUsize::new(0) }; BOOSTABLE];

/// Boost state per worker in [`BOOSTED`]: unboosted, provisionally checking
/// ownership under [`PRIORITY_LOCKS`], or raised to normal priority.
const BOOST_NONE: u8 = 0;
const BOOST_CHECKING: u8 = 1;
const BOOST_RAISED: u8 = 2;

/// Workers raised to `THREAD_PRIORITY_NORMAL` (never above normal) by a thread
/// waiting for the pipeline they make ([`boost_maker`]), until they reset
/// themselves ([`after_made`]).
static BOOSTED: [Aligned<AtomicU8>; BOOSTABLE] = [const { Aligned(AtomicU8::new(BOOST_NONE)) }; BOOSTABLE];
static HELPER_ACTIVE: [Aligned<AtomicBool>; BOOSTABLE] = [const { Aligned(AtomicBool::new(false)) }; BOOSTABLE];

/// Per-worker lock serializing priority changes and [`BOOSTED`] updates between
/// the worker and waiting threads.
static PRIORITY_LOCKS: [Aligned<Mutex<()>>; BOOSTABLE] = [const { Aligned(Mutex::new(())) }; BOOSTABLE];

/// Worker `i`'s id in [`Pending::maker`]: its index plus one.
fn worker_id(i: usize) -> u32 {
    u32::try_from(i + 1).unwrap_or(u32::MAX)
}

/// Keeps background worker `i`'s thread handle for [`boost_maker`].
fn register_worker(i: usize) {
    use windows_sys::Win32::Foundation::{DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_INFORMATION,
        THREAD_SET_LIMITED_INFORMATION,
    };
    let Some(slot) = WORKER_HANDLES.get(i) else { return };
    let mut handle: HANDLE = std::ptr::null_mut();
    // Wine's set_thread_info checks THREAD_SET_INFORMATION for base priority.
    let access = if crate::host::on_wine() {
        THREAD_SET_INFORMATION
    } else {
        THREAD_SET_LIMITED_INFORMATION
    };
    // SAFETY: duplicates this thread's pseudo handle into a real one for this process.
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentThread(),
            GetCurrentProcess(),
            &mut handle,
            access | THREAD_QUERY_LIMITED_INFORMATION,
            0,
            0,
        )
    } != 0;
    if duplicated {
        slot.store(handle as usize, Ordering::Release);
    } else {
        tracing::debug!(worker = i, "host pipeline workers: no handle to raise one by, waits on it are not boosted");
    }
}

/// The worker a waiting thread raises: the one making `p`, unless made or past [`BOOSTABLE`].
fn boost_target(maker: u32, made: bool) -> Option<usize> {
    let i = usize::try_from(maker).ok()?.checked_sub(1)?;
    (!made && i < BOOSTABLE).then_some(i)
}

/// Raises a worker (`raise`) and marks it raised (`mark`) under `lock` if not
/// already raised and still making the waited-for pipeline (`still_making`).
fn raise_marked(
    lock: &Mutex<()>,
    mark: &AtomicU8,
    still_making: impl FnOnce() -> bool,
    raise: impl FnOnce() -> bool,
) -> bool {
    if mark.load(Ordering::Acquire) == BOOST_RAISED {
        return false;
    }
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    if mark.load(Ordering::Relaxed) == BOOST_RAISED {
        return false;
    }
    mark.store(BOOST_CHECKING, Ordering::SeqCst);
    if still_making() && raise() {
        mark.store(BOOST_RAISED, Ordering::SeqCst);
        return true;
    }
    mark.store(BOOST_NONE, Ordering::SeqCst);
    false
}

/// Forgets the worker's cached priority if a waiter raised it during `make()`,
/// so it restores its desired priority before the next pipeline.
fn after_made(lock: &Mutex<()>, mark: &AtomicU8, current: Option<i32>) -> Option<i32> {
    if mark.load(Ordering::SeqCst) == BOOST_NONE {
        return current;
    }
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    if mark.swap(BOOST_NONE, Ordering::SeqCst) == BOOST_RAISED {
        None
    } else {
        current
    }
}

/// Sets a worker's own priority to `want` unless already at `want` or currently
/// raised by a waiter (`BOOST_RAISED`).
fn set_own_priority(
    lock: &Mutex<()>,
    mark: &AtomicU8,
    current: Option<i32>,
    want: i32,
    set: impl FnOnce(i32),
) -> Option<i32> {
    if current == Some(want) {
        return current;
    }
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    if mark.load(Ordering::Relaxed) == BOOST_RAISED {
        return current;
    }
    set(want);
    Some(want)
}

fn boost_maker_in(
    p: &Pending,
    locks: &[Aligned<Mutex<()>>],
    marks: &[Aligned<AtomicU8>],
    raise: impl FnOnce(usize) -> bool,
) -> bool {
    let target = || boost_target(p.maker.load(Ordering::SeqCst), p.is_resolved());
    let Some(i) = target() else { return false };
    let (Some(lock), Some(mark)) = (locks.get(i), marks.get(i)) else { return false };
    raise_marked(&lock.0, &mark.0, || target() == Some(i), || raise(i))
}

/// Raises the background worker making `p` to `THREAD_PRIORITY_NORMAL` (never
/// above normal, and disabled when an explicit worker priority is configured)
/// while a thread waits on `p`, avoiding priority inversion.
fn boost_maker(p: &Pending) {
    if boost_maker_in(p, &PRIORITY_LOCKS, &BOOSTED, raise_to_normal) {
        BOOSTS.fetch_add(1, Ordering::Relaxed);
    }
}

/// What every wait for `p` does at each of its turns: whoever makes it, or has to
/// be through with something else first, does not stay below normal meanwhile.
fn boost_for_wait(p: &Pending) {
    boost_maker(p);
    boost_only_worker(p);
    boost_helpers(p);
}

/// Sets worker `i` to normal priority. False without its handle.
fn raise_to_normal(i: usize) -> bool {
    let handle = WORKER_HANDLES[i].load(Ordering::Acquire);
    // SAFETY: a handle of ours with THREAD_SET_LIMITED_INFORMATION, never closed.
    handle != 0
        && unsafe {
            use windows_sys::Win32::System::Threading::{SetThreadPriority, THREAD_PRIORITY_NORMAL};
            SetThreadPriority(handle as windows_sys::Win32::Foundation::HANDLE, THREAD_PRIORITY_NORMAL) != 0
        }
}

/// `XIAOHU_BOOST_ONLY_WORKER` (alias `VICTORY_BOOST_ONLY_WORKER`), on by default.
fn boosts_only_worker() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_BOOST_ONLY_WORKER", "VICTORY_BOOST_ONLY_WORKER").unwrap_or(true)
    })
}

/// Whether there is one worker in all and it works: `(urgent, all, busy)`. Its
/// index is 0, as the extra ones leave first ([`leaves`]).
fn only_worker_works((urgent, all, busy): (u64, u64, u64)) -> bool {
    urgent == 0 && all == 1 && busy > 0
}

/// Raises the only worker, below normal at a pipeline nobody asked for, while
/// a thread stands until `p` is made, which comes right after that one:
/// [`boost_maker`] finds no maker of `p` yet. Any other worker would take `p`
/// itself. The worker goes back by itself ([`after_made`]).
fn boost_only_worker(p: &Pending) {
    let workers = || {
        (
            URGENT_WORKERS.load(Ordering::Relaxed),
            WORKERS.load(Ordering::Relaxed),
            BUSY.load(Ordering::SeqCst),
        )
    };
    if boosts_only_worker()
        && boost_only_worker_in(p, workers, &PRIORITY_LOCKS[0].0, &BOOSTED[0].0, || raise_to_normal(0))
    {
        BOOSTS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Raises the background workers that help the one urgent worker while a thread
/// stands until `p` is made and nobody has it yet: whichever is through first
/// takes it, and one below normal can be long over what it is at. As with
/// [`boost_only_worker`] each goes back by itself after its pipeline.
fn boost_helpers(p: &Pending) {
    if !STAY.one_urgent() || still_starting() {
        return;
    }
    let helpers = STAY.background.load(Ordering::Relaxed).min(BOOSTABLE);
    for i in 0..helpers {
        if boost_helper_in(p, &HELPER_ACTIVE[i].0, &PRIORITY_LOCKS[i].0, &BOOSTED[i].0, || raise_to_normal(i)) {
            BOOSTS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn boost_helper_in(
    p: &Pending, active: &AtomicBool, lock: &Mutex<()>, mark: &AtomicU8, raise: impl FnOnce() -> bool,
) -> bool {
    let nobody_has_it = || {
        active.load(Ordering::SeqCst)
            && p.maker.load(Ordering::SeqCst) == 0
            && !p.is_resolved()
            && p.queue_state.load(Ordering::Acquire) != MAKING
    };
    nobody_has_it() && raise_marked(lock, mark, nobody_has_it, raise)
}

fn boost_only_worker_in(
    p: &Pending,
    workers: impl Fn() -> (u64, u64, u64),
    lock: &Mutex<()>,
    mark: &AtomicU8,
    raise: impl FnOnce() -> bool,
) -> bool {
    // (One being made without a maker is made by a thread of the title's.)
    let behind_it = || {
        p.maker.load(Ordering::SeqCst) == 0
            && !p.is_resolved()
            && p.queue_state.load(Ordering::Acquire) != MAKING
            && only_worker_works(workers())
    };
    behind_it() && raise_marked(lock, mark, &behind_it, raise)
}

/// Background workers raised to normal priority by a waiting thread since start.
static BOOSTS: AtomicU64 = AtomicU64::new(0);

/// Clears [`Pending::maker`] on drop only if it still holds this worker's id,
/// so a departing worker never erases a successor worker's id.
struct Making<'a> {
    slot: &'a AtomicU32,
    id: u32,
}

impl<'a> Making<'a> {
    fn new(slot: &'a AtomicU32, id: u32) -> Self {
        Self { slot, id }
    }
}

impl Drop for Making<'_> {
    fn drop(&mut self) {
        let _ = self.slot.compare_exchange(self.id, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// The workers' time since the start, in ns: waiting for a pipeline to
/// make, and making them (of which the translations' and the host's are
/// `TRANSLATION_NS` and the blobs' counts). Read by [`say_drained`].
static WORKER_NS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// Whether a worker should record a dummy mesh dispatch before publishing a
/// mesh pipeline (`XIAOHU_MESH_WARM` / `VICTORY_MESH_WARM`, default OFF):
/// only for actual mesh pipelines made on a background pipeline worker during
/// play (never during the menu preload hold or offline preload).
fn should_warm_mesh(
    switch_on: bool,
    is_mesh: bool,
    on_worker: bool,
    holding: bool,
    offline_preload: bool,
) -> bool {
    switch_on && is_mesh && on_worker && !holding && !offline_preload
}

/// Whether a preload worker should record a dummy mesh dispatch before
/// publishing a startup-loaded (`holding`) mesh pipeline
/// (`XIAOHU_MESH_WARM_HOLD` / `VICTORY_MESH_WARM_HOLD`, default OFF):
/// strictly during the loading hold on pipeline workers, never in play and
/// never during offline preload.
fn should_warm_mesh_hold(
    switch_on: bool,
    is_mesh: bool,
    on_worker: bool,
    holding: bool,
    offline_preload: bool,
) -> bool {
    switch_on && is_mesh && on_worker && holding && !offline_preload
}

/// Whether a startup-loaded (`holding`) mesh pipeline should arm
/// `first_mesh_bind_pending` so its first real `SetPipelineState` is timed
/// for `XIAOHU_HITCH_EXPLAIN` (`hitch::Kind::Pipeline`) and first-bind stats.
/// Leaves `first_mesh_draw_pending` unset (no draw-path timer overhead) and
/// costs zero when both observers are off.
fn should_mark_first_mesh_bind_hold(
    is_mesh: bool,
    holding: bool,
    offline_preload: bool,
    hitch_on: bool,
    hold_warm_on: bool,
) -> bool {
    is_mesh && holding && !offline_preload && (hitch_on || hold_warm_on)
}

/// Per-worker cumulative time budget for startup-hold mesh pipeline warm-ups
/// (`XIAOHU_MESH_WARM_HOLD`), keeping added loading-hold makespan bounded to
/// ~1 s whether workers execute in parallel or contend on a driver lock.
const HOLD_MESH_WARM_BUDGET_MS: u64 = 1_000;
const HOLD_MESH_WARM_BUDGET_NS: u64 = HOLD_MESH_WARM_BUDGET_MS * 1_000_000;

#[inline]
fn hold_warm_within_budget(worker_spent_ns: u64, budget_ns: u64) -> bool {
    worker_spent_ns < budget_ns
}

/// Worker-local reusable direct command list (and CommandList6 interface)
/// used by [`warm_mesh`]; allocators are reused per worker thread via
/// `crate::allocators::open`.
struct MeshWarmList {
    list: windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList,
    list6: windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList6,
}

/// Worker-local private direct command allocator + closed list used strictly
/// by [`warm_mesh_hold`] during startup hold. Reset before every dummy record
/// (safe without GPU fencing because the list is never submitted), never
/// touches `crate::allocators` live pools or `hitch::Kind::CmdAlloc`, and
/// dropped once the hold ends.
struct HoldWarmList {
    allocator: windows::Win32::Graphics::Direct3D12::ID3D12CommandAllocator,
    list: windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList,
    list6: windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList6,
}

thread_local! {
    /// True on background pipeline worker threads (`xiaohu-pipelines-*` and
    /// `xiaohu-pipelines-urgent-*`); false on title threads and preload helpers.
    static IS_PIPELINE_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Per-worker closed direct command list reused across in-play mesh warm-ups.
    static MESH_WARM_LIST: std::cell::RefCell<Option<MeshWarmList>> =
        const { std::cell::RefCell::new(None) };
    /// Per-worker private command allocator + closed direct list used only for
    /// startup-hold mesh warm-ups (`XIAOHU_MESH_WARM_HOLD`).
    static HOLD_MESH_WARM_LIST: std::cell::RefCell<Option<HoldWarmList>> =
        const { std::cell::RefCell::new(None) };
    /// Fast flag so steady-state workers drop `HOLD_MESH_WARM_LIST` after hold
    /// without borrowing the `RefCell` on later pipelines.
    static HAS_HOLD_MESH_WARM_LIST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Cumulative nanoseconds this preload worker has spent inside
    /// `warm_mesh_hold` during startup hold.
    static HOLD_MESH_WARM_SPENT_NS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(super) fn is_pipeline_worker() -> bool {
    IS_PIPELINE_WORKER.try_with(std::cell::Cell::get).unwrap_or(false)
}

static MESH_WARM_STATS: crate::latency::LatencyStats = crate::latency::LatencyStats::new();
static MESH_WARM_SKIPPED: AtomicU64 = AtomicU64::new(0);
static FIRST_MESH_BIND_STATS: crate::latency::LatencyStats = crate::latency::LatencyStats::new();
/// Filled only with `XIAOHU_HITCH_EXPLAIN`: compute pipelines and those with a vertex shader.
static FIRST_OTHER_BIND_STATS: crate::latency::LatencyStats = crate::latency::LatencyStats::new();
static FIRST_MESH_DRAW_STATS: crate::latency::LatencyStats = crate::latency::LatencyStats::new();
static WORKER_IN_PLAY_MESH: AtomicU64 = AtomicU64::new(0);
static TITLE_IN_PLAY_MESH: AtomicU64 = AtomicU64::new(0);
static HOLD_MESH_WARM_COUNT: AtomicU64 = AtomicU64::new(0);
static HOLD_MESH_WARM_BUDGET_SKIPPED: AtomicU64 = AtomicU64::new(0);
static HOLD_MESH_WARM_ERR_SKIPPED: AtomicU64 = AtomicU64::new(0);
static HOLD_MESH_WARM_TOTAL_NS: AtomicU64 = AtomicU64::new(0);
static HOLD_MESH_WARM_MAX_WORKER_NS: AtomicU64 = AtomicU64::new(0);

/// Drops this worker's private startup-hold warming list/allocator once the
/// startup hold has ended so no hold D3D12 objects linger during gameplay.
#[inline]
fn release_hold_warm_list() {
    if HAS_HOLD_MESH_WARM_LIST.try_with(std::cell::Cell::get).unwrap_or(false) {
        let _ = HOLD_MESH_WARM_LIST.try_with(|cell| {
            *cell.borrow_mut() = None;
        });
        let _ = HAS_HOLD_MESH_WARM_LIST.try_with(|c| c.set(false));
    }
}

/// Records one dummy `DispatchMesh(1, 1, 1)` for a startup-loaded (`holding`)
/// mesh pipeline on this preload worker's private command allocator and list,
/// closes the list, and never executes it. Bounded per worker to
/// [`HOLD_MESH_WARM_BUDGET_NS`] (~1 s) so loading is not lengthened past ~1 s.
fn warm_mesh_hold(host_pso: &HostPipeline) {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_COMMAND_LIST_TYPE_DIRECT, ID3D12CommandAllocator, ID3D12GraphicsCommandList6,
    };
    use windows::core::Interface;

    let spent_before = HOLD_MESH_WARM_SPENT_NS.try_with(std::cell::Cell::get).unwrap_or(0);
    if !hold_warm_within_budget(spent_before, HOLD_MESH_WARM_BUDGET_NS) {
        HOLD_MESH_WARM_BUDGET_SKIPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }

    let _zone = xiaohu_tracy::zone!("pipeline: hold mesh warm-up");
    let Some(host) = crate::host::host() else {
        HOLD_MESH_WARM_ERR_SKIPPED.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let began = Instant::now();
    let ok = HOLD_MESH_WARM_LIST
        .try_with(|cell| {
            let mut slot = cell.borrow_mut();
            if slot.is_none() {
                // SAFETY: plain D3D12 direct command allocator creation on the live host device.
                let Ok(allocator): windows::core::Result<ID3D12CommandAllocator> =
                    (unsafe { host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) })
                else {
                    return false;
                };
                let Ok(list) = crate::allocators::closed_list(crate::allocators::DIRECT, &host.device)
                else {
                    return false;
                };
                let Ok(list6) = list.cast::<ID3D12GraphicsCommandList6>() else {
                    return false;
                };
                *slot = Some(HoldWarmList { allocator, list, list6 });
                let _ = HAS_HOLD_MESH_WARM_LIST.try_with(|c| c.set(true));
            }
            let warm = slot.as_ref().expect("populated above");
            // SAFETY: `warm.list` is closed and never submitted to any queue, so
            // `warm.allocator` has no in-flight GPU work and may be reset immediately.
            // `host_pso.root` and `host_pso.pso` stay alive through `Close()`.
            let recorded = unsafe {
                warm.allocator.Reset().is_ok()
                    && warm.list.Reset(&warm.allocator, None).is_ok()
                    && {
                        warm.list.SetGraphicsRootSignature(&host_pso.root);
                        host_pso.first_bind.run(windows::core::Interface::as_raw(&host_pso.pso) as usize, || {
                            warm.list.SetPipelineState(&host_pso.pso);
                        });
                        warm.list6.DispatchMesh(1, 1, 1);
                        warm.list.Close().is_ok()
                    }
            };
            if !recorded {
                *slot = None;
                let _ = HAS_HOLD_MESH_WARM_LIST.try_with(|c| c.set(false));
                return false;
            }
            true
        })
        .unwrap_or(false);
    let elapsed_ns = began.elapsed().as_nanos().min(u64::MAX as u128) as u64;
    let spent_after = spent_before.saturating_add(elapsed_ns);
    let _ = HOLD_MESH_WARM_SPENT_NS.try_with(|c| c.set(spent_after));
    HOLD_MESH_WARM_TOTAL_NS.fetch_add(elapsed_ns, Ordering::Relaxed);
    HOLD_MESH_WARM_MAX_WORKER_NS.fetch_max(spent_after, Ordering::Relaxed);
    if ok {
        HOLD_MESH_WARM_COUNT.fetch_add(1, Ordering::Relaxed);
        MESH_WARM_STATS.record_ns(elapsed_ns);
    } else {
        HOLD_MESH_WARM_ERR_SKIPPED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Logs one INFO line at the end of startup hold summarizing
/// `XIAOHU_MESH_WARM_HOLD` warming count and wall-clock ms added.
fn log_hold_mesh_warm_summary() {
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| {
        let warmed = HOLD_MESH_WARM_COUNT.load(Ordering::Relaxed);
        let skipped_budget = HOLD_MESH_WARM_BUDGET_SKIPPED.load(Ordering::Relaxed);
        let skipped_err = HOLD_MESH_WARM_ERR_SKIPPED.load(Ordering::Relaxed);
        let ms = HOLD_MESH_WARM_MAX_WORKER_NS.load(Ordering::Relaxed) / 1_000_000;
        let total_worker_ms = HOLD_MESH_WARM_TOTAL_NS.load(Ordering::Relaxed) / 1_000_000;
        tracing::info!(
            warmed,
            skipped_budget,
            skipped_err,
            ms,
            total_worker_ms,
            budget_ms = HOLD_MESH_WARM_BUDGET_MS,
            "pipelines (XIAOHU_MESH_WARM_HOLD): startup hold mesh pipeline warm-up complete"
        );
    });
}

// ---------------------------------------------------------------------------
// Compact, sequential hold-end mesh warm-up (`XIAOHU_MESH_WARM_EARLY`)
// ---------------------------------------------------------------------------

/// Whether a startup-loaded mesh pipeline should be collected for compact
/// sequential warm-up at the hold's end (`XIAOHU_MESH_WARM_EARLY`) or behind
/// it (`XIAOHU_ENTRY_BINDS`): strictly non-quad
/// mesh PSOs built on preload workers during startup hold (`!offline`).
#[inline]
fn should_collect_early_mesh(
    switch_on: bool,
    is_mesh: bool,
    is_non_quad: bool,
    on_worker: bool,
    holding: bool,
    offline_preload: bool,
) -> bool {
    switch_on && is_mesh && is_non_quad && on_worker && holding && !offline_preload
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EarlyMeshSource {
    EarlyMeshFile,
    DrawnFallback,
    Empty,
}

impl EarlyMeshSource {
    const fn as_str(self) -> &'static str {
        match self {
            Self::EarlyMeshFile => "early-mesh-pipelines.txt",
            Self::DrawnFallback => "drawn-pipelines.txt",
            Self::Empty => "none",
        }
    }
}

/// Builds a first-draw rank lookup table for `XIAOHU_MESH_WARM_EARLY`.
/// Prefers `early-mesh-pipelines.txt` (exact early non-quad mesh bind order
/// from prior runs); falls back on the first run to `drawn-pipelines.txt`
/// (chronological first-draw order) so Run #1 already warms the scene's first
/// mesh PSOs without waiting for a second run.
fn build_early_mesh_rank_table(
    early_mesh: &[String],
    drawn: &[String],
) -> (EarlyMeshSource, HashMap<String, usize>) {
    let (source, keys) = if !early_mesh.is_empty() {
        (EarlyMeshSource::EarlyMeshFile, early_mesh)
    } else if !drawn.is_empty() {
        (EarlyMeshSource::DrawnFallback, drawn)
    } else {
        (EarlyMeshSource::Empty, &[][..])
    };
    let mut table = HashMap::with_capacity(keys.len());
    for (rank, key) in keys.iter().enumerate() {
        table.entry(key.clone()).or_insert(rank);
    }
    (source, table)
}

/// Sorts collected early-mesh candidates by chronological first-draw rank and
/// splits them into `(selected, dropped)` at `cap` so overflow entries can be
/// released through [`crate::host::release_warmed_pso`].
fn partition_early_mesh_candidates<T>(mut items: Vec<(usize, T)>, cap: usize) -> (Vec<T>, Vec<T>) {
    if cap == 0 || items.is_empty() {
        return (Vec::new(), items.into_iter().map(|(_, item)| item).collect());
    }
    items.sort_by_key(|(rank, _)| *rank);
    let rest = if items.len() > cap { items.split_off(cap) } else { Vec::new() };
    (
        items.into_iter().map(|(_, item)| item).collect(),
        rest.into_iter().map(|(_, item)| item).collect(),
    )
}

/// Sorts collected early-mesh candidates by chronological first-draw rank and
/// retains at most `cap` lowest-rank entries.
#[cfg(test)]
fn select_early_mesh_candidates<T>(items: Vec<(usize, T)>, cap: usize) -> Vec<T> {
    partition_early_mesh_candidates(items, cap).0
}

struct EarlyMeshRankTable {
    source: EarlyMeshSource,
    ranks: HashMap<String, usize>,
}

fn early_mesh_rank_table() -> &'static EarlyMeshRankTable {
    static TABLE: OnceLock<EarlyMeshRankTable> = OnceLock::new();
    TABLE.get_or_init(|| {
        let early = super::created::early_mesh_ordered();
        let drawn = if early.is_empty() {
            super::created::drawn_ordered()
        } else {
            Vec::new()
        };
        let (source, ranks) = build_early_mesh_rank_table(&early, &drawn);
        EarlyMeshRankTable { source, ranks }
    })
}

struct EarlyMeshCandidate {
    root: windows::Win32::Graphics::Direct3D12::ID3D12RootSignature,
    pso: windows::Win32::Graphics::Direct3D12::ID3D12PipelineState,
}

// SAFETY: D3D12 root signatures and pipeline states are free-threaded immutable
// COM objects; `HostPipeline` already exposes them across threads.
unsafe impl Send for EarlyMeshCandidate {}

static EARLY_MESH_CANDIDATES: Mutex<Vec<(usize, EarlyMeshCandidate)>> = Mutex::new(Vec::new());
static EARLY_MESH_WARM_DONE: std::sync::Once = std::sync::Once::new();
static ENTRY_BINDS_STOP: AtomicBool = AtomicBool::new(false);
static ENTRY_BINDS_RUNNING: AtomicBool = AtomicBool::new(false);

struct EntryBindsRunGuard;

impl Drop for EntryBindsRunGuard {
    fn drop(&mut self) {
        ENTRY_BINDS_RUNNING.store(false, Ordering::Release);
    }
}

fn release_early_mesh_candidates(items: impl IntoIterator<Item = EarlyMeshCandidate>) {
    for cand in items {
        crate::host::release_warmed_pso(cand.pso);
    }
}

fn drop_early_mesh_candidates() {
    let raw = {
        let mut guard = EARLY_MESH_CANDIDATES.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    };
    release_early_mesh_candidates(raw.into_iter().map(|(_, cand)| cand));
}

/// Signals the background `XIAOHU_ENTRY_BINDS` thread to stop cleanly at
/// shutdown (no-op when not running; bounded to 100 ms).
pub(super) fn stop_entry_binds() {
    ENTRY_BINDS_STOP.store(true, Ordering::Release);
    if !ENTRY_BINDS_RUNNING.load(Ordering::Acquire) {
        return;
    }
    let deadline = Instant::now() + Duration::from_millis(100);
    while ENTRY_BINDS_RUNNING.load(Ordering::Acquire) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn collect_early_mesh_candidate(names: Names<'_>, host_pso: &HostPipeline) {
    let table = early_mesh_rank_table();
    let Some(&rank) = table.ranks.get(names.placed_in(&table.ranks)) else {
        return;
    };
    let cand = EarlyMeshCandidate {
        root: host_pso.root.clone(),
        pso: host_pso.pso.clone(),
    };
    EARLY_MESH_CANDIDATES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((rank, cand));
}

/// Runs once at startup hold end on a single thread when
/// `XIAOHU_MESH_WARM_EARLY` is active: warms only the lowest-rank `<= cap`
/// non-quad mesh PSOs sequentially in first-draw order using one temporary
/// allocator and list, then immediately drops all temporary D3D12 objects and
/// candidate references before gameplay begins.
fn run_early_mesh_warm_at_hold_end() {
    EARLY_MESH_WARM_DONE.call_once(|| warm_early_meshes(false));
}

/// `XIAOHU_ENTRY_BINDS`: the same pipelines, bound on a thread of their own
/// while the title goes from its start through the menu into the loading
/// screen, so that no loading waits for it.
///
/// The host does work of its own at the first `SetPipelineState` of a mesh
/// pipeline, 0.2 to 0.5 ms on average and up to 10. The first world binds
/// about 480 of them for the first time (the loading scene's counted in), some
/// 300 in its own first 0.2 s: 80 to 106 ms of the recording threads in its
/// first frame, which took 53 to 84. A world
/// loaded later, with them bound, comes in frames of 16 to 30 ms.
///
/// `mesh`: those mesh pipelines. `compute`: the compute pipelines worlds
/// dispatch (`XIAOHU_ENTRY_BINDS_COMPUTE`, [`warm_entry_computes`]), behind them.
fn start_entry_binds(mesh: bool, compute: bool) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let drop_all = || {
            if mesh {
                drop_early_mesh_candidates();
            }
            release_early_mesh_candidates(take_entry_computes());
        };
        if ENTRY_BINDS_STOP.load(Ordering::Acquire) {
            drop_all();
            return;
        }
        ENTRY_BINDS_RUNNING.store(true, Ordering::Release);
        let run_guard = EntryBindsRunGuard;
        let bind_guard = super::host::EntryBindsGuard::enter();
        let spawned = std::thread::Builder::new().name("xiaohu-entry-binds".into()).spawn(move || {
            let _run_guard = run_guard;
            let _bind_guard = bind_guard;
            xiaohu_core::threads::hint_background();
            // Below normal.
            set_current_thread_priority(-1);
            if mesh {
                EARLY_MESH_WARM_DONE.call_once(|| warm_early_meshes(true));
            }
            if compute {
                warm_entry_computes();
            }
        });
        if let Err(e) = spawned {
            drop_all();
            tracing::warn!("pipelines (XIAOHU_ENTRY_BINDS): no thread ({e}); the first world binds its pipelines itself");
        }
    });
}

/// With this many compute pipelines noted as dispatched, this PC has shown a
/// world before (one dispatches some 700): its own list says enough.
const ENTRY_COMPUTES_KNOWN: usize = 400;

/// Whether the compute pipeline `key` is bound ahead: dispatched on this PC
/// before; while this PC knows few, also one of the shipped list (which holds
/// those of every world seen, about twice as many as one run uses).
fn binds_compute_ahead(key: &str, here: &HashSet<String>, shipped: Option<&HashMap<String, usize>>) -> bool {
    here.contains(key) || (here.len() < ENTRY_COMPUTES_KNOWN && shipped.is_some_and(|s| s.contains_key(key)))
}

/// Root signatures and pipelines ([`EarlyMeshCandidate`]) of compute
/// pipelines the start made, for [`warm_entry_computes`].
static ENTRY_COMPUTES: Mutex<Vec<EarlyMeshCandidate>> = Mutex::new(Vec::new());

fn take_entry_computes() -> Vec<EarlyMeshCandidate> {
    std::mem::take(&mut *ENTRY_COMPUTES.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The start made the compute pipeline `key`: kept for [`warm_entry_computes`]
/// if worlds dispatch it.
fn collect_entry_compute(key: &str, host_pso: &HostPipeline) {
    static HERE: OnceLock<HashSet<String>> = OnceLock::new();
    let here = HERE.get_or_init(super::created::dispatched);
    if !binds_compute_ahead(key, here, super::first_use::active().map(|m| &m.compute_ranks)) {
        return;
    }
    let cand = EarlyMeshCandidate { root: host_pso.root.clone(), pso: host_pso.pso.clone() };
    ENTRY_COMPUTES.lock().unwrap_or_else(|e| e.into_inner()).push(cand);
}

/// Binds the collected compute pipelines once, on the thread of
/// [`start_entry_binds`], on one list that is never sent. For mesh pipelines
/// that was measured to be enough: the first real bind took 241 us without and
/// 16 with it, the first dispatch behind a bind under 1 us either way. The
/// same calls, pace, limit and stops as theirs.
fn warm_entry_computes() {
    use windows::Win32::Graphics::Direct3D12::{D3D12_COMMAND_LIST_TYPE_DIRECT, ID3D12CommandAllocator};

    let items = take_entry_computes();
    let candidates = items.len();
    if items.is_empty() {
        tracing::info!(candidates, "pipelines (XIAOHU_ENTRY_BINDS_COMPUTE): no compute pipeline to bind ahead");
        return;
    }
    let Some(host) = crate::host::host() else {
        return;
    };
    let started = Instant::now();
    // SAFETY: a plain object creation on the live host device.
    let allocator: windows::core::Result<ID3D12CommandAllocator> =
        unsafe { host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) };
    let list = crate::allocators::closed_list(crate::allocators::DIRECT, &host.device);
    let (Ok(allocator), Ok(list)) = (allocator, list) else {
        release_early_mesh_candidates(items);
        tracing::warn!("pipelines (XIAOHU_ENTRY_BINDS_COMPUTE): no command list; the first world binds its compute pipelines itself");
        return;
    };
    let (mut bound, mut spent_ns, mut longest_ns) = (0u64, 0u64, 0u64);
    let mut pace = EntryBindsPace::default();
    let mut stop = EarlyMeshStop::Continue;
    let mut failed = false;
    for cand in &items {
        stop = early_mesh_stop_reason(
            true,
            crate::draw::last_heap_pass() != 0,
            ENTRY_BINDS_STOP.load(Ordering::Acquire),
            spent_ns,
            HOLD_MESH_WARM_BUDGET_NS,
        );
        if stop != EarlyMeshStop::Continue {
            break;
        }
        let began = Instant::now();
        // SAFETY: the list is closed and never sent, so its allocator is free
        // for the next recording; `items` holds the objects it names until
        // the list and the allocator are gone.
        let ok = unsafe {
            allocator.Reset().is_ok()
                && list.Reset(&allocator, None).is_ok()
                && {
                    list.SetComputeRootSignature(&cand.root);
                    super::host::serialize_pso_bind(windows::core::Interface::as_raw(&cand.pso) as usize, || {
                        list.SetPipelineState(&cand.pso);
                    });
                    list.Dispatch(1, 1, 1);
                    list.Close().is_ok()
                }
        };
        if !ok {
            failed = true;
            break;
        }
        let ns = began.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        bound += 1;
        spent_ns = spent_ns.saturating_add(ns);
        longest_ns = longest_ns.max(ns);
        if pace.rests(ns) {
            std::thread::sleep(EntryBindsPace::REST);
        }
    }
    drop(list);
    drop(allocator);
    release_early_mesh_candidates(items);
    tracing::info!(
        candidates,
        bound,
        stopped = ?stop,
        failed,
        worked_ms = spent_ns / 1_000_000,
        mean_us = spent_ns / 1_000 / bound.max(1),
        longest_us = longest_ns / 1_000,
        ms = started.elapsed().as_millis() as u64,
        "pipelines (XIAOHU_ENTRY_BINDS_COMPUTE): compute pipelines bound ahead of the first world"
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EarlyMeshStop {
    Continue,
    World,
    Shutdown,
    Budget,
}

#[inline]
fn early_mesh_stop_reason(
    behind: bool,
    world_drawn: bool,
    shutdown: bool,
    spent_ns: u64,
    budget_ns: u64,
) -> EarlyMeshStop {
    if behind && shutdown {
        EarlyMeshStop::Shutdown
    } else if behind && world_drawn {
        EarlyMeshStop::World
    } else if !hold_warm_within_budget(spent_ns, budget_ns) {
        EarlyMeshStop::Budget
    } else {
        EarlyMeshStop::Continue
    }
}

/// The pace of [`start_entry_binds`]: it rests often, as the host's locks it
/// takes are those of the threads that draw the menu.
#[derive(Default)]
struct EntryBindsPace {
    since_rest_ns: u64,
}

impl EntryBindsPace {
    const WORK_NS: u64 = 4_000_000;
    const REST: Duration = Duration::from_millis(1);

    /// `ns` were spent on a pipeline: whether to rest now.
    fn rests(&mut self, ns: u64) -> bool {
        self.since_rest_ns = self.since_rest_ns.saturating_add(ns);
        let rest = self.since_rest_ns >= Self::WORK_NS;
        if rest {
            self.since_rest_ns = 0;
        }
        rest
    }
}

/// Binds the collected pipelines once. `behind`: on a thread of its own behind
/// the hold ([`start_entry_binds`]), with rests, and no more of them once a
/// world is drawn.
fn warm_early_meshes(behind: bool) {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_COMMAND_LIST_TYPE_DIRECT, ID3D12CommandAllocator, ID3D12GraphicsCommandList6,
    };
    use windows::core::Interface;

    let switch = if behind { "XIAOHU_ENTRY_BINDS" } else { "XIAOHU_MESH_WARM_EARLY" };
    let cap = crate::perf_flags::early_mesh_cap();
    let raw = {
        let mut guard = EARLY_MESH_CANDIDATES.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    };
    let total_candidates = raw.len();
    let source = early_mesh_rank_table().source.as_str();
    let (selected, overflow) = partition_early_mesh_candidates(raw, cap);
    release_early_mesh_candidates(overflow);
    let target_count = selected.len();
    if selected.is_empty() {
        tracing::info!(
            source,
            candidates = total_candidates,
            warmed = 0u64,
            cap,
            skipped_budget = 0u64,
            skipped_err = 0u64,
            ms = 0u64,
            "pipelines ({switch}): compact sequential mesh warm-up complete"
        );
        return;
    }
    let Some(host) = crate::host::host() else {
        release_early_mesh_candidates(selected);
        return;
    };
    let started = Instant::now();
    let mut warmed = 0u64;
    let mut skipped_budget = 0u64;
    let mut skipped_err = 0u64;
    // Left out as a world was already on the screen (or shutdown began).
    let mut skipped_world = 0u64;
    let mut worked_ns = 0u64;

    // Keep the previously recorded candidate alive until the next reset or
    // until the temporary allocator and command list are dropped below.
    let mut prev: Option<EarlyMeshCandidate> = None;
    let mut remaining: Vec<EarlyMeshCandidate> = Vec::new();

    // Temporary single allocator + list dropped at end of this block so
    // zero warm-up D3D12 objects linger in worker TLS during gameplay.
    {
        // SAFETY: plain D3D12 direct command allocator creation on the live host device.
        let alloc_res: windows::core::Result<ID3D12CommandAllocator> =
            unsafe { host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) };
        let list_res = crate::allocators::closed_list(crate::allocators::DIRECT, &host.device);
        let list6_res = list_res.as_ref().ok().and_then(|l| l.cast::<ID3D12GraphicsCommandList6>().ok());

        if let (Ok(allocator), Ok(list), Some(list6)) = (alloc_res, list_res, list6_res) {
            let mut spent_ns = 0u64;
            let mut pace = EntryBindsPace::default();
            let mut iter = selected.into_iter();
            while let Some(cand) = iter.next() {
                match early_mesh_stop_reason(
                    behind,
                    crate::draw::last_heap_pass() != 0,
                    ENTRY_BINDS_STOP.load(Ordering::Acquire),
                    spent_ns,
                    HOLD_MESH_WARM_BUDGET_NS,
                ) {
                    EarlyMeshStop::Shutdown | EarlyMeshStop::World => {
                        skipped_world += 1 + iter.len() as u64;
                        remaining.push(cand);
                        remaining.extend(iter);
                        break;
                    }
                    EarlyMeshStop::Budget => {
                        skipped_budget += 1 + iter.len() as u64;
                        remaining.push(cand);
                        remaining.extend(iter);
                        break;
                    }
                    EarlyMeshStop::Continue => {}
                }
                let reset_t0 = Instant::now();
                // SAFETY: `list` is closed and never submitted to any queue,
                // so `allocator` has no in-flight GPU work and may be reset
                // before every dummy record; `prev` is released only after the
                // reset succeeds or the temporary list and allocator drop.
                let reset_ok = unsafe {
                    allocator.Reset().is_ok() && list.Reset(&allocator, None).is_ok()
                };
                let reset_ns = reset_t0.elapsed().as_nanos().min(u64::MAX as u128) as u64;
                if !reset_ok {
                    let left = 1 + iter.len() as u64;
                    skipped_err += left;
                    HOLD_MESH_WARM_ERR_SKIPPED.fetch_add(left, Ordering::Relaxed);
                    remaining.push(cand);
                    remaining.extend(iter);
                    break;
                }
                if let Some(old) = prev.take() {
                    crate::host::release_warmed_pso(old.pso);
                }
                let bind_t0 = Instant::now();
                // SAFETY: `list` is open on `allocator`; `cand.root` and
                // `cand.pso` remain alive in `prev` until the next reset or
                // until `list6`, `list`, and `allocator` are dropped.
                let closed_ok = unsafe {
                    list.SetGraphicsRootSignature(&cand.root);
                    super::host::serialize_pso_bind(
                        windows::core::Interface::as_raw(&cand.pso) as usize,
                        || list.SetPipelineState(&cand.pso),
                    );
                    list6.DispatchMesh(1, 1, 1);
                    list.Close().is_ok()
                };
                let dt_ns = reset_ns.saturating_add(bind_t0.elapsed().as_nanos().min(u64::MAX as u128) as u64);
                spent_ns = spent_ns.saturating_add(dt_ns);
                prev = Some(cand);
                if closed_ok {
                    warmed += 1;
                    HOLD_MESH_WARM_COUNT.fetch_add(1, Ordering::Relaxed);
                    MESH_WARM_STATS.record_ns(dt_ns);
                } else {
                    // `list` may still be open or the device removed: stop
                    // reusing this allocator/list immediately.
                    let left = 1 + iter.len() as u64;
                    skipped_err += left;
                    HOLD_MESH_WARM_ERR_SKIPPED.fetch_add(left, Ordering::Relaxed);
                    remaining.extend(iter);
                    break;
                }
                if behind
                    && pace.rests(dt_ns)
                    && !ENTRY_BINDS_STOP.load(Ordering::Acquire)
                    && crate::draw::last_heap_pass() == 0
                {
                    std::thread::sleep(EntryBindsPace::REST);
                }
            }
            worked_ns = spent_ns;
            if skipped_budget > 0 {
                HOLD_MESH_WARM_BUDGET_SKIPPED.fetch_add(skipped_budget, Ordering::Relaxed);
            }
        } else {
            skipped_err = target_count as u64;
            HOLD_MESH_WARM_ERR_SKIPPED.fetch_add(skipped_err, Ordering::Relaxed);
            remaining = selected;
        }
    }
    if let Some(old) = prev {
        crate::host::release_warmed_pso(old.pso);
    }
    release_early_mesh_candidates(remaining);

    tracing::info!(
        source,
        candidates = total_candidates,
        selected = target_count,
        warmed,
        cap,
        skipped_budget,
        skipped_err,
        skipped_world,
        worked_ms = worked_ns / 1_000_000,
        ms = started.elapsed().as_millis() as u64,
        budget_ms = HOLD_MESH_WARM_BUDGET_MS,
        "pipelines ({switch}): compact sequential mesh warm-up complete"
    );
}

/// The host's work at the first real bind of `p` on a recording thread took
/// `took`: a mesh pipeline made in play, any with `XIAOHU_HITCH_EXPLAIN`. One
/// of [`LONG_WAIT`] or more is named, in few lines ([`WaitLines`]).
pub(crate) fn note_first_bind(p: &HostPipeline, took: Duration) {
    static LINES: Mutex<WaitLines> = Mutex::new(WaitLines::new());
    let ns = took.as_nanos() as u64;
    if p.mesh {
        FIRST_MESH_BIND_STATS.record_ns(ns);
    } else {
        FIRST_OTHER_BIND_STATS.record_ns(ns);
    }
    if !long_in_play(took, holding_input()) {
        return;
    }
    let says = LINES.lock().unwrap_or_else(|e| e.into_inner()).says(took, lines_clock());
    let Some(left_out) = says else { return };
    let kind = match (p.compute, p.mesh) {
        (true, _) => "compute",
        (_, true) => "mesh",
        _ => "vertex",
    };
    tracing::info!(
        ms = format_args!("{:.1}", ns as f64 / 1e6),
        kind,
        shaders = %p.name,
        left_out,
        frame = crate::frame::current(),
        "pipeline: its first bind took the driver long"
    );
}

/// Records the first real mesh dispatch duration (`DispatchMesh` or indirect
/// mesh `ExecuteIndirect`) on a recording thread for a worker-made in-play
/// mesh pipeline.
pub(crate) fn note_first_mesh_draw(ns: u64) {
    FIRST_MESH_DRAW_STATS.record_ns(ns);
}

/// Records one dummy `DispatchMesh(1, 1, 1)` for `host_pso` on this worker's
/// reusable command list and allocator, closes the list, and never executes it.
/// Any failure skips the warm-up without failing the pipeline.
fn warm_mesh(host_pso: &HostPipeline) {
    use windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList6;
    use windows::core::Interface;

    let _zone = xiaohu_tracy::zone!("pipeline: mesh warm-up");
    let Some(host) = crate::host::host() else {
        MESH_WARM_SKIPPED.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let began = Instant::now();
    let ok = MESH_WARM_LIST
        .try_with(|cell| {
            let mut slot = cell.borrow_mut();
            if slot.is_none() {
                let Ok(list) = crate::allocators::closed_list(crate::allocators::DIRECT, &host.device)
                else {
                    return false;
                };
                let Ok(list6) = list.cast::<ID3D12GraphicsCommandList6>() else {
                    return false;
                };
                *slot = Some(MeshWarmList { list, list6 });
            }
            let warm = slot.as_ref().expect("populated above");
            let Ok(lease) = crate::allocators::open(crate::allocators::DIRECT, &warm.list) else {
                // Reset failed: discard the cached list so the next warm-up creates a fresh one.
                *slot = None;
                return false;
            };
            // SAFETY: `warm.list` is open via `allocators::open`; `host_pso.root`
            // and `host_pso.pso` stay alive through `Close()`. The list is never
            // submitted to any queue.
            let closed = unsafe {
                warm.list.SetGraphicsRootSignature(&host_pso.root);
                host_pso.first_bind.run(host_pso.pso.as_raw() as usize, || {
                    warm.list.SetPipelineState(&host_pso.pso);
                });
                warm.list6.DispatchMesh(1, 1, 1);
                warm.list.Close()
            };
            lease.closed();
            drop(lease);
            if closed.is_err() {
                *slot = None;
                return false;
            }
            true
        })
        .unwrap_or(false);
    if ok {
        MESH_WARM_STATS.record_ns(began.elapsed().as_nanos() as u64);
    } else {
        MESH_WARM_SKIPPED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Logs one summary line for `XIAOHU_MESH_WARM` / `XIAOHU_MESH_WARM_HOLD`
/// warm-ups and first real mesh binds/draws on recording threads. Cheap to
/// call on the 5-second periodic tick (skipped unless in-play warming, hitch
/// explainer, or in-play mesh pipeline creation is active).
pub(crate) fn mesh_warm_summary_line(at_exit: bool) {
    let on = crate::perf_flags::mesh_warm();
    let hold_on = crate::perf_flags::mesh_warm_hold();
    let hitch_on = crate::hitch::enabled();
    let worker_mesh = WORKER_IN_PLAY_MESH.load(Ordering::Relaxed);
    let title_mesh = TITLE_IN_PLAY_MESH.load(Ordering::Relaxed);
    let skipped = MESH_WARM_SKIPPED.load(Ordering::Relaxed);
    if !at_exit
        && !on
        && !hitch_on
        && worker_mesh == 0
        && title_mesh == 0
        && skipped == 0
    {
        return;
    }
    let hold_warmed = HOLD_MESH_WARM_COUNT.load(Ordering::Relaxed);
    let hold_budget_skipped = HOLD_MESH_WARM_BUDGET_SKIPPED.load(Ordering::Relaxed);
    let hold_err_skipped = HOLD_MESH_WARM_ERR_SKIPPED.load(Ordering::Relaxed);
    let warm = MESH_WARM_STATS.snapshot();
    let bind = FIRST_MESH_BIND_STATS.snapshot();
    let other = FIRST_OTHER_BIND_STATS.snapshot();
    let draw = FIRST_MESH_DRAW_STATS.snapshot();
    let tag = if at_exit { "exit" } else { "periodic" };
    tracing::info!(
        when = tag,
        enabled = on,
        hold_enabled = hold_on,
        hold_warmed,
        hold_budget_skipped,
        hold_err_skipped,
        worker_in_play_mesh = worker_mesh,
        title_in_play_mesh = title_mesh,
        warmed = warm.count,
        warm_skipped = skipped,
        warm_mean_us = format_args!("{:.1}", warm.mean_us),
        warm_p99_us = format_args!("{:.1}", warm.p99_us),
        warm_max_us = format_args!("{:.1}", warm.max_us),
        first_bind_n = bind.count,
        first_bind_mean_us = format_args!("{:.1}", bind.mean_us),
        first_bind_p99_us = format_args!("{:.1}", bind.p99_us),
        first_bind_max_us = format_args!("{:.1}", bind.max_us),
        other_first_bind_n = other.count,
        other_first_bind_mean_us = format_args!("{:.1}", other.mean_us),
        other_first_bind_max_us = format_args!("{:.1}", other.max_us),
        first_draw_n = draw.count,
        first_draw_mean_us = format_args!("{:.1}", draw.mean_us),
        first_draw_p99_us = format_args!("{:.1}", draw.p99_us),
        first_draw_max_us = format_args!("{:.1}", draw.max_us),
        "mesh warm-up summary (XIAOHU_MESH_WARM)"
    );
}

/// The workers ran out of work: the "host pipelines: all made" line, after
/// a batch of 10 or more.
fn say_drained() {
    use super::blobs::{LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        let (from_blob, compiled) = super::blobs::in_play_counts();
        tracing::debug!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed),
            created_in_play = from_blob.n + compiled.n,
            created_in_play_from_blob = from_blob.n,
            from_blob_driver_ms = format_args!("{:.1}", from_blob.total_ms),
            from_blob_longest_ms = format_args!("{:.1}", from_blob.longest_ms),
            created_in_play_compiled = compiled.n,
            compiled_driver_ms = format_args!("{:.1}", compiled.total_ms),
            compiled_longest_ms = format_args!("{:.1}", compiled.longest_ms),
            blocked_ms_total = format_args!("{:.3}", blocked_ms()),
            kept_for_draws = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
            kept_warm_graphics = KEPT_WARM_GRAPHICS.load(Ordering::Relaxed),
            in_play_ahead_kept = IN_PLAY_AHEAD_KEPT.load(Ordering::Relaxed),
            kept_compute = KEPT_COMPUTE.load(Ordering::Relaxed),
            released_unasked = RELEASED.load(Ordering::Relaxed),
            not_made_blob_on_disk = super::blobs::PASSED_OVER.load(Ordering::Relaxed),
            lasting_waits_kept = KEPT[0].load(Ordering::Relaxed),
            lasting_waits_lost = KEPT[1].load(Ordering::Relaxed),
            lasting_wait_ms = KEPT_MS.load(Ordering::Relaxed),
            compile_dropped = COMPILE_DROPPED.load(Ordering::Relaxed),
            created_graphics = CREATED[0].load(Ordering::Relaxed),
            created_compute = CREATED[1].load(Ordering::Relaxed),
            short_wait_episodes = SHORT[0].load(Ordering::Relaxed),
            short_wait_episode_ms = SHORT[1].load(Ordering::Relaxed),
            watchdog_feeds = FEEDS.load(Ordering::Relaxed),
            resident_gb = %crate::host::resident_gb(crate::host::private_resident()),
            workers_waiting_s = WORKER_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            workers_making_s = WORKER_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            translating_s = super::TRANSLATION_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            waiting_for_translations_s =
                super::TRANSLATION_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            "host pipelines: all made"
        );
    }
}

/// Breakable-glass alpha prepass pixel shader that crashes AMD's `amdxc64`
/// shader compiler on RX 9060 XT / 9070 XT (RDNA 3/4). Skipped automatically
/// on AMD GPUs unless `XIAOHU_AMD_GLASS_PREPASS=1`.
const AMD_GLASS_PREPASS: &str = "cad3ecfdcdcf2a7d";

/// Parses `VICTORY_LEAVE_OUT` / `XIAOHU_LEAVE_OUT` hashes (with an optional `0x` prefix) and invalid entries.
fn parse_leave_out(value: Option<&str>) -> (Vec<String>, Vec<String>) {
    let mut hashes = Vec::new();
    let mut invalid = Vec::new();
    for raw in value.unwrap_or_default().split(',') {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        let hash = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or(token)
            .to_ascii_lowercase();
        if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            if !hashes.contains(&hash) {
                hashes.push(hash);
            }
        } else {
            invalid.push(token.to_owned());
        }
    }
    (hashes, invalid)
}

/// Shader hashes whose pipelines are skipped via `VICTORY_LEAVE_OUT` / `XIAOHU_LEAVE_OUT=<hash>[,...]`.
fn leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let value = std::env::var("XIAOHU_LEAVE_OUT")
            .or_else(|_| std::env::var("VICTORY_LEAVE_OUT"))
            .ok();
        let (hashes, invalid) = parse_leave_out(value.as_deref());
        if !invalid.is_empty() {
            tracing::warn!(
                invalid = ?invalid,
                valid = hashes.len(),
                "XIAOHU_LEAVE_OUT ignored invalid shader hash entries"
            );
        }
        hashes
    })
}

fn amd_glass_left_out_for(keep: bool, is_amd: bool, on_wine: bool, has_glass: bool) -> bool {
    !keep && is_amd && !on_wine && has_glass
}

fn amd_glass_left_out(shaders: &[Arc<Shader>]) -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    let keep = *KEEP.get_or_init(xiaohu_core::config::amd_glass_prepass);
    if keep {
        return false;
    }
    static IS_AMD: OnceLock<bool> = OnceLock::new();
    let is_amd = *IS_AMD.get_or_init(|| crate::host::host().is_some_and(|h| h.is_amd()));
    let has_glass = shaders.iter().any(|s| s.hash.eq_ignore_ascii_case(AMD_GLASS_PREPASS));
    amd_glass_left_out_for(keep, is_amd, crate::host::on_wine(), has_glass)
}

/// Mesh shader that triggers a device removal on AMD RX 9000 (RDNA 4) cards.
/// Skipped by default on RX 9000 (`XIAOHU_AMD_LEAVE_OUT=default`).
const AMD_MESH_RX9000: &str = "06a8af4c912176a2";

/// Parses `XIAOHU_AMD_LEAVE_OUT` / `VICTORY_AMD_LEAVE_OUT` into lowercase
/// 16-hex hashes to skip for the active host (`is_amd`, `is_rx9000`).
fn parse_amd_leave_out(value: Option<&str>, is_amd: bool, is_rx9000: bool) -> Vec<String> {
    let raw = value.map(str::trim).filter(|s| !s.is_empty());
    let Some(raw) = raw else {
        return if is_rx9000 {
            vec![AMD_MESH_RX9000.to_string()]
        } else {
            Vec::new()
        };
    };
    let lower = raw.to_ascii_lowercase();
    if matches!(lower.as_str(), "0" | "off" | "none" | "false") {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut push_unique = |h: &str| {
        if !out.iter().any(|x| x == h) {
            out.push(h.to_string());
        }
    };
    for part in raw.split(',') {
        let tok = part.trim();
        if tok.is_empty() {
            continue;
        }
        let tl = tok.to_ascii_lowercase();
        match tl.as_str() {
            "1" | "on" => push_unique(AMD_MESH_RX9000),
            "default" => {
                if is_rx9000 || (is_amd && is_rx9000) {
                    push_unique(AMD_MESH_RX9000);
                }
            }
            _ => {
                let hex = tl.strip_prefix("0x").unwrap_or(&tl);
                if hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    push_unique(hex);
                }
            }
        }
    }
    out
}

fn amd_leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let val = std::env::var("XIAOHU_AMD_LEAVE_OUT")
            .or_else(|_| std::env::var("VICTORY_AMD_LEAVE_OUT"))
            .ok();
        let is_amd = xiaohu_shader::emit::host_is_amd();
        let is_rx9000 = crate::amdgen::is_host_amd_rx9000();
        parse_amd_leave_out(val.as_deref(), is_amd, is_rx9000)
    })
}

/// Short summary string for the startup AMD switches log line.
pub(crate) fn amd_leave_out_summary() -> String {
    let list = amd_leave_out();
    if list.is_empty() {
        "0".to_string()
    } else if list.len() == 1 && list[0] == AMD_MESH_RX9000 {
        "1".to_string()
    } else {
        list.join(",")
    }
}

/// Compute temporal resolve for the see-through / glass reflection layer
/// (`CS_TemporalResolve1_Alpha`). Opt-in skip while hardware ray tracing is off
/// (`XIAOHU_GLASS_RESOLVE_SKIP=1`); kept whenever hardware ray tracing is on.
const GLASS_RESOLVE_HASH: &str = "34992f2b65a789a5";

/// Parses `XIAOHU_GLASS_RESOLVE_SKIP` (alias `VICTORY_GLASS_RESOLVE_SKIP`;
/// `XIAOHU_` takes precedence), default off. Returns `(requested, invalid)`.
fn parse_glass_resolve_skip(primary: Option<&str>, alias: Option<&str>) -> (bool, Option<String>) {
    let raw = primary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| alias.map(str::trim).filter(|s| !s.is_empty()));
    let Some(val) = raw else {
        return (false, None);
    };
    let lower = val.to_ascii_lowercase();
    match lower.as_str() {
        "1" | "on" | "true" | "yes" => (true, None),
        "0" | "off" | "false" | "no" => (false, None),
        _ => (false, Some(val.to_owned())),
    }
}

/// Evaluates whether the glass temporal resolve should be left out for this run.
/// Strictly inactive when `hw_rt` is true so ray-traced window reflections stay intact.
fn glass_resolve_skip_active(
    hw_rt: bool,
    primary: Option<&str>,
    alias: Option<&str>,
) -> (bool, bool, Option<String>) {
    let (requested, invalid) = parse_glass_resolve_skip(primary, alias);
    (requested && !hw_rt, requested, invalid)
}

fn glass_resolve_left_out(shaders: &[Arc<Shader>]) -> bool {
    static SKIP: OnceLock<bool> = OnceLock::new();
    let skip = *SKIP.get_or_init(|| {
        let primary = std::env::var("XIAOHU_GLASS_RESOLVE_SKIP").ok();
        let alias = std::env::var("VICTORY_GLASS_RESOLVE_SKIP").ok();
        let hw_rt = xiaohu_shader::emit::hw_rt();
        let (active, requested, invalid) =
            glass_resolve_skip_active(hw_rt, primary.as_deref(), alias.as_deref());
        if let Some(bad) = invalid {
            tracing::warn!(
                value = %bad,
                "XIAOHU_GLASS_RESOLVE_SKIP: unrecognized value (expected 0/off or 1/on), keeping default off"
            );
        } else if requested && hw_rt {
            tracing::info!(
                "pipelines: XIAOHU_GLASS_RESOLVE_SKIP=1 ignored while hardware ray tracing is on (keeping {GLASS_RESOLVE_HASH} for RT window reflections)"
            );
        } else {
            tracing::info!(
                active,
                hw_rt,
                "pipelines: glass temporal resolve skip (XIAOHU_GLASS_RESOLVE_SKIP): {}",
                if active {
                    "on (leaving out 34992f2b65a789a5 while ray tracing is off)"
                } else {
                    "off"
                }
            );
        }
        active
    });
    skip && shaders
        .iter()
        .any(|s| s.hash.eq_ignore_ascii_case(GLASS_RESOLVE_HASH))
}

fn left_out_from(
    shaders: &[Arc<Shader>],
    leave_out: &[String],
    glass_prepass_skipped: bool,
    amd_leave_out_skipped: bool,
    glass_resolve_skipped: bool,
) -> Option<&'static str> {
    // Driver-crash safety workarounds, not diagnostic skips. Keep them
    // authoritative even if a future shader-name classifier overlaps a hash.
    if glass_prepass_skipped {
        return Some(
            "AMD amdxc64 breakable-glass prepass crash workaround (XIAOHU_AMD_GLASS_PREPASS=1 keeps it)",
        );
    }
    if amd_leave_out_skipped {
        return Some("AMD leave-out workaround (XIAOHU_AMD_LEAVE_OUT=0 keeps it)");
    }
    // The culling guard overrides user-selected XIAOHU_LEAVE_OUT diagnostics so
    // a producer cannot remain permanently absent from the dependency chain.
    if super::requires_cull_wait(shaders) {
        return None;
    }
    if glass_resolve_skipped {
        return Some(
            "see-through layer temporal resolve skipped while ray tracing is off (XIAOHU_GLASS_RESOLVE_SKIP=1)",
        );
    }
    if !leave_out.is_empty()
        && shaders.iter().any(|shader| leave_out.contains(&shader.hash))
    {
        return Some("named in XIAOHU_LEAVE_OUT");
    }
    None
}

fn ignored_culling_leave_out_hash<'a>(
    shaders: &'a [Arc<Shader>],
    hashes: &[String],
) -> Option<&'a str> {
    if hashes.is_empty() || !super::requires_cull_wait(shaders) {
        return None;
    }
    shaders
        .iter()
        .find(|shader| hashes.contains(&shader.hash))
        .map(|shader| shader.hash.as_str())
}

fn left_out(shaders: &[Arc<Shader>]) -> Option<&'static str> {
    static WARNED_CULL_LEAVE_OUT: OnceLock<()> = OnceLock::new();
    let hashes = leave_out();
    let glass_prepass_skipped = amd_glass_left_out(shaders);
    let amd_leave_out_skipped =
        !amd_leave_out().is_empty() && shaders.iter().any(|s| amd_leave_out().contains(&s.hash));
    let glass_resolve_skipped = glass_resolve_left_out(shaders);
    if !glass_prepass_skipped
        && !amd_leave_out_skipped
        && !glass_resolve_skipped
        && let Some(hash) = ignored_culling_leave_out_hash(shaders, hashes)
    {
        WARNED_CULL_LEAVE_OUT.get_or_init(|| {
            tracing::warn!(
                hash,
                "pipelines: XIAOHU_LEAVE_OUT entry is ignored for a dependent culling pipeline while XIAOHU_CULL_FIRST is enabled; set XIAOHU_CULL_FIRST=0 to allow diagnostic skipping (said once)"
            );
        });
    }
    left_out_from(
        shaders,
        hashes,
        glass_prepass_skipped,
        amd_leave_out_skipped,
        glass_resolve_skipped,
    )
}

/// Vectored exception guard for AMD `amdxc64.dll` null-page crashes on
/// pipeline worker threads (`XIAOHU_AMD_COMPILER_GUARD`).
mod amd_guard {
    use super::*;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    pub(super) const SLOTS: usize = 64;
    const MAX_CRASHED_WORKERS: usize = 4;
    const STUCK_WATCHDOG_SECS: u64 = 120;
    /// How often the guard looks once a worker was lost.
    const STUCK_LOOK_MS: u32 = 5_000;
    /// A look that took this long was no wait of [`STUCK_LOOK_MS`]: the PC slept,
    /// or the whole process stood.
    const STOOD_AFTER: Duration = Duration::from_secs(10);

    /// `XIAOHU_SLEEP_GUARD` (alias `VICTORY_SLEEP_GUARD`), on by default: time
    /// the PC slept is not the driver's.
    fn sleep_guard() -> bool {
        xiaohu_core::switch::asked_either("XIAOHU_SLEEP_GUARD", "VICTORY_SLEEP_GUARD").unwrap_or(true)
    }

    /// Whether the driver's compiler stands still after it lost a worker: work
    /// under way and nothing made or loaded for [`STUCK_WATCHDOG_SECS`].
    pub(super) struct StuckWatch {
        made: u64,
        since: Instant,
        sleep_guard: bool,
    }

    impl StuckWatch {
        pub(super) fn new(now: Instant, made: u64, sleep_guard: bool) -> Self {
            Self { made, since: now, sleep_guard }
        }

        /// The time starts anew at `now`.
        fn restart(&mut self, now: Instant) {
            self.since = now;
        }

        /// The look at `now`, after a wait that took `waited`. A compiler that was
        /// at work when the PC went to sleep had no time to go on either: the
        /// first look after it must not take the night for a driver that hangs.
        pub(super) fn look(&mut self, now: Instant, waited: Duration, made: u64, busy: bool) -> bool {
            let slept = self.sleep_guard && waited >= STOOD_AFTER;
            if made != self.made || !busy || slept {
                self.made = made;
                self.restart(now);
                return false;
            }
            now.saturating_duration_since(self.since).as_secs() >= STUCK_WATCHDOG_SECS
        }
    }

    const EXCEPTION_ACCESS_VIOLATION: i32 = 0xC000_0005u32 as i32;
    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
    const ACCESS_VIOLATION_READ: usize = 0;
    const ACCESS_VIOLATION_WRITE: usize = 1;
    const ACCESS_VIOLATION_EXECUTE: usize = 8;
    const GUARD_LOW_PAGE_LIMIT: usize = 0x1_0000;
    const GUARD_RDNA2_INDEXED_NULL_WRITE_ADDR: usize = 0x2000_000c;

    static AMDXC_BASE: AtomicU64 = AtomicU64::new(0);
    static AMDXC_END: AtomicU64 = AtomicU64::new(0);
    static EVENT: AtomicUsize = AtomicUsize::new(0);
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);
    static CRASHED_WORKERS: AtomicUsize = AtomicUsize::new(0);

    struct Slot {
        in_compile: AtomicBool,
        crashed: AtomicBool,
        place: Mutex<WorkerPlace>,
        /// The worker's thread, whose creations nobody may wait for once it is parked.
        thread: AtomicU32,
        fault_access: AtomicUsize,
        fault_addr: AtomicU64,
        rip_offset: AtomicU64,
        pending: Mutex<Option<Arc<Pending>>>,
    }

    impl Slot {
        const fn new() -> Self {
            Self {
                in_compile: AtomicBool::new(false),
                crashed: AtomicBool::new(false),
                place: Mutex::new(WorkerPlace::Spare),
                thread: AtomicU32::new(0),
                fault_access: AtomicUsize::new(0),
                fault_addr: AtomicU64::new(0),
                rip_offset: AtomicU64::new(0),
                pending: Mutex::new(None),
            }
        }
    }

    static REGISTRY: [Slot; SLOTS] = [const { Slot::new() }; SLOTS];

    thread_local! {
        static WORKER_SLOT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }

    static BAD_KEYS: Mutex<Option<HashSet<String>>> = Mutex::new(None);

    pub(super) struct Compile {
        slot: Option<usize>,
    }

    impl Compile {
        pub(super) fn begin(p: &Arc<Pending>, place: WorkerPlace) -> Self {
            Self::enter(p, place)
        }

        /// For a pipeline put off (`first_start`): a crash in it costs that
        /// thread and that pipeline, and none of the workers.
        pub(super) fn begin_spare(p: &Arc<Pending>) -> Self {
            Self::enter(p, WorkerPlace::Spare)
        }

        fn enter(p: &Arc<Pending>, place: WorkerPlace) -> Self {
            if !INSTALLED.load(Ordering::Acquire) {
                return Self { slot: None };
            }
            let slot = WORKER_SLOT.with(|c| {
                if let Some(s) = c.get() {
                    Some(s)
                } else {
                    let s = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
                    if s < SLOTS {
                        c.set(Some(s));
                        Some(s)
                    } else {
                        None
                    }
                }
            });
            if let Some(s) = slot {
                let entry = &REGISTRY[s];
                *entry.place.lock().unwrap_or_else(|e| e.into_inner()) = place;
                entry.thread.store(crate::host::thread_id(), Ordering::Relaxed);
                *entry.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(p.clone());
                entry.in_compile.store(true, Ordering::Release);
            }
            Self { slot }
        }
    }

    impl Drop for Compile {
        fn drop(&mut self) {
            if let Some(s) = self.slot {
                let entry = &REGISTRY[s];
                entry.in_compile.store(false, Ordering::Release);
                *entry.pending.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
        }
    }

    fn amdxc_range() -> Option<(u64, u64)> {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::System::ProcessStatus::{K32GetModuleInformation, MODULEINFO};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let name: Vec<u16> = "amdxc64.dll".encode_utf16().chain([0]).collect();
        // SAFETY: NUL-terminated DLL name; module remains loaded with the D3D12 device.
        unsafe {
            let module = GetModuleHandleW(name.as_ptr());
            if module.is_null() {
                return None;
            }
            let mut info = std::mem::zeroed::<MODULEINFO>();
            let ok = K32GetModuleInformation(
                GetCurrentProcess(),
                module,
                &mut info,
                std::mem::size_of::<MODULEINFO>() as u32,
            );
            if ok == 0 || info.SizeOfImage == 0 {
                return None;
            }
            let base = info.lpBaseOfDll as u64;
            Some((base, base.saturating_add(u64::from(info.SizeOfImage))))
        }
    }

    /// Names the driver and the translator.
    pub(super) fn fingerprint() -> String {
        let mut h = blake3::Hasher::new();
        h.update(crate::shader_cache::build_digest());
        if let Some(host) = crate::host::host() {
            h.update(&host.driver_stamp());
        }
        let hex = h.finalize().to_hex();
        hex[..16].to_string()
    }

    fn warm_bad_path() -> Option<std::path::PathBuf> {
        super::super::blobs::dir().map(|d| d.join("warm-bad.txt"))
    }

    pub(super) fn parse_bad_keys(text: &str, fp: &str) -> HashSet<String> {
        let tag = format!("fp={fp}");
        let mut keys = HashSet::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let mut parts = trimmed.split_whitespace();
            let Some(key) = parts.next() else { continue };
            if parts.any(|p| p == tag) {
                keys.insert(key.to_string());
            }
        }
        keys
    }

    pub(super) fn strike_line(key: &str, fp: &str, shaders: &str) -> String {
        format!("# strike {key} fp={fp} ended the compiler once: {shaders}")
    }

    pub(super) fn has_strike(listed: &str, key: &str, fp: &str) -> bool {
        let tag = format!("fp={fp}");
        listed.lines().any(|line| {
            let mut parts = line
                .trim_start()
                .strip_prefix("# strike ")
                .into_iter()
                .flat_map(str::split_whitespace);
            parts.next() == Some(key) && parts.next() == Some(tag.as_str())
        })
    }

    /// Whether the handler is in place: without it a crash in the compiler
    /// ends the game.
    pub(super) fn installed() -> bool {
        INSTALLED.load(Ordering::Acquire)
    }

    /// Every pipeline of `listed` that ended the compiler once or more.
    pub(super) fn parse_struck(listed: &str, fp: &str) -> HashSet<String> {
        let tag = format!("fp={fp}");
        let mut keys = parse_bad_keys(listed, fp);
        keys.extend(listed.lines().filter_map(|line| {
            let mut parts = line.trim_start().strip_prefix("# strike ")?.split_whitespace();
            let key = parts.next()?;
            (parts.next() == Some(tag.as_str())).then(|| key.to_owned())
        }));
        keys
    }

    /// What is not tried where nobody asks for it: one crash is enough.
    pub(super) fn struck() -> HashSet<String> {
        if installed() { struck_before() } else { HashSet::new() }
    }

    /// [`struck`] for the preparation from the launcher (`preload`). No guard is
    /// in place there: a crash in the compiler ends it, at the same pipeline
    /// every time. The game makes these when it needs them, with the guard.
    pub(super) fn struck_before() -> HashSet<String> {
        if !crate::amdgen::amd_compiler_guard() {
            return HashSet::new();
        }
        warm_bad_path().map_or_else(HashSet::new, |path| struck_in(&path, &fingerprint()))
    }

    pub(super) fn struck_in(path: &std::path::Path, fp: &str) -> HashSet<String> {
        std::fs::read_to_string(path).map_or_else(|_| HashSet::new(), |text| parse_struck(&text, fp))
    }

    pub(super) fn is_quarantined(key: &str) -> bool {
        if !crate::amdgen::amd_compiler_guard() {
            return false;
        }
        let mut guard = BAD_KEYS.lock().unwrap_or_else(|e| e.into_inner());
        let set = guard.get_or_insert_with(|| {
            let Some(path) = warm_bad_path() else {
                return HashSet::new();
            };
            let Ok(text) = std::fs::read_to_string(&path) else {
                return HashSet::new();
            };
            parse_bad_keys(&text, &fingerprint())
        });
        set.contains(key)
    }

    fn record_crash(key: &str, shaders: &str) {
        let fp = fingerprint();
        let Some(path) = warm_bad_path() else { return };
        let existing = std::fs::read_to_string(&path).unwrap_or_default();
        let line = if has_strike(&existing, key, &fp) {
            let mut guard = BAD_KEYS.lock().unwrap_or_else(|e| e.into_inner());
            guard.get_or_insert_with(HashSet::new).insert(key.to_string());
            format!("{key} fp={fp} # second amdxc64 crash: {shaders}")
        } else {
            strike_line(key, &fp, shaders)
        };
        if let Err(e) = append_line(&path, &line) {
            tracing::warn!(error = %e, path = %path.display(), "pipelines: the crash could not be noted for later runs");
        }
    }

    /// Appends `line` to the list at `path` as a line of its own, in one write.
    /// A run that ended while it wrote can leave the last line without its end;
    /// joined onto a strike, which is a comment, an entry would be no entry.
    pub(super) fn append_line(path: &std::path::Path, line: &str) -> std::io::Result<()> {
        use std::io::{Read, Seek, SeekFrom, Write};
        let mut file = std::fs::OpenOptions::new().create(true).read(true).append(true).open(path)?;
        let mut last = [b'\n'];
        if file.metadata()?.len() > 0 {
            file.seek(SeekFrom::End(-1))?;
            file.read_exact(&mut last)?;
        }
        let before = if last == [b'\n'] { "" } else { "\n" };
        file.write_all(format!("{before}{line}\n").as_bytes())
    }

    /// Human-readable label for Windows `EXCEPTION_ACCESS_VIOLATION`
    /// `ExceptionInformation[0]`.
    pub(super) fn fault_access_kind(access: usize) -> &'static str {
        match access {
            ACCESS_VIOLATION_READ => "read",
            ACCESS_VIOLATION_WRITE => "write",
            ACCESS_VIOLATION_EXECUTE => "execute",
            _ => "unknown",
        }
    }

    /// Parking a worker can strand driver locks. Inside `amdxc64.dll` on an active
    /// guarded worker slot, handle only:
    /// - near-null low-page reads or writes (`< 0x10000`, `ExceptionInformation[0]`
    ///   is read `0` or write `1`; execute faults and unknown access kinds pass
    ///   through), or
    /// - writes (`ExceptionInformation[0] == 1`) at the documented RDNA2
    ///   indexed-null-write address (`0x2000000c`).
    ///
    /// All other faults continue to the next handler.
    pub(super) fn is_guarded_fault(
        record: &windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD,
        rip: u64,
        amdxc: (u64, u64),
        slot: usize,
    ) -> bool {
        if record.ExceptionCode != EXCEPTION_ACCESS_VIOLATION
            || record.NumberParameters < 2
            || !(amdxc.0..amdxc.1).contains(&rip)
            || slot >= SLOTS
        {
            return false;
        }
        let access = record.ExceptionInformation[0];
        let addr = record.ExceptionInformation[1];
        let near_null_data_access =
            addr < GUARD_LOW_PAGE_LIMIT && matches!(access, ACCESS_VIOLATION_READ | ACCESS_VIOLATION_WRITE);
        let rdna2_indexed_null_write = access == ACCESS_VIOLATION_WRITE && addr == GUARD_RDNA2_INDEXED_NULL_WRITE_ADDR;
        near_null_data_access || rdna2_indexed_null_write
    }

    unsafe extern "system" fn handler(
        info: *mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
    ) -> i32 {
        // SAFETY: Windows passes a valid EXCEPTION_POINTERS to registered VEH callbacks.
        let Some(info) = (unsafe { info.as_ref() }) else {
            return EXCEPTION_CONTINUE_SEARCH;
        };
        let Some(rec) = (unsafe { info.ExceptionRecord.as_ref() }) else {
            return EXCEPTION_CONTINUE_SEARCH;
        };
        let Some(ctx) = (unsafe { info.ContextRecord.as_ref() }) else {
            return EXCEPTION_CONTINUE_SEARCH;
        };
        #[cfg(target_arch = "x86_64")]
        let rip = ctx.Rip;
        #[cfg(not(target_arch = "x86_64"))]
        let rip = 0;
        // Acquire the range published by start() before reading its base.
        let end = AMDXC_END.load(Ordering::Acquire);
        let base = AMDXC_BASE.load(Ordering::Relaxed);
        let Some(slot) = WORKER_SLOT.try_with(|c| c.get()).ok().flatten() else {
            return EXCEPTION_CONTINUE_SEARCH;
        };
        if base == 0 || !is_guarded_fault(rec, rip, (base, end), slot) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let entry = &REGISTRY[slot];
        if !entry.in_compile.swap(false, Ordering::AcqRel) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        entry.fault_access.store(rec.ExceptionInformation[0], Ordering::Relaxed);
        entry.fault_addr.store(rec.ExceptionInformation[1] as u64, Ordering::Relaxed);
        entry.rip_offset.store(rip - base, Ordering::Relaxed);
        entry.crashed.store(true, Ordering::Release);
        let ev = EVENT.load(Ordering::Acquire);
        if ev != 0 {
            // SAFETY: live auto-reset Win32 event created in `start()`.
            unsafe {
                windows_sys::Win32::System::Threading::SetEvent(ev as _);
            }
        }
        // Park this worker forever so corrupted driver compiler state never unwinds.
        loop {
            unsafe {
                windows_sys::Win32::System::Threading::Sleep(u32::MAX);
            }
        }
    }

    /// Starts a worker at the `place` of one that was lost, `n`th of them: it
    /// is that worker from then on, with its id, its bound and its leaving.
    fn spawn_replacement(explicit: Option<i32>, place: WorkerPlace, n: usize) -> bool {
        let urgent = matches!(place, WorkerPlace::Urgent { .. });
        let name = if urgent {
            format!("xiaohu-pipelines-urgent-r{n}")
        } else {
            format!("xiaohu-pipelines-r{n}")
        };
        let spawned = std::thread::Builder::new().name(name).spawn(move || match place {
            WorkerPlace::Background { index, steady, warm_extra } => {
                bg_worker(index, steady, explicit, warm_extra, None);
            }
            WorkerPlace::Urgent { slot, .. } => {
                urgent_worker(slot, explicit.map_or(0, |p| p.max(0)), None);
            }
            WorkerPlace::Spare => {}
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "AMD compiler guard: replacement worker could not start");
            // One fewer from now on: without urgent ones the others take their work.
            WORKERS.fetch_sub(1, Ordering::Relaxed);
            if urgent {
                URGENT_WORKERS.fetch_sub(1, Ordering::Relaxed);
            }
            wake_workers();
            return false;
        }
        true
    }

    // The last survivor can also be a temporary worker that retires later.
    fn pool_lost(replacement_failed: bool, workers: u64) -> bool {
        replacement_failed && workers == 0
    }

    #[test]
    fn a_failed_replacement_needs_a_survivor() {
        assert!(!pool_lost(false, 0)); // No pool, e.g. a failed spare.
        assert!(!pool_lost(true, 1));
        assert!(pool_lost(true, 0));
    }

    // Only a running monitor can finish a parked worker's job.
    fn publish_monitor<T>(installed: &AtomicBool, started: std::io::Result<T>) -> std::io::Result<()> {
        started?;
        installed.store(true, Ordering::Release);
        Ok(())
    }

    #[test]
    fn a_failed_monitor_never_enables_parking() {
        let installed = AtomicBool::new(false);
        let failed = Err::<(), _>(std::io::ErrorKind::Other.into());
        assert!(publish_monitor(&installed, failed).is_err());
        assert!(!installed.load(Ordering::Acquire));
        publish_monitor(&installed, Ok(())).unwrap();
        assert!(installed.load(Ordering::Acquire));
    }

    pub(super) fn start(explicit: Option<i32>) {
        if !crate::amdgen::amd_compiler_guard() {
            return;
        }
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let Some((base, end)) = amdxc_range() else {
                tracing::info!(
                    "AMD compiler guard: not installed (amdxc64.dll is not loaded in this process)"
                );
                return;
            };
            AMDXC_BASE.store(base, Ordering::Relaxed);
            AMDXC_END.store(end, Ordering::Release);
            // SAFETY: unnamed auto-reset Win32 event.
            let event = unsafe {
                windows_sys::Win32::System::Threading::CreateEventW(
                    std::ptr::null(),
                    0,
                    0,
                    std::ptr::null(),
                )
            };
            if event.is_null() {
                tracing::warn!("AMD compiler guard: CreateEventW failed");
                return;
            }
            let event_addr = event as usize;
            EVENT.store(event_addr, Ordering::Release);
            // SAFETY: handler takes no locks or allocations and returns EXCEPTION_CONTINUE_SEARCH
            // for every fault outside amdxc64.dll null-page accesses on pipeline workers.
            let veh = unsafe {
                windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler(
                    1,
                    Some(handler),
                )
            };
            if veh.is_null() {
                EVENT.store(0, Ordering::Release);
                // SAFETY: the event is ours and no handler or monitor uses it.
                unsafe { windows_sys::Win32::Foundation::CloseHandle(event) };
                tracing::warn!("AMD compiler guard: AddVectoredExceptionHandler failed");
                return;
            }
            let monitor = std::thread::Builder::new()
                .name("xiaohu-amd-guard".into())
                .spawn(move || {
                    let mut saw_crash = false;
                    let mut replacement_failed = false;
                    let made = || {
                        super::super::blobs::MADE.load(Ordering::Relaxed)
                            + super::super::blobs::LOADED.load(Ordering::Relaxed)
                    };
                    let mut stuck = StuckWatch::new(Instant::now(), made(), sleep_guard());
                    loop {
                        let wait_ms = if saw_crash { STUCK_LOOK_MS } else { u32::MAX };
                        let before = Instant::now();
                        // SAFETY: live Win32 event.
                        unsafe {
                            windows_sys::Win32::System::Threading::WaitForSingleObject(
                                event_addr as _,
                                wait_ms,
                            );
                        }
                        let waited = before.elapsed();
                        for entry in &REGISTRY {
                            if !entry.crashed.swap(false, Ordering::AcqRel) {
                                continue;
                            }
                            saw_crash = true;
                            stuck.restart(Instant::now());
                            let place = *entry.place.lock().unwrap_or_else(|e| e.into_inner());
                            let fault_access = entry.fault_access.load(Ordering::Relaxed);
                            let fault_addr = entry.fault_addr.load(Ordering::Relaxed);
                            let rip_offset = entry.rip_offset.load(Ordering::Relaxed);
                            super::super::blobs::thread_parked(entry.thread.load(Ordering::Relaxed));
                            crash_journal::gone(entry.thread.load(Ordering::Relaxed));
                            let pending = entry.pending.lock().unwrap_or_else(|e| e.into_inner()).take();
                            if let Some(p) = pending.as_deref() {
                                let shaders = p
                                    .shaders
                                    .iter()
                                    .map(|s| format!("{} {}", s.stage, s.hash))
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                tracing::error!(
                                    pipeline = %p.key,
                                    shaders = %shaders,
                                    access = format_args!("{} ({fault_access})", fault_access_kind(fault_access)),
                                    amdxc_offset = format_args!("+{rip_offset:#x}"),
                                    fault_addr = format_args!("{fault_addr:#x}"),
                                    "AMD compiler guard: caught amdxc64.dll access violation on pipeline worker; skipping pipeline"
                                );
                                record_crash(&p.key, &shaders);
                                p.set_failed();
                                super::refused::over(p, super::refused::Outcome::Cannot);
                                p.notify_done();
                            }
                            if place == WorkerPlace::Spare {
                                tracing::warn!(
                                    "pipelines (XIAOHU_FIRST_START): the thread for the ones put off is lost; the others are made when asked for"
                                );
                                continue;
                            }
                            BUSY.fetch_sub(1, Ordering::Relaxed);
                            if matches!(place, WorkerPlace::Urgent { .. }) {
                                URGENT_BUSY.fetch_sub(1, Ordering::Relaxed);
                            }
                            // Before its replacement begins, which has the same id.
                            QUEUE
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .worker_lost(place, &URGENT_DROPPABLE_BUSY);
                            wake_workers();
                            if let Some(p) = pending.as_deref() {
                                finished(p);
                            } else {
                                FINISHED.fetch_add(1, Ordering::Relaxed);
                                if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
                                    say_drained();
                                }
                            }
                            let n = CRASHED_WORKERS.fetch_add(1, Ordering::Relaxed) + 1;
                            if n > MAX_CRASHED_WORKERS {
                                crate::host::fail(format_args!(
                                    "AMD compiler guard: amdxc64.dll crashed {n} pipeline workers (limit {MAX_CRASHED_WORKERS}); stopping cleanly"
                                ));
                            }
                            replacement_failed |= !spawn_replacement(explicit, place, n);
                        }
                        if pool_lost(replacement_failed, WORKERS.load(Ordering::Relaxed)) {
                            crate::host::fail(format_args!(
                                "AMD compiler guard: no pipeline worker left after replacement failed"
                            ));
                        }
                        if saw_crash && stuck.look(Instant::now(), waited, made(), BUSY.load(Ordering::Relaxed) != 0) {
                            crate::host::fail(format_args!(
                                "AMD compiler guard: no pipeline created or loaded for {STUCK_WATCHDOG_SECS} s after an amdxc64.dll worker crash; driver compiler appears deadlocked"
                            ));
                        }
                    }
                });
            if let Err(e) = publish_monitor(&INSTALLED, monitor) {
                EVENT.store(0, Ordering::Release);
                // SAFETY: no compile slot could be claimed before publication.
                unsafe {
                    windows_sys::Win32::System::Diagnostics::Debug::RemoveVectoredExceptionHandler(veh);
                    windows_sys::Win32::Foundation::CloseHandle(event);
                }
                tracing::warn!(error = %e, "AMD compiler guard: monitor not started; guard disabled");
                return;
            }
            tracing::info!(
                amdxc_base = format_args!("{base:#x}"),
                amdxc_size = end - base,
                "AMD compiler guard: active for amdxc64.dll on pipeline worker threads"
            );
        });
    }
}

/// Priority tier for offline `preload` scheduling (lower runs first):
/// - `0`: menu + opening world (`BUILTIN_EARLY_KEYS`, `drawn-pipelines.txt`,
///   `BAKE_PIXEL_SHADERS`, and compute pipelines seen in gameplay history).
/// - `1`: remaining Tier-1 / common / startup-hold pipelines.
/// - `2`: remaining Tier-2 world permutations (`preload --all`).
const PRELOAD_TIER_OPENING: u8 = 0;
const PRELOAD_TIER_COMMON: u8 = 1;
const PRELOAD_TIER_WORLD: u8 = 2;

fn preload_priority_tier(
    is_compute: bool,
    is_builtin_early: bool,
    is_drawn: bool,
    is_bake: bool,
    is_early_or_common: bool,
    is_tier1: bool,
) -> u8 {
    if is_builtin_early || is_drawn || is_bake || (is_compute && is_early_or_common) {
        PRELOAD_TIER_OPENING
    } else if is_tier1 {
        PRELOAD_TIER_COMMON
    } else {
        PRELOAD_TIER_WORLD
    }
}

/// Whether `XIAOHU_LAUNCHER_EARLY_START` / `VICTORY_LAUNCHER_EARLY_START` is
/// enabled (default OFF). Only when enabled does `preload --all` split work
/// into two priority-tiered stages (`Stage 1: Tier 0/1 -> tier1_ready ->
/// Stage 2: Tier 2`) so the launcher can auto-start as soon as common shaders
/// are ready. By default, `preload --all` runs a single unified
/// `PreloadScheduler` in compute-first LPT order so shared-stage live-PSO pins
/// and worker utilization stay at peak throughput.
fn parse_preload_early_start(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "on" | "yes")
    )
}

fn preload_early_start() -> bool {
    let raw = std::env::var("XIAOHU_LAUNCHER_EARLY_START")
        .or_else(|_| std::env::var("VICTORY_LAUNCHER_EARLY_START"))
        .ok();
    parse_preload_early_start(raw.as_deref())
}

/// Callback invoked once Stage 1 (menu + opening world + common / Tier-1) is
/// flushed to disk during `preload --all`, before Stage 2 begins.
pub type Tier1ReadyCallback = Arc<dyn Fn(usize, usize) + Send + Sync>;

/// See [`PreloadOptions::on_leave`].
pub type PreloadLeaveCallback = Arc<dyn Fn(&PreloadReport) -> i32 + Send + Sync>;

#[path = "crash_journal.rs"]
pub(super) mod crash_journal;
#[path = "first_start.rs"]
pub(super) mod first_start;
#[path = "preload_process.rs"]
pub(super) mod preload_process;
#[path = "prepare_watch.rs"]
mod prepare_watch;
#[path = "refused.rs"]
pub(super) mod refused;
pub use preload_process::run_child as run_preload_child;

/// `XIAOHU_PREPARE_FREE_HUNG` ([`prepare_watch::frees_hung`]), for the test of the defaults.
#[cfg(test)]
pub(super) fn frees_hung() -> bool {
    prepare_watch::frees_hung()
}

/// `XIAOHU_PREPARE_LET_LIST_GO` (alias `VICTORY_PREPARE_LET_LIST_GO`), off until
/// its run: the preparation frees its copy of the pipeline list once it is read
/// (60 MB on a PC with 103,000 pipelines), not at its end.
fn lets_list_go() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_PREPARE_LET_LIST_GO", "VICTORY_PREPARE_LET_LIST_GO").unwrap_or(false)
    })
}

/// The preparation's copy of the pipeline list after its scan: what the child
/// processes are given of it, and what is held though nothing reads it.
fn list_after_scan(list: Vec<u8>, for_children: bool, let_go: bool) -> (Vec<u8>, Vec<u8>) {
    match (for_children, let_go) {
        (true, _) => (list, Vec::new()),
        (false, true) => (Vec::new(), Vec::new()),
        (false, false) => (Vec::new(), list),
    }
}

pub(super) fn intel_preload_processes() -> Option<usize> {
    if !crate::host::is_intel()
        || (crate::intelgen::generation(crate::device::adapter_device_id()).is_none()
            && !crate::intelgen::test_vendor_intel())
    {
        return None;
    }
    let asked = std::env::var("XIAOHU_INTEL_PRELOAD_PROCS").ok()?
        .trim().parse::<usize>().ok().filter(|&n| n > 0).map(|n| n.min(16))?;
    // Each child process holds its own driver compiler and pipeline memory: on
    // PCs with little RAM, more children trade a faster build for an
    // out-of-memory spike. XIAOHU_INTEL_PRELOAD_PROCS_FORCE=1 lifts the cap.
    let forced = std::env::var("XIAOHU_INTEL_PRELOAD_PROCS_FORCE")
        .is_ok_and(|v| matches!(v.trim(), "1" | "on" | "true" | "yes"));
    let total = host_memory_status().map(|(total, _, _)| total);
    // Built-in graphics share the PC's memory: two, as for compiles ([`intel_ram_worker_cap`]).
    let most = if crate::host::host_is_uma() { 2 } else { usize::MAX };
    let n = if forced { asked } else { intel_preload_processes_for_ram(asked, total).min(most) };
    if n < asked {
        tracing::info!(
            asked,
            used = n,
            total_ram_mb = total.map(|t| t >> 20),
            "offline preload: Intel child processes capped by installed RAM (XIAOHU_INTEL_PRELOAD_PROCS_FORCE=1 lifts it)"
        );
    }
    Some(n)
}

/// How many Intel preload child processes a PC with `total_phys` bytes of RAM
/// may run: at most 2 under 20 GiB, 3 under 28 GiB, otherwise as asked.
fn intel_preload_processes_for_ram(asked: usize, total_phys: Option<u64>) -> usize {
    let cap = match total_phys {
        Some(t) if t > 0 && t < (20 << 30) => 2,
        Some(t) if t > 0 && t < (28 << 30) => 3,
        _ => asked,
    };
    asked.min(cap).max(1)
}

#[cfg(test)]
mod intel_preload_ram_cap_tests {
    use super::intel_preload_processes_for_ram as cap;

    #[test]
    fn small_ram_pcs_get_fewer_children() {
        assert_eq!(cap(4, Some(16 << 30)), 2);
        assert_eq!(cap(4, Some(24 << 30)), 3);
        assert_eq!(cap(4, Some(32 << 30)), 4);
        assert_eq!(cap(1, Some(16 << 30)), 1);
        assert_eq!(cap(8, None), 8);
    }
}

/// Options for offline pipeline preloading (`victory preload`).
#[derive(Clone, Default)]
pub struct PreloadOptions {
    /// Explicit worker thread count (defaults to [`preload_worker_counts`]).
    pub jobs: Option<usize>,
    /// Re-verify and rebuild cached pipeline blobs (e.g. after a GPU driver update).
    pub force: bool,
    /// Only preload Tier-1 active working-set pipelines (compute, early gameplay,
    /// shipped common list, player history, quad-mask variants, and decoration-bake shaders)
    /// instead of all ~84k.
    pub used_only: bool,
    /// Optional cooperative cancel signal file (if it appears on disk, preload
    /// stops cleanly, flushes compiled blobs, and saves warm-map.bin so the next
    /// start resumes).
    pub cancel_file: Option<std::path::PathBuf>,
    /// Optional in-process cooperative cancel flag (e.g. Ctrl+C handler).
    pub cancel_flag: Option<Arc<AtomicBool>>,
    /// Optional checkpoint hook called once Tier-1 is flushed during `--all`.
    pub on_tier1_ready: Option<Tier1ReadyCallback>,
    /// Called instead of returning when a thread will not come back from the
    /// driver's compiler ([`prepare_watch`]): says and stamps what was made and
    /// answers the exit code. The program ends right after.
    pub on_leave: Option<PreloadLeaveCallback>,
}

impl std::fmt::Debug for PreloadOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreloadOptions")
            .field("jobs", &self.jobs)
            .field("force", &self.force)
            .field("used_only", &self.used_only)
            .field("cancel_file", &self.cancel_file)
            .field("has_cancel_flag", &self.cancel_flag.is_some())
            .field("has_on_tier1_ready", &self.on_tier1_ready.is_some())
            .field("has_on_leave", &self.on_leave.is_some())
            .finish()
    }
}

/// Summary returned by [`preload`].
#[derive(Debug, Clone)]
pub struct PreloadReport {
    pub total: usize,
    pub cached: usize,
    pub compiled: usize,
    pub failed: usize,
    pub dedup_skipped: usize,
    pub tier1_ready: bool,
    pub elapsed_s: f64,
    pub cancelled: bool,
}

struct PreloadPriorityGuard;

impl PreloadPriorityGuard {
    fn enter() -> Self {
        super::blobs::set_preload_priority(true);
        Self
    }
}

impl Drop for PreloadPriorityGuard {
    fn drop(&mut self) {
        super::blobs::set_preload_priority(false);
    }
}

/// Immutable `ID3D12PipelineState` kept alive inside [`PreloadScheduler`] so
/// the host driver's in-memory compiled-shader cache stays hot across sibling
/// state permutations and cross-tuple shared stages.
///
/// Per D3D12 specification, `ID3D12PipelineState` is immutable and free-threaded
/// after creation; all instances are dropped before [`preload`] returns.
struct PinnedPso(#[allow(dead_code)] Option<windows::Win32::Graphics::Direct3D12::ID3D12PipelineState>);
// SAFETY: `ID3D12PipelineState` is an immutable COM interface with thread-safe AddRef/Release.
unsafe impl Send for PinnedPso {}
// SAFETY: as above.
unsafe impl Sync for PinnedPso {}

/// One deduplicated pipeline item for offline `preload`: compiles `pending` once
/// and fans out `warm-map.bin` / `PASSED_OVER` accounting to any `aliases` that
/// produced the exact same 16-byte `blob_key`.
struct PreloadItem {
    pending: Arc<Pending>,
    tier: u8,
    blob_key: Option<[u8; 16]>,
    run_own: bool,
    aliases: Vec<(String, bool)>,
    weight: u64,
}

struct DedupPreloadItems {
    items: Vec<(PreloadItem, [usize; 2], u8)>,
    skipped_already_built: usize,
    skipped_on_disk: usize,
    dedup_aliases: usize,
    skipped_unusable: usize,
    /// `(pending_key, blob_key, run_own)` for pipelines skipped via `already_built` or `on_disk`.
    preexisting_warm_notes: Vec<(String, [u8; 16], bool)>,
}

/// Deduplicates pre-planned pipelines by compact 16-byte `blob_key`, promoting
/// the highest-priority (lowest `tier`) across aliases, skipping any `blob_key`
/// already built in an earlier stage (even under `--again` / driver updates) or
/// already on disk when `can_preskip` is true, and leaving `blob_key == None`
/// items (e.g. `RECTANGLES` fallback) unmerged.
fn dedup_preload_items(
    planned: Vec<(Arc<Pending>, u8, Option<super::host::PreloadMeta>)>,
    already_built: &HashSet<[u8; 16]>,
    can_preskip: bool,
    mut on_disk_check: impl FnMut(&[u8; 16]) -> bool,
) -> DedupPreloadItems {
    let n_work = planned.len();
    let mut items: Vec<(PreloadItem, [usize; 2], u8)> = Vec::with_capacity(n_work);
    let mut by_blob_key: HashMap<[u8; 16], usize> = HashMap::with_capacity(n_work);
    let mut skipped_already_built = 0usize;
    let mut skipped_on_disk = 0usize;
    let mut dedup_aliases = 0usize;
    let mut skipped_unusable = 0usize;
    let mut preexisting_warm_notes: Vec<(String, [u8; 16], bool)> = Vec::new();

    for (p, tier, meta) in planned {
        let Some(m) = meta else {
            skipped_unusable += 1;
            continue;
        };
        let p_weight = (pipeline_weight(&p) as u64).max(1);
        if let Some(bk) = m.blob_key {
            if already_built.contains(&bk) {
                skipped_already_built += 1;
                preexisting_warm_notes.push((p.key.clone(), bk, m.run_own));
                continue;
            }
            if can_preskip && on_disk_check(&bk) {
                skipped_on_disk += 1;
                preexisting_warm_notes.push((p.key.clone(), bk, m.run_own));
                continue;
            }
            if let Some(&canon_idx) = by_blob_key.get(&bk) {
                let canon = &mut items[canon_idx].0;
                if tier < canon.tier {
                    canon.tier = tier;
                }
                canon.aliases.push((p.key.clone(), m.run_own));
                canon.weight = canon.weight.saturating_add(p_weight);
                dedup_aliases += 1;
                continue;
            }
            let idx = items.len();
            by_blob_key.insert(bk, idx);
            items.push((
                PreloadItem {
                    pending: p,
                    tier,
                    blob_key: Some(bk),
                    run_own: m.run_own,
                    aliases: Vec::new(),
                    weight: p_weight,
                },
                m.stage_ids,
                m.stage_count,
            ));
        } else {
            items.push((
                PreloadItem {
                    pending: p,
                    tier,
                    blob_key: None,
                    run_own: m.run_own,
                    aliases: Vec::new(),
                    weight: p_weight,
                },
                m.stage_ids,
                m.stage_count,
            ));
        }
    }

    DedupPreloadItems {
        items,
        skipped_already_built,
        skipped_on_disk,
        dedup_aliases,
        skipped_unusable,
        preexisting_warm_notes,
    }
}

/// All deduplicated state permutations sharing one translated shader tuple.
struct PreloadTupleGroup<T> {
    items: Vec<T>,
    tier: u8,
    is_compute: bool,
    weight: usize,
    tie_key: String,
    stage_ids: [usize; 2],
    stage_count: u8,
}

#[derive(Clone, Copy)]
struct SharedStages {
    ids: [usize; 2],
    count: u8,
}

impl SharedStages {
    fn as_slice(&self) -> &[usize] {
        &self.ids[..usize::from(self.count)]
    }

    fn is_empty(&self) -> bool {
        self.count == 0
    }
}

struct PreloadSchedState<T, P> {
    groups: Vec<Option<PreloadTupleGroup<T>>>,
    group_shared: Vec<SharedStages>,
    taken: Vec<bool>,
    next_scan: usize,
    priority_ready: VecDeque<usize>,
    deferred: VecDeque<usize>,
    in_flight_stages: HashSet<usize>,
    /// Stages taken from a group given up in the driver ([`PreloadScheduler::free_hung`]).
    freed_stages: HashSet<usize>,
    compiled_stages: HashSet<usize>,
    remaining_tuples: HashMap<usize, usize>,
    stage_consumers: HashMap<usize, Vec<usize>>,
    pins: HashMap<usize, Arc<P>>,
    pin_lru: VecDeque<usize>,
    max_pins: usize,
    active_workers: usize,
    /// With [`prepare_watch::Order::QuickFirst`] each group's rank, else 0, and
    /// the rank the scan has come to: a consumer of a pinned stage goes before
    /// its turn only within it.
    ranks: Vec<u8>,
    rank_now: u8,
}

/// Conflict-free shared-stage work scheduler with a bounded reference-counted
/// live-PSO pin cache for offline `preload`.
///
/// By default ([`prepare_watch::Order::Weight`]), orders groups compute-first then LPT
/// descending so heavy compute shaders start immediately and shared-stage
/// live-PSO pins stay intact across the full catalog. With `Order::Tiered`
/// (opt-in `XIAOHU_LAUNCHER_EARLY_START=1`), orders groups by priority
/// `tier ASC` (opening -> common -> world) before LPT. Prevents multiple
/// workers from compiling the same uncompiled shared shader stage
/// simultaneously, pins one live representative PSO per active shared stage
/// until its last consumer tuple completes (within `max_pins`), and prioritizes
/// consumers of freshly pinned stages so pins drain quickly.
struct PreloadScheduler<T, P> {
    state: Mutex<PreloadSchedState<T, P>>,
    cv: Condvar,
}

impl<T, P> PreloadScheduler<T, P> {
    #[cfg(test)]
    fn new(groups: Vec<PreloadTupleGroup<T>>, max_pins: usize, tiered: bool) -> Self {
        use prepare_watch::Order;
        Self::ordered(groups, max_pins, if tiered { Order::Tiered } else { Order::Weight })
    }

    fn ordered(
        mut groups: Vec<PreloadTupleGroup<T>>,
        max_pins: usize,
        order: prepare_watch::Order,
    ) -> Self {
        let quick_first = order == prepare_watch::Order::QuickFirst;
        let tiered = order == prepare_watch::Order::Tiered;
        let rank = |g: &PreloadTupleGroup<T>| {
            if quick_first { prepare_watch::rank(g.tier, g.weight) } else { 0 }
        };
        groups.sort_unstable_by(|a, b| {
            if quick_first {
                return rank(a)
                    .cmp(&rank(b))
                    .then_with(|| a.weight.cmp(&b.weight))
                    .then_with(|| b.is_compute.cmp(&a.is_compute))
                    .then_with(|| b.items.len().cmp(&a.items.len()))
                    .then_with(|| a.tie_key.cmp(&b.tie_key));
            }
            let tier_ord = if tiered {
                a.tier.cmp(&b.tier)
            } else {
                std::cmp::Ordering::Equal
            };
            tier_ord
                .then_with(|| b.is_compute.cmp(&a.is_compute))
                .then_with(|| b.weight.cmp(&a.weight))
                .then_with(|| b.items.len().cmp(&a.items.len()))
                .then_with(|| a.tie_key.cmp(&b.tie_key))
        });

        let mut stage_counts: HashMap<usize, usize> = HashMap::new();
        for g in &groups {
            if g.is_compute {
                continue;
            }
            let n = usize::from(g.stage_count).min(2);
            for i in 0..n {
                let sid = g.stage_ids[i];
                if sid != 0 && (i == 0 || g.stage_ids[0] != sid) {
                    *stage_counts.entry(sid).or_default() += 1;
                }
            }
        }

        let mut remaining_tuples: HashMap<usize, usize> = HashMap::new();
        let mut stage_consumers: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut group_shared: Vec<SharedStages> = Vec::with_capacity(groups.len());
        for (gi, g) in groups.iter().enumerate() {
            let mut sh = SharedStages { ids: [0; 2], count: 0 };
            if !g.is_compute {
                let n = usize::from(g.stage_count).min(2);
                for i in 0..n {
                    let sid = g.stage_ids[i];
                    if sid != 0
                        && (i == 0 || g.stage_ids[0] != sid)
                        && stage_counts.get(&sid).copied().unwrap_or(0) > 1
                    {
                        sh.ids[usize::from(sh.count)] = sid;
                        sh.count += 1;
                        *remaining_tuples.entry(sid).or_default() += 1;
                        stage_consumers.entry(sid).or_default().push(gi);
                    }
                }
            }
            group_shared.push(sh);
        }

        let len = groups.len();
        let ranks = groups.iter().map(rank).collect();
        Self {
            state: Mutex::new(PreloadSchedState {
                ranks,
                rank_now: 0,
                groups: groups.into_iter().map(Some).collect(),
                group_shared,
                taken: vec![false; len],
                next_scan: 0,
                priority_ready: VecDeque::new(),
                deferred: VecDeque::new(),
                in_flight_stages: HashSet::new(),
                freed_stages: HashSet::new(),
                compiled_stages: HashSet::new(),
                remaining_tuples,
                stage_consumers,
                pins: HashMap::new(),
                pin_lru: VecDeque::new(),
                max_pins: max_pins.max(1),
                active_workers: 0,
            }),
            cv: Condvar::new(),
        }
    }

    fn conflicts(state: &PreloadSchedState<T, P>, idx: usize) -> bool {
        state.group_shared[idx]
            .as_slice()
            .iter()
            .any(|sid| state.in_flight_stages.contains(sid))
    }

    fn claim(state: &mut PreloadSchedState<T, P>, idx: usize) -> (PreloadTupleGroup<T>, SharedStages) {
        state.taken[idx] = true;
        let shared = state.group_shared[idx];
        for &sid in shared.as_slice() {
            if !state.compiled_stages.contains(&sid) {
                state.in_flight_stages.insert(sid);
            }
        }
        state.active_workers += 1;
        let group = state.groups[idx].take().expect("unclaimed preload group");
        (group, shared)
    }

    fn pop(&self, is_cancelled: &dyn Fn() -> bool) -> Option<(PreloadTupleGroup<T>, SharedStages)> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if is_cancelled() {
                return None;
            }
            while let Some(idx) = state.priority_ready.pop_front() {
                if state.taken[idx] {
                    continue;
                }
                if Self::conflicts(&state, idx) {
                    state.deferred.push_back(idx);
                    continue;
                }
                return Some(Self::claim(&mut state, idx));
            }

            let deferred_len = state.deferred.len();
            for _ in 0..deferred_len {
                let Some(idx) = state.deferred.pop_front() else {
                    break;
                };
                if state.taken[idx] {
                    continue;
                }
                if Self::conflicts(&state, idx) {
                    state.deferred.push_back(idx);
                } else {
                    return Some(Self::claim(&mut state, idx));
                }
            }

            while state.next_scan < state.groups.len() {
                let idx = state.next_scan;
                state.next_scan += 1;
                if state.taken[idx] {
                    continue;
                }
                state.rank_now = state.ranks[idx];
                if Self::conflicts(&state, idx) {
                    state.deferred.push_back(idx);
                    continue;
                }
                return Some(Self::claim(&mut state, idx));
            }

            if state.deferred.is_empty() {
                return None;
            }
            if state.active_workers == 0 {
                // Defensive recovery: no worker is active, so no stage can be in flight.
                state.in_flight_stages.clear();
                continue;
            }
            let (guard, _) = self
                .cv
                .wait_timeout(state, Duration::from_millis(50))
                .unwrap_or_else(|e| e.into_inner());
            state = guard;
        }
    }

    fn finish(&self, shared: SharedStages, pin: Option<Arc<P>>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active_workers = state.active_workers.saturating_sub(1);
        for &sid in shared.as_slice() {
            state.in_flight_stages.remove(&sid);
            if pin.is_some() {
                state.compiled_stages.insert(sid);
            }
            let done_stage = match state.remaining_tuples.get_mut(&sid) {
                Some(rem) => {
                    *rem = rem.saturating_sub(1);
                    *rem == 0
                }
                None => true,
            };
            if done_stage {
                state.remaining_tuples.remove(&sid);
                state.pins.remove(&sid);
                state.stage_consumers.remove(&sid);
            } else if let Some(ref p) = pin {
                if !state.pins.contains_key(&sid) {
                    while state.pins.len() >= state.max_pins {
                        let Some(oldest) = state.pin_lru.pop_front() else {
                            break;
                        };
                        if state.pins.remove(&oldest).is_some() {
                            break;
                        }
                    }
                    state.pins.insert(sid, Arc::clone(p));
                    state.pin_lru.push_back(sid);
                }
                if let Some(consumers) = state.stage_consumers.remove(&sid) {
                    for cidx in consumers {
                        // (One of a later rank is not lost: the scan comes to it.)
                        if !state.taken[cidx] && state.ranks[cidx] <= state.rank_now {
                            state.priority_ready.push_back(cidx);
                        }
                    }
                }
            }
        }
        self.cv.notify_all();
    }

    /// The group that holds the stages `shared` was given up in the driver
    /// ([`prepare_watch`]) and may never [`finish`](Self::finish). The next
    /// group with such a stage takes it over: often only the partner stage is
    /// what the driver hangs at. Once a stage: if the second group hangs too,
    /// it is the stage, and the rest would cost [`prepare_watch`]'s patience
    /// and a thread each. (The second group's other stage has its one turn
    /// still.) Whether any group waited.
    ///
    /// Should the first group come back after all, its `finish` takes the
    /// second one's mark away: at worst a stage is compiled twice.
    fn free_hung(&self, shared: SharedStages) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let held: Vec<usize> = shared
            .as_slice()
            .iter()
            .copied()
            .filter(|sid| state.in_flight_stages.contains(sid) && !state.freed_stages.contains(sid))
            .collect();
        if held.is_empty() {
            return false;
        }
        for sid in held {
            state.in_flight_stages.remove(&sid);
            state.freed_stages.insert(sid);
        }
        let waited = !state.deferred.is_empty();
        drop(state);
        self.cv.notify_all();
        waited
    }

    #[cfg(test)]
    fn active_pin_count(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).pins.len()
    }
}

/// RAII guard ensuring `PreloadScheduler::finish` runs even on early exit or panic.
struct ActivePreloadGroup<'a, T, P> {
    sched: &'a PreloadScheduler<T, P>,
    shared: SharedStages,
    pin: Option<Arc<P>>,
    finished: bool,
}

impl<'a, T, P> ActivePreloadGroup<'a, T, P> {
    fn new(sched: &'a PreloadScheduler<T, P>, shared: SharedStages) -> Self {
        Self { sched, shared, pin: None, finished: false }
    }

    fn set_pin(&mut self, pin: Arc<P>) {
        if self.pin.is_none() {
            self.pin = Some(pin);
        }
    }

    fn finish(mut self) {
        self.finished = true;
        self.sched.finish(self.shared, self.pin.take());
    }
}

impl<T, P> Drop for ActivePreloadGroup<'_, T, P> {
    fn drop(&mut self) {
        if !self.finished {
            self.sched.finish(self.shared, self.pin.take());
        }
    }
}

struct PreparedPreloadStage {
    scheduler: Arc<PreloadScheduler<PreloadItem, PinnedPso>>,
    group_count: usize,
    total_weight: u64,
}

/// Prepares one preload stage: Phase 1 unique-shader translation -> parallel
/// `HostPipeline::preload_meta` -> compact 16-byte `blob_key` deduplication ->
/// full-tuple `PreloadScheduler`. Returns `(scheduler_opt, dedup_skipped,
/// skipped_unusable)`.
#[allow(clippy::too_many_arguments)]
fn prepare_preload_stage(
    stage_work: Vec<(Arc<Pending>, u8)>,
    translate_workers: usize,
    prep_workers: usize,
    force: bool,
    order: prepare_watch::Order,
    built_blob_keys: &HashSet<[u8; 16]>,
    done_count: &AtomicUsize,
    failed_count: &AtomicUsize,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> (Option<PreparedPreloadStage>, usize, usize) {
    if stage_work.is_empty() || is_cancelled() {
        return (None, 0, 0);
    }

    let prep_workers = prep_workers.clamp(1, 32);

    // Phase 1: pre-translate unique shaders in parallel (LPT by container size).
    let phase1_began = Instant::now();
    let pendings: Vec<Arc<Pending>> = stage_work.iter().map(|(p, _)| Arc::clone(p)).collect();
    let (pretranslated, unique_total) = pretranslate_unique_shaders_cancellable(
        &pendings,
        translate_workers,
        |_| false,
        is_cancelled,
        true,
    );
    drop(pendings);
    if pretranslated > 0 {
        println!(
            "[preload] pre-translated {pretranslated} / {unique_total} unique shaders in {:.1}s",
            phase1_began.elapsed().as_secs_f64()
        );
    }
    if is_cancelled() {
        return (None, 0, 0);
    }

    // Pre-Phase-2: resolve cached root signatures and 16-byte blob keys in
    // parallel to pre-skip already-on-disk / already-built blobs, deduplicate
    // duplicate blob keys (eliminating cross-worker `Flight::Wait` stalls),
    // and collect translated stage identities for live-PSO pinning.
    let n_work = stage_work.len();
    let mut metas: Vec<Option<super::host::PreloadMeta>> = (0..n_work).map(|_| None).collect();
    let meta_threads = prep_workers.min(n_work).max(1);
    if meta_threads <= 1 {
        for ((p, _), slot) in stage_work.iter().zip(metas.iter_mut()) {
            *slot = match &p.base {
                None => HostPipeline::preload_meta(&p.shaders, p.graphics.as_deref(), false),
                Some(base) => HostPipeline::preload_meta(&p.shaders, base.graphics.as_deref(), true),
            };
        }
    } else {
        let meta_chunk = n_work.div_ceil(meta_threads);
        std::thread::scope(|s| {
            for (work_slice, meta_slice) in
                stage_work.chunks(meta_chunk).zip(metas.chunks_mut(meta_chunk))
            {
                s.spawn(move || {
                    xiaohu_core::threads::hint_background();
                    set_current_thread_priority(-1);
                    for ((p, _), slot) in work_slice.iter().zip(meta_slice.iter_mut()) {
                        *slot = match &p.base {
                            None => HostPipeline::preload_meta(
                                &p.shaders,
                                p.graphics.as_deref(),
                                false,
                            ),
                            Some(base) => HostPipeline::preload_meta(
                                &p.shaders,
                                base.graphics.as_deref(),
                                true,
                            ),
                        };
                    }
                });
            }
        });
    }

    let planned: Vec<(Arc<Pending>, u8, Option<super::host::PreloadMeta>)> = stage_work
        .into_iter()
        .zip(metas)
        .map(|((p, tier), meta)| (p, tier, meta))
        .collect();
    let can_preskip = !force && !super::blobs::driver_changed();
    let mut dedup = dedup_preload_items(
        planned,
        built_blob_keys,
        can_preskip,
        super::blobs::on_disk_key_now,
    );
    if order == prepare_watch::Order::QuickFirst {
        // Thousands of small ones come first: by their code alone the time left would be told
        // many times too long.
        for (item, _, _) in &mut dedup.items {
            item.weight = item.weight.saturating_add(prepare_watch::ANY);
        }
    }

    if dedup.skipped_unusable > 0 {
        failed_count.fetch_add(dedup.skipped_unusable, Ordering::Relaxed);
        done_count.fetch_add(dedup.skipped_unusable, Ordering::Relaxed);
    }
    let pre_skipped = dedup.skipped_already_built + dedup.skipped_on_disk;
    if pre_skipped > 0 {
        for (pk, bk, run_own) in &dedup.preexisting_warm_notes {
            if *run_own {
                super::blobs::forget_warm_map(pk);
            } else {
                super::blobs::note_warm_map_key(pk, *bk);
            }
        }
        super::blobs::record_passed_over(pre_skipped as u64);
        done_count.fetch_add(pre_skipped, Ordering::Relaxed);
    }
    let dedup_skipped = dedup.dedup_aliases + dedup.skipped_already_built;
    if dedup.dedup_aliases > 0 {
        println!(
            "[preload] dedup: skipped {} duplicate pipelines ({} unique blobs to compile)",
            dedup.dedup_aliases,
            dedup.items.len()
        );
    }
    if dedup.items.is_empty() || is_cancelled() {
        return (None, dedup_skipped, dedup.skipped_unusable);
    }

    // Group deduplicated items by translated shader tuple and build the tiered
    // conflict-free shared-stage scheduler with bounded live-PSO pinning.
    let total_weight: u64 = dedup.items.iter().map(|(it, _, _)| it.weight).sum();
    #[derive(Hash, PartialEq, Eq)]
    enum PreloadGroupKey {
        Translated(bool, [usize; 2], u8),
        Fallback(ShaderTupleKey),
    }
    let mut grouped: HashMap<PreloadGroupKey, (Vec<PreloadItem>, [usize; 2], u8)> = HashMap::new();
    for (item, stage_ids, stage_count) in dedup.items {
        let is_compute = item.pending.computes();
        let key = if !is_compute && stage_count > 0 {
            PreloadGroupKey::Translated(item.pending.base.is_some(), stage_ids, stage_count)
        } else {
            PreloadGroupKey::Fallback(shader_tuple_key(&item.pending))
        };
        grouped
            .entry(key)
            .or_insert_with(|| (Vec::new(), stage_ids, stage_count))
            .0
            .push(item);
    }
    let tuple_groups: Vec<PreloadTupleGroup<PreloadItem>> = grouped
        .into_values()
        .map(|(mut items, stage_ids, stage_count)| {
            if order != prepare_watch::Order::Weight {
                items.sort_by_key(|it| it.tier);
            }
            let tier = items[0].tier;
            let rep = &items[0].pending;
            PreloadTupleGroup {
                tier,
                is_compute: rep.computes(),
                weight: pipeline_weight(rep),
                tie_key: rep.key.clone(),
                stage_ids,
                stage_count,
                items,
            }
        })
        .collect();
    let group_count = tuple_groups.len();
    let max_pins = if is_low_ram_host() { 64 } else { 256 };
    let scheduler = Arc::new(PreloadScheduler::ordered(tuple_groups, max_pins, order));
    (
        Some(PreparedPreloadStage { scheduler, group_count, total_weight }),
        dedup_skipped,
        dedup.skipped_unusable,
    )
}

/// Compiles all items in one claimed [`PreloadTupleGroup`] while keeping one
/// representative live `ID3D12PipelineState` pinned across siblings and shared
/// stages. Returns `(failed_in_group, succeeded_blob_keys)`.
#[allow(clippy::too_many_arguments)]
fn execute_preload_group(
    scheduler: &Arc<PreloadScheduler<PreloadItem, PinnedPso>>,
    group: PreloadTupleGroup<PreloadItem>,
    shared: SharedStages,
    force: bool,
    record_built: bool,
    watch: Option<&prepare_watch::Watch>,
    done_weight: &AtomicU64,
    done_count: &AtomicUsize,
    failed_count: &AtomicUsize,
    is_cancelled: &(dyn Fn() -> bool + Sync),
) -> (usize, Vec<[u8; 16]>) {
    let mut active = ActivePreloadGroup::new(scheduler, shared);
    let want_group_pin = group.items.len() > 1 || !shared.is_empty();
    let mut tuple_pin: Option<Arc<PinnedPso>> = None;
    let mut group_failed = 0usize;
    let mut local_built = Vec::new();
    let watched = watch.map(|w| {
        let keys: Vec<String> = group
            .items
            .iter()
            .flat_map(|it| std::iter::once(&it.pending.key).chain(it.aliases.iter().map(|(k, _)| k)))
            .cloned()
            .collect();
        (w, Arc::new(keys))
    });
    let mut begun = 0usize;
    for item in group.items {
        if is_cancelled() {
            break;
        }
        let p = &item.pending;
        let turn = match &watched {
            Some((w, keys)) => {
                let giant = pipeline_weight(p) >= prepare_watch::GIANT;
                let Some(turn) = w.enter(keys, begun, p.named(), giant, is_cancelled) else {
                    break;
                };
                if !shared.is_empty() && prepare_watch::frees_hung() {
                    let scheduler = Arc::clone(scheduler);
                    turn.when_given_up(Box::new(move || scheduler.free_hung(shared)));
                }
                Some(turn)
            }
            None => {
                pace_worker_compile();
                None
            }
        };
        begun += 1 + item.aliases.len();
        BUSY.fetch_add(1, Ordering::Relaxed);
        let keep_this = want_group_pin && tuple_pin.is_none();
        let ((ok, pso_opt), passed) =
            super::blobs::unless_on_disk_all(!force, true, || match &p.base {
                None => HostPipeline::preload_one_pinned(
                    &p.shaders,
                    p.graphics.as_deref(),
                    false,
                    p.key(),
                    keep_this,
                ),
                Some(base) => HostPipeline::preload_one_pinned(
                    &p.shaders,
                    base.graphics.as_deref(),
                    true,
                    p.key(),
                    keep_this,
                ),
            });
        BUSY.fetch_sub(1, Ordering::Relaxed);
        drop(turn);
        if let Some(pso) = pso_opt {
            let pinned = Arc::new(PinnedPso(Some(pso)));
            if !shared.is_empty() {
                active.set_pin(Arc::clone(&pinned));
            }
            tuple_pin = Some(pinned);
        }
        let succeeded = passed || ok;
        if !succeeded {
            let n_fail = 1 + item.aliases.len();
            group_failed += n_fail;
            failed_count.fetch_add(n_fail, Ordering::Relaxed);
        } else {
            if let Some(bk) = item.blob_key {
                if record_built {
                    local_built.push(bk);
                }
                if !item.aliases.is_empty() {
                    for (alias_key, run_own) in &item.aliases {
                        if *run_own {
                            super::blobs::forget_warm_map(alias_key);
                        } else {
                            super::blobs::note_warm_map_key(alias_key, bk);
                        }
                    }
                    super::blobs::record_passed_over(item.aliases.len() as u64);
                }
            } else if !item.aliases.is_empty() {
                super::blobs::record_passed_over(item.aliases.len() as u64);
            }
        }
        done_weight.fetch_add(item.weight, Ordering::Relaxed);
        done_count.fetch_add(1 + item.aliases.len(), Ordering::Relaxed);
    }
    drop(tuple_pin);
    active.finish();
    (group_failed, local_built)
}

enum Stage2Slot {
    Pending(Option<Vec<(Arc<Pending>, u8)>>),
    Preparing,
    Ready(Option<Arc<PreloadScheduler<PreloadItem, PinnedPso>>>),
}

/// Standalone offline pipeline preloader (`victory preload`): opens the stock
/// D3D12 host device, reads `created-pipelines.bin` + `created-shaders.bin` +
/// `quad-pipelines.txt`, and compiles/caches missing blobs in two priority
/// stages (Stage 1: menu + opening world -> remaining Tier-1/common; Stage 2:
/// remaining Tier-2 world permutations, pipelined onto idle workers as soon as
/// all Stage-1 groups are claimed so long-tail compute compiles never stall the
/// pool) with compact 16-byte `blob_key` deduplication and shared-stage
/// live-PSO scheduling.
pub fn preload(opts: PreloadOptions) -> Result<PreloadReport, String> {
    let began = Instant::now();
    let _prio_guard = PreloadPriorityGuard::enter();
    let Some(host) = crate::host::host() else {
        return Err("could not initialize Direct3D 12 host device for shader preload".to_owned());
    };
    let host_mesh_shaders = host.mesh_shaders();
    crate::descriptor::host::probe_view_limit();

    let archive_on = crate::perf_flags::archive_precompile();
    let (translate_workers, workers) = opts.jobs
        .map(|n| offline_worker_counts(n, false))
        .unwrap_or_else(|| preload_worker_counts(archive_on));
    let processes = intel_preload_processes().filter(|_| {
        super::blobs::preload_cache_available()
            && super::created::has_saved_catalog()
            && !archive_on
    });
    if processes.is_some() {
        super::blobs::stable_preload_order();
    }
    let prep_workers = processes.map_or(workers, |n| opts.jobs.unwrap_or(n).clamp(1, 32));
    let workers = if processes.is_some() { 1 } else { workers };
    if let Some(n) = processes {
        println!("[preload] Intel offline preload: {n} compiler process(es), {prep_workers} metadata threads, {translate_workers} shader translation threads, one native create per process");
    }
    let mut recipes = HashMap::new();

    let cancel_flag = opts
        .cancel_flag
        .clone()
        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
    let cancel_file = opts.cancel_file.clone();
    let is_cancelled = || -> bool {
        if cancel_flag.load(Ordering::Acquire) {
            return true;
        }
        if let Some(ref cf) = cancel_file
            && cf.exists()
        {
            cancel_flag.store(true, Ordering::Release);
            return true;
        }
        false
    };

    let use_tiered = !opts.used_only && preload_early_start();
    let watch = prepare_watch::Watch::open(opts.force);
    let order = if watch.is_some() {
        prepare_watch::Order::QuickFirst
    } else if use_tiered {
        prepare_watch::Order::Tiered
    } else {
        prepare_watch::Order::Weight
    };
    let want_tiers = order != prepare_watch::Order::Weight;
    let only_seen_compute = if opts.used_only || want_tiers {
        warm_early_keys();
        if want_tiers {
            let _ = builtin_early_keys();
        }
        seen_compute_only()
    } else {
        false
    };
    let mut with_variant = super::created::quads();
    with_variant.extend(common_lists().quads.iter().cloned());
    if archive_on
        && let Some(m) = super::first_use::active()
    {
        with_variant.extend(m.quad_order.iter().cloned());
    }
    let bytes = super::created::container_bytes();
    let mut stored = super::created::ListedShaders::new_and_cache_disk(&bytes);

    let list_bytes = super::created::list_bytes();
    let mut states = super::created::GraphicsStates::default();
    let mut seen: HashSet<String> = HashSet::new();
    let mut skipped_catalog_keys: HashSet<String> = HashSet::new();
    let mut work: Vec<(Arc<Pending>, u8)> = Vec::new();
    let mut all_total = 0usize;
    let mut skipped_unsupported = 0usize;
    super::created::visit_listed(&list_bytes, |item| {
        let has_graphics = item.has_graphics();
        let (graphics, described) = item.graphics_cached(&mut states);
        let key = item.key_with(described.ok_or(""));
        let earlier = item.earlier_key(graphics.as_deref());
        let names = Names { key: &key, earlier: earlier.as_deref() };
        if processes.is_some_and(|n| n > 1) {
            recipes.entry(key.clone()).or_insert((item.body_offset as usize, item.body_len as usize));
        }
        let has_quad = has_graphics
            && (with_variant.contains(&key)
                || (quad_prewarm() && graphics.as_deref().is_some_and(|g| g.takes_quad_mask())));
        let (base_wanted, base_tier) = if opts.used_only || want_tiers {
            let drawn = has_graphics && drawn_before(names);
            let is_tier1 = drawn || listed_is_tier1_with(&item, has_graphics, names, only_seen_compute);
            let wanted = !opts.used_only || is_tier1;
            if !wanted && !has_quad {
                if archive_on {
                    skipped_catalog_keys.insert(key);
                }
                all_total += 1;
                return;
            }
            let tier = if want_tiers {
                let is_compute = matches!(item.shaders(), [(stage, _)] if *stage == "compute");
                let is_bake = item.shaders().iter().any(|&(_, hash)| {
                    let hex = super::created::hex_u64(hash);
                    std::str::from_utf8(&hex)
                        .is_ok_and(|s| crate::draw::BAKE_PIXEL_SHADERS.contains(&s))
                });
                preload_priority_tier(
                    is_compute,
                    is_builtin_early_key(&key),
                    drawn,
                    is_bake,
                    is_early_key(names),
                    is_tier1,
                )
            } else {
                PRELOAD_TIER_COMMON
            };
            (wanted, tier)
        } else {
            (true, PRELOAD_TIER_WORLD)
        };
        let shaders: Option<Vec<Arc<Shader>>> = item
            .shaders()
            .iter()
            .map(|&(stage, hash)| stored.resolve(stage, hash))
            .collect();
        let Some(shaders) = shaders else {
            return;
        };
        let p = Arc::new(Pending::new_with_key(shaders, graphics, key));
        if seen.insert(p.key.clone()) {
            all_total += 1;
            if base_wanted {
                if super::host::host_supports_pipeline(
                    &p.shaders,
                    p.graphics.is_some(),
                    false,
                    host_mesh_shaders,
                ) {
                    work.push((p.clone(), base_tier));
                } else {
                    skipped_unsupported += 1;
                }
            }
        }
        if has_quad {
            let quad = Arc::new(Pending::quad_of(&p));
            if seen.insert(quad.key.clone()) {
                all_total += 1;
                let quad_tier = if want_tiers {
                    if base_tier == PRELOAD_TIER_OPENING {
                        PRELOAD_TIER_OPENING
                    } else {
                        PRELOAD_TIER_COMMON
                    }
                } else {
                    PRELOAD_TIER_WORLD
                };
                if super::host::host_supports_pipeline(
                    &quad.shaders,
                    p.graphics.is_some(),
                    true,
                    host_mesh_shaders,
                ) {
                    work.push((quad, quad_tier));
                } else {
                    skipped_unsupported += 1;
                }
            }
        }
    });
    drop(states);
    let (recipe_bytes, _unread_list) = list_after_scan(list_bytes, !recipes.is_empty(), lets_list_go());
    drop(stored);
    drop(bytes);

    // Under `XIAOHU_ARCHIVE_PRECOMPILE`, populate (or supplement) offline
    // preload directly from the title's own `shaders.rpf` + shipped recipes so
    // a fresh install can preload without launching the game first.
    if archive_on
        && let Some(table) = super::archive::load_recipes()
    {
        let archive_started = Instant::now();
        let mut astats = super::archive::ArchiveRunStats {
            source: table.source,
            recipes_total: table.recipes.len() as u64,
            ..Default::default()
        };
        struct ArchivePreloadCand {
            recipe_idx: usize,
            key: String,
            base_wanted: bool,
            base_tier: u8,
            has_quad: bool,
        }
        let mut cands = Vec::new();
        let mut astates = super::created::GraphicsStates::default();
        for recipe_idx in 0..table.recipes.len() {
            let Some(item) = table.listed(recipe_idx) else {
                continue;
            };
            let has_graphics = item.has_graphics();
            let (graphics, described) = item.graphics_cached(&mut astates);
            let key = item.key_with(described.ok_or(""));
            if seen.contains(&key) || skipped_catalog_keys.contains(&key) {
                continue;
            }
            astats.recipes_missing_catalog += 1;
            let has_quad = has_graphics
                && (with_variant.contains(&key)
                    || (quad_prewarm()
                        && graphics.as_deref().is_some_and(|g| g.takes_quad_mask())));
            let earlier = item.earlier_key(graphics.as_deref());
            let names = Names { key: &key, earlier: earlier.as_deref() };
            drop(graphics);
            let (base_wanted, base_tier) = if opts.used_only || want_tiers {
                let drawn = has_graphics && drawn_before(names);
                let is_tier1 = drawn || listed_is_tier1_with(&item, has_graphics, names, only_seen_compute);
                let wanted = !opts.used_only || is_tier1;
                if !wanted && !has_quad {
                    all_total += 1;
                    continue;
                }
                let tier = if want_tiers {
                    let is_compute =
                        matches!(item.shaders(), [(stage, _)] if *stage == "compute");
                    let is_bake = item.shaders().iter().any(|&(_, hash)| {
                        let hex = super::created::hex_u64(hash);
                        std::str::from_utf8(&hex)
                            .is_ok_and(|s| crate::draw::BAKE_PIXEL_SHADERS.contains(&s))
                    });
                    preload_priority_tier(
                        is_compute,
                        is_builtin_early_key(&key),
                        drawn,
                        is_bake,
                        is_early_key(names),
                        is_tier1,
                    )
                } else {
                    PRELOAD_TIER_COMMON
                };
                (wanted, tier)
            } else {
                (true, PRELOAD_TIER_WORLD)
            };
            cands.push(ArchivePreloadCand {
                recipe_idx,
                key,
                base_wanted,
                base_tier,
                has_quad,
            });
        }
        astats.recipes_selected = cands.len() as u64;
        if !cands.is_empty() {
            let mut wanted_shaders: HashSet<u64> = HashSet::new();
            for c in &cands {
                if let Some(item) = table.listed(c.recipe_idx) {
                    for &(_, short) in item.shaders() {
                        wanted_shaders.insert(short);
                    }
                }
            }
            astats.shaders_wanted = wanted_shaders.len() as u64;
            if let Some(game_dir) = super::archive::resolve_game_dir() {
                let mut extracted = super::archive::ExtractedArchiveShaders::extract(
                    &game_dir,
                    &wanted_shaders,
                    translate_workers.max(workers),
                );
                astats.shaders_from_rpf = extracted.from_rpf as u64;
                astats.shaders_from_bins = extracted.from_bins as u64;
                astats.shaders_missing = astats
                    .shaders_wanted
                    .saturating_sub(astats.shaders_from_rpf + astats.shaders_from_bins);
                for c in cands {
                    let Some(item) = table.listed(c.recipe_idx) else {
                        continue;
                    };
                    let shaders: Option<Vec<Arc<Shader>>> = item
                        .shaders()
                        .iter()
                        .map(|&(stage, short)| extracted.resolve(stage, short))
                        .collect();
                    let Some(shaders) = shaders else {
                        continue;
                    };
                    let (graphics, _) = item.graphics_cached(&mut astates);
                    let p = Arc::new(Pending::new_with_key(shaders, graphics, c.key));
                    if seen.insert(p.key.clone()) {
                        all_total += 1;
                        if c.base_wanted {
                            if super::host::host_supports_pipeline(
                                &p.shaders,
                                p.graphics.is_some(),
                                false,
                                host_mesh_shaders,
                            ) {
                                work.push((p.clone(), c.base_tier));
                                astats.queued += 1;
                            } else {
                                skipped_unsupported += 1;
                            }
                        }
                    }
                    if c.has_quad {
                        let quad = Arc::new(Pending::quad_of(&p));
                        if seen.insert(quad.key.clone()) {
                            all_total += 1;
                            let quad_tier = if want_tiers {
                                if c.base_tier == PRELOAD_TIER_OPENING {
                                    PRELOAD_TIER_OPENING
                                } else {
                                    PRELOAD_TIER_COMMON
                                }
                            } else {
                                PRELOAD_TIER_WORLD
                            };
                            if super::host::host_supports_pipeline(
                                &quad.shaders,
                                p.graphics.is_some(),
                                true,
                                host_mesh_shaders,
                            ) {
                                work.push((quad, quad_tier));
                                astats.quad_variants += 1;
                                astats.queued += 1;
                            } else {
                                skipped_unsupported += 1;
                            }
                        }
                    }
                }
            } else {
                astats.shaders_missing = astats.shaders_wanted;
                tracing::warn!(
                    "pipelines (XIAOHU_ARCHIVE_PRECOMPILE): game directory with shaders.rpf not found during offline preload"
                );
            }
        }
        astats.scan_ms = archive_started.elapsed().as_millis() as u64;
        super::archive::log_once(&astats);
    }

    let total = work.len();
    if skipped_unsupported > 0 {
        println!(
            "[preload] skipped {skipped_unsupported} pipelines unsupported by this GPU (e.g. mesh shaders unavailable)"
        );
    }
    if opts.used_only {
        println!(
            "Preloading {total} Tier-1 + common pipelines (of {all_total} recorded) with {workers} worker threads (below-normal priority)..."
        );
    } else {
        println!(
            "Preloading {total} pipelines with {workers} worker threads (below-normal priority)..."
        );
    }

    if total == 0 {
        return Ok(PreloadReport {
            total: 0,
            cached: 0,
            compiled: 0,
            failed: 0,
            dedup_skipped: 0,
            tier1_ready: true,
            elapsed_s: began.elapsed().as_secs_f64(),
            cancelled: false,
        });
    }

    let base_loaded = super::blobs::LOADED.load(Ordering::Relaxed) as usize;
    let base_passed = super::blobs::PASSED_OVER.load(Ordering::Relaxed) as usize;
    let base_made = super::blobs::MADE.load(Ordering::Relaxed) as usize;

    // Partition out left-out/skipped pipelines and (when `!opts.force`) instant
    // `warm_map_hit` cached pipelines WITHOUT touching `shaders/` or `HostPipeline`.
    // By default (`!use_tiered`), all remaining work stays in one unified stage
    // so `PreloadScheduler` keeps full-catalog sibling/shared-stage pinning and
    // worker utilization intact. Only when `XIAOHU_LAUNCHER_EARLY_START=1` is
    // asked for do we split into Stage 1 (Tier 0/1) -> `tier1_ready` -> Stage 2.
    let mut warm_hits = 0usize;
    let mut skipped_left_out = 0usize;
    let mut too_long_before = 0usize;
    let struck = amd_guard::struck_before();
    let mut crashed_before = 0usize;
    let mut stage1_total = 0usize;
    let mut stage1_work: Vec<(Arc<Pending>, u8)> = Vec::new();
    let mut stage2_work: Vec<(Arc<Pending>, u8)> = Vec::new();
    for (p, tier) in work {
        if use_tiered && tier <= PRELOAD_TIER_COMMON {
            stage1_total += 1;
        }
        if left_out(&p.shaders).is_some()
            || super::skipped_shader(&p.shaders).is_some()
            || p.shaders.is_empty()
        {
            skipped_left_out += 1;
        } else if watch.as_ref().is_some_and(|w| w.left_out(p.key())) {
            skipped_left_out += 1;
            too_long_before += 1;
        } else if struck.contains(p.key()) {
            skipped_left_out += 1;
            crashed_before += 1;
        } else if !opts.force && super::blobs::warm_map_hit(p.key()) {
            warm_hits += 1;
        } else if !use_tiered || tier <= PRELOAD_TIER_COMMON {
            stage1_work.push((p, tier));
        } else {
            stage2_work.push((p, tier));
        }
    }
    if too_long_before > 0 {
        println!(
            "[preload] left out: {too_long_before} pipelines the driver did not finish in an earlier preparation (tried again after a driver update)"
        );
    }
    if crashed_before > 0 {
        println!(
            "[preload] left out: {crashed_before} pipelines the driver's compiler crashed at before (the game makes them when it needs them; tried again after a driver update)"
        );
    }
    if warm_hits > 0 {
        super::blobs::PASSED_OVER.fetch_add(warm_hits as u64, Ordering::Relaxed);
        println!(
            "[preload] resuming: {warm_hits} / {total} already cached on disk ({} remaining)",
            stage1_work.len() + stage2_work.len()
        );
    }

    let failed_count = AtomicUsize::new(0);
    let done_count = AtomicUsize::new(warm_hits + skipped_left_out);
    let dedup_skipped = AtomicUsize::new(0);
    let tier1_ready_flag = AtomicBool::new(false);
    let has_stage2 = !stage2_work.is_empty();

    let stage1_built_keys: Mutex<HashSet<[u8; 16]>> = Mutex::new(HashSet::new());
    let prep_began = Instant::now();
    let (stage1_opt, s1_dedup, s1_unusable) = prepare_preload_stage(
        stage1_work,
        translate_workers,
        prep_workers,
        opts.force,
        order,
        &HashSet::new(),
        &done_count,
        &failed_count,
        &is_cancelled,
    );
    if processes.is_some() {
        println!("[preload] CPU preparation finished in {:.3}s",prep_began.elapsed().as_secs_f64());
    }
    dedup_skipped.fetch_add(s1_dedup, Ordering::Relaxed);
    let stage1_failed = AtomicUsize::new(s1_unusable);

    let emit_tier1_ready = || {
        if processes.is_some() && stage1_failed.load(Ordering::Relaxed) > 0 { return; }
        tier1_ready_flag.store(true, Ordering::Release);
        if use_tiered && !opts.used_only && has_stage2 {
            super::blobs::flush_writers_barrier();
            let done = done_count.load(Ordering::Relaxed);
            let cached = (super::blobs::LOADED.load(Ordering::Relaxed) as usize)
                .saturating_sub(base_loaded)
                + (super::blobs::PASSED_OVER.load(Ordering::Relaxed) as usize)
                    .saturating_sub(base_passed);
            let compiled =
                (super::blobs::MADE.load(Ordering::Relaxed) as usize).saturating_sub(base_made);
            let failed = failed_count.load(Ordering::Relaxed);
            let s1_failed = stage1_failed.load(Ordering::Relaxed);
            if let Some(ref cb) = opts.on_tier1_ready {
                cb(stage1_total.saturating_sub(s1_failed), stage1_total);
            }
            println!(
                "[preload] milestone=tier1_ready done={done} / {total} | cached: {cached} | compiled: {compiled} | failed: {failed} | {:.0}s",
                began.elapsed().as_secs_f64()
            );
        }
    };

    let finish = || {
        let cancelled = is_cancelled();
        if cancelled || (processes.is_some() && failed_count.load(Ordering::Relaxed) > 0) {
            super::blobs::flush_writers_barrier();
        } else {
            super::blobs::wait_for_writer_idle();
            if super::blobs::queued_writes() > 0 {
                let flush_limit = preload_flush_limit();
                let drain_began = Instant::now();
                while preload_exit_code(super::blobs::queued_writes(), drain_began.elapsed(), flush_limit).is_none() {
                    std::thread::sleep(Duration::from_millis(50));
                }
                if super::blobs::queued_writes() > 0 {
                    tracing::warn!(
                        remaining = super::blobs::queued_writes(),
                        limit_s = flush_limit.as_secs(),
                        "preload: timed out waiting for .pak blob writer queue to drain"
                    );
                }
                super::blobs::save_warm_map();
                super::blobs::commit_driver_stamp();
            }
        }
        let cached = (super::blobs::LOADED.load(Ordering::Relaxed) as usize)
            .saturating_sub(base_loaded)
            + (super::blobs::PASSED_OVER.load(Ordering::Relaxed) as usize)
                .saturating_sub(base_passed);
        let compiled = (super::blobs::MADE.load(Ordering::Relaxed) as usize)
            .saturating_sub(base_made);
        Ok(PreloadReport {
            total,
            cached,
            compiled,
            failed: failed_count.load(Ordering::Relaxed),
            dedup_skipped: dedup_skipped.load(Ordering::Relaxed),
            tier1_ready: tier1_ready_flag.load(Ordering::Acquire) || (!cancelled && (processes.is_none() || failed_count.load(Ordering::Relaxed) == 0)),
            elapsed_s: began.elapsed().as_secs_f64(),
            cancelled,
        })
    };

    // Ends the program from the progress thread, with threads still in the driver.
    let leave = |w: &prepare_watch::Watch| -> ! {
        let stuck = w.stuck();
        let done = done_count.load(Ordering::Relaxed);
        let cancelled = is_cancelled() || done + stuck < total;
        if cancelled {
            super::blobs::flush_writers_barrier();
        } else {
            super::blobs::wait_for_writer_idle();
        }
        let since = |now: &AtomicU64, base: usize| (now.load(Ordering::Relaxed) as usize).saturating_sub(base);
        let report = PreloadReport {
            total,
            cached: since(&super::blobs::LOADED, base_loaded) + since(&super::blobs::PASSED_OVER, base_passed),
            compiled: since(&super::blobs::MADE, base_made),
            failed: failed_count.load(Ordering::Relaxed) + stuck,
            dedup_skipped: dedup_skipped.load(Ordering::Relaxed),
            tier1_ready: tier1_ready_flag.load(Ordering::Acquire) || !cancelled,
            elapsed_s: began.elapsed().as_secs_f64(),
            cancelled,
        };
        let code = opts.on_leave.as_ref().map_or(if cancelled { 130 } else { 0 }, |f| f(&report));
        prepare_watch::end_program(code)
    };

    if let Some(count) = processes.filter(|&n| n > 1) {
        let mut pool = preload_process::Pool::new(count, &recipes, &recipe_bytes);
        let mut built = HashSet::new();
        let mut execute = |stage, built: &mut HashSet<[u8; 16]>| {
            pool.execute(stage, built, &done_count, &failed_count, &is_cancelled)
                .inspect_err(|_| super::blobs::flush_writers_barrier())
        };
        if let Some(stage) = stage1_opt {
            execute(stage, &mut built)?;
        }
        if !is_cancelled() && failed_count.load(Ordering::Relaxed) == 0 {
            emit_tier1_ready();
        }
        let (stage, skipped, _) = prepare_preload_stage(
            stage2_work, translate_workers, prep_workers, opts.force, order, &built,
            &done_count, &failed_count, &is_cancelled,
        );
        dedup_skipped.fetch_add(skipped, Ordering::Relaxed);
        if let Some(stage) = stage {
            execute(stage, &mut built)?;
        }
        return finish();
    }
    if stage1_opt.is_none() && !is_cancelled() {
        emit_tier1_ready();
    }

    let (initial_stage, pending_stage2): (
        Option<(PreparedPreloadStage, bool)>,
        Option<Vec<(Arc<Pending>, u8)>>,
    ) = match stage1_opt {
        Some(s1) => (
            Some((s1, has_stage2)),
            if has_stage2 { Some(stage2_work) } else { None },
        ),
        None if has_stage2 && !is_cancelled() => {
            let built_snap = stage1_built_keys
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let (s2_opt, s2_dedup, _) = prepare_preload_stage(
                stage2_work,
                translate_workers,
                prep_workers,
                opts.force,
                order,
                &built_snap,
                &done_count,
                &failed_count,
                &is_cancelled,
            );
            dedup_skipped.fetch_add(s2_dedup, Ordering::Relaxed);
            (s2_opt.map(|s2| (s2, false)), None)
        }
        None => (None, None),
    };

    if let Some((first_stage, first_is_stage1)) = initial_stage
        && !is_cancelled()
    {
        struct Stage2PrepGuard<'a>(&'a (Mutex<Stage2Slot>, Condvar), bool);
        impl Drop for Stage2PrepGuard<'_> {
            fn drop(&mut self) {
                if !self.1 {
                    let mut st = self.0.0.lock().unwrap_or_else(|e| e.into_inner());
                    *st = Stage2Slot::Ready(None);
                    self.0.1.notify_all();
                }
            }
        }

        let stage1_groups_left = AtomicUsize::new(if first_is_stage1 {
            first_stage.group_count
        } else {
            0
        });
        let stage2_slot: (Mutex<Stage2Slot>, Condvar) = (
            Mutex::new(match pending_stage2 {
                Some(work) => Stage2Slot::Pending(Some(work)),
                None => Stage2Slot::Ready(None),
            }),
            Condvar::new(),
        );
        let stage_initial_done = done_count.load(Ordering::Relaxed);
        let total_weight = AtomicU64::new(first_stage.total_weight);
        let done_weight = AtomicU64::new(0);
        let progress_done = (Mutex::new(false), Condvar::new());
        let phase2_began = Instant::now();

        std::thread::scope(|s| -> Result<(), String> {
            let stop = StopProgress(&progress_done);
            let progress_handle = std::thread::Builder::new().spawn_scoped(s, || {
                let mut last_done = stage_initial_done;
                let mut ticks = 0u32;
                let mut cancelled_at = None;
                // The launcher was closed: nobody reads any more, and nobody waits for the end.
                let say = |line: String| {
                    if watch.is_none() {
                        println!("{line}");
                    } else if std::io::Write::write_fmt(&mut std::io::stdout(), format_args!("{line}\n")).is_err() {
                        cancel_flag.store(true, Ordering::Release);
                    }
                };
                let mut done_guard = progress_done.0.lock().unwrap_or_else(|e| e.into_inner());
                while !*done_guard {
                    let (guard, _) = progress_done
                        .1
                        .wait_timeout(done_guard, Duration::from_secs(2))
                        .unwrap_or_else(|e| e.into_inner());
                    done_guard = guard;
                    if *done_guard {
                        break;
                    }
                    let cancelled = is_cancelled();
                    if let Some(w) = &watch {
                        let now = Instant::now();
                        let seen = w.look(now);
                        for (name, secs) in seen.given_up {
                            say(format!(
                                "[preload] given up after {secs} s in the graphics driver, the others go on: {name}"
                            ));
                        }
                        let preparing = || {
                            matches!(
                                *stage2_slot.0.lock().unwrap_or_else(|e| e.into_inner()),
                                Stage2Slot::Preparing
                            )
                        };
                        if prepare_watch::waited_enough(&mut cancelled_at, cancelled, now)
                            || (seen.stands && !preparing())
                        {
                            leave(w);
                        }
                    }
                    ticks = ticks.wrapping_add(1);
                    if ticks.is_multiple_of(5) {
                        super::blobs::save_warm_map();
                    }
                    let done = done_count.load(Ordering::Relaxed);
                    let dw = done_weight.load(Ordering::Relaxed);
                    let tw = total_weight.load(Ordering::Relaxed);
                    let cached = (super::blobs::LOADED.load(Ordering::Relaxed) as usize)
                        .saturating_sub(base_loaded)
                        + (super::blobs::PASSED_OVER.load(Ordering::Relaxed) as usize)
                            .saturating_sub(base_passed);
                    let compiled = (super::blobs::MADE.load(Ordering::Relaxed) as usize)
                        .saturating_sub(base_made);
                    let failed = failed_count.load(Ordering::Relaxed);
                    let pct = if total == 0 {
                        100.0
                    } else {
                        (done as f64 / total as f64) * 100.0
                    };
                    let elapsed = began.elapsed().as_secs_f64().max(0.001);
                    let phase2_s = phase2_began.elapsed().as_secs_f64().max(0.001);
                    let inst_rate = (done.saturating_sub(last_done)) as f64 / 2.0;
                    let avg_rate = (done.saturating_sub(stage_initial_done)) as f64 / phase2_s;
                    let eta_s = if phase2_s >= 3.5 && dw > 0 && tw > 0 {
                        let rem_w = tw.saturating_sub(dw);
                        let w_rate = dw as f64 / phase2_s;
                        Some((rem_w as f64 / w_rate).round() as u64)
                    } else {
                        None
                    };
                    last_done = done;
                    if let Some(eta) = eta_s {
                        say(format!(
                            "[preload] {done} / {total} ({pct:.1}%) | cached: {cached} | compiled: {compiled} | failed: {failed} | {avg_rate:.1}/s | {elapsed:.0}s | eta: {eta}s"
                        ));
                    } else {
                        say(format!(
                            "[preload] {done} / {total} ({pct:.1}%) | cached: {cached} | compiled: {compiled} | failed: {failed} | {inst_rate:.1}/s | {elapsed:.0}s"
                        ));
                    }
                }
            }).map_err(|e| format!("preload: cannot start progress thread: {e}"))?;

            let mut handles = Vec::with_capacity(workers);
            for _ in 0..workers {
                let first_sched = &first_stage.scheduler;
                let stage1_groups_left = &stage1_groups_left;
                let watch = watch.as_ref();
                let stage1_failed = &stage1_failed;
                let stage1_built_keys = &stage1_built_keys;
                let stage2_slot = &stage2_slot;
                let total_weight = &total_weight;
                let done_weight = &done_weight;
                let done_count = &done_count;
                let failed_count = &failed_count;
                let dedup_skipped = &dedup_skipped;
                let emit_tier1_ready = &emit_tier1_ready;
                let is_cancelled = &is_cancelled;
                let spawned = std::thread::Builder::new().spawn_scoped(s, move || {
                    xiaohu_core::threads::hint_background();
                    set_current_thread_priority(-1);

                    // Drain Stage 1 (or sole Stage 2 when Stage 1 was pre-skipped).
                    while let Some((group, shared)) = first_sched.pop(is_cancelled) {
                        let (g_fail, local_built) = execute_preload_group(
                            first_sched,
                            group,
                            shared,
                            opts.force,
                            first_is_stage1 && has_stage2,
                            watch,
                            done_weight,
                            done_count,
                            failed_count,
                            is_cancelled,
                        );
                        if first_is_stage1 {
                            if g_fail > 0 {
                                stage1_failed.fetch_add(g_fail, Ordering::Relaxed);
                            }
                            if !local_built.is_empty() {
                                stage1_built_keys
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .extend(local_built);
                            }
                            if stage1_groups_left.fetch_sub(1, Ordering::AcqRel) == 1
                                && !is_cancelled()
                            {
                                emit_tier1_ready();
                            }
                        }
                    }

                    if !first_is_stage1 || is_cancelled() {
                        return;
                    }

                    // Pipeline Stage 2 onto idle workers as soon as all Stage-1
                    // groups have been claimed so long-tail Stage-1 computes
                    // overlap with Stage-2 translation and compilation.
                    let s2_sched = loop {
                        if is_cancelled() {
                            return;
                        }
                        let mut slot = stage2_slot.0.lock().unwrap_or_else(|e| e.into_inner());
                        match &mut *slot {
                            Stage2Slot::Ready(opt) => break opt.clone(),
                            Stage2Slot::Pending(work_opt) => {
                                let work = work_opt.take().unwrap_or_default();
                                *slot = Stage2Slot::Preparing;
                                drop(slot);

                                let mut guard = Stage2PrepGuard(stage2_slot, false);
                                let built_snap = stage1_built_keys
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .clone();
                                let (s2_opt, s2_dedup, _) = prepare_preload_stage(
                                    work,
                                    translate_workers,
                                    prep_workers,
                                    opts.force,
                                    order,
                                    &built_snap,
                                    done_count,
                                    failed_count,
                                    is_cancelled,
                                );
                                dedup_skipped.fetch_add(s2_dedup, Ordering::Relaxed);
                                let sched_opt = s2_opt.map(|s2| {
                                    total_weight.fetch_add(s2.total_weight, Ordering::Relaxed);
                                    s2.scheduler
                                });
                                let mut st = stage2_slot.0.lock().unwrap_or_else(|e| e.into_inner());
                                *st = Stage2Slot::Ready(sched_opt.clone());
                                guard.1 = true;
                                stage2_slot.1.notify_all();
                                break sched_opt;
                            }
                            Stage2Slot::Preparing => {
                                let (g, _) = stage2_slot
                                    .1
                                    .wait_timeout(slot, Duration::from_millis(50))
                                    .unwrap_or_else(|e| e.into_inner());
                                drop(g);
                            }
                        }
                    };

                    if let Some(s2_sched) = s2_sched {
                        while let Some((group, shared)) = s2_sched.pop(is_cancelled) {
                            let _ = execute_preload_group(
                                &s2_sched,
                                group,
                                shared,
                                opts.force,
                                false,
                                watch,
                                done_weight,
                                done_count,
                                failed_count,
                                is_cancelled,
                            );
                        }
                    }
                });
                match spawned {
                    Ok(handle) => handles.push(handle),
                    Err(e) if handles.is_empty() => {
                        return Err(format!("preload: cannot start compiler worker: {e}"));
                    }
                    Err(_) => break, // Started workers share the queue.
                }
            }
            for h in handles {
                let _ = h.join();
            }
            drop(stop);
            let _ = progress_handle.join();
            Ok(())
        })?;
        drop(stage2_slot);
        drop(first_stage);
    }

    finish()
}

const PRELOAD_FLUSH_S: u64 = 120;

/// Whether `XIAOHU_PRELOAD` / `VICTORY_PRELOAD`'s value asks for a preload
/// run, which leaves before any input: only `1` (or `on`, `true`, `yes`), case
/// and surrounding whitespace ignored. Anything else, empty and `0 ` (cmd
/// keeps the space in `set XIAOHU_PRELOAD=0 && ...`) among them, is a normal
/// run.
fn preload_asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

/// `XIAOHU_PRELOAD_FLUSH_S` / `VICTORY_PRELOAD_FLUSH_S`'s value in seconds,
/// [`PRELOAD_FLUSH_S`] when unset or not a number.
fn flush_limit_s(value: Option<&str>) -> u64 {
    value.and_then(|s| s.trim().parse().ok()).unwrap_or(PRELOAD_FLUSH_S)
}

fn preload_env_enabled() -> bool {
    let raw = std::env::var("XIAOHU_PRELOAD")
        .or_else(|_| std::env::var("VICTORY_PRELOAD"))
        .ok();
    preload_asked(raw.as_deref())
}

fn preload_flush_limit() -> Duration {
    let raw = std::env::var("XIAOHU_PRELOAD_FLUSH_S")
        .or_else(|_| std::env::var("VICTORY_PRELOAD_FLUSH_S"))
        .ok();
    Duration::from_secs(flush_limit_s(raw.as_deref()))
}

/// The preload exit code once the writer has drained or the deadline has
/// passed. Allows a 1 s grace window for the last jobs to enter the queue.
/// Returns `Some(0)` when drained, `Some(1)` if the deadline elapsed with
/// writes still pending, or `None` to keep waiting.
fn preload_exit_code(queued: u64, waited: Duration, limit: Duration) -> Option<i32> {
    if waited >= limit {
        return Some(i32::from(queued != 0));
    }
    (queued == 0 && waited >= Duration::from_secs(1)).then_some(0)
}

/// `XIAOHU_PRELOAD=1` / `VICTORY_PRELOAD=1`: after the startup hold empties,
/// flush creations and wait until all queued blobs are written (up to
/// `XIAOHU_PRELOAD_FLUSH_S`, default 120 s), exiting with status 0 on full
/// drain or status 1 if writes remain pending at the deadline.
fn preload_done(made: u64) -> ! {
    super::blobs::set_preload_priority(true);
    super::blobs::save_created();
    super::blobs::wait_for_writer_idle();
    let limit = preload_flush_limit();
    let began = Instant::now();
    loop {
        let queued = super::blobs::queued_writes();
        if let Some(code) = preload_exit_code(queued, began.elapsed(), limit) {
            tracing::info!(
                made,
                blobs_not_written = queued,
                exit_code = code,
                "pipelines: preload done, leaving"
            );
            // Leaving, not a crash of what may still be compiled.
            crash_journal::close();
            xiaohu_core::logging::flush_on_termination();
            std::process::exit(code);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod window_visibility_test;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_card_wait_feeds_the_watchdog_until_its_guard_drops() {
        let held = || CARD_WAITS.load(Ordering::Relaxed);
        assert!(card_wait_feed_of(true, 0).is_none(), "no heartbeat to feed");
        assert!(card_wait_feed_of(false, 8).is_none(), "switched off");
        assert_eq!(held(), 0);
        let first = card_wait_feed_of(true, 8);
        let second = card_wait_feed_of(true, 8);
        assert_eq!(held(), 2);
        drop(first);
        assert_eq!(held(), 1);
        drop(second);
        assert_eq!(held(), 0);
    }

    #[test]
    fn long_card_waits_share_one_limit_until_the_title_begins_a_frame() {
        let start = Instant::now();
        let fed = |waits: &[(u64, u64)], frames: &[u64]| {
            let mut limit = CardFeedLimit::default();
            (0..400u64)
                .filter(|&now| {
                    let waiting = waits.iter().any(|&(from, to)| (from..to).contains(&now));
                    let frame = 7 + frames.iter().filter(|&&at| at <= now).count() as u64;
                    limit.due(waiting, frame, start + Duration::from_secs(now))
                })
                .collect::<Vec<_>>()
        };
        let seconds = |from: u64, to: u64| (from..to).collect::<Vec<_>>();
        assert_eq!(fed(&[(5, 60)], &[]), seconds(5, 60), "one wait feeds as long as it may");
        assert_eq!(fed(&[(5, 60), (50, 105)], &[]), seconds(5, 60));
        assert_eq!(
            fed(&[(5, 30), (40, 95), (100, 155), (300, 355)], &[]),
            [seconds(5, 30), seconds(40, 60)].concat()
        );
        assert_eq!(
            fed(&[(5, 60), (100, 155)], &[98]),
            [seconds(5, 60), seconds(100, 155)].concat()
        );
        assert_eq!(
            fed(&[(5, 30), (50, 105)], &[31]),
            [seconds(5, 30), seconds(50, 105)].concat()
        );
    }

    #[test]
    fn frame_pso_boost_scopes_priority_to_the_claimed_job() {
        use windows::Win32::System::Threading::*;
        // SAFETY: only change the dedicated test thread's priority.
        std::thread::spawn(|| unsafe {
            let thread = GetCurrentThread();
            let priority = || GetThreadPriority(thread);
            SetThreadPriority(thread, THREAD_PRIORITY_NORMAL).unwrap();
            assert_eq!(with_frame_pso_priority(false, priority), THREAD_PRIORITY_NORMAL.0);
            with_frame_pso_priority(true, || {
                assert_eq!(priority(), THREAD_PRIORITY_ABOVE_NORMAL.0);
                assert_eq!(with_frame_pso_priority(true, priority), THREAD_PRIORITY_ABOVE_NORMAL.0);
            });
            assert_eq!(priority(), THREAD_PRIORITY_NORMAL.0);
            for configured in [THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_HIGHEST] {
                SetThreadPriority(thread, configured).unwrap();
                assert_eq!(with_frame_pso_priority(true, priority), configured.0);
                assert_eq!(priority(), configured.0);
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn since_report_gives_the_in_play_split_of_its_stretch_only() {
        use super::super::blobs::InPlay;
        let reading = |blob: (u64, u64), compiled: (u64, u64)| {
            // As `in_play_counts` gives them: whole microseconds / 1000.
            let one = |(n, us): (u64, u64)| InPlay { n, total_ms: us as f64 / 1e3, longest_ms: 0.0 };
            InPlaySplit::of((one(blob), one(compiled)))
        };
        let start = InPlaySplit::default();
        // First stretch: 3 from their blob in 4,501 us, 2 compiled in 1.25 s.
        let first = reading((3, 4_501), (2, 1_250_003));
        assert_eq!(
            first.since(start),
            InPlaySplit { from_blob: 3, from_blob_us: 4_501, compiled: 2, compiled_us: 1_250_003 }
        );
        // Second stretch: one more of each; only those are its own.
        let second = reading((4, 5_000), (3, 1_900_003));
        assert_eq!(
            second.since(first),
            InPlaySplit { from_blob: 1, from_blob_us: 499, compiled: 1, compiled_us: 650_000 }
        );
        // A stretch with none is all zero, and an older reading never wraps.
        assert_eq!(second.since(second), InPlaySplit::default());
        assert_eq!(first.since(second), InPlaySplit::default());
        // Microseconds survive the millisecond reading exactly, past an hour.
        let long = reading((0, 0), (1, 3_600_000_001));
        assert_eq!(long.compiled_us, 3_600_000_001);
    }

    #[test]
    fn warm_kind_separates_reuse_from_a_cold_rebuild() {
        // Nothing compiled and nothing loaded: either a cold rebuild with
        // nothing done yet, or a fully warm-map start.
        assert_eq!(warm_kind(0, 0, 0), WarmKind::ColdRebuild);
        assert_eq!(warm_kind(0, 88_000, 0), WarmKind::ManifestSkip);
        assert_eq!(warm_kind(0, 1, 0), WarmKind::ManifestSkip);
        assert_eq!(warm_kind(5, 88_000, 0), WarmKind::WarmReuse);
        assert_eq!(warm_kind(0, 0, 88_000), WarmKind::ColdRebuild);
        assert_eq!(warm_kind(0, 2, 88_000), WarmKind::ColdRebuild);
        // A quarter of all completed pipelines (loaded + compiled) is warm;
        // one in five is not, even though it is one load per four compiles.
        assert_eq!(warm_kind(1, 0, 3), WarmKind::WarmReuse);
        assert_eq!(warm_kind(1, 0, 4), WarmKind::ColdRebuild);
        assert_eq!(warm_kind(1, 0, 5), WarmKind::ColdRebuild);
        assert_eq!(warm_kind(88_000, 0, 0), WarmKind::WarmReuse);
        assert_eq!(warm_kind(88_000, 0, 4_000), WarmKind::WarmReuse);
        assert_eq!(warm_kind(u64::MAX, 0, 0), WarmKind::WarmReuse);
        assert_eq!(warm_kind(u64::MAX, u64::MAX, u64::MAX), WarmKind::WarmReuse);
    }

    #[test]
    fn warm_report_keeps_loads_separate_from_skipped_entries() {
        let warm = WarmReport::new(880, 1, 20);
        assert_eq!((warm.loaded, warm.skipped, warm.compiled), (880, 1, 20));
        assert_eq!(warm.kind, WarmKind::WarmReuse);
        assert_eq!(
            warm.message(),
            "pipelines: warm start reusing 880 blobs, 20 made without (warm reuse); 1 already on disk and skipped"
        );
        let skipped_only = WarmReport::new(0, 88_000, 0);
        assert_eq!(skipped_only.kind, WarmKind::ManifestSkip);
        assert_eq!(
            skipped_only.message(),
            "pipelines: warm start reusing 0 blobs, 0 made without (manifest skip); 88000 already on disk and skipped"
        );
        let cold = WarmReport::new(0, 2, 88_000);
        assert_eq!((cold.loaded, cold.skipped, cold.compiled), (0, 2, 88_000));
        assert_eq!(cold.kind, WarmKind::ColdRebuild);
        assert_eq!(
            cold.message(),
            "pipelines: warm start reusing 0 blobs, 88000 made without (cold rebuild); 2 already on disk and skipped"
        );
    }

    #[test]
    fn a_refused_scan_worker_runs_its_slice_once_inline() {
        let calls = std::cell::Cell::new(0);
        let scan = || {
            calls.set(calls.get() + 1);
            17
        };
        assert_eq!(scan_or_inline(scan, |f| Ok(f())), Ok(17));
        assert_eq!(scan_or_inline(scan, |_| Err::<(), _>(std::io::ErrorKind::Other.into())), Err(17));
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn warm_start_waits_for_the_listed_scan_before_any_verdict() {
        // `made` can be nonzero before the listed queue is published, and
        // the 30 s due branch must not classify those partial counters.
        assert!(!should_say_warm_start(true, 10, false, true, false, false));
        assert!(!should_say_warm_start(true, 10, false, false, true, false));
        // Once the list is published, the first drain or the 30 s tick says it.
        assert!(should_say_warm_start(true, 10, true, true, false, false));
        assert!(should_say_warm_start(true, 10, true, false, true, false));
        // Only once at the first drain, and never without work or the hold.
        assert!(!should_say_warm_start(true, 10, true, false, true, true));
        assert!(!should_say_warm_start(true, 10, true, false, false, false));
        assert!(!should_say_warm_start(false, 10, true, true, false, false));
        assert!(!should_say_warm_start(true, 0, true, true, true, false));
    }

    #[test]
    fn a_worker_variable_naming_a_count_wins_over_preload_threads() {
        let s = |v: &str| Some(v.to_owned());
        assert_eq!(resolve_worker_value(s("low"), Some("max")), s("low"));
        assert_eq!(resolve_worker_value(s(" 3 "), Some("max")), s(" 3 "));
        assert_eq!(resolve_worker_value(None, Some(" 3 ")), s("3"));
        assert_eq!(resolve_worker_value(None, Some("LOW")), s("LOW"));
        assert_eq!(resolve_worker_value(s("garbage"), Some("low")), s("low"));
        assert_eq!(resolve_worker_value(s("garbage"), Some("nonsense")), s("garbage"));
        assert_eq!(resolve_worker_value(None, Some("nonsense")), None);
        assert_eq!(resolve_worker_value(None, None), None);
        assert_eq!(parse_worker_env(12, 16, Some("low")), 4);
        assert_eq!(parse_worker_env(12, 16, Some("3")), 3);
    }

    #[test]
    fn the_launchers_own_worker_count_is_no_choice_of_the_player() {
        let s = |v: &str| Some(v.to_owned());
        // The launcher sets 12 on most PCs; the settings file names 6.
        assert_eq!(worker_value(s("12"), || true, Some("6")), s("6"));
        assert_eq!(worker_value(s("12"), || false, Some("6")), s("12"), "the player's own variable");
        assert_eq!(worker_value(s("12"), || true, Some("default")), s("12"));
        assert_eq!(worker_value(s("12"), || true, None), s("12"));
        assert_eq!(worker_value(None, || false, Some("6")), s("6"));

        assert!(!chosen_by_player(true, || true, None));
        assert!(!chosen_by_player(true, || true, Some("default")));
        assert!(chosen_by_player(true, || true, Some("6")));
        assert!(chosen_by_player(true, || false, None));
        assert!(!chosen_by_player(false, || false, None));

        // AMD's limit: (forced, by the player, named at all, launcher too).
        let holds = |forced, by_player, named, launcher_too| {
            amd_limit_holds(true, forced, by_player, named, launcher_too)
        };
        assert!(holds(false, false, false, false), "nobody named a count");
        assert!(!holds(false, false, true, false), "the launcher's own, as it was");
        assert!(holds(false, false, true, true), "XIAOHU_AMD_CAP_LAUNCHER=1");
        assert!(!holds(false, true, true, true), "the player's number");
        assert!(!holds(true, false, true, true), "forced");
        assert!(!amd_limit_holds(false, false, false, false, true), "another card");
    }

    #[test]
    fn blank_worker_env_vars_fall_through_to_later_vars_and_settings() {
        let lookup = |pairs: &[(&str, &str)]| {
            first_non_blank_env(&WORKER_ENV_VARS, |name| {
                pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned())
            })
        };

        // Blank or whitespace earlier var falls through to later worker var, trimmed.
        assert_eq!(
            lookup(&[
                ("VICTORY_PIPELINE_WORKERS", ""),
                ("XIAOHU_PIPELINE_WORKERS", "   \t"),
                ("XIAOHU_PRELOAD_THREADS", " 4 "),
            ]),
            Some("4".to_owned())
        );
        // All blank yields None so settings.ini (or default/AMD cap) applies cleanly.
        let all_blank = lookup(&[
            ("VICTORY_PIPELINE_WORKERS", "  "),
            ("XIAOHU_PRELOAD_THREADS", ""),
        ]);
        assert_eq!(all_blank, None);
        assert_eq!(resolve_worker_value(all_blank.clone(), Some("low")), Some("low".to_owned()));
        assert_eq!(resolve_worker_value(all_blank, None), None);
        // Correctly-set earlier var still wins over later vars.
        assert_eq!(
            lookup(&[
                ("VICTORY_PIPELINE_WORKERS", " low "),
                ("XIAOHU_PRELOAD_THREADS", "8"),
            ]),
            Some("low".to_owned())
        );
        // XIAOHU_* wins over VICTORY_* within each worker-count variable pair.
        assert_eq!(
            lookup(&[
                ("VICTORY_PIPELINE_WORKERS", "low"),
                ("XIAOHU_PIPELINE_WORKERS", "high"),
            ]),
            Some("high".to_owned())
        );
        assert_eq!(
            lookup(&[
                ("VICTORY_PRELOAD_THREADS", "2"),
                ("XIAOHU_PRELOAD_THREADS", "6"),
            ]),
            Some("6".to_owned())
        );
        // Non-blank invalid value stays intact (same precedence as before).
        assert_eq!(
            resolve_worker_value(
                lookup(&[("VICTORY_PIPELINE_WORKERS", "garbage")]),
                Some("low"),
            ),
            Some("low".to_owned())
        );
    }

    /// Each is read once a run: a process of its own for each word.
    #[test]
    fn two_tier_wait_once_and_compile_memory_take_every_word() {
        const CHILD: &str = "XIAOHU_TEST_MAKE_WORDS";
        const NAMES: [&str; 3] = ["XIAOHU_TWO_TIER", "XIAOHU_PIPELINE_WAIT_ONCE", "XIAOHU_COMPILE_MEMORY"];
        if let Ok(want) = std::env::var(CHILD) {
            assert_eq!([two_tier(), pipeline_wait_once(), compile_memory_pacing()], [want == "on"; 3]);
            return;
        }
        let thread = std::thread::current();
        let name = thread.name().expect("named libtest thread");
        for (word, want) in [("0", "off"), ("off", "off"), ("False", "off"), ("no", "off"), ("on", "on"), ("1", "on")] {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env(CHILD, want)
                .envs(NAMES.map(|n| (n, word)))
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains("test result: ok. 1 passed;"), "{word}: {stdout}");
        }
    }

    #[test]
    fn a_quad_variant_past_its_cap_takes_no_graphics_place() {
        assert!(takes_warm_place(true, false, true));
        assert!(!takes_warm_place(true, true, true));
        assert!(!takes_warm_place(false, false, true));
        assert!(!takes_warm_place(true, false, false));
    }

    #[test]
    fn the_preparation_holds_the_list_only_for_its_children_once_let_go() {
        let list = vec![7u8; 64];
        for let_go in [false, true] {
            assert_eq!(list_after_scan(list.clone(), true, let_go), (list.clone(), Vec::new()));
        }
        assert_eq!(list_after_scan(list.clone(), false, false), (Vec::new(), list.clone()), "as before");
        assert_eq!(list_after_scan(list, false, true), (Vec::new(), Vec::new()));
        assert!(!lets_list_go(), "off where nobody asks");
    }

    #[test]
    fn a_full_world_load_stops_reading_the_commit() {
        assert!(world_load_reads_commit(0, 1024));
        assert!(world_load_reads_commit(64, 1024));
        assert!(!world_load_reads_commit(65, 1024));
        assert!(!world_load_reads_commit(1024, 1024));
    }

    #[test]
    fn the_world_load_marks_at_most_its_cap_and_none_when_commit_is_low() {
        for cap in [256, 512, 1024, 2048, 4096] {
            let last = u64::try_from(cap).unwrap() - 1;
            assert!(world_load_may_mark(0, cap, false), "cap {cap}");
            assert!(world_load_may_mark(last, cap, false), "cap {cap}: the last one");
            assert!(!world_load_may_mark(last + 1, cap, false), "cap {cap}: past it");
            assert!(!world_load_may_mark(0, cap, true), "cap {cap}: commit low");
        }
        // A larger cap admits what a smaller one refuses.
        assert!(!world_load_may_mark(256, 256, false));
        assert!(world_load_may_mark(256, 512, false));
        assert!(!world_load_may_mark(1024, 1024, false));
        assert!(world_load_may_mark(1024, 4096, false));
    }

    mod world_admission {
        use super::*;

        fn skipped_shader() -> Arc<Shader> {
            super::super::super::shader("pixel", b"world-admission-skipped")
        }

        // The commit guard, admission count and shader skip list are process-wide.
        fn isolated(check: impl FnOnce()) {
            const CHILD: &str = "XIAOHU_TEST_WORLD_ADMISSION";
            let thread = std::thread::current();
            let name = thread.name().expect("named libtest thread");
            if std::env::var(CHILD).as_deref() == Ok(name) {
                // One existing reservation also keeps the test off the OS sampling stride.
                WORLD_LOAD_MARKED.store(1, Ordering::Relaxed);
                check();
                return;
            }
            let skipped = skipped_shader();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env(CHILD, name)
                .env("XIAOHU_SKIP_PIPELINES", skipped.hash.as_str())
                .env("XIAOHU_KEEP_LOAD_PIPELINES", "1")
                .env("XIAOHU_KEEP_DRAWN_PIPELINES", "0")
                .env("XIAOHU_WARM_MANIFEST", "0")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains("test result: ok. 1 passed;"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        fn making() -> Arc<Pending> {
            let shader = super::super::super::shader("vertex", b"world-admission-making");
            let p = Arc::new(Pending::new(vec![shader], None));
            p.queue_state.store(MAKING, Ordering::Relaxed);
            p
        }

        #[test]
        fn early_play_opens_the_world_load_during_the_hold_once() {
            // Play pressed during warmup: the phase build starts while `HOLD`
            // is still true and the hold has not ended. Previously nothing in
            // the build was marked; `render_phases_begin` opens it.
            isolated(|| {
                PHASES_HOOKED.store(true, Ordering::Relaxed);
                HOLD.store(true, Ordering::Relaxed);
                assert!(!world_load_now(false), "closed during the hold before the phase build");
                render_phases_begin();
                assert!(world_load_now(false), "open inside the phase build, hold or not");
                assert!(!world_load_now(true), "compute pipelines are never marked");
                let opened = HOLD_ENDED_MS.load(Ordering::Acquire);
                assert_ne!(opened, 0);
                assert!(WORLD_LOAD_CAP.load(Ordering::Relaxed) > 0);
                // `end_hold` later: the cap and the time are written once.
                std::thread::sleep(std::time::Duration::from_millis(5));
                note_hold_ended();
                assert_eq!(HOLD_ENDED_MS.load(Ordering::Acquire), opened);
                PHASES_DONE.store(true, Ordering::Relaxed);
                assert!(!world_load_now(false), "closed once the phases are built");
            });
        }

        #[test]
        fn marking_after_warmup_decided_to_release_keeps_the_pipeline() {
            isolated(|| {
                let p = making();
                assert!(p.needs_blob_only(false));
                queue(&p, true);
                assert!(!p.release_if_unasked(false));
                assert_eq!(p.queue_state.load(Ordering::Relaxed), MAKING);
                assert!(!p.warmed.load(Ordering::Relaxed));
                assert!(p.world.load(Ordering::Relaxed));
            });
        }

        #[test]
        fn two_creations_of_one_pipeline_reserve_one_place() {
            isolated(|| {
                let p = making();
                // A second admission can start as soon as the first admission returns.
                // Neither caller should have to publish the reservation afterwards.
                mark_for_world_load(&p);
                mark_for_world_load(&p);
                assert_eq!(WORLD_LOAD_MARKED.load(Ordering::Relaxed), 2);
                assert!(p.world.load(Ordering::Relaxed));

                let other = making();
                let start = std::sync::Barrier::new(4);
                std::thread::scope(|s| {
                    for _ in 0..4 {
                        s.spawn(|| {
                            start.wait();
                            queue(&other, true);
                        });
                    }
                });
                assert_eq!(WORLD_LOAD_MARKED.load(Ordering::Relaxed), 3);
                assert!(other.world.load(Ordering::Relaxed));
            });
        }

        #[test]
        fn finished_empty_and_skipped_pipelines_take_no_place() {
            isolated(|| {
                let finished = making();
                assert!(finished.made.set(None).is_ok());
                let empty = Arc::new(Pending::new(Vec::new(), None));
                let skipped = Arc::new(Pending::new(vec![skipped_shader()], None));
                for p in [finished, empty, skipped] {
                    queue(&p, true);
                    assert!(!p.world.load(Ordering::Relaxed), "marked {}", p.key());
                    assert_eq!(WORLD_LOAD_MARKED.load(Ordering::Relaxed), 1);
                }
                queue(&making(), true);
                assert_eq!(WORLD_LOAD_MARKED.load(Ordering::Relaxed), 2);
            });
        }

        #[test]
        fn a_failed_build_returns_its_reservation() {
            isolated(|| {
                for panics in [false, true] {
                    let p = making();
                    queue(&p, true);
                    assert_eq!(WORLD_LOAD_MARKED.load(Ordering::Relaxed), 2);
                    if panics {
                        p.catch_make(|| panic!("simulated build panic"));
                    } else {
                        p.make_with(|| None, None, None);
                    }
                    assert!(matches!(p.made.get(), Some(None)));
                    queue(&p, true);
                    assert_eq!(WORLD_LOAD_MARKED.load(Ordering::Relaxed), 1);
                    assert!(!p.world.load(Ordering::Relaxed));
                }
            });
        }

        #[test]
        fn one_refused_for_memory_is_made_later_or_left_to_its_first_draw() {
            isolated(|| {
                let no_memory = || {
                    refused::set_short();
                    None
                };
                // Nothing asked for it: its first draw queues it as new.
                let p = making();
                p.make_with(no_memory, None, None);
                assert!(!p.is_resolved() && !refused::is_remembered(&p));
                assert_eq!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
                assert!(!p.warmed.load(Ordering::Relaxed), "it left no blob");

                // A draw did: "none" for now, and remembered.
                let p = making();
                p.asked.store(7, Ordering::Relaxed);
                p.make_with(no_memory, None, None);
                assert!(p.is_resolved() && p.get_live().is_none());
                assert!(refused::is_remembered(&p));

                // Refused for another reason, right after one for memory on
                // the same thread: not remembered.
                let invalid = making();
                invalid.asked.store(7, Ordering::Relaxed);
                invalid.make_with(|| None, None, None);
                assert!(invalid.is_resolved() && !refused::is_remembered(&invalid));

                // A new try that finds no memory keeps it, one that shows it
                // invalid does not.
                p.make_again(no_memory);
                assert!(refused::is_remembered(&p) && !refused::trying());
                p.make_again(|| {
                    assert!(refused::trying() && holds_up_the_title());
                    None
                });
                assert!(!refused::is_remembered(&p) && !refused::trying());

                // A panic in it is heard of too.
                let p = making();
                p.asked.store(7, Ordering::Relaxed);
                p.make_with(no_memory, None, None);
                assert!(refused::is_remembered(&p));
                p.catch_make(|| p.make_again(|| panic!("simulated build panic")));
                assert!(!refused::is_remembered(&p) && !refused::trying());
            });
        }

        #[test]
        fn a_damaged_blob_is_compiled_by_a_worker_not_by_the_title_thread() {
            isolated(|| {
                let compiled = std::cell::Cell::new(0);
                let host = || {
                    super::super::super::blobs::make_of_damaged(&compiled);
                    None
                };
                let p = making();
                p.asked.store(7, Ordering::Relaxed);
                p.warmed.store(true, Ordering::Relaxed);
                assert!(known_to_load(&p), "the index says it has one");
                let queue = Mutex::new(Queue::new());
                // An entry from before the title thread took it.
                queue.lock().unwrap().requested.push_back(p.clone());

                // The title thread: no compile, no answer, given back.
                loading_only(true, || p.make_with(host, None, None));
                assert_eq!(compiled.get(), 0, "compiled without the guard");
                assert!(!p.is_resolved(), "it is not refused, only not made yet");
                assert!(!LOADS_ONLY.get());
                assert!(given_back(&queue, &p));
                assert_eq!(p.queue_state.load(Ordering::Relaxed), REQUESTED);
                // Never a load again, so no title thread takes it once more.
                assert!(!loads_without_compiler(known_to_load(&p), false));

                // A worker takes it, once, and compiles it.
                let taken = queue.lock().unwrap().pop_requested(0).expect("asked for");
                assert!(Arc::ptr_eq(&taken, &p));
                assert!(queue.lock().unwrap().pop_requested(1).is_none(), "the old entry");
                p.make_with(host, None, None);
                assert_eq!(compiled.get(), 1);
                assert!(p.is_resolved(), "whoever waits goes on");
                assert!(!given_back(&queue, &p), "made: nothing is given back");

                // Without the guard the thread compiles, as on every other maker's card.
                let p = making();
                p.asked.store(7, Ordering::Relaxed);
                loading_only(false, || p.make_with(host, None, None));
                assert_eq!(compiled.get(), 2);
                assert!(p.is_resolved() && !p.load_missed.load(Ordering::Relaxed));
            });
        }

        #[test]
        fn a_refused_one_is_queued_again_once() {
            let p = making();
            let mut queue = Queue::new();
            assert!(queue.push_again(&p));
            assert_eq!(p.queue_state.load(Ordering::Relaxed), QUEUED);
            assert!(!queue.push_again(&p), "it is in the queue");
            let (popped, asked) = queue.pop(0).expect("queued");
            assert!(Arc::ptr_eq(&popped, &p) && !asked);
            assert!(p.try_again.load(Ordering::Relaxed), "the worker makes it again");
            assert!(queue.pop(0).is_none());
            assert!(queue.push_again(&p), "and after another refusal once more");
        }

        #[test]
        fn a_commit_release_returns_its_place_and_cannot_bypass_the_guard() {
            isolated(|| {
                let p = making();
                queue(&p, true);
                assert_eq!(WORLD_LOAD_MARKED.load(Ordering::Relaxed), 2);
                DRAWN_COMMIT_LOW.store(true, Ordering::Relaxed);
                assert!(p.release_if_unasked(false));
                assert!(!p.world.load(Ordering::Relaxed));
                queue(&p, true);
                assert_eq!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
                assert_eq!(WORLD_LOAD_MARKED.load(Ordering::Relaxed), 1);
                DRAWN_COMMIT_LOW.store(false, Ordering::Relaxed);
                mark_for_world_load(&p);
                assert!(p.world.load(Ordering::Relaxed));
                assert_eq!(WORLD_LOAD_MARKED.load(Ordering::Relaxed), 2);
            });
        }

        #[test]
        fn a_load_short_of_memory_does_not_read_the_commit_at_every_creation() {
            isolated(|| {
                let refreshes = || GUARD_REFRESHES.with(std::cell::Cell::get);
                // On a stride, where each creation would read it.
                WORLD_LOAD_MARKED.store(0, Ordering::Relaxed);
                DRAWN_COMMIT_LOW.store(true, Ordering::Relaxed);
                let before = refreshes();
                for _ in 0..3 {
                    let p = making();
                    mark_for_world_load(&p);
                    assert!(!p.world.load(Ordering::Relaxed));
                }
                assert_eq!(refreshes(), before);
                assert_eq!(WORLD_LOAD_MARKED.load(Ordering::Relaxed), 0);
                DRAWN_COMMIT_LOW.store(false, Ordering::Relaxed);
                mark_for_world_load(&making());
                assert_eq!(refreshes(), before + 1, "with memory it is read there");
            });
        }

        #[test]
        fn world_load_places_taken_at_once_never_pass_the_cap() {
            isolated(|| {
                for places in [1, 3, 7] {
                    WORLD_LOAD_MARKED.store(1, Ordering::Relaxed);
                    WORLD_LOAD_CAP.store(1 + places, Ordering::Relaxed);
                    let pipelines: [_; 8] = std::array::from_fn(|_| making());
                    let start = std::sync::Barrier::new(pipelines.len());
                    std::thread::scope(|s| {
                        for p in &pipelines {
                            s.spawn(|| {
                                start.wait();
                                queue(p, true);
                            });
                        }
                    });
                    assert_eq!(
                        pipelines.iter().filter(|p| p.world.load(Ordering::Relaxed)).count(),
                        places
                    );
                    assert_eq!(WORLD_LOAD_MARKED.load(Ordering::Relaxed), 1 + places as u64);
                }
            });
        }
    }

    #[test]
    fn world_load_cap_scales_with_commit_headroom() {
        const GIB: u64 = 1 << 30;
        let full_ram = Some(crate::host::PhysicalMemory {
            total_bytes: 64 * GIB,
            available_bytes: 32 * GIB,
        });
        assert_eq!(world_load_cap(None, full_ram), 256, "unread commit: the floor");
        assert_eq!(world_load_cap(Some(0), full_ram), 256);
        assert_eq!(world_load_cap(Some(8 * GIB - 1), full_ram), 256);
        assert_eq!(world_load_cap(Some(8 * GIB), full_ram), 512);
        assert_eq!(world_load_cap(Some(16 * GIB - 1), full_ram), 512);
        assert_eq!(world_load_cap(Some(16 * GIB), full_ram), 1024);
        assert_eq!(world_load_cap(Some(32 * GIB - 1), full_ram), 1024);
        assert_eq!(world_load_cap(Some(32 * GIB), full_ram), 2048);
        assert_eq!(world_load_cap(Some(48 * GIB - 1), full_ram), 2048);
        assert_eq!(world_load_cap(Some(48 * GIB), full_ram), 4096);
        assert_eq!(world_load_cap(Some(u64::MAX), full_ram), 4096);
    }

    #[test]
    fn world_load_cap_guards_high_tiers_by_physical_ram() {
        const GIB: u64 = 1 << 30;
        let ram = |total, avail| {
            Some(crate::host::PhysicalMemory {
                total_bytes: total,
                available_bytes: avail,
            })
        };
        // Low physical RAM + large pagefile cannot unlock 2048 or 4096.
        assert_eq!(world_load_cap(Some(64 * GIB), ram(16 * GIB, 12 * GIB)), 1024);
        assert_eq!(world_load_cap(Some(64 * GIB), ram(24 * GIB, 18 * GIB)), 1024);
        assert_eq!(world_load_cap(Some(64 * GIB), ram(31 * GIB, 20 * GIB)), 2048);

        // High-RAM host under available or total physical RAM pressure steps down.
        assert_eq!(world_load_cap(Some(64 * GIB), ram(61 * GIB, 16 * GIB - 1)), 2048);
        assert_eq!(world_load_cap(Some(64 * GIB), ram(61 * GIB, 12 * GIB - 1)), 1024);
        assert_eq!(world_load_cap(Some(64 * GIB), ram(46 * GIB - 1, 20 * GIB)), 2048);
        assert_eq!(world_load_cap(Some(32 * GIB), ram(30 * GIB - 1, 16 * GIB)), 1024);

        // Exact inclusive physical RAM boundaries for 2048 and 4096, plus 64 GiB usable.
        assert_eq!(world_load_cap(Some(32 * GIB), ram(30 * GIB, 12 * GIB)), 2048);
        assert_eq!(world_load_cap(Some(48 * GIB), ram(46 * GIB, 16 * GIB)), 4096);
        assert_eq!(world_load_cap(Some(48 * GIB), ram(61 * GIB, 18 * GIB)), 4096);

        // Unreadable physical RAM locks tiers > 1024 while keeping <= 1024 tiers.
        assert_eq!(world_load_cap(Some(64 * GIB), None), 1024);
        assert_eq!(world_load_cap(Some(16 * GIB), None), 1024);
        assert_eq!(world_load_cap(Some(8 * GIB), None), 512);
        assert_eq!(world_load_cap(Some(8 * GIB - 1), None), 256);

        // Unreadable commit headroom stays at floor even on a 64 GiB workstation.
        assert_eq!(world_load_cap(None, ram(64 * GIB, 48 * GIB)), 256);
    }

    #[test]
    fn physical_memory_bytes_reports_sane_host_totals() {
        let mem = crate::host::physical_memory()
            .expect("GlobalMemoryStatusEx should report physical RAM");
        assert!(mem.total_bytes > 0);
        assert!(mem.available_bytes <= mem.total_bytes);
        assert!(crate::host::available_physical_ram().is_some());
    }

    #[test]
    fn menu_input_requires_the_phase_barrier_and_an_interactive_run() {
        for (hooked, preload) in [(false, false), (false, true), (true, true)] {
            let input = MenuInput(OnceLock::new());
            assert!(!input.blocked(false));
            assert!(input.blocked(true));
            assert!(!input.give_early(hooked, preload));
            assert!(input.blocked(true));
            assert!(input.release());
            assert!(!input.blocked(false));
        }
    }

    #[test]
    fn early_menu_input_keeps_burst_workers_and_the_first_script_epoch() {
        let input = MenuInput(OnceLock::new());
        let warming = true;
        assert!(input.blocked(warming));
        assert!(input.give_early(true, false));
        let first = *input.0.get().unwrap();
        assert!(!input.blocked(warming));
        assert!(!leaves(8, 8, warming));
        assert!(!input.release());
        assert_eq!(input.0.get(), Some(&first));
        assert!(!input.blocked(false));
        assert!(leaves(8, 8, false));
    }

    #[test]
    fn a_warmed_pipeline_is_queued_again_only_for_the_world_load() {
        assert!(!queue_skips_warmed(false, false));
        assert!(!queue_skips_warmed(false, true));
        assert!(queue_skips_warmed(true, false));
        assert!(!queue_skips_warmed(true, true));
    }

    #[test]
    fn world_load_window_needs_the_detour_and_closes() {
        let ended = 10_000;
        // Open: detour placed, hold over, phases not built, within the window.
        assert!(in_world_load(true, false, false, false, ended, ended + 5_000));
        // No detour (no hook for this build, or not placed): never opens.
        assert!(!in_world_load(false, false, false, false, ended, ended + 5_000));
        assert!(!in_world_load(false, true, true, false, ended, ended + 5_000));
        // Still at the menu's hold, or the hold never ended (not in phases_create).
        assert!(!in_world_load(true, true, false, false, ended, ended + 5_000));
        assert!(!in_world_load(true, false, false, false, 0, 5_000));
        // The render phases are built: closed.
        assert!(!in_world_load(true, false, false, true, ended, ended + 5_000));
        assert!(!in_world_load(true, true, true, true, ended, ended + 5_000));
        // Past the time limit on the menu: closed.
        assert!(in_world_load(true, false, false, false, ended, ended + WORLD_LOAD_WINDOW_MS - 1));
        assert!(!in_world_load(true, false, false, false, ended, ended + WORLD_LOAD_WINDOW_MS));
    }

    #[test]
    fn phases_create_opens_world_load_window_during_hold_and_after_menu_timeout() {
        let opened = 10_000;
        // Boot/menu creations during warmup (`hold=true`, `in_phases_create=false`) do not consume slots.
        assert!(!in_world_load(true, true, false, false, 0, opened));
        // Play pressed but the phase build not entered yet: still closed while `hold=true`,
        // even once the hold's time was noted.
        assert!(!in_world_load(true, true, false, false, opened, opened + 1_000));
        // Inside `frame_render_phases_create` (`in_phases_create=true`), slots open even while `hold=true`.
        assert!(in_world_load(true, true, true, false, opened, opened + 1_000));
        // Entering `frame_render_phases_create` after idling past `WORLD_LOAD_WINDOW_MS` on the menu
        // also opens world-load retention until `wait_until_all_made` finishes.
        assert!(in_world_load(true, false, true, false, opened, opened + WORLD_LOAD_WINDOW_MS));
        // Once `wait_until_all_made` finishes (`phases_done=true`), the window closes.
        assert!(!in_world_load(true, true, false, true, opened, opened + 1_000));
        assert!(!in_world_load(true, false, true, true, opened, opened + WORLD_LOAD_WINDOW_MS));
    }

    #[test]
    fn keep_load_pipelines_is_off_by_default_and_honors_switch_precedence() {
        assert!(!parse_keep_world_load(None));
        assert!(parse_keep_world_load(Some("1")));
        assert!(parse_keep_world_load(Some(" 1 ")));
        for on in ["on", "true", "yes", "ON"] {
            assert!(parse_keep_world_load(Some(on)), "{on}");
        }
        assert!(!parse_keep_world_load(Some("")));
        assert!(!parse_keep_world_load(Some("junk")));
        for off in ["0", " 0 ", "off", "false", "no"] {
            assert!(!parse_keep_world_load(Some(off)), "{off}");
        }

        // Default off when nothing is set.
        assert!(!keep_world_load_env(|_| None));
        // Primary switch and alias turn it on.
        assert!(keep_world_load_env(|n| (n == "XIAOHU_KEEP_LOAD_PIPELINES").then(|| "1".into())));
        assert!(keep_world_load_env(|n| (n == "VICTORY_KEEP_LOAD_PIPELINES").then(|| "1".into())));
        // Legacy switch and alias still work when primary is unset or blank.
        assert!(keep_world_load_env(|n| match n {
            "XIAOHU_KEEP_LOAD_PIPELINES" => Some(" ".into()),
            "XIAOHU_KEEP_WORLD_LOAD" => Some("1".into()),
            _ => None,
        }));
        assert!(keep_world_load_env(|n| (n == "VICTORY_KEEP_WORLD_LOAD").then(|| "1".into())));
        // Explicit off on primary overrides legacy on.
        assert!(!keep_world_load_env(|n| match n {
            "XIAOHU_KEEP_LOAD_PIPELINES" => Some("0".into()),
            "XIAOHU_KEEP_WORLD_LOAD" => Some("1".into()),
            _ => None,
        }));
    }

    #[test]
    fn commit_pressure_distinguishes_modest_and_ample_page_file_growth() {
        use crate::commit_pressure::CommitPressure::{Critical, Normal, Tight};
        const GIB: u64 = 1 << 30;
        let mut level = Normal;
        for (live, room, expected) in [
            (12 * GIB / 5, 38 * GIB, Normal),
            (12 * GIB / 5, 7 * GIB, Tight),
            (4 * GIB, 9 * GIB, Tight),
            (4 * GIB, 10 * GIB, Normal),
            (GIB, GIB, Critical),
            (GIB, 5 * GIB / 2, Tight),
            (5 * GIB, 9 * GIB, Normal),
        ] {
            let commit = SystemCommit {
                used: 32 * GIB,
                limit: 32 * GIB + live,
                ceiling: 32 * GIB + room,
            };
            assert_eq!(drawn_commit_headroom_low(commit.growable_headroom()), room < 4 * GIB);
            level = commit.level_after(level);
            assert_eq!(level, expected, "{commit:?}");
        }
    }

    #[test]
    fn commit_headroom_saturates_at_zero() {
        let commit = SystemCommit {
            used: 60 << 30,
            limit: 64 << 30,
            ceiling: 64 << 30,
        };
        assert_eq!(commit.growable_headroom(), 4 << 30);
        let over_limit = SystemCommit { used: 65 << 30, ..commit };
        assert_eq!(over_limit.growable_headroom(), 0);
        assert_eq!(over_limit.live_headroom(), 0);
    }

    #[test]
    fn commit_pressure_caps_background_concurrency_without_blocking_requests() {
        use crate::commit_pressure::CommitPressure::{Critical, Normal, Tight};

        assert_eq!(background_cap_for_pressure(6, Normal), usize::MAX);
        assert_eq!(background_cap_for_pressure(6, Tight), 3);
        assert_eq!(background_cap_for_pressure(5, Tight), 3);
        assert_eq!(background_cap_for_pressure(6, Critical), 1);
        assert_eq!(background_cap_for_pressure(0, Tight), 1);

        let mut q = Queue::new();
        let jobs = [0usize; 4].map(|_| {
            let p = Arc::new(Pending::new(Vec::new(), None));
            q.push(&p, QUEUED);
            p
        });
        let crit = background_cap_for_pressure(4, Critical);
        let tight = background_cap_for_pressure(4, Tight);

        assert!(Arc::ptr_eq(&q.pop_queued_capped(0, crit).unwrap(), &jobs[0]));
        assert!(q.pop_queued_capped(1, crit).is_none());
        assert!(Arc::ptr_eq(&q.pop_queued_capped(1, tight).unwrap(), &jobs[1]));
        assert!(q.pop_queued_capped(2, tight).is_none());

        let urgent = Arc::new(Pending::new(Vec::new(), None));
        q.push(&urgent, REQUESTED);
        assert!(Arc::ptr_eq(&q.pop_requested(2).unwrap(), &urgent));
        assert_eq!(q.active_bg.len(), 2);
        assert!(!q.done(2));
        assert!(q.done(0));
        assert!(q.pop_queued_capped(0, crit).is_none());
        assert!(q.done(1));
        assert!(Arc::ptr_eq(&q.pop_queued_capped(0, crit).unwrap(), &jobs[2]));
        assert!(Arc::ptr_eq(&q.pop_queued_capped(1, usize::MAX).unwrap(), &jobs[3]));
        assert!(q.done(0));
        assert!(q.done(1));
        assert!(q.active_bg.is_empty());

        // An urgent worker that helped with speculative work during hold_or_phases
        // must release its active_bg slot before going idle, otherwise a Critical
        // cap of 1 would stall background workers.
        let extra = Arc::new(Pending::new(Vec::new(), None));
        let next = Arc::new(Pending::new(Vec::new(), None));
        q.push(&extra, QUEUED);
        q.push(&next, QUEUED);
        assert!(Arc::ptr_eq(&q.pop_queued_capped(URGENT_WORKER_BASE, crit).unwrap(), &extra));
        assert!(q.pop_queued_capped(0, crit).is_none());
        assert!(q.done(URGENT_WORKER_BASE));
        assert!(Arc::ptr_eq(&q.pop_queued_capped(0, crit).unwrap(), &next));
        assert!(q.done(0));
        assert!(q.active_bg.is_empty());
    }

    #[test]
    fn a_worker_lost_in_the_driver_leaves_its_place_to_the_others() {
        let crit = background_cap_for_pressure(4, crate::commit_pressure::CommitPressure::Critical);
        let droppable = AtomicU64::new(1);
        let shared = super::super::shader("pixel", b"a stage of the lost worker");
        let mut q = Queue::new();
        let jobs = [0usize; 4].map(|_| {
            let p = Arc::new(Pending::new(vec![shared.clone()], None));
            q.push(&p, QUEUED);
            p
        });
        // Memory is short: one makes at a time, and that one is lost.
        let background = WorkerPlace::Background { index: 2, steady: 4, warm_extra: false };
        assert!(Arc::ptr_eq(&q.pop_queued_capped(2, crit).unwrap(), &jobs[0]));
        assert!(!q.compiling.is_empty());
        assert!(q.pop_queued_capped(0, crit).is_none());
        q.worker_lost(background, &droppable);
        assert!(q.compiling.is_empty() && q.first_by_worker.is_empty());
        assert_eq!(droppable.load(Ordering::Relaxed), 1);
        assert!(Arc::ptr_eq(&q.pop_queued_capped(0, crit).unwrap(), &jobs[1]));
        assert!(q.done(0));

        // An urgent one that helped with the start's work.
        assert!(q.pop_queued_capped(URGENT_WORKER_BASE + 1, crit).is_some());
        q.worker_lost(WorkerPlace::Urgent { slot: 1, took_droppable: false }, &droppable);
        assert_eq!(droppable.load(Ordering::Relaxed), 1);
        assert!(q.pop_queued_capped(2, crit).is_some(), "the replacement, with the id of the first");

        // One that had a droppable pipeline: with 2 urgent workers no other
        // could take such a one until it gives that back.
        assert!(!urgent_may_pop_droppable(true, 2, droppable.load(Ordering::Relaxed), false));
        q.worker_lost(WorkerPlace::Urgent { slot: 0, took_droppable: true }, &droppable);
        assert!(urgent_may_pop_droppable(true, 2, droppable.load(Ordering::Relaxed), false));
        // Work nobody waits for holds nothing here.
        q.worker_lost(WorkerPlace::Spare, &droppable);
        assert_eq!((q.active_bg.len(), droppable.load(Ordering::Relaxed)), (1, 0));
    }

    #[test]
    fn headroom_counts_what_the_page_file_can_still_grow() {
        use xiaohu_core::commit::{PAGE_FILE_DRIVE_RESERVE, PageFile, usable_growth};
        const GIB: u64 = 1 << 30;
        // #2446: 32 GB RAM, page file 8 GB now of 24 GB at most, 37.4 of 40.1 GB committed.
        let pf = PageFile {
            drive: Some(b'C'),
            size: 8 * GIB,
            most: 24 * GIB,
        };
        let growable = usable_growth(&[pf], |_| Some(500 * GIB), PAGE_FILE_DRIVE_RESERVE);
        assert_eq!(growable, 16 * GIB);
        let commit = SystemCommit {
            used: 37_387 << 20,
            limit: 40_084 << 20,
            ceiling: (40_084 << 20) + growable,
        };
        assert!(commit.growable_headroom() > 18 * GIB);
        assert!(!drawn_commit_headroom_low(commit.growable_headroom()));
        assert_eq!(commit.growable(), 16 * GIB);
        assert_eq!(usable_growth(&[pf], |_| Some(25 * GIB), PAGE_FILE_DRIVE_RESERVE), 16 * GIB);
        let nearly_full = usable_growth(&[pf], |_| Some(5 * GIB), PAGE_FILE_DRIVE_RESERVE);
        assert_eq!(nearly_full, 3 * GIB);
        let commit = SystemCommit {
            ceiling: (40_084 << 20) + nearly_full,
            ..commit
        };
        assert_eq!(commit.growable_headroom(), ((40_084 - 37_387) << 20) + 3 * GIB);
        assert!(!drawn_commit_headroom_low(commit.growable_headroom()));
        let tighter = SystemCommit {
            used: 41_000 << 20,
            ..commit
        };
        assert!(drawn_commit_headroom_low(tighter.growable_headroom()));
    }

    #[test]
    fn a_page_file_grown_after_the_reading_is_not_counted_twice() {
        const GIB: u64 = 1 << 30;
        // Read: limit 40 GiB, the page file can grow 16 GiB more.
        let ceiling = 40 * GIB + 16 * GIB;
        // Windows then grows the file by 4 GiB: a fresh limit of 44 GiB,
        // 50 GiB in use. The kept ceiling still holds: 6 GiB left, not 10.
        let grown = SystemCommit {
            used: 50 * GIB,
            limit: 44 * GIB,
            ceiling,
        };
        assert_eq!(grown.growable_headroom(), 6 * GIB);
        assert_eq!(grown.growable(), 12 * GIB);
        // A limit past the kept ceiling (a page file made larger since)
        // counts as it is.
        let raised = SystemCommit {
            used: 50 * GIB,
            limit: 60 * GIB,
            ceiling,
        };
        assert_eq!(raised.growable_headroom(), 10 * GIB);
        assert_eq!(raised.growable(), 0);
    }

    #[test]
    fn only_disk_warmed_unasked_pipelines_become_eligible_for_recreation() {
        let base = Arc::new(Pending::new(Vec::new(), None));
        let quad = Pending::quad_of(&base);
        for pipeline in [&*base, &quad] {
            pipeline.queue_state.store(MAKING, Ordering::Relaxed);
            assert!(!pipeline.release_if_unasked(true));
            assert!(!pipeline.warmed.load(Ordering::Relaxed));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), MAKING);

            pipeline.asked.store(0, Ordering::Relaxed);
            assert!(!pipeline.release_if_unasked(false));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), MAKING);

            pipeline.asked.store(u64::MAX, Ordering::Relaxed);
            assert!(pipeline.release_if_unasked(false));
            assert!(pipeline.warmed.load(Ordering::Relaxed));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        }
    }

    #[test]
    fn reset_after_cached_creation_wakes_a_waiter_without_retrying() {
        use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_RESET;

        let p = Arc::new(Pending::new_with_key(Vec::new(), None, "compute:reset".to_owned()));
        // A draw/dispatch asked for this pipeline, so make_with builds it live rather than warming-only.
        p.asked.store(0, Ordering::Relaxed);
        let (ready, waiting) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let pipeline = &p;
            let waiter = scope.spawn(move || {
                let (lock, done) = &pipeline.done;
                let held = lock.lock().unwrap_or_else(|e| e.into_inner());
                ready.send(()).unwrap();
                let (_held, timeout) = done
                    .wait_timeout_while(held, Duration::from_secs(5), |_| !pipeline.is_resolved())
                    .unwrap_or_else(|e| e.into_inner());
                assert!(!timeout.timed_out());
                assert!(pipeline.is_resolved() && pipeline.get_live().is_none());
            });
            waiting.recv().unwrap();
            // The waiter has released the mutex inside wait_timeout_while.
            drop(p.done.0.lock().unwrap_or_else(|e| e.into_inner()));
            p.make_with(
                || {
                    let error = super::super::blobs::tests::reset_after_cached_creation().unwrap_err();
                    assert_eq!(error.code(), DXGI_ERROR_DEVICE_RESET);
                    // HostPipeline::new reports a failed creation to Pending as None.
                    None
                },
                None,
                None,
            );
            waiter.join().unwrap();
        });
    }

    #[test]
    fn a_panicked_make_wakes_a_waiter_and_the_worker_processes_the_next_job() {
        let p = Arc::new(Pending::new_with_key(Vec::new(), None, "compute:panicked".to_owned()));
        let next = Arc::new(Pending::new_with_key(Vec::new(), None, "compute:next".to_owned()));
        let next_made = Arc::new(AtomicBool::new(false));
        let (waiting_tx, waiting_rx) = std::sync::mpsc::channel();
        let waiter = {
            let p = p.clone();
            std::thread::spawn(move || {
                let (lock, done) = &p.done;
                let held = lock.lock().unwrap_or_else(|e| e.into_inner());
                waiting_tx.send(()).unwrap();
                let held = done
                    .wait_while(held, |_| !p.is_resolved())
                    .unwrap_or_else(|e| e.into_inner());
                drop(held);
                p.is_resolved()
            })
        };
        waiting_rx.recv().unwrap();
        let worker = {
            let p = p.clone();
            let next = next.clone();
            let next_made = next_made.clone();
            std::thread::spawn(move || {
                p.catch_make(|| std::panic::resume_unwind(Box::new("simulated pipeline panic")));
                next.catch_make(|| next_made.store(true, Ordering::Relaxed));
            })
        };
        assert!(waiter.join().unwrap(), "panic result was not published to the waiter");
        worker.join().unwrap();
        assert!(p.is_resolved() && p.get_live().is_none());
        assert!(next_made.load(Ordering::Relaxed), "worker did not process its next job");
    }

    #[test]
    fn failed_preload_launch_stops_scoped_progress() {
        for started in [0, 1] {
            let done = (Mutex::new(false), Condvar::new());
            std::thread::scope(|s| {
                let _stop = StopProgress(&done);
                s.spawn(|| {
                    let (guard, _) = done.1.wait_timeout_while(
                        done.0.lock().unwrap(), Duration::from_secs(2), |v| !*v,
                    ).unwrap();
                    assert!(*guard);
                });
                for _ in 0..started {
                    s.spawn(|| {});
                }
                // Simulate the early return on a launch error.
            });
        }
    }

    #[test]
    fn preload_runs_only_when_asked_for() {
        assert!(!preload_asked(None));
        // `set XIAOHU_PRELOAD=0 && xiaohu ...` in cmd keeps the space before `&&`.
        for off in ["0", "0 ", " 0", "", " ", "off", "OFF", "false", "no"] {
            assert!(!preload_asked(Some(off)), "{off:?}");
        }
        for on in ["1", " 1 ", "on", "True", "yes"] {
            assert!(preload_asked(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn flush_limit_reads_a_padded_number() {
        assert_eq!(flush_limit_s(None), PRELOAD_FLUSH_S);
        assert_eq!(flush_limit_s(Some("30")), 30);
        assert_eq!(flush_limit_s(Some("30 ")), 30);
        assert_eq!(flush_limit_s(Some("soon")), PRELOAD_FLUSH_S);
    }

    #[test]
    fn progress_distinguishes_cache_skips_from_new_creations() {
        use xiaohu_core::i18n::{display_width, text};
        let warm = CacheCounts { loaded: 2000, skipped: 80000, new: 0 };
        for counts in [
            CacheCounts::default(),
            CacheCounts { skipped: 100, ..Default::default() },
            warm,
            CacheCounts { loaded: 100, skipped: 1900, new: 58000 },
        ] {
            let filled = progress_filled(51000, 82000, 0, 0, NVIDIA_REFERENCE_WEIGHT, false);
            let panel = progress_panel(51000, 82000, counts, filled);
            assert_eq!(panel.rows[0].spans[0].text, text("overlay.preparing_pipelines"));
            assert_eq!(panel.rows[0].spans[1].text, "51000 / 82000");
            let detail = &panel.rows[1].spans[0].text;
            assert!(detail.contains(&format!("{} {}", text("overlay.pipelines_loaded"), counts.loaded)));
            assert!(detail.contains(&format!("{} {}", text("overlay.pipelines_skipped"), counts.skipped)));
            assert!(detail.ends_with(&format!("{} {}", text("overlay.pipelines_new"), counts.new)));
            assert!(display_width(detail) <= usize::from(panel.columns));
        }
        assert_eq!(warm.since(warm), CacheCounts::default());
        let next = CacheCounts { new: 3, ..warm };
        assert_eq!(next.since(warm), CacheCounts { new: 3, ..Default::default() });
    }

    #[test]
    fn parse_wait_budget_handles_opt_in_values() {
        assert_eq!(parse_wait_budget(None), None);
        assert_eq!(parse_wait_budget(Some("")), None);
        assert_eq!(parse_wait_budget(Some("0")), None);
        assert_eq!(parse_wait_budget(Some(" 0 ")), None);
        assert_eq!(parse_wait_budget(Some("-5")), None);
        assert_eq!(parse_wait_budget(Some("invalid")), None);
        assert_eq!(parse_wait_budget(Some("8")), Some(Duration::from_millis(8)));
        assert_eq!(parse_wait_budget(Some(" 12 ")), Some(Duration::from_millis(12)));
    }

    #[test]
    fn parse_quad_prewarm_is_on_only_for_one() {
        assert!(!parse_quad_prewarm(None));
        assert!(!parse_quad_prewarm(Some("")));
        assert!(!parse_quad_prewarm(Some("0")));
        assert!(!parse_quad_prewarm(Some("true")));
        assert!(!parse_quad_prewarm(Some("11")));
        assert!(parse_quad_prewarm(Some("1")));
        assert!(parse_quad_prewarm(Some(" 1 ")));
    }

    #[test]
    fn wait_once_stamps_all_cold_psos_when_frame_budget_exhausted() {
        let psos: Vec<Pending> = (0..4).map(|_| Pending::new(Vec::new(), None)).collect();
        let budget = Duration::from_millis(33);
        let mut spent = (u64::MAX, Duration::ZERO);

        assert_eq!(
            reserve_wait_budget(&psos[0], 100, budget, true, &mut spent),
            ReserveWait::Wait(budget)
        );
        for p in &psos[1..] {
            assert_eq!(
                reserve_wait_budget(p, 100, budget, true, &mut spent),
                ReserveWait::BudgetExhausted
            );
        }
        for p in &psos {
            assert_eq!(p.waited_frame.load(Ordering::Relaxed), 100);
        }
        // Frame 101: all 4 PSOs immediately skip without touching frame 101's budget.
        for p in &psos {
            assert_eq!(
                reserve_wait_budget(p, 101, budget, true, &mut spent),
                ReserveWait::SkippedOnce
            );
        }
        assert_eq!(spent.0, 100);
        // A brand-new PSO in frame 101 still gets frame 101's full budget.
        let fresh = Pending::new(Vec::new(), None);
        assert_eq!(
            reserve_wait_budget(&fresh, 101, budget, true, &mut spent),
            ReserveWait::Wait(budget)
        );
        assert_eq!(fresh.waited_frame.load(Ordering::Relaxed), 101);
    }

    #[test]
    fn city_mesh_keys_are_valid_and_unique() {
        let mut keys = HashSet::new();
        parse_early_keys(CITY_GRAPHICS_KEYS, &mut keys);
        assert_eq!(keys.len(), 13);
    }

    #[test]
    fn builtin_early_keys_load_and_parse_cleanly() {
        let mut set = HashSet::new();
        parse_early_keys(BUILTIN_EARLY_KEYS, &mut set);
        assert!(set.len() >= 1900);
        assert!(set.iter().all(|k| k.len() == 32));
    }

    #[test]
    fn grouped_lpt_chunks_prioritize_compute_weight_and_split_overflow() {
        let cs_big = super::super::shader("compute", &vec![0x11u8; 4096]);
        let cs_small = super::super::shader("compute", &vec![0x22u8; 512]);
        let ms_heavy = super::super::shader("mesh", &vec![0x33u8; 2048]);
        let ps_heavy = super::super::shader("pixel", &vec![0x44u8; 1024]);
        let vs_light = super::super::shader("vertex", &vec![0x55u8; 128]);
        let ps_light = super::super::shader("pixel", &vec![0x66u8; 128]);

        let p_cs_small = Arc::new(Pending::new(vec![cs_small], None));
        let p_cs_big = Arc::new(Pending::new(vec![cs_big], None));
        let p_mesh_1 = Arc::new(Pending::new(
            vec![ms_heavy.clone(), ps_heavy.clone()],
            Some(Arc::new(GraphicsState::default())),
        ));
        let p_mesh_2 = Arc::new(Pending::new(
            vec![ms_heavy, ps_heavy],
            Some(Arc::new(GraphicsState::default())),
        ));
        let p_mesh_quad = Arc::new(Pending::quad_of(&p_mesh_1));

        assert!(p_cs_big.is_tier1());
        assert!(p_mesh_quad.is_tier1());
        assert!(!p_mesh_1.is_tier1());

        let light_perms: Vec<Arc<Pending>> = (0..6)
            .map(|_| {
                Arc::new(Pending::new(
                    vec![vs_light.clone(), ps_light.clone()],
                    Some(Arc::new(GraphicsState::default())),
                ))
            })
            .collect();

        let mut input = vec![
            light_perms[0].clone(),
            p_mesh_1.clone(),
            p_cs_small.clone(),
            p_mesh_quad.clone(),
            light_perms[1].clone(),
            p_cs_big.clone(),
            light_perms[2].clone(),
            p_mesh_2.clone(),
        ];
        input.extend(light_perms[3..].iter().cloned());

        let chunks = build_grouped_lpt_chunks(input, 4);
        assert_eq!(chunks.len(), 7);
        assert_eq!(chunks.iter().map(Vec::len).sum::<usize>(), 11);

        // Compute groups first, largest weight descending.
        assert_eq!(chunks[0].len(), 1);
        assert_eq!(chunks[0][0].key(), p_cs_big.key());
        assert_eq!(chunks[1].len(), 1);
        assert_eq!(chunks[1][0].key(), p_cs_small.key());
        // Heaviest graphics/mesh groups next: len 2 non-quad before len 1 quad variant.
        assert_eq!(chunks[2].len(), 2);
        assert!(chunks[2].iter().all(|p| p.base.is_none()));
        assert_eq!(chunks[3].len(), 1);
        assert!(chunks[3][0].base.is_some());
        // Light group head capped at max_inline = 4, overflow 1-item chunks at tail.
        assert_eq!(chunks[4].len(), 4);
        assert_eq!(chunks[4][0].key(), light_perms[0].key());
        assert_eq!(chunks[5].len(), 1);
        assert_eq!(chunks[6].len(), 1);
        assert_eq!(chunks[5][0].key(), light_perms[0].key());
        assert_eq!(chunks[6][0].key(), light_perms[0].key());
    }

    #[test]
    fn warm_graphics_cap_scales_with_ram_and_clamps_to_ram_ceiling() {
        let gib = 1u64 << 30;
        // Default tiers when env is unset.
        assert_eq!(resolve_warm_graphics_cap(None, Some(16 * gib)), 2_000);
        assert_eq!(resolve_warm_graphics_cap(None, Some(19 * gib)), 2_000);
        assert_eq!(resolve_warm_graphics_cap(None, Some(20 * gib)), 5_000);
        assert_eq!(resolve_warm_graphics_cap(None, Some(23 * gib)), 5_000);
        assert_eq!(resolve_warm_graphics_cap(None, None), 5_000);
        assert_eq!(resolve_warm_graphics_cap(None, Some(24 * gib)), 8_000);
        assert_eq!(resolve_warm_graphics_cap(None, Some(32 * gib)), 8_000);
        assert_eq!(resolve_warm_graphics_cap(None, Some(43 * gib)), 8_000);
        assert_eq!(resolve_warm_graphics_cap(None, Some(44 * gib)), 16_000);
        assert_eq!(resolve_warm_graphics_cap(None, Some(48 * gib)), 16_000);
        assert_eq!(resolve_warm_graphics_cap(None, Some(64 * gib)), 16_000);

        // Explicit values clamp against physical-RAM safety ceiling unless forced.
        assert_eq!(resolve_warm_graphics_cap(Some("0"), Some(64 * gib)), 0);
        assert_eq!(resolve_warm_graphics_cap(Some("3000"), Some(16 * gib)), 3_000);
        assert_eq!(resolve_warm_graphics_cap(Some("90000"), Some(16 * gib)), 4_000);
        assert_eq!(resolve_warm_graphics_cap(Some("90000"), Some(22 * gib)), 8_000);
        assert_eq!(resolve_warm_graphics_cap(Some("90000"), None), 8_000);
        assert_eq!(resolve_warm_graphics_cap(Some("20000"), Some(32 * gib)), 20_000);
        assert_eq!(resolve_warm_graphics_cap(Some("90000"), Some(32 * gib)), 24_000);
        assert_eq!(resolve_warm_graphics_cap(Some("90000"), Some(44 * gib)), 90_000);
        assert_eq!(resolve_warm_graphics_cap(Some("200000"), Some(64 * gib)), 120_000);

        // Explicit escape hatch (`VICTORY_WARM_GRAPHICS_CAP_FORCE=1`) bypasses RAM ceiling up to 120k.
        assert_eq!(
            resolve_warm_graphics_cap_with_force(Some("90000"), false, Some(16 * gib)),
            (4_000, Some(90_000))
        );
        assert_eq!(
            resolve_warm_graphics_cap_with_force(Some("90000"), true, Some(16 * gib)),
            (90_000, None)
        );
        assert_eq!(
            resolve_warm_graphics_cap_with_force(Some("200000"), true, Some(16 * gib)),
            (120_000, Some(200_000))
        );

        // 12 GB Series X profile caps default warm graphics residency at 4,000 (keeps 16 GB RAM's 2,000, respects explicit override).
        assert_eq!(resolve_warm_graphics_cap_for_profile(None, false, Some(32 * gib), false), (8_000, None));
        assert_eq!(resolve_warm_graphics_cap_for_profile(None, false, Some(32 * gib), true), (8_000, None));
        assert_eq!(resolve_warm_graphics_cap_for_profile(None, false, Some(16 * gib), true), (2_000, None));
        assert_eq!(resolve_warm_graphics_cap_for_profile(Some("8000"), false, Some(32 * gib), true), (8_000, None));
    }

    #[test]
    fn worker_count_capped_by_physical_ram_unless_forced() {
        let gib = 1u64 << 30;
        let mib = 1u64 << 20;

        // Boundary RAM caps.
        assert_eq!(ram_worker_cap(Some(16 * gib)), 4);
        assert_eq!(ram_worker_cap(Some(16 * gib + 512 * mib)), 4);
        assert_eq!(ram_worker_cap(Some(16 * gib + 513 * mib)), 6);
        assert_eq!(ram_worker_cap(Some(24 * gib + 512 * mib)), 6);
        assert_eq!(ram_worker_cap(Some(25 * gib)), 12);
        assert_eq!(ram_worker_cap(Some(32 * gib + 512 * mib)), 12);
        assert_eq!(ram_worker_cap(Some(33 * gib)), 16);
        assert_eq!(ram_worker_cap(Some(64 * gib + 512 * mib)), 16);
        assert_eq!(ram_worker_cap(Some(65 * gib)), 24);
        assert_eq!(ram_worker_cap(Some(128 * gib)), 24);

        // 16 GB PCs clamp default and env values (including launcher's 6) to 4 unless forced.
        assert_eq!(resolve_worker_count_for(16, None, Some(16 * gib), false), (4, Some(8)));
        assert_eq!(resolve_worker_count_for(16, Some("6"), Some(16 * gib), false), (4, Some(6)));
        assert_eq!(resolve_worker_count_for(16, Some("12"), Some(16 * gib), true), (12, None));
        assert_eq!(resolve_worker_count_for(4, None, Some(16 * gib), false), (2, None));

        // 24 / 32 / 64 / 96 GB PCs cap concurrency safely by RAM tier.
        assert_eq!(resolve_worker_count_for(32, Some("high"), Some(24 * gib), false), (6, Some(24)));
        assert_eq!(resolve_worker_count_for(24, None, Some(32 * gib), false), (12, Some(18)));
        assert_eq!(resolve_worker_count_for(32, None, Some(64 * gib), false), (16, Some(24)));
        assert_eq!(resolve_worker_count_for(32, None, Some(96 * gib), false), (24, None));
    }

    #[test]
    fn queue_pops_requested_before_compute_before_graphics() {
        let vs1 = super::super::shader("vertex", b"queue-test-vs-1");
        let ps1 = super::super::shader("pixel", b"queue-test-ps-1");
        let vs2 = super::super::shader("vertex", b"queue-test-vs-2");
        let ps2 = super::super::shader("pixel", b"queue-test-ps-2");
        let vs3 = super::super::shader("vertex", b"queue-test-vs-3");
        let ps3 = super::super::shader("pixel", b"queue-test-ps-3");
        let cs1 = super::super::shader("compute", b"queue-test-cs-1");
        let cs2 = super::super::shader("compute", b"queue-test-cs-2");

        let gfx1 = Arc::new(Pending::new(vec![vs1, ps1], Some(Arc::new(GraphicsState::default()))));
        let gfx2 = Arc::new(Pending::new(vec![vs2, ps2], Some(Arc::new(GraphicsState::default()))));
        let gfx_req = Arc::new(Pending::new(vec![vs3, ps3], Some(Arc::new(GraphicsState::default()))));
        let comp1 = Arc::new(Pending::new(vec![cs1], None));
        let comp2 = Arc::new(Pending::new(vec![cs2], None));

        let mut q = Queue::new();
        // Push graphics first, then compute, then a requested graphics PSO.
        assert_eq!(q.push(&gfx1, QUEUED), Some(true));
        assert_eq!(q.push(&gfx2, QUEUED), Some(true));
        assert_eq!(q.push(&comp1, QUEUED), Some(true));
        assert_eq!(q.push(&comp2, QUEUED), Some(true));
        assert_eq!(q.push(&gfx_req, REQUESTED), Some(true));
        // Upgrade already-queued `gfx2` to `REQUESTED` — should pop ahead of compute and not duplicate.
        assert_eq!(q.push(&gfx2, REQUESTED), Some(false));

        let (p0, req0) = q.pop(0).expect("first requested");
        assert!(req0);
        assert_eq!(p0.key(), gfx_req.key());

        let (p1, req1) = q.pop(0).expect("upgraded requested");
        assert!(req1);
        assert_eq!(p1.key(), gfx2.key());

        let (p2, req2) = q.pop(0).expect("compute 1 ahead of graphics");
        assert!(!req2);
        assert!(p2.computes());
        assert_eq!(p2.key(), comp1.key());

        let (p3, req3) = q.pop(0).expect("compute 2 ahead of graphics");
        assert!(!req3);
        assert!(p3.computes());
        assert_eq!(p3.key(), comp2.key());

        let (p4, req4) = q.pop(0).expect("remaining graphics");
        assert!(!req4);
        assert!(!p4.computes());
        assert_eq!(p4.key(), gfx1.key());

        // Upgraded `gfx2` entry left in `queued` must be skipped cleanly.
        assert!(q.pop(0).is_none());
    }

    #[test]
    fn trickle_pauses_on_wait_requested_hold_and_memory_pressure() {
        let gib = 1u64 << 30;
        let mib = 1u64 << 20;
        let healthy = Some((16 * gib, 4 * gib, 6 * gib));

        // Healthy gameplay state: trickle runs.
        assert!(!trickle_should_pause(0, false, false, 0, healthy));
        // Exact boundary (1.5 GiB phys, 2.0 GiB commit): allowed.
        assert!(!trickle_should_pause(
            0,
            false,
            false,
            0,
            Some((16 * gib, 1536 * mib, 2 * gib))
        ));
        // Unknown memory status never deadlocks trickle.
        assert!(!trickle_should_pause(0, false, false, 0, None));

        // Active wait / requested PSO / hold-or-phases / Tier-1 queue pauses immediately.
        assert!(trickle_should_pause(1, false, false, 0, healthy));
        assert!(trickle_should_pause(0, true, false, 0, healthy));
        assert!(trickle_should_pause(0, false, true, 0, healthy));
        assert!(trickle_should_pause(0, false, false, 1, healthy));

        // Memory pressure (< 1.5 GiB phys or < 2.0 GiB commit) pauses immediately.
        assert!(trickle_should_pause(
            0,
            false,
            false,
            0,
            Some((16 * gib, 1535 * mib, 6 * gib))
        ));
        assert!(trickle_should_pause(
            0,
            false,
            false,
            0,
            Some((16 * gib, 4 * gib, 2047 * mib))
        ));

        // Tier-2 trickle defaults OFF and only enables on explicit opt-in.
        assert!(!parse_tier2_trickle(None));
        assert!(!parse_tier2_trickle(Some("")));
        assert!(!parse_tier2_trickle(Some("0")));
        assert!(!parse_tier2_trickle(Some("false")));
        assert!(!parse_tier2_trickle(Some("off")));
        assert!(parse_tier2_trickle(Some("1")));
        assert!(parse_tier2_trickle(Some(" true ")));
        assert!(parse_tier2_trickle(Some("ON")));

        // Inter-PSO yield scales with RAM and logical core count (50 ms low-RAM / <=8 cores, 25 ms otherwise).
        assert_eq!(trickle_yield_duration(Some(16 * gib), 16), Duration::from_millis(50));
        assert_eq!(trickle_yield_duration(Some(32 * gib), 8), Duration::from_millis(50));
        assert_eq!(trickle_yield_duration(Some(32 * gib), 16), Duration::from_millis(25));
        assert_eq!(trickle_yield_duration(None, 12), Duration::from_millis(25));
    }

    fn dedup_shader(stage: &'static str, name: &str) -> Arc<Shader> {
        super::super::shader(stage, format!("dedup-test-{stage}-{name}").as_bytes())
    }

    /// What worker `worker` pops.
    fn took(queue: &mut Queue, worker: usize) -> Arc<Pending> {
        queue.pop(worker).expect("a pipeline queued").0
    }

    #[test]
    fn graphics_lane_passes_over_a_shader_another_worker_compiles_first() {
        let [m1, m2, m3, m4] = ["m1", "m2", "m3", "m4"].map(|n| dedup_shader("mesh", n));
        let [pa, pb, pc, pd, pe, pf, pg] =
            ["pa", "pb", "pc", "pd", "pe", "pf", "pg"].map(|n| dedup_shader("pixel", n));
        let of = |m: &Arc<Shader>, p: &Arc<Shader>| Arc::new(Pending::new(vec![m.clone(), p.clone()], None));
        let mut queue = Queue::new();
        let [a1, a2, b1, c1] = [of(&m1, &pa), of(&m1, &pb), of(&m2, &pc), of(&m3, &pd)];
        for p in [&a1, &a2, &b1, &c1] {
            queue.push(p, QUEUED);
        }
        assert!(Arc::ptr_eq(&took(&mut queue, 0), &a1));
        // m1 is being compiled by worker 0: a2 waits, not compiled twice.
        assert!(Arc::ptr_eq(&took(&mut queue, 1), &b1));
        // One asked for by a draw goes first all the same.
        let asked = of(&m1, &pe);
        queue.push(&asked, REQUESTED);
        assert!(Arc::ptr_eq(&took(&mut queue, 2), &asked));
        // Worker 0 made a1: m1 is compiled, a2 is next again, in order.
        assert!(Arc::ptr_eq(&took(&mut queue, 0), &a2));
        assert!(Arc::ptr_eq(&took(&mut queue, 1), &c1));
        // With none to pass to, the front one is made anyway.
        let [e1, e2] = [of(&m4, &pf), of(&m4, &pg)];
        queue.push(&e1, QUEUED);
        queue.push(&e2, QUEUED);
        assert!(Arc::ptr_eq(&took(&mut queue, 0), &e1));
        assert!(Arc::ptr_eq(&took(&mut queue, 1), &e2));
        assert!(queue.pop(2).is_none());
        // A quad mask variant shares its base's mesh program, not its pixel one.
        let quad = Pending::quad_of(&a1);
        let [base, variant] = [a1.stage_keys().collect::<Vec<_>>(), quad.stage_keys().collect::<Vec<_>>()];
        assert_eq!(base[0], variant[0]);
        assert_ne!(base[1], variant[1]);
    }

    #[test]
    fn the_first_pipeline_with_a_shader_carries_its_compile() {
        let [m1, m2] = ["m1", "m2"].map(|n| dedup_shader("mesh", n));
        let [pa, pb] = ["pa", "pb"].map(|n| dedup_shader("pixel", n));
        let of = |m: &Arc<Shader>, p: &Arc<Shader>| Arc::new(Pending::new(vec![m.clone(), p.clone()], None));
        let mut queue = Queue::new();
        let [a, b, c, d] = [of(&m1, &pa), of(&m1, &pa), of(&m1, &pb), of(&m2, &pb)];
        for p in [&a, &b, &c, &d] {
            assert_eq!(queue.push(p, QUEUED), Some(true));
        }
        let new_shaders = [&a, &b, &c, &d].map(|p| p.new_shaders.load(Ordering::Relaxed));
        assert_eq!(new_shaders, [2, 0, 1, 1]);
        // Asked for later, a queued one is counted once.
        assert_eq!(queue.push(&b, REQUESTED), Some(false));
        assert_eq!(b.new_shaders.load(Ordering::Relaxed), 0);
        // Another pipeline of shaders the driver has seen brings none.
        let other = of(&m2, &pb);
        assert_eq!(queue.push(&other, QUEUED), Some(true));
        assert_eq!(other.new_shaders.load(Ordering::Relaxed), 0);
        // Released and asked for again before its worker counted it made,
        // `a` keeps its two: its shaders are known now.
        a.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        assert_eq!(queue.push(&a, REQUESTED), Some(true));
        assert_eq!(a.new_shaders.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn the_bar_follows_the_compiles_not_the_count() {
        // An empty cache as in #4508: 2,000 pipelines bring 8,000 new shaders
        // and 58,000 variants reuse them. With those 2,000 made the count is
        // at 3 %; the work, and the bar, are nearly done.
        let (made, of, shaders) = (2_000, 60_000, 8_000);
        let w = NVIDIA_REFERENCE_WEIGHT;
        let count = u32::try_from(made * u64::from(u16::MAX) / of).unwrap();
        assert!(count < u32::from(u16::MAX) / 20);
        let filled = progress_filled(made, of, shaders, shaders, w, false);
        assert!(filled > u16::MAX / 10 * 9, "{filled}");
        // Half of the new shaders made: the bar near half, the count at 1.7 %.
        let half = progress_filled(1_000, of, shaders / 2, shaders, w, false);
        assert!((u16::MAX / 10 * 4..u16::MAX / 10 * 5).contains(&half), "{half}");
        // From the blobs on disk every pipeline costs alike: the count. So
        // with a new shader measured to cost nothing more.
        assert_eq!(progress_filled(made, of, shaders, shaders, w, true), count as u16);
        assert_eq!(progress_filled(made, of, shaders, shaders, 0, false), count as u16);
        // Done, or nothing to make, is full; never past full.
        assert_eq!(progress_filled(of, of, shaders, shaders, w, false), u16::MAX);
        assert_eq!(progress_filled(0, 0, 0, 0, w, false), u16::MAX);
        assert_eq!(progress_filled(5, 4, 9, 8, w, false), u16::MAX);
    }

    #[test]
    fn progress_uses_count_only_until_local_weight_is_measured() {
        assert_eq!(progress_shader_weight(None), 0);
        assert_eq!(
            progress_shader_weight(Some(NVIDIA_REFERENCE_WEIGHT)),
            NVIDIA_REFERENCE_WEIGHT
        );
    }

    #[test]
    fn make_times_record_elapsed_samples_from_title_thread() {
        let times = MakeTimesNow::default();
        times.add_elapsed(2, Duration::from_millis(5));
        times.add_elapsed(0, Duration::from_millis(1));

        let measured = times.read();
        assert_eq!(measured.first, 1);
        assert_eq!(measured.first_ns, 5_000_000);
        assert_eq!(measured.first_shaders, 2);
        assert_eq!(measured.plain, 1);
        assert_eq!(measured.plain_ns, 1_000_000);
    }

    #[test]
    fn a_new_shader_weighs_what_pipeline_makes_measured() {
        let ms = 1_000_000;
        // The figures in `Queue::pop_graphics` (NVIDIA): 37 ms for a pipeline
        // whose shaders are compiled, 5.0 s for one that brings a new mesh and
        // pixel shader: (5,000 - 37) / 2 / 37 = 67.07.
        let nvidia = MakeTimes { plain: 100, plain_ns: 100 * 37 * ms, first: 20, first_ns: 20 * 5_000 * ms, first_shaders: 40 };
        assert_eq!(nvidia.shader_weight(), Some(67));
        // A driver that compiles a shader in 10 ms, with the same 37 ms for
        // the rest: (37 + 2 * 10 - 37) / 2 / 37 = 0.27, so 0.
        let quick = MakeTimes { first_ns: 20 * (37 + 20) * ms, ..nvidia };
        assert_eq!(quick.shader_weight(), Some(0));
        // One that takes 1 s a shader: (37 + 2,000 - 37) / 2 / 37 = 27.03.
        let slower = MakeTimes { first_ns: 20 * (37 + 2_000) * ms, ..nvidia };
        assert_eq!(slower.shader_weight(), Some(27));
        // Made from blobs: both groups alike, nothing more for a shader.
        let blobs = MakeTimes { first_ns: 20 * 37 * ms, ..nvidia };
        assert_eq!(blobs.shader_weight(), Some(0));
        // Too few made in either group to say yet.
        assert_eq!(MakeTimes { plain: MEASURED_FROM_PLAIN - 1, ..nvidia }.shader_weight(), None);
        assert_eq!(MakeTimes { first: MEASURED_FROM_FIRST - 1, ..nvidia }.shader_weight(), None);
        assert_eq!(MakeTimes::default().shader_weight(), None);
        // Pipelines that took no measurable time do not divide by zero.
        let instant = MakeTimes { plain_ns: 0, first_ns: 0, ..nvidia };
        assert_eq!(instant.shader_weight(), Some(0));
    }

    #[test]
    fn intel_adapter_serializes_pso_workers_unless_overridden() {
        // Non-Intel hosts keep bg workers + 2 (low RAM) or 4 urgent workers.
        assert_eq!(resolve_worker_pool(8, false, false, false), (8, 4, false));
        assert_eq!(resolve_worker_pool(4, true, false, false), (4, 2, false));
        // Explicit 1-worker config disables urgent workers so serialization is honored.
        assert_eq!(resolve_worker_pool(1, false, false, false), (1, 0, false));
        // Intel adapters force 1 worker and 0 urgent workers by default.
        assert_eq!(resolve_worker_pool(12, false, true, false), (1, 0, true));
        assert_eq!(resolve_worker_pool(4, true, true, false), (1, 0, true));
        // Explicit Intel parallel override restores normal worker pool counts.
        assert_eq!(resolve_worker_pool(8, false, true, true), (8, 4, false));
        assert_eq!(resolve_worker_pool(4, true, true, true), (4, 2, false));
    }

    #[test]
    fn a_test_run_leaves_the_same_share_of_pipelines_to_the_draws() {
        for off in [None, Some(""), Some("0"), Some("1"), Some("65"), Some("x")] {
            assert_eq!(parse_cold_share(off), None, "{off:?}");
        }
        assert_eq!(parse_cold_share(Some(" 4 ")), Some(4));
        let left = |share| (0..=255u8).filter(|byte| left_cold(&format!("{byte:02x}ab"), share)).count();
        assert_eq!([left(None), left(Some(2)), left(Some(4))], [0, 128, 64]);
        assert!(!left_cold("", Some(2)) && !left_cold("zz", Some(2)));
        let mut p = budget_pending(23);
        p.key = "00ab".to_owned();
        assert!(defer_cold(&p, Some(4))); // Prefetch.
        p.asked.store(1, Ordering::Release);
        assert!(!defer_cold(&p, Some(4))); // First draw.
        p.asked.store(u64::MAX, Ordering::Release);
        p.try_again.store(true, Ordering::Release);
        assert!(!defer_cold(&p, Some(4))); // Retry even without a draw.
    }

    #[test]
    fn every_worker_stays_in_play_unless_the_pc_has_few_cores() {
        // Nothing here sets it: as on every PC without the switch.
        assert!(!STAY.one_urgent() && !STAY.some_leave());
        for index in [0, 1, 3, 31] {
            assert!(!leaves(index, STAY.urgent.load(Ordering::Relaxed), false));
            assert!(!leaves(index, STAY.background.load(Ordering::Relaxed), false));
        }
        for usually in [false, true] {
            for at_work in [false, true] {
                assert_eq!(left_to_the_urgent_one(usually, false, at_work), usually);
            }
            for waited in [false, true] {
                assert_eq!(makes_as_asked_for(usually, false, waited), usually);
            }
        }
    }

    #[test]
    fn six_threads_keep_one_urgent_and_two_background_workers_after_the_start() {
        use xiaohu_core::few_cores::{background_compilers, urgent_compilers};
        let (bg, urgent, _) = resolve_worker_pool(4, false, false, false);
        let stay = |few, starting| {
            let count = |of: usize, most| (0..of).filter(|&i| !leaves(i, most, starting)).count();
            (count(urgent, urgent_compilers(few, urgent)), count(bg, background_compilers(few, bg)))
        };
        // While the title waits for them all of them work.
        assert_eq!([stay(None, true), stay(Some(12), true), stay(Some(6), true)], [(4, 4); 3]);
        assert_eq!([stay(None, false), stay(Some(12), false), stay(Some(6), false)], [(4, 4), (2, 4), (1, 2)]);
        // The one urgent worker is helped while it works, by threads that stay below the frame's.
        assert!(left_to_the_urgent_one(true, true, false));
        assert!(!left_to_the_urgent_one(true, true, true));
        assert!(!makes_as_asked_for(true, true, false));
        assert!(makes_as_asked_for(true, true, true), "a frame stands for it already");
        assert!(!makes_as_asked_for(false, true, true));
    }

    #[test]
    fn an_urgent_worker_too_many_leaves_when_the_hold_ends_without_the_phases_detour() {
        crate::pipeline::isolated_pipeline_test(&[], || {
            STAY.urgent.store(1, Ordering::Relaxed);
            HOLD.store(true, Ordering::Release);
            let (left, seen) = std::sync::mpsc::channel();
            std::thread::spawn(move || left.send(next_urgent(1).is_none()));
            // It sleeps: there is nothing to make.
            assert!(seen.recv_timeout(Duration::from_millis(200)).is_err());
            end_hold();
            assert_eq!(seen.recv_timeout(Duration::from_secs(30)), Ok(true));
        });
    }

    #[test]
    fn with_menu_the_urgent_workers_take_only_what_is_asked_for_until_the_phases() {
        crate::pipeline::isolated_pipeline_test(&[("XIAOHU_PIPELINE_HOLD_PRIORITY", "menu")], || {
            let put = |priority| {
                let p = Arc::new(Pending::new(Vec::new(), None));
                QUEUE.lock().unwrap().push(&p, priority);
                URGENT_AVAILABLE.notify_all();
                p
            };
            HOLD.store(true, Ordering::Release);
            URGENT_WORKERS.store(1, Ordering::Relaxed);
            WORKERS.store(2, Ordering::Relaxed);
            let (took, seen) = std::sync::mpsc::channel();
            let next = || {
                let took = took.clone();
                std::thread::spawn(move || took.send(next_urgent(0).map(|(p, asked, _)| (p, asked))));
            };
            let soon = Duration::from_secs(30);
            let listed = put(QUEUED);
            next();
            assert!(seen.recv_timeout(Duration::from_millis(200)).is_err(), "it took one of the list");
            // What a draw asks for it takes at once, before the list.
            let asked = put(REQUESTED);
            let (p, by_a_draw) = seen.recv_timeout(soon).unwrap().unwrap();
            assert!(Arc::ptr_eq(&p, &asked) && by_a_draw);
            // The title waits for the list: it helps again.
            next();
            assert!(seen.recv_timeout(Duration::from_millis(200)).is_err());
            {
                let _queue = QUEUE.lock().unwrap();
                AT_PHASES.store(true, Ordering::Release);
                URGENT_AVAILABLE.notify_all();
            }
            let (p, by_a_draw) = seen.recv_timeout(soon).unwrap().unwrap();
            assert!(Arc::ptr_eq(&p, &listed) && !by_a_draw);
            // Without a background worker nobody else would make the list.
            AT_PHASES.store(false, Ordering::Release);
            WORKERS.store(1, Ordering::Relaxed);
            let alone = put(QUEUED);
            next();
            assert!(Arc::ptr_eq(&seen.recv_timeout(soon).unwrap().unwrap().0, &alone));
        });
        for hold in [HoldPriority::Normal, HoldPriority::Below, HoldPriority::Files] {
            assert!(!leaves_the_list(hold, false, true), "{hold:?}: as before");
        }
    }

    #[test]
    fn a_thread_that_waits_is_seen_by_the_worker_that_takes_its_pipeline() {
        let p = Pending::new(Vec::new(), None);
        let stands = || p.blocked.load(Ordering::SeqCst) > 0;
        assert!(!stands());
        {
            let _waiter = DoneWaiterGuard::enter(&p);
            assert!(stands());
        }
        assert!(!stands());
    }

    #[test]
    fn helpers_are_raised_for_what_nobody_has_yet_and_go_back_after_their_pipeline() {
        let lock = Mutex::new(());
        let mark = AtomicU8::new(BOOST_NONE);
        let p = Pending::new(Vec::new(), None);
        p.queue_state.store(REQUESTED, Ordering::Relaxed);
        let active = AtomicBool::new(false);
        assert!(!boost_helper_in(&p, &active, &lock, &mark, || panic!("asleep")));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);
        active.store(true, Ordering::SeqCst);
        assert!(boost_helper_in(&p, &active, &lock, &mark, || true));
        assert!(!boost_helper_in(&p, &active, &lock, &mark, || panic!("raised already")));
        assert_eq!(after_made(&lock, &mark, Some(-1)), None);
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);
        // Taken by a worker ([`boost_maker`]'s), by a thread of the title's, or made.
        p.maker.store(worker_id(1), Ordering::SeqCst);
        assert!(!boost_helper_in(&p, &active, &lock, &mark, || true));
        p.maker.store(0, Ordering::SeqCst);
        p.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(!boost_helper_in(&p, &active, &lock, &mark, || true));
        p.queue_state.store(REQUESTED, Ordering::Relaxed);
        let _ = p.made.set(None);
        assert!(!boost_helper_in(&p, &active, &lock, &mark, || true));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);
    }

    #[test]
    fn dropped_once_disables_wait_budget_on_subsequent_draw() {
        let vs = super::super::shader("vertex", &[1u8; 64]);
        let ps = super::super::shader("pixel", &[2u8; 64]);
        let p = Pending::new(vec![vs, ps], Some(Arc::new(GraphicsState::default())));
        let budget = Some(Duration::from_millis(8));
        assert_eq!(p.dropped_frame.load(Ordering::Relaxed), NO_DROPPED_FRAME);
        assert_eq!(budget_for_ready(&p, budget), budget);
        record_budget_miss(&p.dropped_frame, 7);
        assert_eq!(budget_for_ready(&p, budget), None);

        // Lasting (compute) pipelines never use the wait budget.
        let cs = super::super::shader("compute", &[3u8; 64]);
        let pc = Pending::new(vec![cs], None);
        assert_eq!(budget_for_ready(&pc, budget), None);
    }

    #[test]
    fn compile_drop_env_gating_and_lasting_or_screen_protection() {
        use windows::Win32::Graphics::Direct3D12::D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;

        // Defaults ON; 0 / off / false disable.
        assert!(parse_compile_drop(None));
        assert!(parse_compile_drop(Some("")));
        assert!(parse_compile_drop(Some("1")));
        assert!(parse_compile_drop(Some("on")));
        assert!(parse_compile_drop(Some("true")));
        assert!(!parse_compile_drop(Some("0")));
        assert!(!parse_compile_drop(Some(" 0 ")));
        assert!(!parse_compile_drop(Some("off")));
        assert!(!parse_compile_drop(Some("OFF")));
        assert!(!parse_compile_drop(Some("false")));

        let vs = super::super::shader("vertex", b"cd-vs-world");
        let ms = super::super::shader("mesh", b"cd-ms-world");
        let ps = super::super::shader("pixel", b"cd-ps-world");
        let cs = super::super::shader("compute", b"cd-cs-world");

        // Regular world graphics pipeline (depth-only / undefined topo) and mesh pipeline:
        // eligible for compile-drop when enabled, disabled when opted out.
        let world_gfx = Pending::new(vec![vs.clone(), ps.clone()], Some(Arc::new(GraphicsState::default())));
        assert!(!world_gfx.screen);
        assert!(!world_gfx.lasting());
        assert!(can_compile_drop_with(&world_gfx, true));
        assert!(!can_compile_drop_with(&world_gfx, false));

        let mut mesh_state = GraphicsState::default();
        mesh_state.targets.NumRenderTargets = 1;
        mesh_state.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        let world_mesh = Pending::new(vec![ms, ps.clone()], Some(Arc::new(mesh_state)));
        assert!(!world_mesh.screen, "mesh shader draws are never screen passes");
        assert!(can_compile_drop_with(&world_mesh, true));

        // Fullscreen / postprocess graphics pass (no inputs, no DSV, >=1 RT, triangle topo):
        // wait-protected under compile-drop.
        let mut screen_state = GraphicsState::default();
        screen_state.targets.NumRenderTargets = 1;
        screen_state.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        let screen_pso = Pending::new(vec![vs.clone(), ps], Some(Arc::new(screen_state)));
        assert!(screen_pso.screen);
        assert!(!can_compile_drop_with(&screen_pso, true));

        // Compute pipeline: lasting and wait-protected.
        let compute_pso = Pending::new(vec![cs], None);
        assert!(compute_pso.lasting());
        assert!(!can_compile_drop_with(&compute_pso, true));

        // Character skinning compute pipelines must always wait and never compile-drop.
        for name in [
            b"DXBC..CS_PedStandardSkinning_0_15f19d85_Wrapped..".as_slice(),
            b"DXBC..CSComputeSkinningPed_1c34db0a_Wrapped..".as_slice(),
            b"DXBC..clothSkinning_a250f417_Wrapped..".as_slice(),
        ] {
            let skin_cs = super::super::shader("compute", name);
            let skin_pso = Pending::new(vec![skin_cs], None);
            assert!(skin_pso.computes());
            assert!(skin_pso.lasting());
            assert!(skin_pso.is_tier1());
            assert!(!can_compile_drop_with_safe(&skin_pso, true, false));
            assert!(!can_compile_drop_with_safe(&skin_pso, true, true));
            assert!(skin_pso.named().contains("_Wrapped"));
        }

        // Bake / decoration-blend / one-time LUT pixel shader: lasting and wait-protected.
        let bake_ps = Arc::new(Shader {
            stage: "pixel",
            hash: crate::draw::BAKE_PIXEL_SHADERS[0].to_owned(),
            hash_u64: xiaohu_core::pipeline_in_flight::parse_hex16(crate::draw::BAKE_PIXEL_SHADERS[0]),
            cull: false,
            hit_shading: false,
            index_user: OnceLock::new(),
            container: super::super::catalog::ContainerBytes::Own(Vec::new()),
            builder: OnceLock::new(),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
            native_meta: OnceLock::new(),
            quad_mask_ps: OnceLock::new(),
            tess_domain_mesh: OnceLock::new(),
            unreplaced: OnceLock::new(),
            unreplaced_quad: OnceLock::new(),
            lean: [OnceLock::new(), OnceLock::new()],
            quad_mask_ps_fallback: OnceLock::new(),
        });
        let bake_pso = Pending::new(vec![vs, bake_ps], Some(Arc::new(GraphicsState::default())));
        assert!(bake_pso.lasting());
        assert!(!can_compile_drop_with(&bake_pso, true));
    }

    #[test]
    fn hold_workers_and_priority_and_preload_flush_rules() {
        let gib = 1u64 << 30;
        assert_eq!(hold_workers_for(12, Some(31 * gib), 9), 12);
        assert_eq!(hold_workers_for(12, Some(16 * gib), 4), 4);
        assert_eq!(hold_workers_for(20, Some(64 * gib), 15), 16);
        assert_eq!(hold_workers_for(20, Some(128 * gib), 15), 20);
        assert!(!leaves(8, 9, false));
        assert!(!leaves(9, 9, true));
        assert!(leaves(9, 9, false));

        for normal in [None, Some("normal"), Some(" 1 "), Some("nonsense")] {
            assert_eq!(parse_hold_priority(normal), HoldPriority::Normal);
        }
        for below in ["below", "BELOW_NORMAL", "0"] {
            assert_eq!(parse_hold_priority(Some(below)), HoldPriority::Below);
        }
        assert_eq!(parse_hold_priority(Some(" Menu ")), HoldPriority::Menu);
        assert_eq!(parse_hold_priority(Some("Files")), HoldPriority::Files);
        use HoldPriority::{Below, Files, Menu, Normal};
        // (while the pipelines are made, once the title waits for them, in play)
        for (hold, first, for_files, want) in [
            (Normal, false, false, [0, 0, -1]),
            (Normal, false, true, [0, 0, -1]),
            (Normal, true, false, [-1, -1, -1]),
            (Below, false, true, [-1, -1, -1]),
            (Menu, false, false, [-2, 0, -1]),
            (Menu, true, false, [-2, -1, -1]),
            (Files, false, false, [0, 0, -1]),
            (Files, false, true, [-2, 0, -1]),
            (Files, true, true, [-2, -1, -1]),
        ] {
            let got = [(true, false), (true, true), (false, false)]
                .map(|(h, p)| idle_item_priority(hold, h, p, first, for_files));
            assert_eq!(got, want, "{hold:?} first={first} for_files={for_files}");
        }
        assert_eq!(idle_item_priority(Normal, false, true, false, false), 0, "the title's second batch");

        let s = Duration::from_secs;
        assert_eq!(preload_exit_code(5, s(0), s(120)), None);
        assert_eq!(preload_exit_code(5, s(119), s(120)), None);
        assert_eq!(preload_exit_code(5, s(120), s(120)), Some(1));
        // Not in its first second: the last blobs may not be queued yet.
        assert_eq!(preload_exit_code(0, Duration::from_millis(500), s(120)), None);
        assert_eq!(preload_exit_code(0, s(1), s(120)), Some(0));
        assert_eq!(preload_exit_code(0, s(0), s(0)), Some(0));
        assert_eq!(preload_exit_code(5, s(0), s(0)), Some(1));
    }

    #[test]
    fn dxil_eviction_retries_on_sustained_guard_sample_without_spamming_build_refreshes() {
        const GIB: u64 = 1 << 30;
        let low = AtomicBool::new(false);
        let evict_asked = AtomicBool::new(false);

        assert_eq!(update_drawn_commit_guard_state(8 * GIB, false, &low, &evict_asked, true), None);
        assert!(!low.load(Ordering::Relaxed));
        assert!(!evict_asked.load(Ordering::Relaxed));

        assert_eq!(update_drawn_commit_guard_state(3 * GIB, false, &low, &evict_asked, false), Some(true));
        assert!(low.load(Ordering::Relaxed));
        assert!(evict_asked.swap(false, Ordering::Relaxed));

        assert_eq!(update_drawn_commit_guard_state(3 * GIB, false, &low, &evict_asked, false), None);
        assert!(low.load(Ordering::Relaxed));
        assert!(!evict_asked.load(Ordering::Relaxed));

        assert_eq!(update_drawn_commit_guard_state(3 * GIB, false, &low, &evict_asked, true), None);
        assert!(low.load(Ordering::Relaxed));
        assert!(evict_asked.swap(false, Ordering::Relaxed));

        assert_eq!(update_drawn_commit_guard_state(5 * GIB, false, &low, &evict_asked, true), None);
        assert!(low.load(Ordering::Relaxed));
        assert!(evict_asked.swap(false, Ordering::Relaxed));

        assert!(commit_sample_wanted(false, false, low.load(Ordering::Relaxed)));

        assert_eq!(update_drawn_commit_guard_state(6 * GIB, false, &low, &evict_asked, true), Some(false));
        assert!(!low.load(Ordering::Relaxed));
        assert!(!evict_asked.load(Ordering::Relaxed));
    }

    #[test]
    fn a_wait_is_said_only_when_long_and_in_play() {
        assert!(long_in_play(LONG_WAIT, false));
        assert!(long_in_play(Duration::from_secs(5), false));
        assert!(!long_in_play(LONG_WAIT - Duration::from_millis(1), false));
        assert!(!long_in_play(Duration::from_secs(5), true));
    }

    #[test]
    fn long_waits_are_named_in_a_limited_number_of_lines() {
        let short = Duration::from_millis(9);
        let mut lines = WaitLines::new();
        let said = (0..20).filter(|_| lines.says(short, 3).is_some()).count();
        assert_eq!(said, WaitLines::EACH_WINDOW as usize);
        // A wait seen by itself is never crowded out by the short ones.
        assert_eq!(lines.says(HITCH_WAIT, 3), Some(12));
        // The next ten seconds have lines of their own.
        assert_eq!(lines.says(short, 10), Some(0));
        let said = (2..2000).filter(|s| lines.says(short, s * 10).is_some()).count();
        assert_eq!(said as u32, WaitLines::EACH_RUN - WaitLines::EACH_WINDOW - 1);
        // The 2nd to the 16th, the 32nd and the 64th.
        let long = (1..64).filter(|_| lines.says(HITCH_WAIT, 0).is_some()).count();
        assert_eq!(long, 17);
    }

    /// The frames a test passes to [`wait_budgeted`], held for as long as it
    /// calls it ([`budget_frames`]).
    struct BudgetFrames {
        first: u64,
        _held: std::sync::MutexGuard<'static, u64>,
    }

    impl BudgetFrames {
        /// How many frames each holder is given.
        const EACH: u64 = 16;

        /// The holder's frame `n`: a higher `n` is a newer frame.
        fn nth(&self, n: u64) -> u64 {
            assert!(n < Self::EACH, "frame {n} of the {} a test is given", Self::EACH);
            self.first + n
        }
    }

    /// Frames for one test's calls of [`wait_budgeted`], newer than any given
    /// out before, and the lock on that wait until the result is dropped.
    ///
    /// `wait_budgeted` keeps one budget for the whole process, the newest
    /// frame's: a frame older than one it has seen gets nothing and does not
    /// wait. With a fixed frame number in each test, the one that ran after a
    /// test with higher numbers found no budget and failed its check that the
    /// pipeline was waited for. The lock keeps another test's waits from
    /// falling between this one's, which would take the same budget away.
    fn budget_frames() -> BudgetFrames {
        static NEXT: Mutex<u64> = Mutex::new(1 << 62);
        let mut next = NEXT.lock().unwrap_or_else(|e| e.into_inner());
        let first = *next;
        assert!(first < NO_DROPPED_FRAME - BudgetFrames::EACH, "out of frames below NO_DROPPED_FRAME");
        *next = first + BudgetFrames::EACH;
        BudgetFrames { first, _held: next }
    }

    #[test]
    fn a_wait_out_of_frame_budget_does_not_mark_the_pipeline_waited_for() {
        // Frames no other test uses, newer than any used before:
        // `wait_budgeted`'s budget is per frame, and the newest frame's.
        let frames = budget_frames();
        let frame = frames.nth(0);
        let p = Pending::new(Vec::new(), None);
        // The frame's budget is used up: it returns without waiting, so a
        // worker's creation of `p` is not counted in play.
        wait_budgeted(&p, frame, Duration::ZERO);
        assert!(!p.waited.load(Ordering::Relaxed));
        // A newer frame begins a budget of its own, so a fresh pipeline waits
        // (here until the budget runs out, as nothing makes it): marked.
        let p2 = Pending::new(Vec::new(), None);
        let before = BLOCKED_US.load(Ordering::Relaxed);
        wait_budgeted(&p2, frames.nth(1), Duration::from_millis(2));
        assert!(p2.waited.load(Ordering::Relaxed));
        assert!(BLOCKED_US.load(Ordering::Relaxed) > before);
    }

    #[test]
    fn a_same_frame_repeat_after_a_budget_miss_does_not_mark_the_pipeline_waited_for() {
        let frames = budget_frames();
        let frame = frames.nth(0);
        let p = Pending::new(Vec::new(), None);
        let ask = |p: &Pending, frame| {
            run_budgeted_wait(
                false,
                false,
                &p.dropped_frame,
                frame,
                Some(Duration::from_millis(2)),
                false,
                |budget| wait_budgeted(p, frame, budget),
                || p.is_resolved(),
            )
        };
        // The first ask waits out its budget and misses: marked.
        assert_eq!(ask(&p, frame), BudgetedWait::Wait(Duration::from_millis(2)));
        assert!(p.waited.load(Ordering::Relaxed));
        // A second pipeline asked for again in the same frame returns at once
        // without waiting, so it is not counted in play.
        let q = Pending::new(Vec::new(), None);
        q.dropped_frame.store(frame, Ordering::Release);
        assert_eq!(ask(&q, frame), BudgetedWait::SkipInFlight);
        assert!(!q.waited.load(Ordering::Relaxed));
    }

    #[test]
    fn compile_drop_safe_protects_warmed_and_bounds_first_frame_wait() {
        // Defaults OFF; 1 / on / true enable.
        assert!(!parse_compile_drop_safe(None));
        assert!(!parse_compile_drop_safe(Some("")));
        assert!(!parse_compile_drop_safe(Some("0")));
        assert!(!parse_compile_drop_safe(Some("off")));
        assert!(!parse_compile_drop_safe(Some("false")));
        assert!(parse_compile_drop_safe(Some("1")));
        assert!(parse_compile_drop_safe(Some(" 1 ")));
        assert!(parse_compile_drop_safe(Some("on")));
        assert!(parse_compile_drop_safe(Some("TRUE")));

        let vs = super::super::shader("vertex", b"cds-vs-world");
        let ps = super::super::shader("pixel", b"cds-ps-world");
        let p = Pending::new(vec![vs, ps], Some(Arc::new(GraphicsState::default())));

        // Before warming: eligible under both default and safe modes.
        assert!(can_compile_drop_with_safe(&p, true, false));
        assert!(can_compile_drop_with_safe(&p, true, true));

        // Once warmed/verified on disk: protected under safe mode, unchanged under default mode.
        p.warmed.store(true, Ordering::Release);
        assert!(can_compile_drop_with_safe(&p, true, false));
        assert!(!can_compile_drop_with_safe(&p, true, true));

        // Safe first-frame grace tracking: compiling PSO is NOT skipped on its first frame,
        // and IS skipped immediately on subsequent frames, compiling or still queued.
        let p2 = Pending::new(
            vec![
                super::super::shader("vertex", b"cds-vs-cold"),
                super::super::shader("pixel", b"cds-ps-cold"),
            ],
            Some(Arc::new(GraphicsState::default())),
        );
        p2.compiling.store(true, Ordering::Release);
        assert!(!safe_skip_compiling(&p2, 50));
        p2.waited_frame.store(50, Ordering::Release);
        assert!(!safe_skip_compiling(&p2, 50));
        assert!(safe_skip_compiling(&p2, 51));
        p2.compiling.store(false, Ordering::Release);
        assert!(!safe_skip_with(&p2, 50, || false));
        assert!(safe_skip_with(&p2, 51, || false), "queued behind others: no 50 ms in every frame");
        assert!(!safe_skip_with(&p2, 51, || true), "on disk: waited for");
        let _ = p2.made.set(None);
        assert!(!safe_skip_with(&p2, 51, || false), "made");
    }

    #[test]
    fn guarded_pipeline_completions_sample_even_with_interleaved_demand_and_honor_a_pause() {
        let builds = AtomicU64::new(0);
        let low = AtomicBool::new(false);
        // Guarded builds take the odd slots, ordinary draws all even slots.
        // The last guarded completion samples low headroom before retaining its PSO.
        for i in 1..=DRAWN_COMMIT_CHECK_STRIDE {
            let keep = retain_built_graphics(true, &builds, &low, || low.store(true, Ordering::Relaxed));
            assert_eq!(keep, i < DRAWN_COMMIT_CHECK_STRIDE);
            assert!(!retain_built_graphics(false, &builds, &low, || panic!("ordinary draw sampled")));
        }
        assert_eq!(builds.load(Ordering::Relaxed), DRAWN_COMMIT_CHECK_STRIDE);

        // A second speculative build already in flight sees the pause at completion.
        let keep = retain_built_graphics(true, &builds, &low, || panic!("already paused"));
        let unasked = Pending::new(
            vec![super::super::shader("pixel", b"background")],
            Some(Arc::new(GraphicsState::default())),
        );
        assert!(unasked.release_if_unasked(keep));
        let demanded = Pending::new(
            vec![super::super::shader("pixel", b"a draw asked during the build")],
            Some(Arc::new(GraphicsState::default())),
        );
        demanded.asked.store(1, Ordering::Relaxed);
        assert!(!demanded.release_if_unasked(keep));
    }

    #[test]
    fn drawn_pipeline_residency_defaults_on_with_opt_out_and_commit_guard() {
        assert!(parse_keep_drawn_pipelines(None));
        assert!(parse_keep_drawn_pipelines(Some("")));
        assert!(parse_keep_drawn_pipelines(Some("1")));
        assert!(parse_keep_drawn_pipelines(Some("on")));
        assert!(!parse_keep_drawn_pipelines(Some("0")));
        assert!(!parse_keep_drawn_pipelines(Some("off")));
        assert!(!parse_keep_drawn_pipelines(Some("FALSE")));
        assert!(!parse_keep_drawn_pipelines(Some(" no ")));

        assert!(drawn_commit_headroom_low(DRAWN_LOW_COMMIT_HEADROOM_BYTES - 1));
        assert!(!drawn_commit_headroom_low(DRAWN_LOW_COMMIT_HEADROOM_BYTES));
        assert!(!drawn_commit_headroom_low(16 << 30));
    }

    #[test]
    fn the_commit_pause_ends_once_headroom_is_back_above_the_band() {
        const GIB: u64 = 1 << 30;
        // Running: pauses below 4 GiB only.
        assert!(!drawn_commit_paused(false, 5 * GIB));
        assert!(!drawn_commit_paused(false, 4 * GIB));
        assert!(drawn_commit_paused(false, 4 * GIB - 1));
        // Paused: stays paused inside the band, resumes from 6 GiB.
        assert!(drawn_commit_paused(true, 2 * GIB));
        assert!(drawn_commit_paused(true, 5 * GIB));
        assert!(drawn_commit_paused(true, 6 * GIB - 1));
        assert!(!drawn_commit_paused(true, 6 * GIB));
        assert!(!drawn_commit_paused(true, 16 * GIB));

        // #2446's run: one sample at 2.6 GiB, then the page file grows.
        let mut paused = false;
        let mut seen = Vec::new();
        for headroom_mib in [9000u64, 2696, 3500, 5000, 7000, 7500, 4500, 3000] {
            paused = drawn_commit_paused(paused, headroom_mib << 20);
            seen.push(paused);
        }
        assert_eq!(seen, [false, true, true, true, false, false, false, true]);
    }

    #[test]
    fn a_paused_guard_is_sampled_with_every_retention_setting_off() {
        assert!(commit_sample_wanted(false, false, true));
        assert!(!commit_sample_wanted(false, false, false));
        assert!(commit_sample_wanted(true, false, false));
        assert!(commit_sample_wanted(false, true, false));
    }

    #[test]
    fn the_page_file_query_runs_once_per_interval_however_often_it_is_asked() {
        let cell = Mutex::new(None);
        let reads = std::cell::Cell::new(0u32);
        let read = || {
            reads.set(reads.get() + 1);
            u64::from(reads.get()) << 30
        };
        let start = Instant::now();
        let every = Duration::from_secs(30);
        // 1,000 stride checks inside one interval: one query.
        for k in 0..1000u64 {
            assert_eq!(
                cached(&cell, start + Duration::from_millis(k * 20), every, read),
                1 << 30
            );
        }
        assert_eq!(reads.get(), 1);
        // Due again at the interval: read once more, then kept.
        assert_eq!(cached(&cell, start + every, every, read), 2 << 30);
        assert_eq!(
            cached(&cell, start + every + Duration::from_secs(1), every, read),
            2 << 30
        );
        assert_eq!(reads.get(), 2);
    }

    #[test]
    fn quad_mask_variants_skip_wait_budget_and_same_frame_retries_skip_in_flight() {
        let b = Some(Duration::from_millis(8));
        // With XIAOHU_QUAD_VARIANT_WAIT=1, an unset budget keeps the default path.
        for lasting in [false, true] {
            for is_quad in [false, true] {
                for dropped_frame in [u64::MAX, 10, 11] {
                    assert_eq!(
                        budgeted_wait(lasting, is_quad, dropped_frame, 11, None, true),
                        BudgetedWait::DefaultPath
                    );
                }
            }
        }
        // Lasting pipelines always keep the default wait path.
        for is_quad in [false, true] {
            for dropped_frame in [u64::MAX, 10, 11] {
                assert_eq!(
                    budgeted_wait(true, is_quad, dropped_frame, 11, b, true),
                    BudgetedWait::DefaultPath
                );
            }
        }
        // Non-lasting quad_mask variants skip spending wait budget immediately.
        assert_eq!(budgeted_wait(false, true, u64::MAX, 10, b, true), BudgetedWait::SkipQuadVariant);
        assert_eq!(budgeted_wait(false, true, 10, 10, b, true), BudgetedWait::SkipQuadVariant);
        assert_eq!(budgeted_wait(false, true, 10, 11, b, true), BudgetedWait::SkipQuadVariant);
        // Normal non-lasting pipelines spend budget on the first miss, skip repeats in the
        // same frame (and a stale read of an earlier frame), and fall back to DefaultPath
        // on strictly later frames.
        assert_eq!(
            budgeted_wait(false, false, u64::MAX, 10, b, true),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(budgeted_wait(false, false, 10, 10, b, true), BudgetedWait::SkipInFlight);
        assert_eq!(budgeted_wait(false, false, 11, 10, b, true), BudgetedWait::SkipInFlight);
        assert_eq!(budgeted_wait(false, false, 10, 11, b, true), BudgetedWait::DefaultPath);
    }

    /// A non-lasting graphics pipeline (vertex + pixel, default state) for the
    /// budgeted-wait tests; `seed` keeps the programs apart.
    fn budget_pending(seed: u8) -> Pending {
        let vs = super::super::shader("vertex", &[seed; 64]);
        let ps = super::super::shader("pixel", &[seed.wrapping_add(1); 64]);
        Pending::new(vec![vs, ps], Some(Arc::new(GraphicsState::default())))
    }

    #[test]
    fn a_failure_published_after_the_first_lookup_stays_missing() {
        let p = Arc::new(budget_pending(42));
        assert!(p.get_live().is_none());
        p.set_failed();
        assert!(ready_after_miss(&p).is_none());
    }

    #[test]
    fn inline_claim_follows_the_listed_release() {
        let p = budget_pending(74);
        assert!(claim_inline(&p));
        assert!(!claim_inline(&p));
        assert!(p.release_if_unasked(false));
        p.asked.store(1, Ordering::Release);
        assert!(claim_inline(&p));
        assert!(!p.release_if_unasked(false));
        assert_eq!(p.queue_state.load(Ordering::Acquire), MAKING);
    }

    #[test]
    fn dropped_frame_state_transitions_across_same_and_next_frame() {
        let b = Some(Duration::from_millis(8));

        // 1. A pipeline that finishes within its budgeted wait keeps `NO_DROPPED_FRAME`.
        let fast = budget_pending(11);
        assert!(!fast.lasting());
        let mut waited = 0usize;
        assert_eq!(
            run_budgeted_wait(
                fast.lasting(),
                fast.base.is_some(),
                &fast.dropped_frame,
                10,
                b,
                false,
                |_| waited += 1,
                || true,
            ),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(waited, 1);
        assert_eq!(fast.dropped_frame.load(Ordering::Acquire), NO_DROPPED_FRAME);

        // 2. First miss on frame 10 records `10`; a same-frame repeat returns
        //    `SkipInFlight` without waiting again; the next frame escalates to
        //    `DefaultPath`.
        let slow = budget_pending(21);
        let mut wait_calls = 0usize;
        assert_eq!(
            run_budgeted_wait(
                slow.lasting(),
                slow.base.is_some(),
                &slow.dropped_frame,
                10,
                b,
                false,
                |_| wait_calls += 1,
                || false,
            ),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(wait_calls, 1);
        assert_eq!(slow.dropped_frame.load(Ordering::Acquire), 10);
        assert_eq!(
            run_budgeted_wait(
                slow.lasting(),
                slow.base.is_some(),
                &slow.dropped_frame,
                10,
                b,
                false,
                |_| wait_calls += 1,
                || false,
            ),
            BudgetedWait::SkipInFlight
        );
        assert_eq!(wait_calls, 1);
        assert_eq!(
            run_budgeted_wait(
                slow.lasting(),
                slow.base.is_some(),
                &slow.dropped_frame,
                11,
                b,
                false,
                |_| wait_calls += 1,
                || false,
            ),
            BudgetedWait::DefaultPath
        );
        assert_eq!(wait_calls, 1);

        // 3. Frame 0 leaves `NO_DROPPED_FRAME` cleanly without colliding with
        //    the sentinel: a repeat on 0 skips, frame 1 escalates.
        let zero = budget_pending(31);
        let mut zero_waits = 0usize;
        assert_eq!(
            run_budgeted_wait(
                zero.lasting(),
                zero.base.is_some(),
                &zero.dropped_frame,
                0,
                b,
                false,
                |_| zero_waits += 1,
                || false,
            ),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
        assert_eq!(zero_waits, 1);
        assert_eq!(zero.dropped_frame.load(Ordering::Acquire), 0);
        assert_eq!(
            run_budgeted_wait(
                zero.lasting(),
                zero.base.is_some(),
                &zero.dropped_frame,
                0,
                b,
                false,
                |_| zero_waits += 1,
                || false,
            ),
            BudgetedWait::SkipInFlight
        );
        assert_eq!(
            run_budgeted_wait(
                zero.lasting(),
                zero.base.is_some(),
                &zero.dropped_frame,
                1,
                b,
                false,
                |_| zero_waits += 1,
                || false,
            ),
            BudgetedWait::DefaultPath
        );
        assert_eq!(zero_waits, 1);
    }

    #[test]
    fn out_of_order_budget_misses_preserve_latest_frame() {
        let b = Some(Duration::from_millis(8));
        let probe = |p: &Pending, frame: u64, calls: &mut usize| {
            run_budgeted_wait(p.lasting(), p.base.is_some(), &p.dropped_frame, frame, b, false, |_| *calls += 1, || false)
        };

        // Later frame (12) drops first, then a delayed concurrent miss from the
        // earlier frame (11): the marker keeps 12, so repeats in 12 (and 11)
        // still skip, while the strictly later frame 13 waits in full.
        let p = budget_pending(41);
        record_budget_miss(&p.dropped_frame, 12);
        assert_eq!(p.dropped_frame.load(Ordering::Acquire), 12);
        record_budget_miss(&p.dropped_frame, 11);
        assert_eq!(p.dropped_frame.load(Ordering::Acquire), 12);
        let mut wait_calls = 0usize;
        assert_eq!(probe(&p, 12, &mut wait_calls), BudgetedWait::SkipInFlight);
        assert_eq!(probe(&p, 11, &mut wait_calls), BudgetedWait::SkipInFlight);
        assert_eq!(probe(&p, 13, &mut wait_calls), BudgetedWait::DefaultPath);
        assert_eq!(wait_calls, 0);

        // Frame 12 drops, concurrent frame 13 drops, then a delayed frame 12
        // report: the marker advances to and stays at 13.
        let q = budget_pending(51);
        record_budget_miss(&q.dropped_frame, 12);
        assert_eq!(q.dropped_frame.load(Ordering::Acquire), 12);
        record_budget_miss(&q.dropped_frame, 13);
        assert_eq!(q.dropped_frame.load(Ordering::Acquire), 13);
        record_budget_miss(&q.dropped_frame, 12);
        assert_eq!(q.dropped_frame.load(Ordering::Acquire), 13);
        assert_eq!(probe(&q, 13, &mut wait_calls), BudgetedWait::SkipInFlight);
        assert_eq!(probe(&q, 12, &mut wait_calls), BudgetedWait::SkipInFlight);
        assert_eq!(probe(&q, 14, &mut wait_calls), BudgetedWait::DefaultPath);
        assert_eq!(wait_calls, 0);

        // A frame number at the sentinel is clamped below it, so `Wait` never re-opens.
        let r = budget_pending(61);
        record_budget_miss(&r.dropped_frame, u64::MAX);
        assert_eq!(r.dropped_frame.load(Ordering::Acquire), NO_DROPPED_FRAME - 1);
    }

    #[test]
    fn peek_returns_none_without_side_effects_on_cold_pipeline() {
        let p = budget_pending(71);
        assert!(peek(&p).is_none());
        assert_eq!(p.asked.load(Ordering::Relaxed), u64::MAX);
        assert_eq!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        assert_eq!(p.dropped_frame.load(Ordering::Relaxed), NO_DROPPED_FRAME);
    }

    #[test]
    fn frame_budget_exhausts_within_frame_and_resets_next_frame() {
        let spent: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
        let budget = Duration::from_millis(8);
        let mut ran = 0usize;

        // First caller sleeps past the budget, exhausting frame 100.
        run_with_frame_budget(&spent, budget, 100, |left| {
            assert_eq!(left, budget);
            ran += 1;
            std::thread::sleep(Duration::from_millis(12));
        });
        assert_eq!(ran, 1);

        // A second caller in the same frame sees no budget left and skips.
        run_with_frame_budget(&spent, budget, 100, |_| ran += 1);
        assert_eq!(ran, 1);

        // A caller while the budget is held by another thread also skips.
        *spent.lock().unwrap() = (101, budget);
        run_with_frame_budget(&spent, budget, 101, |_| ran += 1);
        assert_eq!(ran, 1);

        // The next frame resets the shared budget.
        run_with_frame_budget(&spent, budget, 102, |left| {
            assert_eq!(left, budget);
            ran += 1;
        });
        assert_eq!(ran, 2);
    }

    #[test]
    fn quad_mask_variants_stay_resident_only_while_commit_headroom_holds() {
        assert!(keeps_quad_variant(true, false));
        // Low Windows commit headroom pauses their retention, as the drawn pipelines'.
        assert!(!keeps_quad_variant(true, true));
        assert!(!keeps_quad_variant(false, false));
        assert!(!keeps_quad_variant(false, true));
    }

    #[test]
    fn quad_mask_variants_are_not_waited_for_by_default() {
        let b = Some(Duration::from_millis(8));
        for budget in [None, b] {
            for dropped_frame in [u64::MAX, 10, 11] {
                assert_eq!(
                    budgeted_wait(false, true, dropped_frame, 11, budget, false),
                    BudgetedWait::SkipQuadVariant
                );
                // A lasting variant (a bake target) keeps the default wait.
                assert_eq!(
                    budgeted_wait(true, true, dropped_frame, 11, budget, false),
                    BudgetedWait::DefaultPath
                );
            }
        }
        // Other pipelines are unchanged by it.
        assert_eq!(budgeted_wait(false, false, u64::MAX, 10, None, false), BudgetedWait::DefaultPath);
        assert_eq!(budgeted_wait(true, false, u64::MAX, 10, None, false), BudgetedWait::DefaultPath);
        assert_eq!(
            budgeted_wait(false, false, u64::MAX, 10, b, false),
            BudgetedWait::Wait(Duration::from_millis(8))
        );
    }

    #[test]
    fn blocked_time_counts_the_whole_wait_past_the_frame_budget() {
        // A title thread making a pipeline itself does not stop at `left`:
        // the counter keeps the compile past the budget, which the clamped
        // value used for the give-back would drop.
        static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
        let before = BLOCKED_US.load(Ordering::Relaxed);
        run_with_frame_budget(&SPENT, Duration::from_millis(2), 42, |left| {
            assert!(left <= Duration::from_millis(2));
            std::thread::sleep(Duration::from_millis(20));
        });
        let added = BLOCKED_US.load(Ordering::Relaxed).saturating_sub(before);
        assert!(added >= 10_000, "only {added} us of a >=20 ms wait counted");
    }

    #[test]
    fn a_departing_worker_clears_only_its_own_maker() {
        let slot = AtomicU32::new(worker_id(1));
        let first = Making::new(&slot, worker_id(1));
        // Another worker takes the pipeline after an unasked release before `first` drops.
        slot.store(worker_id(2), Ordering::SeqCst);
        drop(first);
        assert_eq!(slot.load(Ordering::SeqCst), worker_id(2));
        drop(Making::new(&slot, worker_id(2)));
        assert_eq!(slot.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_departing_worker_leaves_the_next_ones_compile_mark() {
        let p = Arc::new(Pending::new(
            vec![super::super::shader("pixel", b"compile mark")],
            Some(Arc::new(GraphicsState::default())),
        ));
        let current = Arc::as_ptr(&p);
        let making = || MakingOver { current, prev: MAKING_HERE.with(|m| m.replace(current)) };
        for unwarmed in [true, false] {
            let leaving = making();
            p.compiling.store(true, Ordering::Release);
            assert!(if unwarmed { p.release_unwarmed_if_unasked() } else { p.release_if_unasked(false) });
            assert!(!p.compiling.load(Ordering::Acquire));
            // A draw asks, and another worker begins before the first is out.
            p.compiling.store(true, Ordering::Release);
            drop(leaving);
            assert!(p.compiling.load(Ordering::Acquire), "the next worker's mark");
            assert!(MAKING_HERE.with(std::cell::Cell::get).is_null());
        }
        // A making that ends before it gave the pipeline back (a panic).
        drop(making());
        assert!(!p.compiling.load(Ordering::Acquire));
    }

    #[test]
    fn a_waiter_leaves_a_worker_that_finished_or_gave_up_its_pipeline() {
        let locks = [Aligned(Mutex::new(())), Aligned(Mutex::new(()))];
        let marks = [Aligned(AtomicU8::new(BOOST_NONE)), Aligned(AtomicU8::new(BOOST_NONE))];
        let p = Pending::new(Vec::new(), None);
        // No maker -> not raised.
        assert!(!boost_maker_in(&p, &locks, &marks, |_| true));
        assert_eq!(marks[0].load(Ordering::SeqCst), BOOST_NONE);

        // Worker 0 is making `p` -> raised once, second waiter skips via fast path.
        p.maker.store(worker_id(0), Ordering::SeqCst);
        let mut calls = 0usize;
        assert!(boost_maker_in(&p, &locks, &marks, |i| {
            assert_eq!(i, 0);
            calls += 1;
            true
        }));
        assert_eq!(calls, 1);
        assert_eq!(marks[0].load(Ordering::SeqCst), BOOST_RAISED);
        assert!(!boost_maker_in(&p, &locks, &marks, |_| {
            calls += 1;
            true
        }));
        assert_eq!(calls, 1);

        // Worker finishes: `after_made` clears the mark and forgets cached priority.
        p.maker.store(0, Ordering::SeqCst);
        assert_eq!(after_made(&locks[0].0, &marks[0].0, Some(-1)), None);
        assert_eq!(marks[0].load(Ordering::SeqCst), BOOST_NONE);
        // Once made, no waiter boosts even if maker were nonzero.
        let _ = p.made.set(None);
        p.maker.store(worker_id(0), Ordering::SeqCst);
        assert!(!boost_maker_in(&p, &locks, &marks, |_| true));
    }

    #[test]
    fn the_only_worker_is_raised_for_what_waits_behind_its_work() {
        let lock = Mutex::new(());
        let mark = AtomicU8::new(BOOST_NONE);
        let p = Pending::new(Vec::new(), None);
        p.queue_state.store(REQUESTED, Ordering::Relaxed);
        let lifts = |p: &Pending, workers| boost_only_worker_in(p, || workers, &lock, &mark, || true);
        // Idle, or with others beside it that take `p` themselves.
        for workers in [(0, 1, 0), (0, 2, 1), (1, 2, 1), (0, 0, 0)] {
            assert!(!lifts(&p, workers), "{workers:?}");
        }
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);
        // At work on another one: raised once, and back after that one.
        assert!(lifts(&p, (0, 1, 1)));
        assert!(!lifts(&p, (0, 1, 1)), "raised already");
        assert_eq!(after_made(&lock, &mark, Some(-1)), None);
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);
        // It ended that one between the two looks: not raised for nothing.
        let looks = std::cell::Cell::new(0u64);
        let ends = || {
            looks.set(looks.get() + 1);
            (0, 1, u64::from(looks.get() == 1))
        };
        assert!(!boost_only_worker_in(&p, ends, &lock, &mark, || panic!("raised an idle worker")));
        assert_eq!((looks.get(), mark.load(Ordering::SeqCst)), (2, BOOST_NONE));
        // Being made: by the worker (`boost_maker`'s), by a thread of the title's; made.
        p.maker.store(worker_id(0), Ordering::SeqCst);
        assert!(!lifts(&p, (0, 1, 1)));
        p.maker.store(0, Ordering::SeqCst);
        p.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(!lifts(&p, (0, 1, 1)));
        p.queue_state.store(REQUESTED, Ordering::Relaxed);
        let _ = p.made.set(None);
        assert!(!lifts(&p, (0, 1, 1)));
    }

    #[test]
    fn the_waits_with_an_end_raise_the_only_worker_too() {
        crate::pipeline::isolated_pipeline_test(&[], || {
            // This thread stands for the worker, at work on another pipeline.
            register_worker(0);
            WORKERS.store(1, Ordering::Relaxed);
            BUSY.store(1, Ordering::SeqCst);
            let p = Pending::new(Vec::new(), None);
            p.queue_state.store(REQUESTED, Ordering::Relaxed);
            let waits: [fn(&Pending, Duration); 2] = [until_made, until_made_bounded];
            for (i, wait) in waits.into_iter().enumerate() {
                assert_eq!(BOOSTED[0].0.load(Ordering::SeqCst), BOOST_NONE);
                wait(&p, Duration::from_millis(1));
                assert_eq!(BOOSTED[0].0.load(Ordering::SeqCst), BOOST_RAISED, "wait {i}");
                assert_eq!(after_made(&PRIORITY_LOCKS[0].0, &BOOSTED[0].0, Some(-1)), None);
            }
        });
    }

    #[test]
    fn raises_and_set_backs_on_one_worker_never_leave_it_raised() {
        let lock = Mutex::new(());
        let mark = AtomicU8::new(BOOST_NONE);
        let mut prio = Some(-1);
        assert!(raise_marked(&lock, &mark, || true, || true));
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_RAISED);
        // `set_own_priority` does not clobber an active boost.
        let mut set_called = false;
        prio = set_own_priority(&lock, &mark, prio, 0, |_| set_called = true);
        assert!(!set_called);
        // `after_made` clears mark and returns `None` so next pipeline restores -1.
        prio = after_made(&lock, &mark, prio);
        assert_eq!(prio, None);
        assert_eq!(mark.load(Ordering::SeqCst), BOOST_NONE);
        prio = set_own_priority(&lock, &mark, prio, -1, |_| set_called = true);
        assert!(set_called);
        assert_eq!(prio, Some(-1));
    }
}

#[cfg(test)]
mod leave_out_tests {
    use super::parse_leave_out;

    #[test]
    fn parses_prefixed_and_unprefixed_hashes_case_insensitively() {
        let (hashes, invalid) = parse_leave_out(Some(
            " 0xC10E7D95D8266D2A, 0X43FC2AF1F70920F1, c10e7d95d8266d2a, ",
        ));
        assert_eq!(hashes, [
            "c10e7d95d8266d2a",
            "43fc2af1f70920f1",
        ]);
        assert!(invalid.is_empty());
    }

    #[test]
    fn reports_non_hash_tokens_and_ignores_empty_entries() {
        let (hashes, invalid) = parse_leave_out(Some(" , all,not-a-hash,0x,1234, "));
        assert!(hashes.is_empty());
        assert_eq!(invalid, ["all", "not-a-hash", "0x", "1234"]);
        assert_eq!(parse_leave_out(None), (Vec::new(), Vec::new()));
        assert_eq!(parse_leave_out(Some(" , ")), (Vec::new(), Vec::new()));
    }

    #[test]
    fn amd_leave_out_defaults_to_rx9000_only_and_supports_overrides() {
        use super::{AMD_MESH_RX9000, parse_amd_leave_out};
        assert_eq!(parse_amd_leave_out(None, true, true), vec![AMD_MESH_RX9000]);
        assert!(parse_amd_leave_out(None, true, false).is_empty());
        assert!(parse_amd_leave_out(None, false, false).is_empty());
        assert!(parse_amd_leave_out(Some("0"), true, true).is_empty());
        assert!(parse_amd_leave_out(Some("off"), true, true).is_empty());
        assert_eq!(parse_amd_leave_out(Some("1"), false, false), vec![AMD_MESH_RX9000]);
        assert_eq!(parse_amd_leave_out(Some("on"), false, false), vec![AMD_MESH_RX9000]);
        assert_eq!(
            parse_amd_leave_out(Some("default,0x4CC64E0E379E2541"), true, true),
            vec![AMD_MESH_RX9000, "4cc64e0e379e2541"]
        );
    }

    #[test]
    fn a_warm_bad_line_cut_off_mid_write_does_not_swallow_the_next() {
        use super::amd_guard::{append_line, has_strike, parse_bad_keys, strike_line};
        use std::collections::HashSet;
        let path = std::env::temp_dir().join(format!("xiaohu-warm-bad-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let fp = "8899aabbccddeeff";
        let (cut, listed, after) = ("a".repeat(32), "b".repeat(32), "c".repeat(32));
        let entry = |key: &str| format!("{key} fp={fp} # second amdxc64 crash: [ps]");

        // The first line of a new file has nothing before it.
        append_line(&path, &strike_line(&listed, fp, "[ps]")).unwrap();
        let first = std::fs::read_to_string(&path).unwrap();
        assert_eq!(first, format!("{}\n", strike_line(&listed, fp, "[ps]")));

        // A strike cut off before its line's end, then two entries.
        std::fs::write(&path, format!("{first}# strike {cut} fp=8899")).unwrap();
        append_line(&path, &entry(&listed)).unwrap();
        append_line(&path, &entry(&after)).unwrap();

        // The launcher's preparation leaves out each that crashed, by the same file.
        let struck = super::amd_guard::struck_in(&path, fp);
        assert_eq!(struck, HashSet::from([listed.clone(), after.clone()]));
        assert!(super::amd_guard::struck_in(&path, "another driver").is_empty());

        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(super::amd_guard::struck_in(&path, fp).is_empty(), "no file, none left out");
        assert_eq!(parse_bad_keys(&text, fp), HashSet::from([listed.clone(), after]));
        assert!(has_strike(&text, &listed, fp));
        assert!(!has_strike(&text, &cut, fp));
        assert_eq!(text.lines().count(), 4, "no empty line is left between entries: {text:?}");
    }

    #[test]
    fn amd_guard_warm_bad_strikes_and_fingerprint_parsing() {
        use super::amd_guard::{has_strike, parse_bad_keys, strike_line};
        let fp = "0123456789abcdef";
        let s1 = strike_line("pipe-a", fp, "compute deadbeef");
        assert!(has_strike(&s1, "pipe-a", fp));
        assert!(!has_strike(&s1, "pipe-a", "fedcba9876543210"));
        assert!(parse_bad_keys(&s1, fp).is_empty());

        let text = format!("{s1}\npipe-a fp={fp} # second\npipe-b fp=otherfp # stale\n");
        let parsed = parse_bad_keys(&text, fp);
        assert!(parsed.contains("pipe-a"));
        assert!(!parsed.contains("pipe-b"));

        // Where nobody asks for a pipeline, one strike is enough.
        let once = strike_line("pipe-c", fp, "compute 01");
        let old = strike_line("pipe-d", "otherfp", "compute 02");
        let struck = super::amd_guard::parse_struck(&format!("{text}{once}\n{old}\n# strike pipe-e"), fp);
        assert_eq!(struck, std::collections::HashSet::from(["pipe-a".to_owned(), "pipe-c".to_owned()]));
    }

    #[test]
    fn a_night_asleep_is_no_compiler_that_hangs() {
        use super::amd_guard::StuckWatch;
        use std::time::{Duration, Instant};
        let look = Duration::from_secs(5);
        let night = Duration::from_secs(8 * 3600);
        let t = Instant::now();
        // The looks of 5 s until the guard gives the driver up.
        let gives_up = |watch: &mut StuckWatch, from: Instant| {
            (1..=100u32).find(|&n| watch.look(from + look * n, look, 7, true))
        };
        let mut watch = StuckWatch::new(t, 7, true);
        assert_eq!(gives_up(&mut watch, t), Some(24), "120 s of standing still");

        // Asleep with a pipeline under way: not given up on waking, and the
        // compiler has its whole time again.
        let mut watch = StuckWatch::new(t, 7, true);
        assert!(!watch.look(t + night, night, 7, true));
        assert_eq!(gives_up(&mut watch, t + night), Some(24));
        // Switched off: as it was.
        let mut watch = StuckWatch::new(t, 7, false);
        assert!(watch.look(t + night, night, 7, true));

        // One made, or none under way, begins the time anew.
        let late = t + Duration::from_secs(119);
        let mut watch = StuckWatch::new(t, 7, true);
        assert!(!watch.look(late, look, 8, true));
        assert!(!watch.look(late + look, look, 8, true));
        let mut watch = StuckWatch::new(t, 7, true);
        assert!(!watch.look(t + Duration::from_secs(500), look, 7, false));
    }

    #[test]
    fn amd_guard_matches_low_page_reads_writes_and_rdna2_indexed_null_write() {
        use super::amd_guard::{SLOTS, fault_access_kind, is_guarded_fault};
        use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, EXCEPTION_BREAKPOINT};
        use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD;

        const AMDXC: (u64, u64) = (0x7ff0_0000_0000, 0x7ff0_0100_0000);
        let access_violation = |access: usize, address: usize| {
            let mut record = EXCEPTION_RECORD {
                ExceptionCode: EXCEPTION_ACCESS_VIOLATION,
                NumberParameters: 2,
                ..Default::default()
            };
            record.ExceptionInformation[0] = access;
            record.ExceptionInformation[1] = address;
            record
        };
        let matches = |access, address| is_guarded_fault(&access_violation(access, address), AMDXC.0 + 0xd5aab0, AMDXC, 0);

        // Near-null low-page reads/writes and documented RDNA2 indexed-null write match.
        assert!(matches(0, 0), "null read");
        assert!(matches(0, 8), "near-null read");
        assert!(matches(0, 0xffff), "last low-page read");
        assert!(matches(1, 0), "null write");
        assert!(matches(1, 0xffff), "last low-page write");
        assert!(matches(1, 0x2000_000c), "documented RDNA2 indexed-null write");

        // Execution faults, unknown access types, non-write at 0x2000000c, and other addresses pass through.
        assert!(!matches(8, 0), "execution fault at null");
        assert!(!matches(8, 8), "execution fault in low page");
        assert!(!matches(8, 0xffff), "execution fault at last low-page byte");
        assert!(!matches(2, 8), "unknown access type in low page");
        assert!(!matches(0, 0x1_0000), "first read outside low pages");
        assert!(!matches(1, 0x1_0000), "first write outside low pages");
        assert!(!matches(0, 0x2000_000c), "read at RDNA2 address");
        assert!(!matches(8, 0x2000_000c), "execute at RDNA2 address");
        assert!(!matches(2, 0x2000_000c), "unknown access at RDNA2 address");
        assert!(!matches(1, 0x2000_0000), "page base of RDNA2 address");
        assert!(!matches(1, 0x2000_000b), "byte before RDNA2 address");
        assert!(!matches(1, 0x2000_000d), "byte after RDNA2 address");
        assert!(!matches(1, 0x1234_5678), "unrelated heap write");
        assert!(!matches(0, usize::MAX), "unrelated high read");
        assert!(!matches(1, usize::MAX), "unrelated high write");

        let rip = AMDXC.1 - 1;
        for (access, addr) in [(0, 8), (1, 8), (1, 0x2000_000c)] {
            let mut record = access_violation(access, addr);
            assert!(is_guarded_fault(&record, AMDXC.0, AMDXC, 0));
            assert!(is_guarded_fault(&record, rip, AMDXC, SLOTS - 1));
            assert!(!is_guarded_fault(&record, AMDXC.0 - 1, AMDXC, 0));
            assert!(!is_guarded_fault(&record, AMDXC.1, AMDXC, 0));
            assert!(!is_guarded_fault(&record, rip, (0, 0), 0));
            assert!(!is_guarded_fault(&record, rip, AMDXC, SLOTS));
            assert!(!is_guarded_fault(&record, rip, AMDXC, usize::MAX));
            record.ExceptionCode = EXCEPTION_BREAKPOINT;
            assert!(!is_guarded_fault(&record, rip, AMDXC, 0));
            record.ExceptionCode = EXCEPTION_ACCESS_VIOLATION;
            record.NumberParameters = 1;
            assert!(!is_guarded_fault(&record, rip, AMDXC, 0));
        }

        assert_eq!(fault_access_kind(0), "read");
        assert_eq!(fault_access_kind(1), "write");
        assert_eq!(fault_access_kind(8), "execute");
        assert_eq!(fault_access_kind(2), "unknown");
        assert_eq!(fault_access_kind(usize::MAX), "unknown");
    }

    #[test]
    fn common_list_parses_graphics_and_quads_and_ignores_junk() {
        use super::{CommonSource, parse_common_list, parse_common_source};
        let sample = "\
# comment line
0123456789abcdef0123456789abcdef
ABCDEF0123456789ABCDEF0123456789
quad 11112222333344445555666677778888
quad AAAAbbbbCCCCddddEEEEffff00001111
not-a-key
C:\\Users\\someone\\secret
quad short
";
        let mut keys = std::collections::HashSet::new();
        let mut quads = std::collections::HashSet::new();
        parse_common_list(sample, &mut keys, &mut quads);
        assert_eq!(keys.len(), 2);
        assert!(keys.contains("0123456789abcdef0123456789abcdef"));
        assert!(keys.contains("abcdef0123456789abcdef0123456789"));
        assert_eq!(quads.len(), 2);
        assert!(quads.contains("11112222333344445555666677778888"));
        assert!(quads.contains("aaaabbbbccccddddeeeeffff00001111"));

        assert_eq!(parse_common_source(None), CommonSource::Default);
        assert_eq!(parse_common_source(Some("off")), CommonSource::Off);
        assert_eq!(parse_common_source(Some("0")), CommonSource::Off);
        assert_eq!(parse_common_source(Some("none")), CommonSource::Off);
        assert_eq!(parse_common_source(Some("1")), CommonSource::Default);
        assert_eq!(
            parse_common_source(Some("custom/list.txt")),
            CommonSource::File(std::path::PathBuf::from("custom/list.txt"))
        );
    }

    #[test]
    fn shipped_common_list_is_nonempty_and_strictly_valid_hex() {
        use super::{BUILTIN_COMMON_KEYS, parse_common_list};
        let mut keys = std::collections::HashSet::new();
        let mut quads = std::collections::HashSet::new();
        parse_common_list(BUILTIN_COMMON_KEYS, &mut keys, &mut quads);
        let entries = BUILTIN_COMMON_KEYS.lines().map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#')).count();
        assert_eq!(entries, keys.len() + quads.len(), "duplicate or invalid common entry");
        for (effect, key) in [
            ("explosion circle", "96907ff2c7f0f81e8f6564a015a60af7"),
            ("particle alpha threshold", "0018d07e6a9fa4e51ea292a82bec751f"),
            ("mesh fire", "000f4c4ce6d8c612a5cde09ffeb28df3"),
            ("cracked glass", "00b40337d1259bf088a53384eff2f65a"),
            ("entity fire resolve", "e0ae8268b62a703f76ae00aa7c31b14e"),
        ] {
            assert!(keys.contains(key), "missing common {effect} pipeline {key}");
        }
        assert!(keys.len() >= 4000, "expected >=4000 common keys, got {}", keys.len());
        assert!(quads.len() >= 400, "expected >=400 common quad keys, got {}", quads.len());
        for line in BUILTIN_COMMON_KEYS.lines() {
            let t = line.trim();
            assert!(
                t.is_empty()
                    || t.starts_with('#')
                    || (t.len() == 32 && t.bytes().all(|b| b.is_ascii_hexdigit()))
                    || (t.starts_with("quad ") && t[5..].len() == 32 && t[5..].bytes().all(|b| b.is_ascii_hexdigit())),
                "unexpected line in shaders/common-pipelines.txt: {t}"
            );
        }
    }

    #[test]
    fn intel_native_limit_preserves_shader_translation_budget() {
        assert_eq!(super::offline_worker_counts(12, true), (12, 1));
        assert_eq!(super::offline_worker_counts(1, true), (1, 1));
        assert_eq!(super::offline_worker_counts(8, false), (8, 8));
    }

    #[test]
    fn default_preload_workers_scales_by_cpu_and_ram() {
        use super::default_preload_workers;
        let ram32 = Some(32u64 << 30);
        let ram22 = Some(22u64 << 30);
        let ram16 = Some(16u64 << 30);
        assert_eq!(default_preload_workers(16, ram32), 16);
        assert_eq!(default_preload_workers(12, ram32), 12);
        assert_eq!(default_preload_workers(8, ram32), 8);
        assert_eq!(default_preload_workers(6, ram32), 6);
        assert_eq!(default_preload_workers(4, ram32), 4);
        assert_eq!(default_preload_workers(2, ram32), 2);
        assert_eq!(default_preload_workers(64, ram32), 32);
        assert_eq!(default_preload_workers(16, ram22), 12);
        // 16 GiB: one worker a core and a third, 8 at most.
        assert_eq!(default_preload_workers(16, ram16), 8);
        assert_eq!(default_preload_workers(12, ram16), 8);
        assert_eq!(default_preload_workers(8, ram16), 5);
        assert_eq!(default_preload_workers(4, ram16), 2);
        // Less memory than 12 GiB: as before.
        assert_eq!(default_preload_workers(12, Some(8 << 30)), 4);
    }

    #[test]
    fn offline_builds_on_16_gib_are_not_held_to_the_count_for_play() {
        use super::{resolve_preload_workers_for, resolve_worker_count_for};
        let ram16 = Some((16u64 << 30) - (100 << 20));
        assert_eq!(resolve_preload_workers_for(12, None, ram16, false, false), (8, None, 8));
        // A player's own count holds, up to the same limit.
        assert_eq!(resolve_preload_workers_for(12, Some("3"), ram16, false, false), (3, None, 8));
        assert_eq!(resolve_preload_workers_for(12, Some("12"), ram16, false, false), (8, Some(12), 8));
        // Beside the game nothing changes.
        assert_eq!(resolve_worker_count_for(12, None, ram16, false).0, 4);
    }

    #[test]
    fn warm_places_go_to_drawn_ones_then_the_opening() {
        use super::{choose_warm_places, warm_places_most};
        let key = |n: u8| [n; 16];
        // 3 of no known use, 2 of the opening, 2 drawn before.
        let listed = [
            (key(1), None, false),
            (key(2), None, false),
            (key(3), None, true),
            (key(4), Some(7), true),
            (key(5), None, true),
            (key(6), Some(2), false),
            (key(7), None, false),
        ];
        assert!(choose_warm_places(listed.into_iter(), 7, 10).is_none(), "all fit");
        assert!(choose_warm_places(listed.into_iter(), 0, 10).is_none(), "nothing is kept");
        let w = choose_warm_places(listed.into_iter(), 3, 4).unwrap();
        assert_eq!((w.places, w.keys.len()), (3, 3));
        assert!(w.keys.contains(&key(4)) && w.keys.contains(&key(6)));
        assert!(w.keys.contains(&key(3)) || w.keys.contains(&key(5)));
        // More drawn than places: some more places, the first drawn first.
        let drawn = (0..9u8).map(|n| (key(n), Some(usize::from(n)), false));
        let w = choose_warm_places(drawn, 4, 6).unwrap();
        assert_eq!(w.places, 6);
        assert!((0..6).all(|n| w.keys.contains(&key(n))) && !w.keys.contains(&key(6)));

        let gib = 1u64 << 30;
        assert_eq!(warm_places_most(2_000, false, Some(16 * gib)), 3_000);
        assert_eq!(warm_places_most(5_000, false, Some(22 * gib)), 7_500);
        assert_eq!(warm_places_most(2_500, true, Some(16 * gib)), 2_500);
    }

    #[test]
    fn archive_preload_workers_capped_under_half_physical_ram() {
        use super::{archive_preload_worker_cap, resolve_preload_workers_for};
        let gib = 1u64 << 30;
        assert_eq!(archive_preload_worker_cap(Some(8 * gib)), 2);
        assert_eq!(archive_preload_worker_cap(Some(12 * gib - 1)), 4);
        assert_eq!(archive_preload_worker_cap(Some(12 * gib)), 8);
        assert_eq!(archive_preload_worker_cap(Some(16 * gib)), 8);
        assert_eq!(archive_preload_worker_cap(Some(24 * gib)), 8);
        assert_eq!(archive_preload_worker_cap(Some(32 * gib)), 12);
        assert_eq!(archive_preload_worker_cap(Some(64 * gib)), 16);
        assert_eq!(archive_preload_worker_cap(Some(128 * gib)), 24);
        assert_eq!(archive_preload_worker_cap(None), 8);

        // With archive_on = false, 32 GiB / 16T keeps stock behavior (16 workers, uncapped).
        assert_eq!(
            resolve_preload_workers_for(16, None, Some(32 * gib), false, false),
            (16, None, 12)
        );
        // With archive_on = true, 32 GiB / 16T is capped to 12 (clamped_from = Some(16)).
        assert_eq!(
            resolve_preload_workers_for(16, None, Some(32 * gib), false, true),
            (12, Some(16), 12)
        );
        // 24 GiB / 16T is capped to 8 when archive_on = true.
        assert_eq!(
            resolve_preload_workers_for(16, None, Some(24 * gib), false, true),
            (8, Some(16), 8)
        );
        // 16 GiB: as many as a build from this PC's own list takes.
        for (logical, workers) in [(4, 2), (8, 5), (12, 8), (16, 8)] {
            for archive_on in [false, true] {
                let (got, clamped_from, _) =
                    resolve_preload_workers_for(logical, None, Some(16 * gib), false, archive_on);
                assert_eq!((got, clamped_from), (workers, None), "{logical} threads, archive {archive_on}");
            }
        }
        // 8 GiB / 12T: default_preload_workers clamps to ram_worker_cap(8 GiB) = 4,
        // then archive_on = true caps to 2.
        assert_eq!(
            resolve_preload_workers_for(12, None, Some(8 * gib), false, true),
            (2, Some(4), 2)
        );
        // Explicit force = true bypasses the RAM cap.
        assert_eq!(
            resolve_preload_workers_for(16, Some("16"), Some(32 * gib), true, true),
            (16, None, 12)
        );
        // Explicit env value larger than cap is still clamped unless forced.
        assert_eq!(
            resolve_preload_workers_for(16, Some("20"), Some(32 * gib), false, true),
            (12, Some(20), 12)
        );
    }

    #[test]
    fn a_group_that_hangs_gives_its_shared_stage_to_one_more() {
        use super::{ActivePreloadGroup, PreloadScheduler, PreloadTupleGroup};
        let mk = |id: usize, w: usize, s0: usize, s1: usize| PreloadTupleGroup {
            items: vec![id],
            tier: 0,
            is_compute: false,
            weight: w,
            tie_key: format!("{id:04}"),
            stage_ids: [s0, s1],
            stage_count: 2,
        };
        let sched = || -> PreloadScheduler<usize, usize> {
            let groups = vec![mk(1, 500, 1, 100), mk(2, 490, 2, 100), mk(3, 480, 3, 100)];
            PreloadScheduler::new(groups, 2, false)
        };
        // As the workers ask: `None` where one would wait.
        let pop = |s: &PreloadScheduler<usize, usize>| {
            let asked = std::cell::Cell::new(false);
            s.pop(&|| asked.replace(true)).map(|(g, shared)| (g.items[0], shared))
        };

        // The partner of stage 100 hangs: the others are made without it.
        let s = sched();
        let (first, hung) = pop(&s).unwrap();
        assert_eq!(first, 1);
        assert!(pop(&s).is_none(), "both others wait for stage 100");
        assert!(s.free_hung(hung));
        let (second, shared) = pop(&s).expect("takes stage 100 over");
        assert_eq!(second, 2);
        assert!(pop(&s).is_none(), "one at a time");
        let mut active = ActivePreloadGroup::new(&s, shared);
        active.set_pin(std::sync::Arc::new(2));
        active.finish();
        let (third, shared) = pop(&s).unwrap();
        assert_eq!(third, 3);
        ActivePreloadGroup::new(&s, shared).finish();
        assert!(s.pop(&|| false).is_none(), "all but the hung one are done");
        assert!(!s.free_hung(hung), "it holds nothing any more");
        // It comes back after all.
        ActivePreloadGroup::new(&s, hung).finish();

        // Stage 100 itself hangs: the second is the last to try.
        let s = sched();
        let (_, hung) = pop(&s).unwrap();
        assert!(pop(&s).is_none());
        assert!(s.free_hung(hung));
        let (_, hung_too) = pop(&s).unwrap();
        assert!(!s.free_hung(hung_too));
        assert!(pop(&s).is_none());

        // The second group hangs at the first one's stage 100 again: its own shared
        // stage 200 is free for the last group, 100 stays taken.
        let groups = vec![mk(1, 500, 100, 1), mk(2, 490, 100, 200), mk(3, 480, 3, 200), mk(4, 470, 4, 100)];
        let s: PreloadScheduler<usize, usize> = PreloadScheduler::new(groups, 2, false);
        let (first, hung) = pop(&s).unwrap();
        assert_eq!(first, 1);
        assert!(!s.free_hung(hung), "nobody waited for it yet");
        let (second, hung) = pop(&s).unwrap();
        assert_eq!(second, 2);
        assert!(pop(&s).is_none(), "3 waits for stage 200, 4 for 100");
        assert!(s.free_hung(hung));
        assert_eq!(pop(&s).unwrap().0, 3);
        assert!(pop(&s).is_none(), "nobody tries stage 100 a third time");
    }

    #[test]
    fn preload_scheduler_avoids_shared_stage_collisions_and_evicts_pins() {
        use super::{ActivePreloadGroup, PreloadScheduler, PreloadTupleGroup};

        // 3 tuples sharing pixel stage 100 (with distinct mesh stages 1, 2, 3),
        // plus 1 unrelated tuple (mesh 4, pixel 200).
        let mk = |id: usize, w: usize, s0: usize, s1: usize| PreloadTupleGroup {
            items: vec![id],
            tier: 0,
            is_compute: false,
            weight: w,
            tie_key: format!("{id:04}"),
            stage_ids: [s0, s1],
            stage_count: 2,
        };
        let sched: PreloadScheduler<usize, usize> = PreloadScheduler::new(
            vec![
                mk(1, 500, 1, 100),
                mk(2, 490, 2, 100),
                mk(3, 480, 3, 100),
                mk(4, 100, 4, 200),
            ],
            2,
            false,
        );
        let never = || false;

        // First pop claims heaviest tuple 1 (stage 100 now in-flight).
        let (g1, sh1) = sched.pop(&never).expect("first group");
        assert_eq!(g1.items, vec![1]);
        let mut a1 = ActivePreloadGroup::new(&sched, sh1);

        // Second pop must skip tuples 2 & 3 (conflict on in-flight stage 100) and
        // return unrelated tuple 4 immediately.
        let (g4, sh4) = sched.pop(&never).expect("non-conflicting group");
        assert_eq!(g4.items, vec![4]);
        ActivePreloadGroup::new(&sched, sh4).finish();

        // Completing tuple 1 pins stage 100 and unlocks tuples 2 & 3 in priority order.
        a1.set_pin(std::sync::Arc::new(100));
        a1.finish();
        assert_eq!(sched.active_pin_count(), 1);

        // Now tuples 2 and 3 can both be claimed concurrently against the live pin!
        let (g2, sh2) = sched.pop(&never).expect("consumer 2");
        let (g3, sh3) = sched.pop(&never).expect("consumer 3");
        assert_eq!(g2.items, vec![2]);
        assert_eq!(g3.items, vec![3]);
        ActivePreloadGroup::new(&sched, sh2).finish();
        assert_eq!(sched.active_pin_count(), 1, "still 1 remaining consumer");
        ActivePreloadGroup::new(&sched, sh3).finish();
        assert_eq!(sched.active_pin_count(), 0, "pin dropped once last consumer finishes");
        assert!(sched.pop(&never).is_none());
    }

    #[test]
    fn preload_scheduler_caps_pins_and_recovers_on_seed_failure() {
        use super::{ActivePreloadGroup, PreloadScheduler, PreloadTupleGroup};

        let mk = |id: usize, w: usize, s0: usize, s1: usize| PreloadTupleGroup {
            items: vec![id],
            tier: 0,
            is_compute: false,
            weight: w,
            tie_key: format!("{id:04}"),
            stage_ids: [s0, s1],
            stage_count: 2,
        };
        // Two shared stages (10, 20), max_pins = 1.
        let sched: PreloadScheduler<usize, usize> = PreloadScheduler::new(
            vec![
                mk(1, 300, 1, 10),
                mk(2, 290, 2, 10),
                mk(3, 280, 3, 20),
                mk(4, 270, 4, 20),
            ],
            1,
            false,
        );
        let never = || false;

        // Seed 1 fails (no pin set): must still unlock consumer 2 without hanging,
        // so consumer 2 becomes the new seed for stage 10 (heavier than tuple 3).
        let (g1, sh1) = sched.pop(&never).unwrap();
        assert_eq!(g1.items, vec![1]);
        ActivePreloadGroup::new(&sched, sh1).finish();
        assert_eq!(sched.active_pin_count(), 0);

        // Consumer 2 now runs as seed for stage 10; once done (last tuple for
        // stage 10), stage 10 has 0 remaining consumers so its pin is dropped.
        let (g2, sh2) = sched.pop(&never).unwrap();
        assert_eq!(g2.items, vec![2]);
        let mut a2 = ActivePreloadGroup::new(&sched, sh2);
        a2.set_pin(std::sync::Arc::new(10));
        a2.finish();
        assert_eq!(sched.active_pin_count(), 0);

        // Seed 3 succeeds and pins stage 20 (cap = 1).
        let (g3, sh3) = sched.pop(&never).unwrap();
        assert_eq!(g3.items, vec![3]);
        let mut a3 = ActivePreloadGroup::new(&sched, sh3);
        a3.set_pin(std::sync::Arc::new(20));
        a3.finish();
        assert_eq!(sched.active_pin_count(), 1);

        // Drain consumer 4 and verify pin drops cleanly.
        let (g4, sh4) = sched.pop(&never).unwrap();
        assert_eq!(g4.items, vec![4]);
        ActivePreloadGroup::new(&sched, sh4).finish();
        assert_eq!(sched.active_pin_count(), 0);
        assert!(sched.pop(&never).is_none());

        // Verify LRU eviction when max_pins = 1 with two active shared stages.
        let sched2: PreloadScheduler<usize, usize> = PreloadScheduler::new(
            vec![
                mk(1, 300, 1, 10),
                mk(2, 290, 2, 10),
                mk(3, 280, 3, 20),
                mk(4, 270, 4, 20),
            ],
            1,
            false,
        );
        let (x1, sx1) = sched2.pop(&never).unwrap();
        let (x3, sx3) = sched2.pop(&never).unwrap();
        assert_eq!(x1.items, vec![1]);
        assert_eq!(x3.items, vec![3]);
        let mut ax1 = ActivePreloadGroup::new(&sched2, sx1);
        ax1.set_pin(std::sync::Arc::new(10));
        ax1.finish();
        assert_eq!(sched2.active_pin_count(), 1);
        let mut ax3 = ActivePreloadGroup::new(&sched2, sx3);
        ax3.set_pin(std::sync::Arc::new(20));
        ax3.finish();
        assert_eq!(sched2.active_pin_count(), 1, "max_pins=1 evicts oldest pin");
        while let Some((_, sh)) = sched2.pop(&never) {
            ActivePreloadGroup::new(&sched2, sh).finish();
        }
        assert_eq!(sched2.active_pin_count(), 0);
    }

    #[test]
    fn export_common_pipelines_unions_caches_and_strips_invalid_lines() {
        use super::{export_common_pipelines, parse_common_list};
        let root = std::env::temp_dir().join(format!(
            "xiaohu-export-common-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let p1 = root.join("c1").join("pipelines");
        let p2 = root.join("c2").join("pipelines");
        std::fs::create_dir_all(&p1).unwrap();
        std::fs::create_dir_all(&p2).unwrap();
        let k1 = "00000000000000000000000000000001";
        let k2 = "00000000000000000000000000000002";
        let k3 = "00000000000000000000000000000003";
        let q1 = "10000000000000000000000000000001";
        std::fs::write(p1.join("drawn-pipelines.txt"), format!("{k1}\n{k2}\ngarbage\n")).unwrap();
        std::fs::write(p1.join("quad-pipelines.txt"), format!("{q1}\n")).unwrap();
        std::fs::write(p2.join("early-pipelines.txt"), format!("{k2}\n{k3}\n")).unwrap();
        let out = root.join("out.txt");
        let (ng, nq, bytes) =
            export_common_pipelines(&[root.join("c1"), root.join("c2")], &[], &out).unwrap();
        assert_eq!(ng, 3);
        assert_eq!(nq, 1);
        assert!(bytes > 100);
        let text = std::fs::read_to_string(&out).unwrap();
        assert!(!text.contains("garbage"));
        let mut g = std::collections::HashSet::new();
        let mut q = std::collections::HashSet::new();
        parse_common_list(&text, &mut g, &mut q);
        assert_eq!(g.len(), 3);
        assert_eq!(q.len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn should_warm_mesh_requires_switch_mesh_worker_and_in_play() {
        use super::should_warm_mesh;
        assert!(should_warm_mesh(true, true, true, false, false));
        assert!(!should_warm_mesh(false, true, true, false, false));
        assert!(!should_warm_mesh(true, false, true, false, false));
        assert!(!should_warm_mesh(true, true, false, false, false));
        assert!(!should_warm_mesh(true, true, true, true, false));
        assert!(!should_warm_mesh(true, true, true, false, true));
    }

    #[test]
    fn should_warm_mesh_hold_requires_switch_mesh_worker_holding_and_online() {
        use super::should_warm_mesh_hold;
        assert!(should_warm_mesh_hold(true, true, true, true, false));
        assert!(!should_warm_mesh_hold(false, true, true, true, false));
        assert!(!should_warm_mesh_hold(true, false, true, true, false));
        assert!(!should_warm_mesh_hold(true, true, false, true, false));
        assert!(!should_warm_mesh_hold(true, true, true, false, false));
        assert!(!should_warm_mesh_hold(true, true, true, true, true));
    }

    #[test]
    fn should_mark_first_mesh_bind_hold_requires_mesh_holding_online_and_observer() {
        use super::should_mark_first_mesh_bind_hold;
        assert!(should_mark_first_mesh_bind_hold(true, true, false, true, false));
        assert!(should_mark_first_mesh_bind_hold(true, true, false, false, true));
        assert!(should_mark_first_mesh_bind_hold(true, true, false, true, true));
        assert!(!should_mark_first_mesh_bind_hold(true, true, false, false, false));
        assert!(!should_mark_first_mesh_bind_hold(false, true, false, true, true));
        assert!(!should_mark_first_mesh_bind_hold(true, false, false, true, true));
        assert!(!should_mark_first_mesh_bind_hold(true, true, true, true, true));
    }

    #[test]
    fn hold_warm_within_budget_enforces_strict_upper_bound() {
        use super::{HOLD_MESH_WARM_BUDGET_NS, hold_warm_within_budget};
        assert_eq!(HOLD_MESH_WARM_BUDGET_NS, 1_000_000_000);
        assert!(hold_warm_within_budget(0, HOLD_MESH_WARM_BUDGET_NS));
        assert!(hold_warm_within_budget(
            HOLD_MESH_WARM_BUDGET_NS - 1,
            HOLD_MESH_WARM_BUDGET_NS
        ));
        assert!(!hold_warm_within_budget(
            HOLD_MESH_WARM_BUDGET_NS,
            HOLD_MESH_WARM_BUDGET_NS
        ));
        assert!(!hold_warm_within_budget(
            HOLD_MESH_WARM_BUDGET_NS + 50_000_000,
            HOLD_MESH_WARM_BUDGET_NS
        ));
    }

    /// About 480 pipelines of 0.4 ms: a rest at least every 5 ms, and no
    /// rest behind each of the many that cost next to nothing.
    #[test]
    fn entry_binds_rests_by_time_worked() {
        use super::EntryBindsPace;
        let mut pace = EntryBindsPace::default();
        let rests = (0..480).filter(|_| pace.rests(400_000)).count();
        assert_eq!(rests, 48);
        assert_eq!((0..480).filter(|_| pace.rests(2_000)).count(), 0);
        assert!(pace.rests(10_000_000), "one slow bind alone");
        assert!(!pace.rests(3_999_999));
        assert!(pace.rests(1));
    }

    /// This PC's own list decides once it knows a world; until then the
    /// shipped one counts too, if it is read at all.
    #[test]
    fn entry_binds_takes_the_computes_worlds_dispatch() {
        use super::{ENTRY_COMPUTES_KNOWN, binds_compute_ahead};
        use std::collections::{HashMap, HashSet};
        let shipped = HashMap::from([("shipped".to_owned(), 0usize)]);
        let few = HashSet::from(["here".to_owned()]);
        assert!(binds_compute_ahead("here", &few, Some(&shipped)));
        assert!(binds_compute_ahead("here", &few, None));
        assert!(binds_compute_ahead("shipped", &few, Some(&shipped)));
        assert!(!binds_compute_ahead("shipped", &few, None));
        assert!(!binds_compute_ahead("neither", &few, Some(&shipped)));
        let many: HashSet<String> = (0..ENTRY_COMPUTES_KNOWN).map(|i| i.to_string()).collect();
        assert!(binds_compute_ahead("7", &many, Some(&shipped)));
        assert!(!binds_compute_ahead("shipped", &many, Some(&shipped)));
    }

    #[test]
    fn entry_binds_partitions_overflow_and_honors_stop_reasons() {
        use super::{
            EarlyMeshStop, HOLD_MESH_WARM_BUDGET_NS, early_mesh_stop_reason,
            partition_early_mesh_candidates,
        };
        let (kept, dropped) = partition_early_mesh_candidates(
            vec![(40, "late"), (5, "first"), (12, "second"), (99, "overflow")],
            2,
        );
        assert_eq!(kept, vec!["first", "second"]);
        assert_eq!(dropped, vec!["late", "overflow"]);
        let (empty, all_dropped) = partition_early_mesh_candidates(vec![(1, "x")], 0);
        assert!(empty.is_empty());
        assert_eq!(all_dropped, vec!["x"]);

        assert_eq!(
            early_mesh_stop_reason(true, false, false, 0, HOLD_MESH_WARM_BUDGET_NS),
            EarlyMeshStop::Continue
        );
        assert_eq!(
            early_mesh_stop_reason(true, true, false, 0, HOLD_MESH_WARM_BUDGET_NS),
            EarlyMeshStop::World
        );
        assert_eq!(
            early_mesh_stop_reason(true, false, true, 0, HOLD_MESH_WARM_BUDGET_NS),
            EarlyMeshStop::Shutdown
        );
        assert_eq!(
            early_mesh_stop_reason(false, true, true, 0, HOLD_MESH_WARM_BUDGET_NS),
            EarlyMeshStop::Continue
        );
        assert_eq!(
            early_mesh_stop_reason(true, false, false, HOLD_MESH_WARM_BUDGET_NS, HOLD_MESH_WARM_BUDGET_NS),
            EarlyMeshStop::Budget
        );
    }

    #[test]
    fn early_mesh_warm_selection_excludes_quad_prefers_early_file_and_caps_in_order() {
        use super::{
            EarlyMeshSource, build_early_mesh_rank_table, select_early_mesh_candidates,
            should_collect_early_mesh,
        };

        assert!(should_collect_early_mesh(true, true, true, true, true, false));
        assert!(!should_collect_early_mesh(false, true, true, true, true, false));
        assert!(!should_collect_early_mesh(true, false, true, true, true, false));
        assert!(!should_collect_early_mesh(true, true, false, true, true, false));
        assert!(!should_collect_early_mesh(true, true, true, false, true, false));
        assert!(!should_collect_early_mesh(true, true, true, true, false, false));
        assert!(!should_collect_early_mesh(true, true, true, true, true, true));

        let drawn = vec!["k_d0".into(), "k_d1".into(), "k_d2".into()];
        let early = vec!["k_e0".into(), "k_e1".into()];

        let (src, tbl) = build_early_mesh_rank_table(&early, &drawn);
        assert_eq!(src, EarlyMeshSource::EarlyMeshFile);
        assert_eq!(tbl.get("k_e0"), Some(&0));
        assert_eq!(tbl.get("k_e1"), Some(&1));
        assert_eq!(tbl.get("k_d0"), None);

        let (src_fb, tbl_fb) = build_early_mesh_rank_table(&[], &drawn);
        assert_eq!(src_fb, EarlyMeshSource::DrawnFallback);
        assert_eq!(tbl_fb.get("k_d0"), Some(&0));
        assert_eq!(tbl_fb.get("k_d2"), Some(&2));

        let (src_empty, tbl_empty) = build_early_mesh_rank_table(&[], &[]);
        assert_eq!(src_empty, EarlyMeshSource::Empty);
        assert!(tbl_empty.is_empty());

        let selected = select_early_mesh_candidates(
            vec![(40, "late"), (5, "first"), (12, "second"), (99, "overflow")],
            2,
        );
        assert_eq!(selected, vec!["first", "second"]);
        assert!(select_early_mesh_candidates(vec![(1, "x")], 0).is_empty());
    }

    #[test]
    fn host_supports_pipeline_filters_impossible_stages_and_mesh_support() {
        use super::super::host::host_supports_pipeline;
        use super::super::shader;

        let cs = vec![shader("compute", b"cs-support-1")];
        let vs_ps = vec![shader("vertex", b"vs-support-1"), shader("pixel", b"ps-support-1")];
        let ms_ps = vec![shader("mesh", b"ms-support-1"), shader("pixel", b"ps-support-2")];
        let gs = vec![
            shader("vertex", b"vs-support-2"),
            shader("geometry", b"gs-support-1"),
            shader("pixel", b"ps-support-3"),
        ];
        let ps_only = vec![shader("pixel", b"ps-support-4")];

        assert!(host_supports_pipeline(&cs, false, false, false));
        assert!(!host_supports_pipeline(&cs, false, true, true));
        assert!(host_supports_pipeline(&vs_ps, true, false, false));
        assert!(!host_supports_pipeline(&vs_ps, false, false, true));
        assert!(host_supports_pipeline(&ms_ps, true, false, true));
        assert!(!host_supports_pipeline(&ms_ps, true, false, false));
        assert!(!host_supports_pipeline(&gs, true, false, true));
        assert!(!host_supports_pipeline(&ps_only, true, false, true));
    }

    #[test]
    fn seen_compute_only_switch_defaults_off() {
        use super::parse_seen_compute_only;
        for off in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no"), Some("junk")] {
            assert!(!parse_seen_compute_only(off), "{off:?}");
        }
        for on in [Some("1"), Some(" 1 "), Some("on"), Some("TRUE"), Some("yes")] {
            assert!(parse_seen_compute_only(on), "{on:?}");
        }
    }

    #[test]
    fn preload_priority_tier_places_opening_before_common_before_world() {
        use super::{
            PRELOAD_TIER_COMMON, PRELOAD_TIER_OPENING, PRELOAD_TIER_WORLD, preload_priority_tier,
        };
        // Opening / menu / drawn / bake / seen compute -> Tier 0
        assert_eq!(preload_priority_tier(false, true, false, false, true, true), PRELOAD_TIER_OPENING);
        assert_eq!(preload_priority_tier(false, false, true, false, false, true), PRELOAD_TIER_OPENING);
        assert_eq!(preload_priority_tier(false, false, false, true, false, true), PRELOAD_TIER_OPENING);
        assert_eq!(preload_priority_tier(true, false, false, false, true, true), PRELOAD_TIER_OPENING);
        // Unseen compute or remaining common -> Tier 1
        assert_eq!(preload_priority_tier(true, false, false, false, false, true), PRELOAD_TIER_COMMON);
        assert_eq!(preload_priority_tier(false, false, false, false, true, true), PRELOAD_TIER_COMMON);
        // Remaining world permutations -> Tier 2
        assert_eq!(preload_priority_tier(false, false, false, false, false, false), PRELOAD_TIER_WORLD);
    }

    #[test]
    fn dedup_preload_items_merges_aliases_promotes_tier_and_respects_flags() {
        use std::collections::HashSet;
        use std::sync::Arc;
        use super::super::host::PreloadMeta;
        use super::super::shader;
        use super::{
            PRELOAD_TIER_COMMON, PRELOAD_TIER_OPENING, PRELOAD_TIER_WORLD, Pending,
            dedup_preload_items,
        };

        let p1 = Arc::new(Pending::new_with_key(
            vec![shader("compute", b"dedup-cs-1")],
            None,
            "00000000000000000000000000000001".to_owned(),
        ));
        let p2 = Arc::new(Pending::new_with_key(
            vec![shader("compute", b"dedup-cs-2")],
            None,
            "00000000000000000000000000000002".to_owned(),
        ));
        let p3 = Arc::new(Pending::new_with_key(
            vec![shader("compute", b"dedup-cs-3")],
            None,
            "00000000000000000000000000000003".to_owned(),
        ));
        let p4 = Arc::new(Pending::new_with_key(
            vec![shader("compute", b"dedup-cs-4")],
            None,
            "00000000000000000000000000000004".to_owned(),
        ));
        let p5 = Arc::new(Pending::new_with_key(
            vec![shader("compute", b"dedup-cs-5")],
            None,
            "00000000000000000000000000000005".to_owned(),
        ));
        let p6 = Arc::new(Pending::new_with_key(
            vec![shader("compute", b"dedup-cs-6")],
            None,
            "00000000000000000000000000000006".to_owned(),
        ));
        let p7 = Arc::new(Pending::new_with_key(
            vec![shader("compute", b"dedup-cs-7")],
            None,
            "00000000000000000000000000000007".to_owned(),
        ));

        let bk_a = [0xAAu8; 16];
        let bk_b = [0xBBu8; 16];
        let bk_d = [0xDDu8; 16];
        let mut already_built = HashSet::new();
        already_built.insert(bk_a);

        let planned = vec![
            // Duplicate pair sharing bk_b: p1 is Tier 2, p2 is Tier 0 -> merged item promoted to Tier 0.
            (
                p1.clone(),
                PRELOAD_TIER_WORLD,
                Some(PreloadMeta {
                    blob_key: Some(bk_b),
                    run_own: false,
                    stage_ids: [0, 0],
                    stage_count: 0,
                }),
            ),
            (
                p2.clone(),
                PRELOAD_TIER_OPENING,
                Some(PreloadMeta {
                    blob_key: Some(bk_b),
                    run_own: true,
                    stage_ids: [0, 0],
                    stage_count: 0,
                }),
            ),
            // Already built in Stage 1 -> skipped even when can_preskip is false (--again / driver update),
            // preserving warm-map alias note.
            (
                p3.clone(),
                PRELOAD_TIER_WORLD,
                Some(PreloadMeta {
                    blob_key: Some(bk_a),
                    run_own: false,
                    stage_ids: [0, 0],
                    stage_count: 0,
                }),
            ),
            // On disk when can_preskip == false -> MUST NOT be skipped under --again / driver update.
            (
                p7.clone(),
                PRELOAD_TIER_COMMON,
                Some(PreloadMeta {
                    blob_key: Some(bk_d),
                    run_own: false,
                    stage_ids: [0, 0],
                    stage_count: 0,
                }),
            ),
            // Non-dedup-eligible (blob_key == None, e.g. RECTANGLES fallback): never merged.
            (
                p4.clone(),
                PRELOAD_TIER_COMMON,
                Some(PreloadMeta {
                    blob_key: None,
                    run_own: false,
                    stage_ids: [10, 20],
                    stage_count: 2,
                }),
            ),
            (
                p5.clone(),
                PRELOAD_TIER_COMMON,
                Some(PreloadMeta {
                    blob_key: None,
                    run_own: false,
                    stage_ids: [10, 20],
                    stage_count: 2,
                }),
            ),
            // Unusable / untranslatable -> counted as skipped_unusable.
            (p6.clone(), PRELOAD_TIER_COMMON, None),
        ];

        let res = dedup_preload_items(planned, &already_built, false, |k| *k == bk_d);
        assert_eq!(res.dedup_aliases, 1);
        assert_eq!(res.skipped_already_built, 1);
        assert_eq!(res.skipped_on_disk, 0);
        assert_eq!(res.skipped_unusable, 1);
        assert_eq!(
            res.preexisting_warm_notes,
            vec![(p3.key.clone(), bk_a, false)]
        );
        assert_eq!(res.items.len(), 4);
        assert_eq!(res.items[0].0.pending.key, p1.key);
        assert_eq!(res.items[0].0.tier, PRELOAD_TIER_OPENING);
        assert_eq!(res.items[0].0.aliases, vec![(p2.key.clone(), true)]);
        assert_eq!(res.items[1].0.pending.key, p7.key);
        assert_eq!(res.items[2].0.pending.key, p4.key);
        assert_eq!(res.items[3].0.pending.key, p5.key);

        // When can_preskip == true, on-disk blob bk_d IS pre-skipped and warm-mapped.
        let res_warm = dedup_preload_items(
            vec![(
                p7.clone(),
                PRELOAD_TIER_COMMON,
                Some(PreloadMeta {
                    blob_key: Some(bk_d),
                    run_own: false,
                    stage_ids: [0, 0],
                    stage_count: 0,
                }),
            )],
            &HashSet::new(),
            true,
            |k| *k == bk_d,
        );
        assert_eq!(res_warm.skipped_on_disk, 1);
        assert_eq!(res_warm.skipped_already_built, 0);
        assert_eq!(res_warm.items.len(), 0);
        assert_eq!(
            res_warm.preexisting_warm_notes,
            vec![(p7.key.clone(), bk_d, false)]
        );
    }

    #[test]
    fn preload_early_start_switch_defaults_off() {
        use super::parse_preload_early_start;
        for off in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no"), Some("junk")] {
            assert!(!parse_preload_early_start(off), "{off:?}");
        }
        for on in [Some("1"), Some(" 1 "), Some("on"), Some("TRUE"), Some("yes")] {
            assert!(parse_preload_early_start(on), "{on:?}");
        }
    }

    #[test]
    fn quick_first_takes_small_ones_first_and_no_pin_pulls_a_giant_forward() {
        use super::prepare_watch::{GIANT, Order};
        use super::{
            ActivePreloadGroup, PRELOAD_TIER_COMMON, PRELOAD_TIER_OPENING, PreloadScheduler,
            PreloadTupleGroup,
        };

        let mk = |id: usize, tier: u8, weight: usize, s1: usize| PreloadTupleGroup {
            tie_key: format!("{id:04}"),
            items: vec![id],
            tier,
            is_compute: s1 == 0,
            weight,
            stage_ids: [id, s1],
            stage_count: if s1 == 0 { 0 } else { 2 },
        };
        let sched: PreloadScheduler<usize, usize> = PreloadScheduler::ordered(
            vec![
                mk(1, PRELOAD_TIER_COMMON, GIANT * 4, 0),
                mk(2, PRELOAD_TIER_OPENING, GIANT, 100),
                mk(3, PRELOAD_TIER_COMMON, 10, 0),
                mk(4, PRELOAD_TIER_OPENING, 5_000, 200),
                mk(5, PRELOAD_TIER_OPENING, 20, 100),
                mk(6, PRELOAD_TIER_OPENING, 9_000, 100),
            ],
            4,
            Order::QuickFirst,
        );
        let mut order = Vec::new();
        while let Some((g, sh)) = sched.pop(&|| false) {
            order.push(g.items[0]);
            let mut active = ActivePreloadGroup::new(&sched, sh);
            active.set_pin(std::sync::Arc::new(0));
            active.finish();
        }
        // 5 pins what 6 and 2 share: 6 goes right after it, the giant 2 waits for its turn.
        assert_eq!(order, [5, 6, 4, 3, 2, 1]);
    }

    #[test]
    fn preload_scheduler_orders_tiers_strictly_while_keeping_full_tuples() {
        use super::{
            ActivePreloadGroup, PRELOAD_TIER_COMMON, PRELOAD_TIER_OPENING, PRELOAD_TIER_WORLD,
            PreloadScheduler, PreloadTupleGroup,
        };

        let mk = |items: Vec<usize>, tier: u8, is_compute: bool, weight: usize, s0: usize, s1: usize| {
            PreloadTupleGroup {
                tie_key: format!("{:04}", items[0]),
                items,
                tier,
                is_compute,
                weight,
                stage_ids: [s0, s1],
                stage_count: if is_compute { 0 } else { 2 },
            }
        };

        // When tiered == true (XIAOHU_LAUNCHER_EARLY_START=1), tiers dispatch
        // strictly Opening -> Common -> World, keeping full tuples intact.
        let sched_tiered: PreloadScheduler<usize, usize> = PreloadScheduler::new(
            vec![
                mk(vec![10, 11], PRELOAD_TIER_WORLD, false, 900, 10, 110),
                mk(vec![20], PRELOAD_TIER_COMMON, true, 700, 0, 0),
                mk(vec![1, 2, 3, 4], PRELOAD_TIER_OPENING, false, 100, 1, 101),
            ],
            4,
            true,
        );
        let never = || false;
        let mut order: Vec<(u8, Vec<usize>)> = Vec::new();
        while let Some((g, sh)) = sched_tiered.pop(&never) {
            order.push((g.tier, g.items));
            ActivePreloadGroup::new(&sched_tiered, sh).finish();
        }
        assert_eq!(
            order,
            vec![
                (PRELOAD_TIER_OPENING, vec![1, 2, 3, 4]),
                (PRELOAD_TIER_COMMON, vec![20]),
                (PRELOAD_TIER_WORLD, vec![10, 11]),
            ]
        );

        // When tiered == false (default path), compute runs first, then LPT
        // descending regardless of tier, keeping full tuples intact.
        let sched_default: PreloadScheduler<usize, usize> = PreloadScheduler::new(
            vec![
                mk(vec![10, 11], PRELOAD_TIER_WORLD, false, 900, 10, 110),
                mk(vec![20], PRELOAD_TIER_COMMON, true, 700, 0, 0),
                mk(vec![1, 2, 3, 4], PRELOAD_TIER_OPENING, false, 100, 1, 101),
            ],
            4,
            false,
        );
        let mut default_order: Vec<(u8, Vec<usize>)> = Vec::new();
        while let Some((g, sh)) = sched_default.pop(&never) {
            default_order.push((g.tier, g.items));
            ActivePreloadGroup::new(&sched_default, sh).finish();
        }
        assert_eq!(
            default_order,
            vec![
                (PRELOAD_TIER_COMMON, vec![20]),
                (PRELOAD_TIER_WORLD, vec![10, 11]),
                (PRELOAD_TIER_OPENING, vec![1, 2, 3, 4]),
            ]
        );
    }
}

#[cfg(test)]
mod lru_tests {
    use super::*;

    #[test]
    fn pipeline_lru_and_dedup_switches_default_off_and_clamp_minimum() {
        assert_eq!(parse_lru_cap(None), 0);
        assert_eq!(parse_lru_cap(Some("")), 0);
        assert_eq!(parse_lru_cap(Some("0")), 0);
        assert_eq!(parse_lru_cap(Some("off")), 0);
        assert_eq!(parse_lru_cap(Some("false")), 0);
        assert_eq!(parse_lru_cap(Some("10")), LRU_CAP_MIN);
        assert_eq!(parse_lru_cap(Some("2000")), 2000);
        assert_eq!(parse_lru_cap(Some("invalid")), 0);

        assert!(!parse_opt_bool(None, false));
        assert!(parse_opt_bool(None, true));
        assert!(parse_opt_bool(Some("1"), false));
        assert!(parse_opt_bool(Some("on"), false));
        assert!(!parse_opt_bool(Some("0"), true));
        assert!(!parse_opt_bool(Some("off"), true));
    }

    #[test]
    fn drawn_headroom_guard_respects_physical_ram_even_with_large_pagefile() {
        // Legacy path (phys_guard=false): 30 GiB commit headroom stays green even at 500 MiB phys.
        assert!(!drawn_headroom_low(Some(30 << 30), Some(500 << 20), false));
        // Physical guard ON (LRU mode): <2 GiB available physical RAM trips even with 30 GiB pagefile commit.
        assert!(drawn_headroom_low(Some(30 << 30), Some(1500 << 20), true));
        assert!(!drawn_headroom_low(Some(30 << 30), Some(3 << 30), true));
        // Commit floor (<4 GiB) still trips regardless.
        assert!(drawn_headroom_low(Some(3 << 30), Some(8 << 30), true));
    }

    #[test]
    fn lru_eviction_protects_cooldown_and_diskless_and_prioritizes_cost_efficiency() {
        let cands = vec![
            // idx 0: recently drawn compute (within 180-frame cooldown) -> MUST NOT evict
            LruCandidate { idx: 0, last_used: 950, kind: KIND_COMPUTE, has_disk_blob: true, protected: false },
            // idx 1: idle compute without disk blob -> MUST NOT evict (avoid cold compile)
            LruCandidate { idx: 1, last_used: 100, kind: KIND_COMPUTE, has_disk_blob: false, protected: false },
            // idx 2: idle mesh (idle=500, weight=1 -> score=500)
            LruCandidate { idx: 2, last_used: 500, kind: KIND_MESH, has_disk_blob: true, protected: false },
            // idx 3: idle graphics (idle=300, weight=3 -> score=900)
            LruCandidate { idx: 3, last_used: 700, kind: KIND_GRAPHICS, has_disk_blob: true, protected: false },
            // idx 4: idle compute (idle=300, weight=4 -> score=1200)
            LruCandidate { idx: 4, last_used: 700, kind: KIND_COMPUTE, has_disk_blob: true, protected: false },
            // idx 5: unasked startup-warmed graphics -> evicted FIRST (tier 0)
            LruCandidate { idx: 5, last_used: 0, kind: KIND_GRAPHICS, has_disk_blob: true, protected: false },
            // idx 6: unasked startup-warmed compute -> evicted VERY FIRST (tier 0, higher weight)
            LruCandidate { idx: 6, last_used: 0, kind: KIND_COMPUTE, has_disk_blob: true, protected: false },
        ];
        // At or below cap -> evict nothing.
        assert!(select_lru_evictions(&cands, 1000, 1000, 1000, 180, 256).is_empty());

        // One just made for a thread that waits is no victim; one nobody asked for is.
        for (asked, evicted) in [(u64::MAX, vec![0]), (99_990, vec![])] {
            let p = Pending::new_with_key(Vec::new(), None, "compute:just-made".to_owned());
            p.asked.store(asked, Ordering::Relaxed);
            p.use_if_asked(100_000);
            let made = LruCandidate {
                idx: 0,
                last_used: p.last_used_frame.load(Ordering::Relaxed),
                kind: KIND_COMPUTE,
                has_disk_blob: true,
                protected: false,
            };
            assert_eq!(select_lru_evictions(&[made], 1001, 1000, 100_001, LRU_COOLDOWN_FRAMES, 256), evicted);
        }
        // Resident=1004, cap=1000 -> target=900 -> wants 104, only 5 eligible:
        // expected order: unasked compute (6), unasked graphics (5), idle compute (4), idle graphics (3), idle mesh (2).
        let victims = select_lru_evictions(&cands, 1004, 1000, 1000, 180, 256);
        assert_eq!(victims, vec![6, 5, 4, 3, 2]);
        // Batch cap limits single sweep.
        assert_eq!(select_lru_evictions(&cands, 1004, 1000, 1000, 180, 2), vec![6, 5]);
    }

    #[test]
    fn lru_eviction_never_takes_protected_common_pipelines() {
        let cands = vec![
            // Common (protected) pipelines: never evicted, however idle or unasked.
            LruCandidate { idx: 0, last_used: 0, kind: KIND_COMPUTE, has_disk_blob: true, protected: true },
            LruCandidate { idx: 1, last_used: 10, kind: KIND_GRAPHICS, has_disk_blob: true, protected: true },
            // Rare pipelines: the only ones swapped.
            LruCandidate { idx: 2, last_used: 10, kind: KIND_MESH, has_disk_blob: true, protected: false },
            LruCandidate { idx: 3, last_used: 0, kind: KIND_GRAPHICS, has_disk_blob: true, protected: false },
        ];
        assert_eq!(select_lru_evictions(&cands, 5000, 1000, 100_000, 1800, 256), vec![3, 2]);
    }

    #[test]
    fn lru_policy_requires_ssd_unless_any_drive_override_is_set() {
        use super::super::drive::CacheDriveKind;

        // Default off: never active even on SSD.
        let off = resolve_lru_policy(None, "default", CacheDriveKind::Ssd, false);
        assert_eq!(off.effective_cap, 0);
        assert!(!off.gated_off_by_drive);
        assert!(off.summary.starts_with("off"));

        // Requested on SSD: active.
        let ssd = resolve_lru_policy(Some("2000"), "XIAOHU_PIPELINE_LRU_CAP", CacheDriveKind::Ssd, false);
        assert_eq!(ssd.effective_cap, 2000);
        assert!(!ssd.gated_off_by_drive);
        assert!(ssd.summary.contains("on (2000, SSD"));

        // Requested on HDD, unknown, network, removable USB, spanned: gated OFF.
        for why in ["hard disk", "unknown", "network", "removable USB", "spanned volume"] {
            let blocked = resolve_lru_policy(
                Some("2000"),
                "XIAOHU_PIPELINE_LRU_CAP",
                CacheDriveKind::NotSsd(why),
                false,
            );
            assert_eq!(blocked.effective_cap, 0, "must stay off on {why}");
            assert!(blocked.gated_off_by_drive, "must log gate on {why}");
            assert!(blocked.summary.contains("off") && blocked.summary.contains(why));
        }

        // Forced with XIAOHU_PIPELINE_LRU_CAP_ANY_DRIVE=1 on HDD: active.
        let forced = resolve_lru_policy(
            Some("2000"),
            "XIAOHU_PIPELINE_LRU_CAP",
            CacheDriveKind::NotSsd("hard disk"),
            true,
        );
        assert_eq!(forced.effective_cap, 2000);
        assert!(!forced.gated_off_by_drive);
        assert!(forced.summary.contains("XIAOHU_PIPELINE_LRU_CAP_ANY_DRIVE=1"));
    }

    #[test]
    fn cpuf_pending_cache_line_layout_and_ready_bench() {
        // Hot fields checked on every `ready()` call must share cache line 0.
        assert!(std::mem::offset_of!(Pending, asked) < 64);
        assert!(std::mem::offset_of!(Pending, made_ptr) < 64);
        assert!(std::mem::offset_of!(Pending, last_used_frame) < 64);

        // Microbenchmark: legacy two-cache-line `asked` + `made.get()` + double `lru_enabled()`
        // vs cache-line-0 `asked` + `made_ptr` + single `lru_enabled()` across 256 cold Pending entries.
        let pendings: Vec<Arc<Pending>> = (0..256)
            .map(|i| {
                let p = Pending::new_described(Vec::new(), None, &format!("cpuf-bench-{i}"));
                p.asked.store(1, Ordering::Relaxed);
                Arc::new(p)
            })
            .collect();
        let iters = 400_000usize;
        let t0 = std::time::Instant::now();
        let mut old_hits = 0usize;
        for i in 0..iters {
            let p = std::hint::black_box(&pendings[i & 255]);
            if p.asked.load(Ordering::Relaxed) != u64::MAX {
                if p.get_live().is_some() {
                    if lru_enabled() {
                        old_hits += 1;
                    }
                    old_hits += 1;
                }
            }
        }
        let dt_old = t0.elapsed();

        let t1 = std::time::Instant::now();
        let mut new_hits = 0usize;
        for i in 0..iters {
            let p = std::hint::black_box(&pendings[i & 255]);
            let lru = lru_enabled();
            if p.asked.load(Ordering::Relaxed) != u64::MAX && !lru {
                let ptr = p.made_ptr.load(Ordering::Acquire);
                if !ptr.is_null() {
                    new_hits += 1;
                }
            }
        }
        let dt_new = t1.elapsed();
        assert_eq!(old_hits, new_hits);
        eprintln!(
            "BENCH_CPUF pipeline::make::ready fast check (256 Pending, {iters} calls): old={:.2} ns/call new={:.2} ns/call speedup={:.2}x (asked_off={}, made_ptr_off={}, size={})",
            dt_old.as_nanos() as f64 / iters as f64,
            dt_new.as_nanos() as f64 / iters as f64,
            dt_old.as_secs_f64() / dt_new.as_secs_f64().max(1e-9),
            std::mem::offset_of!(Pending, asked),
            std::mem::offset_of!(Pending, made_ptr),
            std::mem::size_of::<Pending>(),
        );
    }

    #[test]
    fn pipeline_ahead_hold_release_waits_for_title_first_create_only_when_early() {
        let need = Duration::from_millis(500);
        // Default (not early): releases as soon as listed and empty for `need`.
        assert!(can_end_hold(true, true, false, false, need, need));
        assert!(!can_end_hold(true, true, false, false, Duration::from_millis(499), need));
        assert!(!can_end_hold(true, false, false, true, need, need));
        assert!(!can_end_hold(false, true, false, true, need, need));

        // Early manifest warmup: waits for the title's first pipeline creation
        // so `input_given_at()` stays aligned with menu boot.
        assert!(!can_end_hold(true, true, true, false, Duration::from_secs(5), need));
        assert!(can_end_hold(true, true, true, true, need, need));
        assert!(!can_end_hold(true, true, true, true, Duration::from_millis(100), need));
    }

    #[test]
    fn pipeline_ahead_manifest_priority_orders_compute_then_drawn_then_common_then_quad() {
        assert_eq!(manifest_warm_priority(true, false, false), 3);
        assert_eq!(manifest_warm_priority(true, true, false), 3);
        assert_eq!(manifest_warm_priority(false, true, false), 2);
        assert_eq!(manifest_warm_priority(false, false, false), 1);
        assert_eq!(manifest_warm_priority(false, false, true), 0);
        assert_eq!(manifest_warm_priority(false, true, true), 0);

        let cs = super::super::shader("compute", &vec![0x11u8; 64]);
        let vs = super::super::shader("vertex", &vec![0x22u8; 128]);
        let ps = super::super::shader("pixel", &vec![0x33u8; 256]);
        let p_compute = Arc::new(Pending::new_described(vec![cs], None, ""));
        let p_gfx = Arc::new(Pending::new_described(vec![vs, ps], None, "gfx"));
        let p_quad = Arc::new(Pending::quad_of(&p_gfx));

        let chunks = build_grouped_lpt_chunks_prioritized(
            vec![p_quad.clone(), p_gfx.clone(), p_compute.clone()],
            4,
            true,
        );
        let keys: Vec<&str> = chunks.iter().flatten().map(|p| p.key()).collect();
        assert_eq!(keys, vec![p_compute.key(), p_gfx.key(), p_quad.key()]);
    }

    #[test]
    fn a_mesh_pipeline_is_known_as_one_before_it_is_made() {
        // (A program is kept by its bytes, and a real one's say its stage.)
        let of = |stage: &'static str| {
            let first = format!("a first stage of a pipeline: {stage}");
            let shaders = vec![super::super::shader(stage, first.as_bytes()), super::super::shader("pixel", b"ps")];
            Arc::new(Pending::new_described(shaders, None, "gfx"))
        };
        let mesh = of("mesh");
        assert_eq!(mesh.evict_kind.load(Ordering::Relaxed), KIND_UNKNOWN);
        assert!(mesh.is_base_mesh());
        assert!(!of("vertex").is_base_mesh());
        assert!(!Pending::quad_of(&mesh).is_base_mesh());
    }

    #[test]
    fn a_title_thread_never_asks_windows_for_the_commit_guard() {
        let p = Arc::new(Pending::new(
            vec![super::super::shader("pixel", b"asked on a title thread")],
            Some(Arc::new(GraphicsState::default())),
        ));
        let refreshes = || GUARD_REFRESHES.with(std::cell::Cell::get);
        let before = refreshes();
        in_play_ahead_admits(&p);
        warm_siblings_for(&p);
        assert_eq!(refreshes(), before);
    }

    #[test]
    fn pipeline_ahead_in_play_budget_respects_cap_and_commit_guard() {
        assert!(in_play_ahead_may_mark(0, false));
        assert!(in_play_ahead_may_mark(IN_PLAY_AHEAD_MAX - 1, false));
        assert!(!in_play_ahead_may_mark(IN_PLAY_AHEAD_MAX, false));
        assert!(!in_play_ahead_may_mark(0, true));
        // Ahead-marked pipelines re-enter the worker queue even if previously disk-warmed.
        assert!(queue_skips_warmed(true, false));
        assert!(!queue_skips_warmed(true, true));
    }

    #[test]
    fn pipeline_ahead_pending_keeps_hot_cache_line_layout() {
        assert!(std::mem::offset_of!(Pending, asked) < 64);
        assert!(std::mem::offset_of!(Pending, made_ptr) < 64);
        assert!(std::mem::offset_of!(Pending, last_used_frame) < 64);
        let base = Arc::new(Pending::new_described(Vec::new(), None, "ahead-layout"));
        assert!(!base.ahead.load(Ordering::Relaxed));
        let quad = Pending::quad_of(&base);
        assert!(!quad.ahead.load(Ordering::Relaxed));
    }

    /// The first start after the update on a card that makes 16-bit depth 32 bits wide: its own
    /// files name such a pipeline by the key of before. Each reader of those files must find it.
    #[test]
    fn what_was_drawn_under_the_earlier_key_is_not_forgotten() {
        const CHILD: &str = "XIAOHU_TEST_EARLIER_KEYS";
        let state = |samples: u32| {
            let mut g = GraphicsState::default();
            // SAFETY: subobjects 9 (the sample mask) and 16 (the depth format, D16_UNORM).
            unsafe {
                assert!(g.read(9, [9u32, samples].as_ptr().cast()));
                assert!(g.read(16, [16u32, 55].as_ptr().cast()));
            }
            g.make_depth16(true);
            Arc::new(g)
        };
        let [drawn, early, never] = [1, 2, 3].map(state);
        let earlier = |g: &GraphicsState| {
            key_of_described(std::iter::empty(), g.earlier_key_str().expect("16-bit depth made 32 bits wide"))
        };
        let Some(dir) = std::env::var_os(CHILD) else {
            // The lists are read once a process: the check runs in one of its own.
            let dir = std::env::temp_dir().join(format!("xiaohu-earlier-keys-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let other = "0123456789abcdef0123456789abcdef";
            std::fs::write(dir.join("drawn-pipelines.txt"), format!("{other}\n{}\n", earlier(&drawn))).unwrap();
            std::fs::write(dir.join(EARLY_FILE), format!("{}\n", earlier(&early))).unwrap();
            let thread = std::thread::current();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", thread.name().expect("named libtest thread")])
                .env(CHILD, &dir)
                .env("XIAOHU_KEEP_DRAWN_PIPELINES", "1")
                .output()
                .unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains("test result: ok. 1 passed;"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        };
        crate::pipeline::blobs::use_pipeline_cache(dir.into());
        let before = [earlier(&drawn), earlier(&early)];
        let [drawn, early, never] =
            [drawn, early, never].map(|g| Arc::new(Pending::new(Vec::new(), Some(g))));
        assert!(!before.contains(&drawn.key) && !before.contains(&early.key));

        assert!(early.early && !drawn.early && !never.early);
        assert_eq!([&drawn, &early, &never].map(|p| drawn_before(p.names())), [true, false, false]);
        assert_eq!(drawn_order_ranks().get(drawn.names().placed_in(drawn_order_ranks())), Some(&1));
        assert_eq!(never.names().placed_in(drawn_order_ranks()), never.key);
        // The commit guard may pause the keeping on a full PC, for drawn ones under either key.
        DRAWN_COMMIT_LOW.store(false, Ordering::Relaxed);
        assert!(keep_drawn_pipeline(drawn.names()) && drawn.is_tier1());
        assert!(!keep_drawn_pipeline(never.names()) && !never.is_tier1());
        // The hints of a warm map from before the update.
        let hints = before.iter().filter_map(|k| crate::pipeline::created::parse_hex16(k)).collect();
        assert!(carried_in(drawn.names(), &hints) && !carried_in(never.names(), &hints));
    }

    /// Drawn before under the old key, a pipeline keeps its place among the first; the better place
    /// counts where both keys have one.
    #[test]
    fn a_pipelines_place_is_the_better_one_of_its_two_names() {
        let ranks: HashMap<String, usize> = [("old", 3), ("new", 9), ("late", 12)]
            .map(|(name, place)| (name.to_owned(), place))
            .into();
        let placed = |key, earlier| Names { key, earlier }.placed_in(&ranks);
        assert_eq!(placed("new", Some("old")), "old");
        assert_eq!(placed("unknown", Some("old")), "old");
        assert_eq!(placed("new", Some("late")), "new");
        assert_eq!(placed("new", Some("unknown")), "new");
        assert_eq!(placed("unknown", Some("no list")), "unknown");
        assert_eq!(placed("new", None), "new");
    }

    /// A pipeline the title makes has one key on every card, also where the card makes its 16-bit
    /// depth 32 bits wide.
    #[test]
    fn a_pending_pipelines_key_does_not_say_what_the_card_makes_of_16_bit_depth() {
        let pending = |as_32: bool| {
            let mut g = GraphicsState::default();
            // SAFETY: subobject 16 is its type and the depth format, D16_UNORM.
            assert!(unsafe { g.read(16, [16u32, 55].as_ptr().cast()) });
            g.make_depth16(as_32);
            Pending::new(Vec::new(), Some(Arc::new(g)))
        };
        let (kept, wide) = (pending(false), pending(true));
        assert_eq!(kept.key, wide.key);
        assert_eq!(key_of(std::iter::empty(), wide.graphics.as_deref()), kept.key);
        // The text a blob is named by stays the card's own.
        let text = |p: &Pending| p.graphics.as_deref().unwrap().describe_str().to_owned();
        assert_ne!(text(&kept), text(&wide));
        assert_eq!(key_of_described(std::iter::empty(), &text(&kept)), kept.key);
    }

    /// A cached description gives `key_of_described`'s key at every length
    /// of names and text around the chunk and subtree boundaries, and again
    /// when its kept subtree values are reused.
    #[test]
    fn a_cached_description_keys_as_the_plain_hash_does() {
        let hash = "0123456789abcdef";
        let long = "s".repeat(1100);
        let name_sets: [&[(&str, &str)]; 6] = [
            &[],
            &[("compute", hash)],
            &[("vertex", hash), ("pixel", hash)],
            &[("mesh", hash), ("amplification", hash), ("pixel", hash)],
            // Names that end exactly at, and past, the first chunk.
            &[(&long[..1008], hash)],
            &[(&long, hash)],
        ];
        let lengths = [
            0, 1, 950, 981, 982, 1001, 1023, 1024, 1025, 2000, 2047, 2048, 2049, 3071, 3072,
            4095, 4096, 4097, 5000, 8192, 9001,
        ];
        for len in lengths {
            let text: String = (0..len).map(|i| char::from(b'!' + (i * 7 % 90) as u8)).collect();
            let described = Described::new(text.clone());
            // Twice over the sets: the second pass reads the kept values.
            for names in name_sets.iter().chain(&name_sets) {
                let plain = key_of_described(names.iter().copied(), &text);
                assert_eq!(
                    described.key(names.iter().copied()),
                    plain,
                    "text of {len} bytes after {names:?}"
                );
            }
        }
    }

    #[test]
    fn different_hashes_of_the_same_length_share_only_the_right_subtrees() {
        let text = "s".repeat(4097);
        let described = Described::new(text.clone());
        let first = [("compute", "0123456789abcdef")];
        let second = [("compute", "fedcba9876543210")];

        let first_plain = key_of_described(first.iter().copied(), &text);
        let second_plain = key_of_described(second.iter().copied(), &text);
        assert_ne!(first_plain, second_plain);

        assert_eq!(described.key(first.iter().copied()), first_plain);
        assert_eq!(described.key(second.iter().copied()), second_plain);
        assert_eq!(described.key(first.iter().copied()), first_plain);
    }

    #[test]
    fn warm_siblings_caps_and_commit_guard_scale_safely() {
        let normal = resolve_sibling_caps(false, 0);
        assert_eq!(normal.total, SIBLING_TOTAL_MAX);
        assert_eq!(normal.manifest, SIBLING_MANIFEST_MAX);
        assert_eq!(normal.per_family, SIBLING_PER_FAMILY_MAX);
        assert!(normal.manifest < normal.total);

        let low = resolve_sibling_caps(true, 0);
        assert_eq!(low.total, SIBLING_TOTAL_MAX_LOW_RAM);
        assert_eq!(low.manifest, SIBLING_MANIFEST_MAX_LOW_RAM);
        assert_eq!(low.per_family, SIBLING_PER_FAMILY_MAX_LOW_RAM);

        let lru = resolve_sibling_caps(false, 400);
        assert_eq!(lru.total, 100);
        assert_eq!(lru.manifest, 100);

        assert_eq!(sibling_may_mark(0, 10, false), Ok(()));
        assert_eq!(sibling_may_mark(9, 10, false), Ok(()));
        assert_eq!(sibling_may_mark(10, 10, false), Err(false));
        assert_eq!(sibling_may_mark(0, 10, true), Err(true));
    }

    #[test]
    fn warm_siblings_yields_to_draw_waiting_work_in_play() {
        // Startup hold / render-phase barrier allows draining siblings so WAITING reaches 0.
        assert!(may_pop_sibling(true, true, 2, 1));
        // In play: allowed only when nothing is requested, no urgent worker is busy, and no title thread waits.
        assert!(may_pop_sibling(false, false, 0, 0));
        assert!(!may_pop_sibling(false, true, 0, 0));
        assert!(!may_pop_sibling(false, false, 1, 0));
        assert!(!may_pop_sibling(false, false, 0, 1));
    }

    #[test]
    fn queue_orders_sibling_lane_strictly_behind_requested_compute_and_graphics() {
        use super::super::shader;
        let vs = shader("vertex", b"sib-q-vs");
        let ps = shader("pixel", b"sib-q-ps");
        let cs = shader("compute", b"sib-q-cs");

        let sib1 = Arc::new(Pending::new_described(vec![vs.clone(), ps.clone()], None, "sib-1"));
        let sib2 = Arc::new(Pending::new_described(vec![vs.clone(), ps.clone()], None, "sib-2"));
        let gfx = Arc::new(Pending::new_described(vec![vs.clone(), ps.clone()], None, "gfx-1"));
        let comp = Arc::new(Pending::new_described(vec![cs], None, "comp-1"));
        let req = Arc::new(Pending::new_described(vec![vs, ps], None, "req-1"));

        let mut q = Queue::new();
        assert_eq!(q.push(&sib1, SIBLING_QUEUED), Some(true));
        assert_eq!(q.push(&sib2, SIBLING_QUEUED), Some(true));
        assert_eq!(q.push(&gfx, QUEUED), Some(true));
        assert_eq!(q.push(&comp, QUEUED), Some(true));
        assert_eq!(q.push(&req, REQUESTED), Some(true));
        // Promoting a queued sibling to REQUESTED moves it to the urgent lane without double-counting.
        assert_eq!(q.push(&sib2, REQUESTED), Some(false));

        let (p0, r0) = q.pop(0).expect("first requested");
        assert!(r0 && Arc::ptr_eq(&p0, &req));
        let (p1, r1) = q.pop(0).expect("promoted sibling requested");
        assert!(r1 && Arc::ptr_eq(&p1, &sib2));
        let (p2, r2) = q.pop(0).expect("compute ahead of graphics");
        assert!(!r2 && Arc::ptr_eq(&p2, &comp));
        let (p3, r3) = q.pop(0).expect("normal graphics ahead of sibling");
        assert!(!r3 && Arc::ptr_eq(&p3, &gfx));
        let (p4, r4) = q.pop(0).expect("remaining sibling last");
        assert!(!r4 && Arc::ptr_eq(&p4, &sib1));
        assert!(q.pop(0).is_none());
    }

    #[test]
    fn sibling_family_key_matches_render_state_variants_only() {
        use super::super::shader;
        use windows::Win32::Graphics::Direct3D12::D3D12_PRIMITIVE_TOPOLOGY_TYPE_LINE;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;

        let vs = shader("vertex", b"fam-vs");
        let ps = shader("pixel", b"fam-ps");
        let ps_other = shader("pixel", b"fam-ps-other");
        let cs = shader("compute", b"fam-cs");

        let g1 = Arc::new(GraphicsState::default());
        let mut g2_raw = GraphicsState::default();
        g2_raw.targets.NumRenderTargets = 1;
        g2_raw.targets.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
        let g2 = Arc::new(g2_raw);

        let mut g_line_raw = GraphicsState::default();
        g_line_raw.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE_LINE;
        let g_line = Arc::new(g_line_raw);

        let p1 = Arc::new(Pending::new(vec![vs.clone(), ps.clone()], Some(g1.clone())));
        let p2 = Arc::new(Pending::new(vec![ps.clone(), vs.clone()], Some(g2)));
        let p_line = Arc::new(Pending::new(vec![vs.clone(), ps.clone()], Some(g_line)));
        let p_other_ps = Arc::new(Pending::new(vec![vs, ps_other], Some(g1)));
        let p_comp = Arc::new(Pending::new(vec![cs], None));
        let p_quad = Arc::new(Pending::quad_of(&p1));

        let f1 = SiblingFamilyKey::from_pending(&p1).expect("graphics family");
        let f2 = SiblingFamilyKey::from_pending(&p2).expect("sibling RT variant");
        let f_line = SiblingFamilyKey::from_pending(&p_line).expect("line topology");
        let f_other = SiblingFamilyKey::from_pending(&p_other_ps).expect("other ps");

        assert_eq!(f1, f2, "different render-target format shares sibling family");
        assert_ne!(f1, f_line, "different topology does not share sibling family");
        assert_ne!(f1, f_other, "different pixel shader does not share sibling family");
        assert!(SiblingFamilyKey::from_pending(&p_comp).is_none());
        assert!(SiblingFamilyKey::from_pending(&p_quad).is_none());
    }

    #[test]
    fn select_manifest_siblings_enforces_drawn_filter_caps_and_commit_guard() {
        let fam_drawn = SiblingFamilyKey {
            stages: vec![("pixel", 2), ("vertex", 1)],
            invariant: (3, 1, 0, 0),
        };
        let fam_unseen = SiblingFamilyKey {
            stages: vec![("pixel", 99), ("vertex", 1)],
            invariant: (3, 1, 0, 0),
        };
        let drawn_families: HashSet<SiblingFamilyKey> = [fam_drawn.clone()].into_iter().collect();
        let already: HashSet<String> = ["already-tier1".to_string()].into_iter().collect();

        let make_cand = |key: &str, fam: &SiblingFamilyKey| ManifestSiblingCandidate {
            body_start: 0,
            body_end: 1,
            key: key.to_string(),
            family: fam.clone(),
        };
        let cands = vec![
            make_cand("already-tier1", &fam_drawn),
            make_cand("unseen-1", &fam_unseen),
            make_cand("sib-a", &fam_drawn),
            make_cand("sib-a", &fam_drawn), // duplicate key
            make_cand("sib-b", &fam_drawn),
            make_cand("sib-c", &fam_drawn), // over per-family cap of 2
        ];
        let caps = SiblingCaps {
            total: 4,
            manifest: 3,
            per_family: 2,
        };

        let (picked, per_fam, skipped_cap, skipped_mem) =
            select_manifest_siblings(cands, &drawn_families, &already, caps, false);
        assert_eq!(
            picked.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(),
            vec!["sib-a", "sib-b"]
        );
        assert_eq!(per_fam.get(&fam_drawn), Some(&2));
        assert_eq!(skipped_cap, 1);
        assert_eq!(skipped_mem, 0);

        // Commit guard pauses all manifest sibling selection cleanly.
        let cands2 = vec![make_cand("sib-x", &fam_drawn), make_cand("sib-y", &fam_drawn)];
        let (picked2, _, skipped_cap2, skipped_mem2) =
            select_manifest_siblings(cands2, &drawn_families, &already, caps, true);
        assert!(picked2.is_empty());
        assert_eq!(skipped_cap2, 0);
        assert_eq!(skipped_mem2, 2);
    }

    #[test]
    fn sibling_index_collects_bounded_unresolved_in_play_siblings() {
        use super::super::shader;
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM,
        };

        let vs = shader("vertex", b"idx-vs");
        let ps = shader("pixel", b"idx-ps");

        let make_rt = |fmt| {
            let mut g = GraphicsState::default();
            g.targets.NumRenderTargets = 1;
            g.targets.RTFormats[0] = fmt;
            Arc::new(Pending::new(vec![vs.clone(), ps.clone()], Some(Arc::new(g))))
        };
        let p0 = Arc::new(Pending::new(
            vec![vs.clone(), ps.clone()],
            Some(Arc::new(GraphicsState::default())),
        ));
        let p1 = make_rt(DXGI_FORMAT_R8G8B8A8_UNORM);
        let p2 = make_rt(DXGI_FORMAT_R16G16B16A16_FLOAT);
        let p3 = Arc::new(Pending::new_described(
            vec![vs.clone(), ps.clone()],
            Some(Arc::new(GraphicsState::default())),
            "idx-extra-3",
        ));

        let fam = SiblingFamilyKey::from_pending(&p0).expect("family");
        let mut idx = SiblingIndex::default();
        assert!(!idx.register(fam.clone(), &p0));
        assert!(!idx.register(fam.clone(), &p1));
        assert!(!idx.register(fam.clone(), &p2));
        assert!(!idx.register(fam.clone(), &p3));

        // Mark p2 already queued so it is skipped.
        p2.queue_state.store(QUEUED, Ordering::Relaxed);

        // Triggering from p0 with per_family_cap=1 collects p1 and skips p3 by cap.
        let (cands, skipped) = idx.collect_candidates(&fam, &p0, false, 1);
        assert_eq!(cands.len(), 1);
        assert!(Arc::ptr_eq(&cands[0], &p1));
        assert_eq!(skipped, 1);
        idx.note_warmed(&fam, 1);

        // Once per_family_cap is reached, another trigger collects nothing.
        let (cands2, skipped2) = idx.collect_candidates(&fam, &p0, false, 1);
        assert!(cands2.is_empty());
        assert_eq!(skipped2, 2); // p1 (still unqueued in unit test) + p3
    }

    fn shader_with_cull(stage: &'static str, name: &str, cull: bool) -> Arc<Shader> {
        Arc::new(Shader {
            stage,
            hash: name.to_owned(),
            hash_u64: u64::from_str_radix(name, 16).unwrap_or(0),
            cull,
            hit_shading: false,
            index_user: OnceLock::new(),
            container: super::super::catalog::ContainerBytes::Own(Vec::new()),
            builder: OnceLock::new(),
            translated: OnceLock::new(),
            quad: OnceLock::new(),
            native_meta: OnceLock::new(),
            quad_mask_ps: OnceLock::new(),
            tess_domain_mesh: OnceLock::new(),
            unreplaced: OnceLock::new(),
            unreplaced_quad: OnceLock::new(),
            lean: [OnceLock::new(), OnceLock::new()],
            quad_mask_ps_fallback: OnceLock::new(),
        })
    }

    #[test]
    fn culling_chain_bypasses_first_use_wait_budget_only_for_base_pipeline() {
        let base = Arc::new(Pending::new(
            vec![shader_with_cull("compute", "cull", true)],
            None,
        ));
        let mut waited = false;
        let mut budgeted = false;
        run_first_use_wait(&base, || waited = true, || budgeted = true);
        assert!(waited);
        assert!(!budgeted);

        // Exercise the real `Pending::quad_of` relationship: quad-mask variants
        // inherit culling shaders but must keep the normal frame wait budget.
        let quad = Pending::quad_of(&base);
        waited = false;
        budgeted = false;
        run_first_use_wait(&quad, || waited = true, || budgeted = true);
        assert!(!waited);
        assert!(budgeted);

        let ordinary = Pending::new(
            vec![shader_with_cull("compute", "ordinary", false)],
            None,
        );
        waited = false;
        budgeted = false;
        run_first_use_wait(&ordinary, || waited = true, || budgeted = true);
        assert!(!waited);
        assert!(budgeted);

        // Base culling-chain pixel pipelines (e.g. PS_DownsampleMinDepth) must
        // never be compile-dropped either, while their quad variants stay unaffected.
        let cull_ps = Arc::new(Pending::new(
            vec![
                shader_with_cull("vertex", "vs", false),
                shader_with_cull("pixel", "ps_cull", true),
            ],
            Some(Arc::new(GraphicsState::default())),
        ));
        assert!(!can_compile_drop_with_safe(&cull_ps, true, false));
        assert!(!can_compile_drop_with_safe(&cull_ps, true, true));
        let cull_ps_quad = Pending::quad_of(&cull_ps);
        assert!(can_compile_drop_with_safe(&cull_ps_quad, true, false));
    }

    #[test]
    fn culling_guard_identifies_only_leave_out_hashes_it_ignores() {
        let culling = [shader_with_cull("compute", "0123456789abcdef", true)];
        let matching = vec!["0123456789abcdef".to_owned()];
        assert_eq!(
            ignored_culling_leave_out_hash(&culling, &matching),
            Some("0123456789abcdef")
        );

        let unrelated = [shader_with_cull("compute", "0123456789abcdef", false)];
        assert_eq!(ignored_culling_leave_out_hash(&unrelated, &matching), None);

        let other_hash = vec!["fedcba9876543210".to_owned()];
        assert_eq!(ignored_culling_leave_out_hash(&culling, &other_hash), None);
    }

    #[test]
    fn culling_chain_overrides_leave_out_but_not_amd_crash_workaround() {
        let cull = [shader_with_cull("compute", "0123456789abcdef", true)];
        let hashes = vec!["0123456789abcdef".to_owned()];
        assert_eq!(left_out_from(&cull, &hashes, false, false, false), None);
        assert_eq!(left_out_from(&cull, &[], false, false, true), None);
        assert_eq!(
            left_out_from(&cull, &[], true, false, false),
            Some(
                "AMD amdxc64 breakable-glass prepass crash workaround (XIAOHU_AMD_GLASS_PREPASS=1 keeps it)",
            )
        );
        assert_eq!(
            left_out_from(&cull, &[], false, true, false),
            Some("AMD leave-out workaround (XIAOHU_AMD_LEAVE_OUT=0 keeps it)")
        );

        let ordinary = [shader_with_cull("compute", "0123456789abcdef", false)];
        assert_eq!(
            left_out_from(&ordinary, &hashes, false, false, false),
            Some("named in XIAOHU_LEAVE_OUT")
        );
        assert_eq!(
            left_out_from(&ordinary, &[], true, false, false),
            Some(
                "AMD amdxc64 breakable-glass prepass crash workaround (XIAOHU_AMD_GLASS_PREPASS=1 keeps it)",
            )
        );
        assert_eq!(
            left_out_from(&ordinary, &[], false, true, false),
            Some("AMD leave-out workaround (XIAOHU_AMD_LEAVE_OUT=0 keeps it)")
        );
    }

    #[test]
    fn amd_glass_prepass_is_kept_under_wine_and_skipped_only_on_native_windows_amd() {
        assert!(amd_glass_left_out_for(false, true, false, true));
        assert!(!amd_glass_left_out_for(false, true, true, true));
        assert!(!amd_glass_left_out_for(true, true, false, true));
        assert!(!amd_glass_left_out_for(false, false, false, true));
        assert!(!amd_glass_left_out_for(false, true, false, false));
    }

    #[test]
    fn intel_ram_worker_cap_bounds_uma_and_system_memory_tiers() {
        assert_eq!(intel_ram_worker_cap(Some(16), true), 2);
        assert_eq!(intel_ram_worker_cap(Some(32), true), 2);
        assert_eq!(intel_ram_worker_cap(None, true), 2);
        assert_eq!(intel_ram_worker_cap(Some(16), false), 3);
        assert_eq!(intel_ram_worker_cap(Some(24), false), 4);
        assert_eq!(intel_ram_worker_cap(Some(32), false), 6);
        assert_eq!(intel_ram_worker_cap(None, false), 6);

        // Live pool bounding keeps bg + urgent <= cap across all tiers.
        assert_eq!(bound_intel_parallel_pool(2, 4, 2), (1, 1));
        assert_eq!(bound_intel_parallel_pool(3, 2, 3), (2, 1));
        // The launcher asks for 4 by name on a PC with 16 GB: three in all, not six.
        assert_eq!(bound_intel_parallel_pool(4, 2, intel_ram_worker_cap(Some(15), false)), (2, 1));
        assert_eq!(bound_intel_parallel_pool(4, 4, 4), (2, 2));
        assert_eq!(bound_intel_parallel_pool(6, 4, 6), (4, 2));
        assert_eq!(bound_intel_parallel_pool(1, 0, 1), (1, 0));
        assert_eq!(bound_intel_parallel_pool(2, 0, 6), (2, 0));
    }

    #[test]
    fn glass_resolve_skip_defaults_off_and_stays_off_with_hw_rt() {
        assert_eq!(GLASS_RESOLVE_HASH.len(), 16);
        assert!(
            GLASS_RESOLVE_HASH
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );

        // Default off in both RT modes.
        assert_eq!(glass_resolve_skip_active(false, None, None), (false, false, None));
        assert_eq!(glass_resolve_skip_active(true, None, None), (false, false, None));

        // Opt-in turns on only when RT is off.
        for on in ["1", " on ", "TRUE", "yes"] {
            assert_eq!(
                glass_resolve_skip_active(false, Some(on), None),
                (true, true, None),
                "primary={on:?}"
            );
            assert_eq!(
                glass_resolve_skip_active(true, Some(on), None),
                (false, true, None),
                "hw_rt=true primary={on:?}"
            );
        }

        // XIAOHU_ wins over VICTORY_; blank primary falls back to VICTORY_.
        assert_eq!(
            glass_resolve_skip_active(false, Some("0"), Some("1")),
            (false, false, None)
        );
        assert_eq!(
            glass_resolve_skip_active(false, Some("1"), Some("0")),
            (true, true, None)
        );
        assert_eq!(
            glass_resolve_skip_active(false, Some("   "), Some("1")),
            (true, true, None)
        );

        // Unrecognized value keeps default off and surfaces the invalid token.
        assert_eq!(
            glass_resolve_skip_active(false, Some("maybe"), None),
            (false, false, Some("maybe".to_owned()))
        );
    }

    #[test]
    fn glass_resolve_skip_leaves_out_ordinary_pipeline_beside_user_list() {
        let glass = [shader_with_cull("compute", GLASS_RESOLVE_HASH, false)];
        assert_eq!(left_out_from(&glass, &[], false, false, false), None);
        assert_eq!(
            left_out_from(&glass, &[], false, false, true),
            Some(
                "see-through layer temporal resolve skipped while ray tracing is off (XIAOHU_GLASS_RESOLVE_SKIP=1)",
            )
        );
    }

    #[test]
    fn keep_compute_switch_parsing_defaults_to_all_and_accepts_dispatched() {
        use std::ffi::OsStr;
        let parse = |v: Option<&str>| parse_keep_compute(v.map(OsStr::new));

        for all in [None, Some(""), Some("  "), Some("all"), Some(" ALL "), Some("0"), Some("1"), Some("bogus")] {
            assert_eq!(parse(all), KeepCompute::All, "{all:?} must keep all compute pipelines");
        }
        for dispatched in ["dispatched", "DISPATCHED", " dispatched ", "Dispatched\r"] {
            assert_eq!(
                parse(Some(dispatched)),
                KeepCompute::Dispatched,
                "{dispatched:?} must enable selective compute retention"
            );
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            let non_utf16 = std::ffi::OsString::from_wide(&[0x64, 0xD800]);
            assert_eq!(parse_keep_compute(Some(&non_utf16)), KeepCompute::All);
        }
    }

    #[test]
    fn keep_compute_falls_back_to_all_when_history_empty_or_full_wait_disabled() {
        let empty = HashSet::new();
        let populated = HashSet::from(["aa11".to_owned()]);

        assert!(keep_compute_for(KeepCompute::All, true, &populated, "aa11"));
        assert!(keep_compute_for(KeepCompute::All, true, &populated, "unseen"));
        assert!(keep_compute_for(KeepCompute::All, false, &populated, "unseen"));

        assert!(keep_compute_for(KeepCompute::Dispatched, true, &empty, "unseen"));

        assert!(keep_compute_for(KeepCompute::Dispatched, false, &populated, "aa11"));
        assert!(keep_compute_for(KeepCompute::Dispatched, false, &populated, "unseen"));

        assert!(keep_compute_for(KeepCompute::Dispatched, true, &populated, "aa11"));
        assert!(!keep_compute_for(KeepCompute::Dispatched, true, &populated, "unseen"));

        let kept = |lazy, key: &str| {
            compute_is_kept(true, lazy, || keep_compute_for(KeepCompute::Dispatched, true, &populated, key))
        };
        assert!(kept(false, "aa11") && !kept(false, "unseen") && !kept(true, "aa11"));
        assert!(!compute_is_kept(false, false, || panic!("a graphics pipeline looked up")));
    }

    #[test]
    fn keep_compute_dispatched_warms_drops_unseen_and_reloads_on_demand() {
        let dispatched_pso = Arc::new(Pending::new(vec![super::super::shader("compute", b"compute-dispatched")], None));
        let unseen_cold = Arc::new(Pending::new(vec![super::super::shader("compute", b"compute-unseen-cold")], None));
        let unseen_warm = Arc::new(Pending::new(vec![super::super::shader("compute", b"compute-unseen-warm")], None));
        let history = HashSet::from([dispatched_pso.key().to_owned()]);

        // 1. Previously dispatched compute PSO stays resident.
        let keep_dispatched = keep_compute_for(KeepCompute::Dispatched, true, &history, dispatched_pso.key());
        assert!(keep_dispatched);
        assert!(!dispatched_pso.needs_blob_only(keep_dispatched));
        dispatched_pso.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(!dispatched_pso.release_if_unasked(keep_dispatched));

        // 2. Unseen compute PSO without ask warms for its blob and is released.
        let keep_cold = keep_compute_for(KeepCompute::Dispatched, true, &history, unseen_cold.key());
        assert!(!keep_cold);
        assert!(unseen_cold.needs_blob_only(keep_cold));
        unseen_cold.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(unseen_cold.release_if_unasked(keep_cold), "unseen compute PSO must drop after blob warmup");
        assert!(unseen_cold.warmed.load(Ordering::Relaxed));
        assert_eq!(unseen_cold.queue_state.load(Ordering::Relaxed), NOT_QUEUED);

        // 3. Runtime dispatch of a released unseen compute PSO re-queues, never drops on budget,
        //    and stays resident on reload.
        let keep_warm = keep_compute_for(KeepCompute::Dispatched, true, &history, unseen_warm.key());
        assert!(!keep_warm);
        unseen_warm.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(unseen_warm.release_if_unasked(keep_warm));
        unseen_warm.asked.store(42, Ordering::Relaxed);
        assert!(unseen_warm.lasting(), "compute dispatches are lasting and never dropped on budget");
        assert_eq!(
            budgeted_wait(unseen_warm.lasting(), false, NO_DROPPED_FRAME, 42, Some(Duration::from_millis(8)), false),
            BudgetedWait::DefaultPath
        );
        let mut queue = Queue::new();
        assert_eq!(queue.push(&unseen_warm, REQUESTED), Some(true));
        let (popped, _) = queue.pop(0).expect("requested compute PSO must pop");
        assert!(Arc::ptr_eq(&popped, &unseen_warm));
        assert!(!unseen_warm.needs_blob_only(keep_warm), "asked compute PSO is no longer blob-only");
        assert!(!unseen_warm.release_if_unasked(keep_warm), "asked compute PSO must stay resident after reload");
    }

    #[test]
    fn cold_smooth_cold_session_and_probe_skip_predicates() {
        assert!(is_cold_session_counts(0, 0, 0), "empty cache is cold");
        assert!(is_cold_session_counts(100, 10, 50), "mostly-rebuilt session is cold");
        assert!(!is_cold_session_counts(5000, 4000, 20), "warm session is not cold");
        assert!(!is_cold_session_counts(5000, 0, 5), "tiny warm startup before threshold is not cold");

        // Switch off never skips the 16 ms probe.
        assert!(!should_skip_compile_drop_probe(false, false, true));
        assert!(!should_skip_compile_drop_probe(false, true, true));
        // Switch on skips when untranslated OR in a cold session.
        assert!(should_skip_compile_drop_probe(true, false, false));
        assert!(should_skip_compile_drop_probe(true, true, true));
        assert!(should_skip_compile_drop_probe(true, false, true));
        assert!(!should_skip_compile_drop_probe(true, true, false));

        // Urgent worker reservation: only active during live play with >=2 workers and switch on.
        assert!(urgent_may_pop_droppable(false, 4, 3, false));
        assert!(urgent_may_pop_droppable(true, 4, 3, true), "during hold/phases all workers help");
        assert!(urgent_may_pop_droppable(true, 1, 0, false), "single urgent worker cannot reserve");
        assert!(urgent_may_pop_droppable(true, 4, 2, false));
        assert!(
            !urgent_may_pop_droppable(true, 4, 3, false),
            "4th urgent worker must remain reserved for blocking waits"
        );
        assert!(!urgent_may_pop_droppable(true, 2, 1, false));
    }

    #[test]
    fn cold_smooth_boot_priority_uses_drawn_head_or_fresh_install_non_mesh_early() {
        let mut ranks = HashMap::new();
        ranks.insert("boot0".to_owned(), 0);
        ranks.insert("boot63".to_owned(), BOOT_DRAWN_HEAD - 1);
        ranks.insert("later64".to_owned(), BOOT_DRAWN_HEAD);

        assert!(is_boot_priority_key("boot0", false, false, false, &ranks, false));
        assert!(is_boot_priority_key("boot63", false, false, true, &ranks, false));
        assert!(!is_boot_priority_key("later64", false, false, false, &ranks, true));
        assert!(!is_boot_priority_key("boot0", true, false, false, &ranks, true));
        assert!(!is_boot_priority_key("boot0", false, true, false, &ranks, true));

        let empty = HashMap::new();
        assert!(is_boot_priority_key("early_vs", false, false, false, &empty, true));
        assert!(!is_boot_priority_key("early_mesh", false, false, true, &empty, true));
        assert!(!is_boot_priority_key("non_early", false, false, false, &empty, false));
    }

    #[test]
    fn cold_smooth_queue_lanes_prioritize_blocking_and_boot_ahead_of_bulk() {
        let gfx_bulk = Arc::new(Pending::new(vec![super::super::shader("pixel", b"cs-gfx-bulk")], None));
        let compute_bulk = Arc::new(Pending::new(vec![super::super::shader("compute", b"cs-cmp-bulk")], None));
        let gfx_boot = Arc::new(Pending::new(vec![super::super::shader("pixel", b"cs-gfx-boot")], None));
        let req_drop = Arc::new(Pending::new(vec![super::super::shader("pixel", b"cs-req-drop")], None));
        let req_block = Arc::new(Pending::new(vec![super::super::shader("pixel", b"cs-req-block")], None));

        let mut queue = Queue::new();
        assert_eq!(queue.push(&gfx_bulk, QUEUED), Some(true));
        assert_eq!(queue.push(&compute_bulk, QUEUED), Some(true));
        assert_eq!(queue.push_with_lane(&gfx_boot, QUEUED, false, true), Some(true));
        assert_eq!(queue.push_with_lane(&req_drop, REQUESTED, false, false), Some(true));
        assert_eq!(queue.push_with_lane(&req_block, REQUESTED, true, false), Some(true));

        let (p1, r1) = queue.pop(0).expect("blocking requested pops first");
        assert!(r1 && Arc::ptr_eq(&p1, &req_block));
        let (p2, r2) = queue.pop(0).expect("droppable requested pops second");
        assert!(r2 && Arc::ptr_eq(&p2, &req_drop));
        let (p3, r3) = queue.pop(0).expect("boot graphics pops ahead of bulk compute");
        assert!(!r3 && Arc::ptr_eq(&p3, &gfx_boot));
        let (p4, r4) = queue.pop(0).expect("bulk compute pops ahead of bulk graphics");
        assert!(!r4 && Arc::ptr_eq(&p4, &compute_bulk));
        let (p5, r5) = queue.pop(0).expect("bulk graphics pops last");
        assert!(!r5 && Arc::ptr_eq(&p5, &gfx_bulk));
    }

    #[test]
    fn cold_smooth_startup_ordering_puts_dispatched_compute_and_first_use_drawn_first() {
        let cmp_unseen = Arc::new(Pending::new(vec![super::super::shader("compute", b"cs-ord-cmp-unseen-large-payload")], None));
        let cmp_disp = Arc::new(Pending::new(vec![super::super::shader("compute", b"cs-ord-cmp-disp")], None));
        let gfx_unranked = Arc::new(Pending::new(vec![super::super::shader("pixel", b"cs-ord-gfx-unranked-large")], None));
        let gfx_late = Arc::new(Pending::new(vec![super::super::shader("pixel", b"cs-ord-gfx-late")], None));
        let gfx_early = Arc::new(Pending::new(vec![super::super::shader("pixel", b"cs-ord-gfx-early")], None));
        let gfx_quad = Arc::new(Pending::quad_of(&gfx_early));

        let mut drawn_ranks = HashMap::new();
        drawn_ranks.insert(gfx_early.key().to_owned(), 2);
        drawn_ranks.insert(gfx_late.key().to_owned(), 50);
        let dispatched = HashSet::from([cmp_disp.key().to_owned()]);

        let (chunks, first_use_n, disp_n) = build_grouped_lpt_chunks_cold_smooth(
            vec![
                gfx_quad.clone(),
                gfx_unranked.clone(),
                gfx_late.clone(),
                cmp_unseen.clone(),
                gfx_early.clone(),
                cmp_disp.clone(),
            ],
            8,
            &drawn_ranks,
            &dispatched,
        );
        let flat: Vec<String> = chunks.into_iter().flatten().map(|p| p.key().to_owned()).collect();
        assert_eq!(first_use_n, 2);
        assert_eq!(disp_n, 1);
        assert_eq!(
            flat,
            vec![
                cmp_disp.key().to_owned(),
                cmp_unseen.key().to_owned(),
                gfx_early.key().to_owned(),
                gfx_late.key().to_owned(),
                gfx_unranked.key().to_owned(),
                gfx_quad.key().to_owned(),
            ]
        );
    }

    #[test]
    fn warm_map_carry_tier2_budget_and_miss_release() {
        // Budget partitioning respects warm_graphics_cap headroom and commit guard.
        assert_eq!(split_carry_tier2_budget(500, 8_000, 6_000, false), 500);
        assert_eq!(split_carry_tier2_budget(5_000, 8_000, 6_000, false), 2_000);
        assert_eq!(split_carry_tier2_budget(500, 8_000, 8_500, false), 0);
        assert_eq!(split_carry_tier2_budget(500, 8_000, 1_000, true), 0);

        // Carried Tier-2 resident hint whose content-keyed blob misses must release
        // back to NOT_QUEUED without marking failed or warmed, and count as missed.
        let p = Arc::new(Pending::new(vec![super::super::shader("pixel", b"carry-t2-miss")], None));
        p.queue_state.store(MAKING, Ordering::Release);
        p.carry_kind.store(CARRY_TIER2_RESIDENT, Ordering::Release);
        let missed_before = CARRY_MISSED.load(Ordering::Relaxed);

        p.make_with(|| None, None, None);

        assert!(!p.is_resolved(), "blob-only miss must leave pipeline unresolved for normal draw compile");
        assert!(!p.warmed.load(Ordering::Acquire), "blob-only miss must not set warmed=true");
        assert_eq!(p.queue_state.load(Ordering::Acquire), NOT_QUEUED);
        assert_eq!(p.carry_kind.load(Ordering::Acquire), CARRY_NONE);
        assert_eq!(CARRY_MISSED.load(Ordering::Relaxed), missed_before + 1);
    }

    #[test]
    fn carry_verify_outcome_drops_failed_stale_and_unrecorded_entries() {
        use super::super::blobs::BlobMakeOutcome;

        let passed = BlobMakeOutcome {
            passed: true,
            blob_missed: false,
            from_blob: false,
        };
        let loaded = BlobMakeOutcome {
            passed: false,
            blob_missed: false,
            from_blob: true,
        };
        let missed = BlobMakeOutcome {
            passed: false,
            blob_missed: true,
            from_blob: false,
        };
        let cold = BlobMakeOutcome {
            passed: false,
            blob_missed: false,
            from_blob: false,
        };

        assert_eq!(
            classify_carry_verify_outcome(false, passed, true),
            CarryVerifyOutcome::Verified
        );
        assert_eq!(
            classify_carry_verify_outcome(true, loaded, true),
            CarryVerifyOutcome::Verified
        );
        // Must never verify if not present in the active WarmMap (e.g. run_own sampler).
        assert_eq!(
            classify_carry_verify_outcome(true, passed, false),
            CarryVerifyOutcome::Dropped
        );
        assert_eq!(
            classify_carry_verify_outcome(true, loaded, false),
            CarryVerifyOutcome::Dropped
        );
        // Blob-only miss or cold compile must always be dropped.
        assert_eq!(
            classify_carry_verify_outcome(false, missed, false),
            CarryVerifyOutcome::Dropped
        );
        assert_eq!(
            classify_carry_verify_outcome(true, missed, true),
            CarryVerifyOutcome::Dropped
        );
        assert_eq!(
            classify_carry_verify_outcome(true, cold, true),
            CarryVerifyOutcome::Dropped
        );
        assert_eq!(
            classify_carry_verify_outcome(false, cold, false),
            CarryVerifyOutcome::Dropped
        );
    }

    #[test]
    fn carry_verify_pause_predicate_respects_waits_requests_holds_and_memory() {
        let plenty = Some((32u64 << 30, 8u64 << 30, 8u64 << 30));
        let exact_min = Some((
            16u64 << 30,
            CARRY_VERIFY_MIN_AVAIL_PHYS,
            CARRY_VERIFY_MIN_AVAIL_COMMIT,
        ));
        let low_phys = Some((
            16u64 << 30,
            CARRY_VERIFY_MIN_AVAIL_PHYS - 1,
            8u64 << 30,
        ));
        let low_commit = Some((
            16u64 << 30,
            8u64 << 30,
            CARRY_VERIFY_MIN_AVAIL_COMMIT - 1,
        ));

        assert!(!carry_verify_should_pause(0, false, false, 0, false, plenty));
        assert!(!carry_verify_should_pause(0, false, false, 0, false, exact_min));
        assert!(!carry_verify_should_pause(0, false, false, 0, false, None));
        assert!(carry_verify_should_pause(1, false, false, 0, false, plenty));
        assert!(carry_verify_should_pause(0, true, false, 0, false, plenty));
        assert!(carry_verify_should_pause(0, false, true, 0, false, plenty));
        assert!(carry_verify_should_pause(0, false, false, 1, false, plenty));
        assert!(carry_verify_should_pause(0, false, false, 0, true, plenty));
        assert!(carry_verify_should_pause(0, false, false, 0, false, low_phys));
        assert!(carry_verify_should_pause(0, false, false, 0, false, low_commit));
    }

    #[test]
    fn carry_verify_loop_drops_stale_never_uses_before_verified_and_bounds_slices() {
        // Carried entries: (pending_key, current_blob_matches_disk)
        let carried = [
            (1u64, true),
            (2, false), // stale
            (3, true),
            (4, true),
            (5, false), // stale
            (6, true),
            (7, true),
            (8, false), // stale
            (9, true),
            (10, true),
        ];
        let mut active_warm_map: HashSet<u64> = HashSet::new();
        let mut sleeps: Vec<Duration> = Vec::new();
        let cfg = CarryVerifyConfig {
            slice_max_items: 3,
            slice_budget: Duration::from_millis(100),
            yield_duration: Duration::from_millis(16),
            pause_sleep: Duration::from_millis(50),
            max_active_time: Duration::from_secs(15),
            save_every: 4,
            local_shader_cap: 64,
        };

        let stats = run_carry_verify_loop_with_clock(
            &carried,
            cfg,
            None,
            || Duration::ZERO,
            || false,
            || false,
            || false,
            |&(pk, blob_valid)| {
                // No carried entry may be present/trusted before it passes verification.
                assert!(!active_warm_map.contains(&pk));
                if blob_valid {
                    active_warm_map.insert(pk);
                    CarryVerifyOutcome::Verified
                } else {
                    CarryVerifyOutcome::Dropped
                }
            },
            || {},
            |d| sleeps.push(d),
        );

        assert_eq!(stats.reason, CarryVerifyStopReason::Complete);
        assert_eq!(stats.verified, 7);
        assert_eq!(stats.dropped, 3);
        assert_eq!(stats.verified + stats.dropped, carried.len() as u64);
        assert_eq!(stats.slices, 4); // 3 + 3 + 3 + 1
        assert_eq!(sleeps, vec![Duration::from_millis(16); 3]);
        assert_eq!(stats.saves, 2); // periodic save at 4 verified + final save for remaining 3
        // Only verified entries entered WarmMap; all stale entries were dropped.
        for &(pk, blob_valid) in &carried {
            assert_eq!(active_warm_map.contains(&pk), blob_valid);
        }
    }

    #[test]
    fn carry_verify_loop_caps_slice_time_and_total_active_budget_dropping_remainder() {
        let items: Vec<u64> = (0..12).collect();
        let clock = std::cell::Cell::new(Duration::ZERO);
        let active_counter = AtomicU64::new(0);
        let mut verified_keys = HashSet::new();
        let mut sleeps = Vec::new();
        let cfg = CarryVerifyConfig {
            slice_max_items: 32,
            slice_budget: Duration::from_millis(4),
            yield_duration: Duration::from_millis(16),
            pause_sleep: Duration::from_millis(50),
            max_active_time: Duration::from_millis(10),
            save_every: 100,
            local_shader_cap: 64,
        };

        let stats = run_carry_verify_loop_with_clock(
            &items,
            cfg,
            Some(&active_counter),
            || clock.get(),
            || false,
            || false,
            || false,
            |&k| {
                // Simulate 2 ms per item: each 4 ms slice fits 2 items; 10 ms budget fits 5 items.
                clock.set(clock.get() + Duration::from_millis(2));
                verified_keys.insert(k);
                CarryVerifyOutcome::Verified
            },
            || {},
            |d| sleeps.push(d),
        );

        assert_eq!(stats.reason, CarryVerifyStopReason::BudgetCapped);
        assert_eq!(stats.verified, 5);
        assert_eq!(stats.dropped, 7);
        assert_eq!(stats.verified + stats.dropped, items.len() as u64);
        assert_eq!(stats.slices, 3); // 2 items (4 ms) + 2 items (4 ms) + 1 item (2 ms = 10 ms cap)
        assert_eq!(stats.active_us, 10_000);
        assert_eq!(active_counter.load(Ordering::Relaxed), 10_000);
        assert_eq!(sleeps, vec![Duration::from_millis(16); 2]);
        assert_eq!(stats.saves, 1);
        // Unverified tail (5..12) was dropped and never inserted.
        for k in 0..5 {
            assert!(verified_keys.contains(&k));
        }
        for k in 5..12 {
            assert!(!verified_keys.contains(&k));
        }
    }

    #[test]
    fn carry_verify_loop_pauses_stops_and_aborts_on_driver_change_cleanly() {
        let items: Vec<u64> = (0..6).collect();
        let cfg = CarryVerifyConfig {
            slice_max_items: 10,
            slice_budget: Duration::from_millis(100),
            yield_duration: Duration::ZERO,
            pause_sleep: Duration::from_millis(50),
            max_active_time: Duration::from_secs(10),
            save_every: 100,
            local_shader_cap: 64,
        };

        // 1. Pauses for 2 ticks, then completes.
        let mut pause_ticks = 2u32;
        let mut sleeps = Vec::new();
        let stats_pause = run_carry_verify_loop_with_clock(
            &items,
            cfg,
            None,
            || Duration::ZERO,
            || false,
            || false,
            || {
                if pause_ticks > 0 {
                    pause_ticks -= 1;
                    true
                } else {
                    false
                }
            },
            |_| CarryVerifyOutcome::Verified,
            || {},
            |d| sleeps.push(d),
        );
        assert_eq!(stats_pause.reason, CarryVerifyStopReason::Complete);
        assert_eq!(stats_pause.verified, 6);
        assert_eq!(stats_pause.dropped, 0);
        assert_eq!(sleeps, vec![Duration::from_millis(50); 2]);

        // 2. Shutdown stop after 2 items drops the rest and still saves verified ones.
        let seen = std::cell::Cell::new(0u64);
        let mut saves = 0u64;
        let stats_stop = run_carry_verify_loop_with_clock(
            &items,
            cfg,
            None,
            || Duration::ZERO,
            || seen.get() >= 2,
            || false,
            || false,
            |_| {
                seen.set(seen.get() + 1);
                CarryVerifyOutcome::Verified
            },
            || saves += 1,
            |_| {},
        );
        assert_eq!(stats_stop.reason, CarryVerifyStopReason::Stopped);
        assert_eq!(stats_stop.verified, 2);
        assert_eq!(stats_stop.dropped, 4);
        assert_eq!(saves, 1);

        // 3. Driver change after 2 items drops the rest and skips saving warm map.
        let seen_drv = std::cell::Cell::new(0u64);
        let mut saves_drv = 0u64;
        let stats_drv = run_carry_verify_loop_with_clock(
            &items,
            cfg,
            None,
            || Duration::ZERO,
            || false,
            || seen_drv.get() >= 2,
            || false,
            |_| {
                seen_drv.set(seen_drv.get() + 1);
                CarryVerifyOutcome::Verified
            },
            || saves_drv += 1,
            |_| {},
        );
        assert_eq!(stats_drv.reason, CarryVerifyStopReason::DriverChanged);
        assert_eq!(stats_drv.verified, 2);
        assert_eq!(stats_drv.dropped, 4);
        assert_eq!(saves_drv, 0);

        // 4. Stop while paused exits immediately without stalling.
        let pause_sleeps = std::cell::Cell::new(0u64);
        let stats_paused_stop = run_carry_verify_loop_with_clock(
            &items,
            cfg,
            None,
            || Duration::ZERO,
            || pause_sleeps.get() >= 1,
            || false,
            || true,
            |_| CarryVerifyOutcome::Verified,
            || {},
            |_| pause_sleeps.set(pause_sleeps.get() + 1),
        );
        assert_eq!(stats_paused_stop.reason, CarryVerifyStopReason::Stopped);
        assert_eq!(stats_paused_stop.verified, 0);
        assert_eq!(stats_paused_stop.dropped, 6);
        assert_eq!(pause_sleeps.get(), 1);
    }

    #[test]
    fn first_use_manifest_fresh_cache_queue_drains_in_chronological_order() {
        let gfx_unranked = Arc::new(Pending::new(vec![super::super::shader("pixel", b"fu-gfx-unranked")], None));
        let cmp_unseen = Arc::new(Pending::new(vec![super::super::shader("compute", b"fu-cmp-unseen")], None));
        let gfx_late = Arc::new(Pending::new(vec![super::super::shader("pixel", b"fu-gfx-late")], None));
        let gfx_mid = Arc::new(Pending::new(vec![super::super::shader("pixel", b"fu-gfx-mid")], None));
        let cmp_disp = Arc::new(Pending::new(vec![super::super::shader("compute", b"fu-cmp-disp")], None));
        let gfx_boot_5 = Arc::new(Pending::new(vec![super::super::shader("pixel", b"fu-gfx-boot-5")], None));
        let gfx_boot_0 = Arc::new(Pending::new(vec![super::super::shader("pixel", b"fu-gfx-boot-0")], None));

        let mut draw_ranks = HashMap::new();
        draw_ranks.insert(gfx_boot_0.key().to_owned(), 0);
        draw_ranks.insert(gfx_boot_5.key().to_owned(), 5);
        draw_ranks.insert(gfx_mid.key().to_owned(), BOOT_DRAWN_HEAD + 10);
        draw_ranks.insert(gfx_late.key().to_owned(), BOOT_DRAWN_HEAD + 200);
        let mut compute_ranks = HashMap::new();
        compute_ranks.insert(cmp_disp.key().to_owned(), 0);

        let place = |p: &Arc<Pending>| {
            first_use_placement_for(
                p.key(),
                p.computes(),
                p.base.is_some(),
                &draw_ranks,
                &compute_ranks,
            )
        };

        // Push in worst-case reverse/arbitrary title creation order on a fresh cache.
        let mut queue = Queue::new();
        for p in [
            &gfx_unranked,
            &cmp_unseen,
            &gfx_late,
            &gfx_mid,
            &cmp_disp,
            &gfx_boot_5,
            &gfx_boot_0,
        ] {
            assert_eq!(
                queue.push_with_first_use(p, QUEUED, false, false, place(p)),
                Some(true)
            );
        }

        let mut popped = Vec::new();
        while let Some((p, is_req)) = queue.pop(0) {
            assert!(!is_req);
            popped.push(p.key().to_owned());
        }
        // Expected fresh-cache order:
        // boot_0 (rank 0) -> boot_5 (rank 5) -> dispatched compute ->
        // mid draw (rank 74) -> late draw (rank 264) ->
        // unseen compute -> unranked graphics.
        assert_eq!(
            popped,
            vec![
                gfx_boot_0.key().to_owned(),
                gfx_boot_5.key().to_owned(),
                cmp_disp.key().to_owned(),
                gfx_mid.key().to_owned(),
                gfx_late.key().to_owned(),
                cmp_unseen.key().to_owned(),
                gfx_unranked.key().to_owned(),
            ]
        );
    }

    #[test]
    fn first_use_graphics_pop_avoids_in_flight_shader_conflict_when_possible() {
        let shared_ps = super::super::shader("pixel", b"fu-shared-ps-conflict");
        let other_ps = super::super::shader("pixel", b"fu-other-ps-free");
        let p0 = Arc::new(Pending::new(vec![shared_ps.clone()], None));
        let p1_conflict = Arc::new(Pending::new(vec![shared_ps, super::super::shader("vertex", b"fu-v1")], None));
        let p2_free = Arc::new(Pending::new(vec![other_ps], None));

        let mut queue = Queue::new();
        queue.push_with_first_use(&p0, QUEUED, false, false, FirstUsePlacement::Draw(100));
        queue.push_with_first_use(&p1_conflict, QUEUED, false, false, FirstUsePlacement::Draw(101));
        queue.push_with_first_use(&p2_free, QUEUED, false, false, FirstUsePlacement::Draw(102));

        // Worker 0 pops rank 100 (`shared_ps` is now in `compiling`).
        let (first, _) = queue.pop(0).unwrap();
        assert!(Arc::ptr_eq(&first, &p0));
        // Worker 1 skips rank 101 (shares `shared_ps`) and pops rank 102 (`other_ps`).
        let (second, _) = queue.pop(1).unwrap();
        assert!(Arc::ptr_eq(&second, &p2_free));
        // Once worker 0 finishes, rank 101 pops next.
        let (third, _) = queue.pop(0).unwrap();
        assert!(Arc::ptr_eq(&third, &p1_conflict));
    }

    #[test]
    fn warm_workers_scale_budgets_headroom_caps_at_24_and_gates_cold_cache() {
        const GIB: u64 = 1 << 30;
        assert_eq!(warm_scale_ceiling(32, false, false, false), Some(24));
        assert_eq!(warm_scale_ceiling(16, false, false, false), Some(16));
        assert_eq!(warm_scale_ceiling(1, false, false, false), Some(2));
        // Explicit override, Intel serialized, or AMD capped disables scaling.
        assert_eq!(warm_scale_ceiling(24, true, false, false), None);
        assert_eq!(warm_scale_ceiling(24, false, true, false), None);
        assert_eq!(warm_scale_ceiling(24, false, false, true), None);

        // 12 running workers need 12*1.5 + 3 = 21 GiB reserved before extras.
        // With 23 GiB free headroom -> 2 GiB spare -> +4 workers => 16 total.
        assert_eq!(
            warm_scale_target(12, Some(16), true, false, 0, Some(23 * GIB)),
            16
        );
        // With 22 GiB free headroom -> 1 GiB spare -> +2 workers => 14 total.
        assert_eq!(
            warm_scale_target(12, Some(24), true, false, 8, Some(22 * GIB)),
            14
        );
        // > 8 uncached compiles retires scaling immediately.
        assert_eq!(
            warm_scale_target(12, Some(24), true, false, 9, Some(40 * GIB)),
            12
        );
        // Not holding, spawn failed, or tight headroom adds nothing.
        assert_eq!(
            warm_scale_target(12, Some(24), false, false, 0, Some(40 * GIB)),
            12
        );
        assert_eq!(
            warm_scale_target(12, Some(24), true, true, 0, Some(40 * GIB)),
            12
        );
        assert_eq!(
            warm_scale_target(4, Some(16), true, false, 0, Some(8 * GIB)),
            4
        );
        // Never exceeds ceiling (24).
        assert_eq!(
            warm_scale_target(16, Some(24), true, false, 0, Some(64 * GIB)),
            24
        );
    }

    #[test]
    fn warm_scale_rendezvous_fires_once_in_either_order() {
        let pool = WarmPoolInfo {
            steady_bg: 8,
            while_held_bg: 10,
            urgent_count: 2,
            explicit_prio: None,
            ceiling: Some(16),
            spawn_failed: false,
        };
        let mut r1 = WarmScaleRendezvous::new();
        assert!(r1.set_pool(pool).is_none());
        assert_eq!(r1.set_manifest(4096), Some((pool, 4096)));
        assert!(r1.set_manifest(4096).is_none());

        let mut r2 = WarmScaleRendezvous::new();
        assert!(r2.set_manifest(512).is_none());
        assert_eq!(r2.set_pool(pool), Some((pool, 512)));
        assert!(r2.set_pool(pool).is_none());
    }
}
