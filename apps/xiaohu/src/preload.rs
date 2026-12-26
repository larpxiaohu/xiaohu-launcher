//! `xiaohu preload`, `xiaohu shader-key`, and `xiaohu export-common`:
//! standalone offline pipeline preloading, launcher cache-status reporting,
//! common-pipeline list generation, and prebuild state stamping.
//!
//! Uses stock `xiaohu_gpu::pipeline` host creation and blob caching without
//! altering any runtime shader translation or pipeline compilation behavior.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;

const PREBUILD_STATE_FILE: &str = "prebuild-state.txt";

/// Outcome of `victory preload`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreloadOutcome {
    Completed,
    Cancelled,
}

/// Persisted state of the last completed prebuild in `<pipelines_dir>/prebuild-state.txt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrebuildState {
    pub shader_key: String,
    pub driver_stamp: String,
    pub scope: String,
    pub total: usize,
    pub built: usize,
    pub exe_version: String,
}

/// Disk space check result before starting an offline preload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskSpaceAdvice {
    Ok,
    Warn(String),
    TooLow(String),
}

/// Resolves the cache root directory (`XIAOHU_CACHE_DIR` / `VICTORY_CACHE_DIR`
/// / `Config::load().cache_dir`).
fn resolve_cache_dir() -> Result<PathBuf> {
    #[cfg(test)]
    {
        Ok(xiaohu_core::test_home::require("cache-v3").join("cache-v3"))
    }
    #[cfg(not(test))]
    {
        for var in ["XIAOHU_CACHE_DIR", "VICTORY_CACHE_DIR"] {
            if let Some(v) = std::env::var_os(var).filter(|s| !s.is_empty()) {
                return Ok(PathBuf::from(v));
            }
        }
        Ok(xiaohu_core::Config::load()?.effective_cache_dir().to_path_buf())
    }
}

/// Parses `XIAOHU_*` / `VICTORY_*` key-value lines from a settings file.
fn read_settings_kv(path: &Path, mut inherited: BTreeMap<String, String>) -> BTreeMap<String, String> {
    let entries = xiaohu_core::config::read_settings_text(path)
        .map(|text| xiaohu_core::config::parse_settings_file(&text))
        .unwrap_or_default();
    let updates = xiaohu_core::config::resolve_settings_updates(&inherited, &entries);
    inherited.extend(updates);
    inherited
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn read_prebuild_state(pipelines_dir: &Path) -> Option<PrebuildState> {
    let text = std::fs::read_to_string(pipelines_dir.join(PREBUILD_STATE_FILE)).ok()?;
    let mut shader_key = String::new();
    let mut driver_stamp = String::new();
    let mut scope = String::new();
    let mut total = 0usize;
    let mut built = 0usize;
    let mut exe_version = String::new();
    for raw in text.lines() {
        let line = raw.trim().trim_start_matches('\u{feff}');
        if let Some((k, v)) = line.split_once('=') {
            let val = v.trim();
            match k.trim() {
                "shader_key" => shader_key = val.to_ascii_lowercase(),
                "driver_stamp" => driver_stamp = val.to_ascii_lowercase(),
                "scope" => scope = val.to_ascii_lowercase(),
                "total" => total = val.parse().unwrap_or(0),
                "built" => built = val.parse().unwrap_or(0),
                "exe_version" => exe_version = val.to_owned(),
                _ => {}
            }
        }
    }
    if !is_hex64(&shader_key) || (scope != "all" && scope != "used") {
        return None;
    }
    Some(PrebuildState {
        shader_key,
        driver_stamp,
        scope,
        total,
        built,
        exe_version,
    })
}

/// Writes `body` to `path` via a unique sibling temp file flushed to disk and
/// atomically renamed into place (with bounded Windows sharing-violation retries).
/// Never falls back to a destructive non-atomic overwrite on rename failure.
fn write_atomic_text(path: &Path, body: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let pid = std::process::id();
    let (tmp, mut file) = loop {
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut name = path.as_os_str().to_os_string();
        name.push(format!(".{pid}.{seq}.tmp"));
        let candidate = PathBuf::from(name);
        match std::fs::File::create_new(&candidate) {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let written = file.write_all(body).and_then(|()| file.sync_data());
    drop(file);
    let result = written.and_then(|()| {
        const RETRY_MS: [u64; 5] = [2, 4, 8, 16, 32];
        let mut delays = RETRY_MS.into_iter();
        loop {
            match std::fs::rename(&tmp, path) {
                Ok(()) => return Ok(()),
                Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                    let Some(ms) = delays.next() else { return Err(e) };
                    std::thread::sleep(std::time::Duration::from_millis(ms));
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

pub fn write_prebuild_state(pipelines_dir: &Path, state: &PrebuildState) -> Result<()> {
    if !is_hex64(&state.shader_key) {
        return Ok(());
    }
    // Never downgrade an already-matching "all" stamp to "used".
    if state.scope == "used"
        && let Some(prev) = read_prebuild_state(pipelines_dir)
        && prev.scope == "all"
        && prev.shader_key == state.shader_key
        && (state.driver_stamp.is_empty() || prev.driver_stamp == state.driver_stamp)
    {
        return Ok(());
    }
    std::fs::create_dir_all(pipelines_dir)?;
    let path = pipelines_dir.join(PREBUILD_STATE_FILE);
    let body = format!(
        "shader_key={}\r\ndriver_stamp={}\r\nscope={}\r\ntotal={}\r\nbuilt={}\r\nexe_version={}\r\n",
        state.shader_key,
        state.driver_stamp,
        state.scope,
        state.total,
        state.built,
        state.exe_version
    );
    write_atomic_text(&path, body.as_bytes())?;
    Ok(())
}

/// Evaluates whether the recorded `prebuild-state.txt` satisfies the current
/// `(shader_key, driver_stamp)` and non-empty blob cache.
pub fn effective_prebuild_scope(
    state: Option<&PrebuildState>,
    shader_key: &str,
    driver_stamp: &str,
    blob_count: usize,
    driver_changed: bool,
) -> &'static str {
    if driver_changed || blob_count == 0 {
        return "none";
    }
    let Some(st) = state else {
        return "none";
    };
    if !st.shader_key.eq_ignore_ascii_case(shader_key) {
        return "none";
    }
    if !driver_stamp.is_empty()
        && !st.driver_stamp.is_empty()
        && !st.driver_stamp.eq_ignore_ascii_case(driver_stamp)
    {
        return "none";
    }
    match st.scope.as_str() {
        "all" => "all",
        "used" => "used",
        _ => "none",
    }
}

/// Returns free disk space in MiB on the volume containing `path` (walking up
/// to the first existing ancestor).
fn free_disk_mb(path: &Path) -> Option<u64> {
    let there = path.ancestors().find(|dir| dir.exists())?;
    xiaohu_core::host_files::free_bytes(there).map(|free| free / (1024 * 1024))
}

fn driver_cache_root() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Resolves the directory whose volume holds the graphics driver's shader
/// cache (`XIAOHU_NV_DXCACHE_DIR` / `VICTORY_NV_DXCACHE_DIR` when configured,
/// otherwise `LOCALAPPDATA` where NVIDIA `DXCache`, AMD `DxCache`, and
/// `D3DSCache` live by default).
fn driver_cache_root_for(
    cache_dir: &Path,
    nv_dxcache_override: Option<&str>,
    local_app_data: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(raw) = nv_dxcache_override.map(str::trim).filter(|s| !s.is_empty()) {
        if raw.eq_ignore_ascii_case("auto") {
            return Some(cache_dir.join("nv-dxcache"));
        }
        return Some(PathBuf::from(raw));
    }
    local_app_data
}

fn active_driver_cache_root(cache_dir: &Path) -> Option<PathBuf> {
    let override_val = env_os_non_blank("XIAOHU_NV_DXCACHE_DIR", "VICTORY_NV_DXCACHE_DIR")
        .and_then(|v| v.into_string().ok());
    driver_cache_root_for(cache_dir, override_val.as_deref(), driver_cache_root())
}

fn drive_label(path: &Path) -> String {
    let s = path.to_string_lossy();
    let trimmed = s.strip_prefix(r"\\?\").unwrap_or(&s);
    if trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':' {
        let letter = (trimmed.as_bytes()[0] as char).to_ascii_uppercase();
        return format!("{letter}:");
    }
    path.display().to_string()
}

/// Evaluates whether the cache drive and graphics driver cache drive have enough
/// free space for `preload --all` or `preload --used`.
pub fn assess_disk_space(
    cache_free_mb: Option<u64>,
    driver_free_mb: Option<u64>,
    used_only: bool,
) -> DiskSpaceAdvice {
    let (min_cache, warn_cache, min_drv, warn_drv) = if used_only {
        (512u64, 1536u64, 512u64, 1536u64)
    } else {
        (2048u64, 6144u64, 1536u64, 4096u64)
    };
    let mode = if used_only {
        "building common shaders"
    } else {
        "building all shaders"
    };
    if let Some(mb) = cache_free_mb
        && mb < min_cache
    {
        return DiskSpaceAdvice::TooLow(format!(
            "Not enough free disk space on the shader cache drive ({:.1} GB free; need at least {:.1} GB for {mode}). Free space or pick Play now.",
            mb as f64 / 1024.0,
            min_cache as f64 / 1024.0
        ));
    }
    if let Some(mb) = driver_free_mb
        && mb < min_drv
    {
        return DiskSpaceAdvice::TooLow(format!(
            "Not enough free disk space on the Windows/driver cache drive ({:.1} GB free; need at least {:.1} GB for {mode}, because the graphics driver also keeps its own shader cache there). Free space or pick Play now.",
            mb as f64 / 1024.0,
            min_drv as f64 / 1024.0
        ));
    }
    let mut warnings = Vec::new();
    if let Some(mb) = cache_free_mb
        && mb < warn_cache
    {
        warnings.push(format!(
            "shader cache drive has only {:.1} GB free ({:.1} GB recommended for {mode})",
            mb as f64 / 1024.0,
            warn_cache as f64 / 1024.0
        ));
    }
    if let Some(mb) = driver_free_mb
        && mb < warn_drv
    {
        warnings.push(format!(
            "Windows/driver cache drive has only {:.1} GB free ({:.1} GB recommended because the graphics driver also caches shaders there)",
            mb as f64 / 1024.0,
            warn_drv as f64 / 1024.0
        ));
    }
    if warnings.is_empty() {
        DiskSpaceAdvice::Ok
    } else {
        DiskSpaceAdvice::Warn(format!("Low disk space: {}.", warnings.join("; ")))
    }
}

#[cfg(windows)]
fn set_process_below_normal() {
    use windows_sys::Win32::System::Threading::{
        BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, SetPriorityClass,
    };
    // SAFETY: adjusts only this preload process's scheduling class.
    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
    }
}

#[cfg(windows)]
static CTRL_C_FLAG: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();

#[cfg(windows)]
unsafe extern "system" fn preload_ctrl_handler(ctrl_type: u32) -> windows_sys::core::BOOL {
    // CTRL_C_EVENT (0) or CTRL_BREAK_EVENT (1) or CTRL_CLOSE_EVENT (2)
    if ctrl_type <= 2
        && let Some(flag) = CTRL_C_FLAG.get()
        && !flag.swap(true, Ordering::AcqRel)
    {
        eprintln!(
            "\n[preload] Cancel requested - saving shaders built so far so the next start can resume..."
        );
        return 1;
    }
    0
}

#[cfg(windows)]
fn install_ctrl_c_handler(flag: Arc<AtomicBool>) {
    let _ = CTRL_C_FLAG.set(flag);
    // SAFETY: registers static extern "system" handler.
    unsafe {
        let _ = windows_sys::Win32::System::Console::SetConsoleCtrlHandler(
            Some(preload_ctrl_handler),
            1,
        );
    }
}

/// Computes the deterministic 64-hex BLAKE3 fingerprint of the shader translator
/// sources, version, active replacement shaders (`shader-replace/`), and
/// normalized shader switches.
pub fn compute_shader_key(settings_file: Option<&Path>) -> String {
    let settings = settings_file.map(|p| read_settings_kv(p, std::env::vars().collect()));
    // Without a file it is this start that is asked about, and what was chosen in `settings.ini`
    // alone is in no variable: `run` has already taken it into its decision.
    let ini = if settings.is_none() {
        let word = |on: bool| String::from(if on { "on" } else { "off" });
        let rays = xiaohu_hle::hwrt_policy::decision();
        IniRows {
            ray_tracing: (rays.source == xiaohu_hle::hwrt_policy::HwRtSource::ExplicitIni).then(|| word(rays.enabled)),
            aniso_16: Some(word(xiaohu_gpu::sampler::aniso_16_known())),
        }
    } else {
        IniRows::default()
    };
    fingerprint_with_ini(KeyInputs::Requested(settings), &ini, env!("CARGO_PKG_VERSION"))
}

/// The rows of the title's `settings.ini` that change the shaders or the pipelines, as `run` takes
/// them. In a new folder a choice made in the F1 menu stands there alone.
#[derive(Default)]
struct IniRows {
    ray_tracing: Option<String>,
    aniso_16: Option<String>,
}

impl IniRows {
    /// `cleared`: whether `victory-settings.txt` puts a row back to its default with an empty line
    /// of one of these names. Such a row says nothing.
    fn read(game_dir: Option<&Path>, cleared: impl Fn(&[&str]) -> bool) -> IniRows {
        settings_ini(game_dir).map_or_else(IniRows::default, |ini| IniRows::of(&ini, cleared))
    }

    fn of(ini: &Path, cleared: impl Fn(&[&str]) -> bool) -> IniRows {
        let value = xiaohu_hle::settings::layer_reader(ini);
        let row = |key: &str, names: &[&str]| if cleared(names) { None } else { value(key) };
        IniRows {
            ray_tracing: xiaohu_gpu::gtx::ini_choice(row("ray_tracing", &HW_RT_KEYS)),
            aniso_16: row("aniso_16", &ANISO_16_KEYS),
        }
    }

    /// Hands on what a start with `settings` would run with, for all that is named by it in this
    /// process: ray tracing to `rays`, 16x filtering to `sixteen`.
    fn apply(&self, settings: Option<&BTreeMap<String, String>>, rays: impl FnOnce(bool), sixteen: impl FnOnce(bool)) {
        let get = |key: &str| requested_value(settings, key);
        rays(requested_hw_rt(get, self.ray_tracing.as_deref()));
        sixteen(self.aniso_16(get));
    }

    /// 16x filtering of a start with these settings, as `xiaohu_gpu::sampler::aniso_16` decides it.
    fn aniso_16(&self, get: impl Fn(&str) -> Option<String>) -> bool {
        use xiaohu_gpu::sampler::parse_aniso_16_opt;
        parse_aniso_16_opt(get("XIAOHU_ANISO_16").as_deref(), get("VICTORY_ANISO_16").as_deref())
            .or_else(|| parse_aniso_16_opt(self.aniso_16.as_deref(), None))
            .unwrap_or(false)
    }
}

/// The title's `settings.ini` that `run` reads.
fn settings_ini(game_dir: Option<&Path>) -> Option<PathBuf> {
    match std::env::var_os("XIAOHU_SETTINGS_INI").filter(|v| !v.is_empty()) {
        Some(named) => Some(PathBuf::from(named)),
        None => title_settings_ini(game_dir),
    }
}

/// The folder compiled pipelines are kept in, as `run` takes it: `XIAOHU_PIPELINE_CACHE_DIR`, else
/// `pipeline_cache_dir` of `settings.ini`, else the cache's `pipelines`.
fn pipelines_dir_in(cache_dir: &Path, game_dir: Option<&Path>) -> PathBuf {
    let env = env_os_non_blank("XIAOHU_PIPELINE_CACHE_DIR", "VICTORY_PIPELINE_CACHE_DIR");
    let setting = settings_ini(game_dir)
        .and_then(|ini| xiaohu_hle::settings::layer_value(&ini, "pipeline_cache_dir"));
    pipelines_dir_from(cache_dir, env.as_deref(), setting.as_deref())
}

fn pipelines_dir_from(cache_dir: &Path, env: Option<&std::ffi::OsStr>, setting: Option<&str>) -> PathBuf {
    let own = cache_dir.join("pipelines");
    let Some((dir, _)) = xiaohu_core::config::pipelines_override(env, setting) else {
        return own;
    };
    xiaohu_core::config::cache_dir_at(&dir).unwrap_or_else(|e| {
        tracing::warn!(
            "pipeline cache: {} cannot be used ({e:#}); the cache's pipelines folder is used",
            dir.display()
        );
        own
    })
}

/// Hardware ray tracing as a start with these settings decides it. `get`: a variable of the settings asked about.
fn requested_hw_rt(get: impl Fn(&str) -> Option<String>, ini_ray_tracing: Option<&str>) -> bool {
    xiaohu_hle::hwrt_policy::resolve_with_overrides(
        get("XIAOHU_HW_RT").as_deref(),
        get("VICTORY_HW_RT").as_deref(),
        ini_ray_tracing,
    )
    .enabled
        // As `main` does at a start, whatever the file says (`keep_ray_tracing_off`).
        && !xiaohu_gpu::gtx::rays_stay_off_here()
}

/// The variable `key` of the settings asked about: of `settings`, else of this process.
fn requested_value(settings: Option<&BTreeMap<String, String>>, key: &str) -> Option<String> {
    match settings {
        Some(kv) => kv.get(key).map(|v| v.trim().to_owned()),
        None => std::env::var(key).ok().map(|v| v.trim().to_owned()),
    }
}

#[cfg(not(test))]
fn title_settings_ini(game_dir: Option<&Path>) -> Option<PathBuf> {
    let cfg = xiaohu_core::Config::load().ok()?;
    Some(crate::run::settings_ini_in(&cfg.data_dir, game_dir.or(cfg.game_dir.as_deref())))
}

/// A test names its file in `XIAOHU_SETTINGS_INI`; the player's own is never looked for.
#[cfg(test)]
fn title_settings_ini(_game_dir: Option<&Path>) -> Option<PathBuf> {
    None
}

const HW_RT_KEYS: [&str; 2] = ["VICTORY_HW_RT", "XIAOHU_HW_RT"];
/// The row's own line: the one whose emptying `xiaohu_hle::settings::load` takes for "default".
const ANISO_16_KEYS: [&str; 1] = ["XIAOHU_ANISO_16"];

/// Whether `settings_file` puts a row back to its default with an empty line of one of these names.
fn cleared_in(settings_file: Option<&Path>) -> impl Fn(&[&str]) -> bool + use<> {
    let entries = settings_file
        .and_then(|path| xiaohu_core::config::read_settings_text(path).ok())
        .map(|text| xiaohu_core::config::parse_settings_file(&text))
        .unwrap_or_default();
    let cleared = xiaohu_core::config::cleared_settings_keys(&entries);
    move |names| names.iter().any(|key| cleared.contains(*key))
}

/// The settings file a start really reads: the one named, else the one found at this program's start
/// (a new folder has none, and an older one under `%LOCALAPPDATA%` then counts).
fn settings_file_in_use(named: Option<&Path>) -> Option<PathBuf> {
    named
        .filter(|path| path.is_file())
        .map(Path::to_path_buf)
        .or_else(xiaohu_core::config::loaded_settings_file)
        .or_else(|| named.map(Path::to_path_buf))
}

// Startup applied the saved settings to the environment, preserving process overrides.
fn runtime_shader_key() -> String {
    fingerprint(KeyInputs::Runtime)
}

enum KeyInputs {
    Requested(Option<BTreeMap<String, String>>),
    Runtime,
}

fn parse_opt_in(xiaohu: Option<&str>, victory: Option<&str>) -> bool {
    let raw = xiaohu
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| victory.map(str::trim).filter(|v| !v.is_empty()));
    matches!(
        raw.map(|v| v.to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

/// Whether a release's digest list can hold a card of this maker. None is made
/// for Intel's (`HostCard`): its shaders are translated again after an update
/// whatever the list says, so its key goes by the translator's sources.
fn digest_list_covers(vendor: Option<u32>) -> bool {
    vendor != Some(0x8086)
}

fn fingerprint(inputs: KeyInputs) -> String {
    fingerprint_with_version(inputs, env!("CARGO_PKG_VERSION"))
}

fn fingerprint_with_version(inputs: KeyInputs, pkg_version: &str) -> String {
    fingerprint_with_ini(inputs, &IniRows::default(), pkg_version)
}

/// `ini`: the rows in `settings.ini`, for the inputs that are not this process's own.
fn fingerprint_with_ini(inputs: KeyInputs, ini: &IniRows, pkg_version: &str) -> String {
    let file_kv = match &inputs {
        KeyInputs::Requested(settings) => settings.as_ref(),
        KeyInputs::Runtime => None,
    };
    let raw = |key: &str| requested_value(file_kv, key);
    let (dense, words) = match inputs {
        KeyInputs::Runtime => xiaohu_shader::emit::user_data_layout(),
        KeyInputs::Requested(_) => xiaohu_shader::emit::user_data_layout_in(
            raw("XIAOHU_USER_DATA_DENSE").as_deref().map(std::ffi::OsStr::new),
            raw("XIAOHU_USER_TABLE_WORDS").as_deref().map(std::ffi::OsStr::new),
        ),
    };
    let hot_asked = match inputs {
        KeyInputs::Runtime => xiaohu_shader::emit::with_list_words(xiaohu_shader::emit::user_table_hot),
        KeyInputs::Requested(_) => xiaohu_core::switch::value_on(
            "XIAOHU_USER_TABLE_HOT",
            raw("XIAOHU_USER_TABLE_HOT").as_deref().map(std::ffi::OsStr::new),
        ),
    };
    let hot = dense && words && hot_asked;
    // Keep the existing key bytes for unset and "1". Both the manifest
    // decision and the key must ignore inert words and equivalent spellings.
    let get = |key: &str| match key {
        "XIAOHU_USER_DATA_DENSE" => dense.then(|| "1".to_owned()),
        "XIAOHU_USER_TABLE_WORDS" => words.then(|| "1".to_owned()),
        "XIAOHU_SHIFT_WORDS" => {
            let asked = raw(key);
            xiaohu_shader::emit::shift_words_in(
                asked.as_deref().map(std::ffi::OsStr::new),
                xiaohu_shader::emit::parse_direct_bindings(
                    raw("XIAOHU_DIRECT_BINDINGS").as_deref(),
                    raw("VICTORY_DIRECT_BINDINGS").as_deref(),
                ),
            )
            .then(|| "1".to_owned())
        }
        "XIAOHU_USER_TABLE_HOT" => hot.then(|| "1".to_owned()),
        _ => raw(key),
    };
    let (digest_keep_on, carry_on) = xiaohu_gpu::shader_cache::digest_manifest::kept_over_an_update(
        (get("XIAOHU_SHADER_DIGEST_KEEP").as_deref(), get("VICTORY_SHADER_DIGEST_KEEP").as_deref()),
        (get("XIAOHU_WARM_MAP_CARRY").as_deref(), get("VICTORY_WARM_MAP_CARRY").as_deref()),
    );
    let omit_pkg_version = carry_on || parse_opt_in(
        get("XIAOHU_CACHE_KEY_SCOPED").as_deref(),
        get("VICTORY_CACHE_KEY_SCOPED").as_deref(),
    ) || digest_keep_on;

    let digest_corpus = if digest_keep_on {
        // Conservatively fall back to raw translator sources whenever any
        // non-standard translator switch is set so unprofiled debug/opt-in
        // switches never produce a false "up to date" key.
        let has_custom_switch = xiaohu_shader::SWITCHES.iter().any(|&sw| {
            !matches!(
                sw,
                "XIAOHU_HW_RT" | "XIAOHU_NVIDIA_USER_ZERO" | "VICTORY_NVIDIA_USER_ZERO"
            ) && get(sw).is_some_and(|v| {
                !v.is_empty() && !xiaohu_gpu::shader_cache::switch_value_is_default(sw, v.as_bytes())
            })
        });
        if has_custom_switch
            || !digest_list_covers(xiaohu_gpu::dxgi::selected_adapter().map(|a| a.vendor_id))
        {
            None
        } else {
            let manifest_override = get("XIAOHU_SHADER_DIGEST_MANIFEST")
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    get("VICTORY_SHADER_DIGEST_MANIFEST").filter(|s| !s.is_empty())
                })
                .map(PathBuf::from);
            xiaohu_gpu::shader_cache::verified_manifest_corpus_digest(manifest_override.as_deref())
        }
    } else {
        None
    };

    let mut hasher = blake3::Hasher::new();
    // Package version does not enter `shaders/` translation keys or
    // content-keyed `blobs-*.pak` PSO keys; omitting it under
    // `XIAOHU_WARM_MAP_CARRY=1`, `XIAOHU_CACHE_KEY_SCOPED=1`, or
    // `XIAOHU_SHADER_DIGEST_KEEP=1` avoids spurious launcher "Changed" preload
    // prompts after non-shader updates; with all three off the v2 keys are
    // byte for byte as before. When `XIAOHU_SHADER_DIGEST_KEEP=1` has a
    // build-verified `XSD1` output-digest manifest, key on the manifest's
    // output `corpus_digest()` instead of raw translator source text.
    if let Some(corpus) = digest_corpus {
        hasher.update(b"xiaohu-v3-shader-key-v4-digest\n");
        hasher.update(&corpus);
        hasher.update(b"\n");
    } else {
        if omit_pkg_version {
            hasher.update(b"xiaohu-v3-shader-key-v3-noversion\n");
        } else {
            hasher.update(b"xiaohu-v3-shader-key-v2\n");
            hasher.update(pkg_version.as_bytes());
            hasher.update(b"\n");
        }

        for src in xiaohu_shader::sources() {
            hasher.update(src.as_bytes());
            hasher.update(b"\0");
        }
    }
    let bool_on = |x_key: &str, v_key: &str, default_on: bool| -> &'static str {
        let raw = get(x_key)
            .filter(|s| !s.is_empty())
            .or_else(|| get(v_key).filter(|s| !s.is_empty()));
        let on = match raw.as_deref() {
            Some("1") => true,
            Some("0") => false,
            _ => default_on,
        };
        if on { "1" } else { "0" }
    };

    // Normalized boolean switches so unset and explicit defaults produce the
    // exact same cache key. Hardware ray tracing uses the single policy
    // resolver so `shader-key`, `preload`, and `run` always agree.
    let hw_rt = match inputs {
        KeyInputs::Runtime => xiaohu_shader::emit::hw_rt(),
        KeyInputs::Requested(_) => requested_hw_rt(&get, ini.ray_tracing.as_deref()),
    };
    let hw_rt_val = if hw_rt { "1" } else { "0" };
    let user_zero_on = match inputs {
        KeyInputs::Runtime => xiaohu_shader::emit::nvidia_user_zero(),
        KeyInputs::Requested(_) => {
            // As in emit::env_var_os, only an absent primary falls through.
            let raw = get("XIAOHU_NVIDIA_USER_ZERO").or_else(|| get("VICTORY_NVIDIA_USER_ZERO"));
            let requested = xiaohu_shader::emit::parse_nvidia_user_zero_override(raw.as_deref());
            let nvidia = xiaohu_gpu::dxgi::selected_adapter()
                .is_some_and(|a| a.vendor_id == xiaohu_gpu::hwrt_policy::NVIDIA_VENDOR_ID);
            xiaohu_shader::emit::effective_nvidia_user_zero(nvidia, requested, words)
        }
    };
    let norm: &[(&str, &str)] = &[
        ("hw_rt", hw_rt_val),
        ("hw_rt_lift", bool_on("XIAOHU_HW_RT_LIFT", "VICTORY_HW_RT_LIFT", true)),
        ("hwrt_min_t", bool_on("XIAOHU_HWRT_MIN_T", "VICTORY_HWRT_MIN_T", true)),
        ("bvh_miss", bool_on("XIAOHU_BVH_MISS", "VICTORY_BVH_MISS", true)),
        (
            "amd_glass_prepass",
            if xiaohu_core::config::amd_glass_prepass_with(&get) { "1" } else { "0" },
        ),
        ("nvidia_user_zero", if user_zero_on { "1" } else { "0" }),
    ];
    for &(name, val) in norm {
        hasher.update(name.as_bytes());
        hasher.update(b"=");
        hasher.update(val.as_bytes());
        hasher.update(b"\n");
    }

    let optimizer = match &file_kv {
        Some(kv) => xiaohu_shader::emit::effective_shader_opt(
            kv.get("XIAOHU_SHADER_OPT").map(String::as_str),
            kv.get("XIAOHU_SHADER_HOIST").or_else(|| kv.get("VICTORY_SHADER_HOIST"))
                .map(std::ffi::OsStr::new),
        ),
        None => xiaohu_shader::emit::shader_opt(),
    };
    hasher.update(b"shader_opt=");
    hasher.update(&optimizer.to_le_bytes());
    hasher.update(b"\n");

    let sec_bias = match inputs {
        KeyInputs::Runtime => xiaohu_gpu::sampler::sec_bias_mode(),
        KeyInputs::Requested(_) => xiaohu_gpu::sampler::parse_sec_bias_mode_str(
            get("XIAOHU_SAMPLER_SEC_BIAS").as_deref(),
            get("VICTORY_SAMPLER_SEC_BIAS").as_deref(),
        ),
    };
    if let Some(mode) = sec_bias.cache_key() {
        hasher.update(b"sampler_sec_bias=");
        hasher.update(mode.as_bytes());
        hasher.update(b"\n");
    }

    let aniso_16 = match inputs {
        KeyInputs::Runtime => xiaohu_gpu::sampler::aniso_16(),
        KeyInputs::Requested(_) => ini.aniso_16(&get),
    };
    if aniso_16 {
        hasher.update(b"aniso_16=1\n");
    }

    let d16_s8_depth_bias = match inputs {
        KeyInputs::Runtime => xiaohu_gpu::pipeline::d16_s8_depth_bias(),
        KeyInputs::Requested(_) => xiaohu_gpu::sampler::parse_aniso_16_str(
            get("XIAOHU_D16_S8_DEPTH_BIAS").as_deref(),
            get("VICTORY_D16_S8_DEPTH_BIAS").as_deref(),
        ),
    };
    if d16_s8_depth_bias {
        hasher.update(b"d16_s8_depth_bias=1\n");
    }

    let early_depth_recover = match inputs {
        KeyInputs::Runtime => xiaohu_shader::emit::early_depth_recover(),
        KeyInputs::Requested(_) => xiaohu_shader::emit::parse_early_depth_recover(
            get("XIAOHU_EARLY_DEPTH_RECOVER").as_deref(),
            get("VICTORY_EARLY_DEPTH_RECOVER").as_deref(),
        ),
    };
    if early_depth_recover {
        hasher.update(b"early_depth_recover=1\n");
    }

    let sun_tile_pack = match inputs {
        KeyInputs::Runtime => xiaohu_shader::emit::sun_tile_pack(),
        KeyInputs::Requested(_) => {
            let raw = get("XIAOHU_SUN_TILE_PACK")
                .filter(|v| !v.trim().is_empty())
                .or_else(|| get("VICTORY_SUN_TILE_PACK").filter(|v| !v.trim().is_empty()));
            xiaohu_shader::emit::parse_sun_tile_pack(raw.as_deref())
        }
    };
    if sun_tile_pack {
        hasher.update(b"sun_tile_pack=1\n");
    }

    let direct_bindings = match inputs {
        KeyInputs::Runtime => xiaohu_shader::emit::startup_direct_bindings(),
        KeyInputs::Requested(_) => xiaohu_shader::emit::parse_direct_bindings(
            get("XIAOHU_DIRECT_BINDINGS").as_deref(),
            get("VICTORY_DIRECT_BINDINGS").as_deref(),
        ),
    };
    if let Some(mode) = direct_bindings.cache_key() {
        hasher.update(b"direct_bindings=");
        hasher.update(mode.as_bytes());
        hasher.update(b"\n");
    }

    let dxil_opt = match inputs {
        KeyInputs::Runtime => xiaohu_shader::emit::dxil_opt_key(),
        KeyInputs::Requested(_) => {
            let requested = xiaohu_shader::emit::parse_dxil_opt(
                get("XIAOHU_DXIL_OPT").as_deref(),
                get("VICTORY_DXIL_OPT").as_deref(),
            );
            let is_nvidia = xiaohu_gpu::dxgi::selected_adapter()
                .is_some_and(|a| a.vendor_id == xiaohu_gpu::hwrt_policy::NVIDIA_VENDOR_ID);
            xiaohu_shader::emit::dxil_opt_canonical(
                xiaohu_shader::emit::dxil_opt_effective_for(requested, is_nvidia),
            )
        }
    };
    if let Some(passes) = dxil_opt {
        hasher.update(b"dxil_opt=");
        hasher.update(passes.as_bytes());
        hasher.update(b"\n");
    }

    let shader_known_bits = match inputs {
        KeyInputs::Runtime => xiaohu_shader::emit::shader_known_bits(),
        KeyInputs::Requested(_) => xiaohu_shader::emit::parse_opt_in_flag(
            get("XIAOHU_SHADER_KNOWN_BITS").as_deref(),
            get("VICTORY_SHADER_KNOWN_BITS").as_deref(),
        ),
    };
    if shader_known_bits {
        hasher.update(b"shader_known_bits=1\n");
    }

    let shader_fp_clean = match inputs {
        KeyInputs::Runtime => xiaohu_shader::emit::shader_fp_clean(),
        KeyInputs::Requested(_) => xiaohu_shader::emit::parse_opt_in_flag(
            get("XIAOHU_SHADER_FP_CLEAN").as_deref(),
            get("VICTORY_SHADER_FP_CLEAN").as_deref(),
        ),
    };
    if shader_fp_clean {
        hasher.update(b"shader_fp_clean=1\n");
    }

    let shader_fp_class = match inputs {
        KeyInputs::Runtime => xiaohu_shader::emit::shader_fp_class(),
        KeyInputs::Requested(_) => xiaohu_shader::emit::parse_opt_in_flag(
            get("XIAOHU_SHADER_FP_CLASS").as_deref(),
            get("VICTORY_SHADER_FP_CLASS").as_deref(),
        ),
    };
    if shader_fp_class {
        hasher.update(b"shader_fp_class=1\n");
    }

    let mesh_fold = match inputs {
        KeyInputs::Runtime => xiaohu_shader::emit::mesh_fold_asked(),
        KeyInputs::Requested(_) => xiaohu_shader::emit::parse_opt_in_flag(
            get("XIAOHU_MESH_FOLD").as_deref(),
            get("VICTORY_MESH_FOLD").as_deref(),
        ),
    };
    if mesh_fold {
        hasher.update(b"mesh_fold=1\n");
    }

    let mesh_flat = match inputs {
        KeyInputs::Runtime => xiaohu_shader::emit::mesh_flat_asked(),
        KeyInputs::Requested(_) => xiaohu_core::switch::value_on(
            "XIAOHU_MESH_FLAT",
            get("XIAOHU_MESH_FLAT").as_deref().map(std::ffi::OsStr::new),
        ),
    };
    if mesh_flat {
        hasher.update(b"mesh_flat=1\n");
    }

    let shader_wave_uniform = match inputs {
        KeyInputs::Runtime => xiaohu_shader::emit::shader_wave_uniform(),
        KeyInputs::Requested(_) => xiaohu_shader::emit::parse_opt_in_flag(
            get("XIAOHU_SHADER_WAVE_UNIFORM").as_deref(),
            get("VICTORY_SHADER_WAVE_UNIFORM").as_deref(),
        ),
    };
    if shader_wave_uniform {
        hasher.update(b"shader_wave_uniform=1\n");
    }

    let shader_plain_branch = match inputs {
        KeyInputs::Runtime => xiaohu_shader::emit::shader_plain_branch(),
        KeyInputs::Requested(_) => {
            let raw = get("XIAOHU_SHADER_PLAIN_BRANCH")
                .filter(|v| !v.trim().is_empty())
                .or_else(|| get("VICTORY_SHADER_PLAIN_BRANCH"));
            let is_amd = xiaohu_gpu::dxgi::selected_adapter()
                .is_some_and(|a| a.vendor_id == 0x1002);
            xiaohu_shader::emit::parse_shader_plain_branch_for(
                raw.as_deref(),
                is_amd,
                xiaohu_gpu::on_wine(),
            )
        }
    };
    if shader_plain_branch {
        hasher.update(b"shader_plain_branch=1\n");
    }

    let committed_guard = match inputs {
        KeyInputs::Runtime => xiaohu_shader::emit::committed_guard_enabled(),
        KeyInputs::Requested(_) => {
            let raw = get("XIAOHU_COMMITTED_GUARD")
                .filter(|v| !v.trim().is_empty())
                .or_else(|| get("VICTORY_COMMITTED_GUARD"));
            let vendor = xiaohu_gpu::dxgi::selected_adapter().map(|a| a.vendor_id);
            let is_amd = vendor == Some(0x1002);
            let is_intel = vendor == Some(0x8086);
            xiaohu_shader::emit::parse_committed_guard_for(
                raw.as_deref(),
                is_intel,
                is_amd,
                xiaohu_gpu::on_wine(),
            )
        }
    };

    // Hashed only where a form is on, so the keys of other makers' cards stay as they were.
    let intel_group_forms = match inputs {
        KeyInputs::Runtime => {
            xiaohu_shader::emit::intel_forms()
                & (xiaohu_shader::emit::INTEL_EVERY_THREAD_WAITS | xiaohu_shader::emit::INTEL_MESH_FOLD)
        }
        KeyInputs::Requested(_) => {
            let either = |name: &str, alias: &str| {
                get(name).filter(|v| !v.trim().is_empty()).or_else(|| get(alias))
            };
            xiaohu_shader::emit::parse_intel_group_forms(
                either("XIAOHU_INTEL_EVERY_THREAD_WAITS", "VICTORY_INTEL_EVERY_THREAD_WAITS").as_deref(),
                either("XIAOHU_INTEL_MESH_FOLD", "VICTORY_INTEL_MESH_FOLD").as_deref(),
                xiaohu_gpu::dxgi::selected_adapter().is_some_and(|a| a.vendor_id == 0x8086),
            )
        }
    };
    if intel_group_forms != 0 {
        hasher.update(b"intel_group_forms=");
        hasher.update(&[intel_group_forms]);
        hasher.update(b"\n");
    }

    let extra_switches: &[&str] = &[
        "XIAOHU_LEAVE_OUT",
        "VICTORY_LEAVE_OUT",
        "XIAOHU_SKIP_PIPELINES",
        "VICTORY_SKIP_PIPELINES",
        // Not here: XIAOHU_NVIDIA_SHADOW_REPLACE / XIAOHU_FORCE_191ECAED. Every name of this list is
        // hashed even when unset, so a new name changes the key on every PC and the launcher would
        // say "shaders changed" to everyone after an update. Which build of that replacement is used
        // already reaches the key through the replacement digest below.
    ];
    // (A name that is neither here nor older than a release changes the key on every PC, set or
    // not, as the note above says.)
    let normalized_skip: &[&str] = &[
        "XIAOHU_SHIFT_WORDS",
        "XIAOHU_SHADER_OPT",
        "XIAOHU_HW_RT",
        "XIAOHU_HW_RT_LIFT",
        "XIAOHU_HWRT_MIN_T",
        "XIAOHU_BVH_MISS",
        "XIAOHU_NVIDIA_USER_ZERO",
        "VICTORY_NVIDIA_USER_ZERO",
        "XIAOHU_EARLY_DEPTH_RECOVER",
        "VICTORY_EARLY_DEPTH_RECOVER",
        "XIAOHU_SUN_TILE_PACK",
        "VICTORY_SUN_TILE_PACK",
        "XIAOHU_DIRECT_BINDINGS",
        "VICTORY_DIRECT_BINDINGS",
        "XIAOHU_DXIL_OPT",
        "VICTORY_DXIL_OPT",
        "XIAOHU_SHADER_KNOWN_BITS",
        "VICTORY_SHADER_KNOWN_BITS",
        "XIAOHU_SHADER_FP_CLEAN",
        "VICTORY_SHADER_FP_CLEAN",
        "XIAOHU_SHADER_FP_CLASS",
        "VICTORY_SHADER_FP_CLASS",
        "XIAOHU_SHADER_WAVE_UNIFORM",
        "VICTORY_SHADER_WAVE_UNIFORM",
        "XIAOHU_SHADER_PLAIN_BRANCH",
        "VICTORY_SHADER_PLAIN_BRANCH",
        "XIAOHU_USER_TABLE_HOT",
        "XIAOHU_MESH_FLAT",
    ];

    for &sw in xiaohu_shader::SWITCHES.iter().chain(extra_switches.iter()) {
        if normalized_skip.contains(&sw) {
            continue;
        }
        hasher.update(sw.as_bytes());
        hasher.update(b"=");
        if let Some(v) = get(sw) {
            hasher.update(v.as_bytes());
        }
        hasher.update(b"\n");
    }

    // Only where it is on: a name hashed when unset would change the key on every PC.
    if hot {
        hasher.update(b"user_table_hot=1\n");
    }
    let shift_words = get("XIAOHU_SHIFT_WORDS").is_some();
    if shift_words {
        hasher.update(b"shift_words=1\n");
    }
    if dense || shift_words {
        for hash in xiaohu_gpu::pipeline::visibility_program_hashes() {
            hasher.update(b"console-cull=");
            hasher.update(&hash.to_le_bytes());
        }
    }

    // Programs with list words of their own: nothing while they are off, or on another maker's card,
    // which does not take them.
    let list_words = xiaohu_gpu::shader_replace::list_words_of(
        ["XIAOHU_LIST_WORDS", "VICTORY_LIST_WORDS"]
            .into_iter()
            .find_map(|name| get(name).filter(|v| !v.is_empty()))
            .as_deref(),
    );
    let list_words_card = (list_words.replaced || list_words.translated)
        && xiaohu_gpu::dxgi::selected_adapter()
            .is_some_and(|a| a.vendor_id == xiaohu_gpu::hwrt_policy::NVIDIA_VENDOR_ID);
    // (the replacements' digest below is that of the ordinary builds in every process: the launcher
    // does not have the switch its settings file asks for)
    if list_words_card && list_words.replaced {
        hasher.update(b"replaced-list-words=");
        hasher.update(&xiaohu_gpu::shader_replace::list_words_files_digest());
    }
    if list_words_card && list_words.translated && user_zero_on && !dense {
        hasher.update(&xiaohu_gpu::pipeline::heavy_key());
        if hot_asked {
            hasher.update(b"heavy-user-table-hot=1\n");
        }
    }

    // Programs left out of the preparation while no ray hits anything. Like the
    // note above: a name that is always hashed would change every PC's key, so
    // this adds nothing unless something is left out.
    if let Some(part) = xiaohu_gpu::rayless_hits::key_part(
        get("XIAOHU_RAYLESS_HITS_SKIP").as_deref(),
        get("VICTORY_RAYLESS_HITS_SKIP").as_deref(),
        hw_rt,
        bool_on("XIAOHU_BVH_MISS", "VICTORY_BVH_MISS", true) == "1",
    ) {
        hasher.update(part.as_bytes());
    }
    // Mesh pipelines that only write depth, prepared with an empty pixel program: again nothing
    // where that is off.
    if let Some(part) = xiaohu_gpu::depth_pixel::key_part(
        get("XIAOHU_DEPTH_ONLY_PIXELS").as_deref(),
        get("VICTORY_DEPTH_ONLY_PIXELS").as_deref(),
    ) {
        hasher.update(part.as_bytes());
    }

    // Mix active `shader-replace/` contents (`.dxil`, `.views`, `.interface`)
    // so any replacement shader update invalidates `shader-key` and
    // `preloaded-keys.txt` on the very first launch.
    let _ = xiaohu_hle::modules::d3d12x::shader_replace::open();
    let replace_digest = xiaohu_hle::modules::d3d12x::shader_replace::digest_for_hw_rt_with_guard(
        hw_rt_val == "1",
        committed_guard,
    );
    hasher.update(b"shader_replace=");
    hasher.update(&replace_digest);
    hasher.update(b"\n");

    hasher.finalize().to_hex().to_string()
}

/// Appends a 64-hex lowercase key to `<pipelines_dir>/preloaded-keys.txt` if
/// not already recorded.
pub fn append_preloaded_key(pipelines_dir: &Path, key: &str) -> Result<()> {
    let low = key.trim().to_ascii_lowercase();
    if !is_hex64(&low) {
        return Ok(());
    }
    std::fs::create_dir_all(pipelines_dir)?;
    let path = pipelines_dir.join("preloaded-keys.txt");
    let mut keys: Vec<String> = Vec::new();
    if let Ok(text) = std::fs::read_to_string(&path) {
        for raw in text.lines() {
            let t = raw.trim().trim_start_matches('\u{feff}').to_ascii_lowercase();
            if is_hex64(&t) && !keys.iter().any(|k| k == &t) {
                keys.push(t);
            }
        }
    }
    if keys.iter().any(|k| k == &low) {
        return Ok(());
    }
    keys.push(low);
    let mut body = keys.join("\r\n");
    body.push_str("\r\n");
    write_atomic_text(&path, body.as_bytes())?;
    Ok(())
}

// All runtime stamp writers use the same key for the warmed list and its scope.
fn record_runtime_key(pipelines_dir: &Path) -> (String, Result<()>) {
    let key = runtime_shader_key();
    let result = append_preloaded_key(pipelines_dir, &key);
    (key, result)
}

/// Spawns a lightweight background thread during `run --execute` that stamps
/// `preloaded-keys.txt` the moment in-game startup shader warmup completes
/// (`warming_up()` transitions `true -> false`), so the launcher shows
/// `UP TO DATE` even if the user closes the window with X or crashes later.
/// When two-tier mode is off (`VICTORY_TWO_TIER=0`), also stamps `prebuild-state.txt`
/// as `scope=all` once startup warmup finishes. `pipelines_dir`: the folder this run keeps its pipelines in.
pub fn spawn_auto_stamp_after_warmup(pipelines_dir: PathBuf) {
    let menu_file = std::env::var_os("VICTORY_MENU_FILE")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let settings_file = menu_file.as_deref().and_then(|named| settings_file_in_use(Some(named)));
    let ini = IniRows::read(None, cleared_in(settings_file.as_deref()));
    // Guard against stamping an RT-ON key during an RT-OFF run (e.g. PLAY_16GB
    // overriding a saved VICTORY_HW_RT=1 in victory-settings.txt).
    let file_rt_on = settings_file
        .as_deref()
        .map(|path| read_settings_kv(path, BTreeMap::new()))
        .map_or_else(
            || xiaohu_hle::hwrt_policy::decision().enabled,
            |kv| requested_hw_rt(|key| kv.get(key).cloned(), ini.ray_tracing.as_deref()),
        );
    let runtime_rt_on = xiaohu_shader::emit::hw_rt();
    if file_rt_on != runtime_rt_on {
        return;
    }

    let _ = std::thread::Builder::new()
        .name("xiaohu-shader-stamp".into())
        .spawn(move || {
            // Wait up to 5 minutes for startup pipeline warmup to begin.
            let mut saw_hold = false;
            for _ in 0..1200 {
                if xiaohu_hle::modules::d3d12x::warming_up() {
                    saw_hold = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            if !saw_hold {
                return;
            }
            // Wait until startup pipeline warmup finishes.
            while xiaohu_hle::modules::d3d12x::warming_up() {
                std::thread::sleep(Duration::from_millis(250));
            }
            // Host-dependent translation defaults have been configured by warmup.
            let (key, result) = record_runtime_key(&pipelines_dir);
            if let Err(e) = result {
                tracing::warn!(error = %e, "shaders: could not auto-stamp preloaded-keys.txt");
            } else {
                tracing::info!(
                    hash = &key[..8],
                    "shaders: auto-stamped preloaded-keys.txt after in-game warmup"
                );
            }
            if !xiaohu_hle::modules::d3d12x::is_two_tier_enabled() {
                let probe = xiaohu_hle::modules::d3d12x::probe_cache(&pipelines_dir);
                let _ = write_prebuild_state(
                    &pipelines_dir,
                    &PrebuildState {
                        shader_key: key,
                        driver_stamp: probe.driver_stamp_hex,
                        scope: "all".to_owned(),
                        total: probe.listed_total,
                        built: probe.blob_count,
                        exe_version: env!("CARGO_PKG_VERSION").to_owned(),
                    },
                );
            }
        });
}

/// Returns the first value that is non-empty after trimming UTF-8 whitespace.
/// Non-UTF-8 values are kept verbatim when non-empty.
fn first_non_blank_os<'a>(
    primary: Option<&'a std::ffi::OsStr>,
    alias: Option<&'a std::ffi::OsStr>,
) -> Option<&'a std::ffi::OsStr> {
    let non_blank = |v: &&std::ffi::OsStr| v.to_str().map_or(!v.is_empty(), |s| !s.trim().is_empty());
    primary.filter(non_blank).or_else(|| alias.filter(non_blank))
}

fn env_os_non_blank(primary: &str, alias: &str) -> Option<std::ffi::OsString> {
    let p = std::env::var_os(primary);
    let a = std::env::var_os(alias);
    first_non_blank_os(p.as_deref(), a.as_deref()).map(std::ffi::OsStr::to_os_string)
}

fn preload_used_from_env(xiaohu: Option<&str>, victory: Option<&str>) -> bool {
    let chosen = xiaohu
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| victory.map(str::trim).filter(|v| !v.is_empty()));
    chosen == Some("1")
}

/// Runs `xiaohu preload`: compiles any missing cached D3D12 pipeline blobs from
/// `created-pipelines.bin` + `created-shaders.bin` (or directly from the title's
/// `shaders.rpf` when `XIAOHU_ARCHIVE_PRECOMPILE` is enabled) using stock
/// `HostPipeline`.
pub fn run(
    game_dir: Option<PathBuf>,
    jobs: Option<usize>,
    again: bool,
    used: bool,
    all: bool,
    cancel_file: Option<PathBuf>,
) -> Result<PreloadOutcome> {
    #[cfg(windows)]
    set_process_below_normal();
    let full_speed = xiaohu_hle::runtime::use_full_speed();
    tracing::info!(
        full_speed,
        "preload: Windows is asked not to slow this process down (XIAOHU_NO_ECOQOS=0 leaves it to Windows)"
    );
    // Until this function returns, on every path.
    let _keep_awake = crate::keepawake::while_preparing();
    // As `run` decides it: ray tracing or 16x filtering chosen in the F1 menu may stand in `settings.ini`
    // alone (a new folder), and every shader or pipeline is another one with it.
    let ini = IniRows::read(game_dir.as_deref(), xiaohu_core::config::settings_file_cleared_any);
    let _ = xiaohu_hle::hwrt_policy::init(ini.ray_tracing.as_deref());
    xiaohu_gpu::sampler::ask_aniso_16(ini.aniso_16(|key| requested_value(None, key)));
    let cache_dir = resolve_cache_dir()?;
    let shaders_dir = cache_dir.join("shaders");
    let pipelines_dir = pipelines_dir_in(&cache_dir, game_dir.as_deref());
    let listed_file = pipelines_dir.join("created-pipelines.bin");
    let archive_on = xiaohu_gpu::pipeline::archive_precompile();

    let used_only = if all {
        false
    } else if used {
        true
    } else {
        let xiaohu = std::env::var("XIAOHU_PRELOAD_USED").ok();
        let victory = std::env::var("VICTORY_PRELOAD_USED").ok();
        preload_used_from_env(xiaohu.as_deref(), victory.as_deref())
    };

    let drv_root = active_driver_cache_root(&cache_dir);
    let cache_free = free_disk_mb(&pipelines_dir);
    let drv_free = drv_root.as_deref().and_then(free_disk_mb);
    if archive_on {
        let drv_label = drv_root
            .as_deref()
            .map(drive_label)
            .unwrap_or_else(|| "Windows".to_owned());
        let cache_label = drive_label(&pipelines_dir);
        let drv_free_gb = drv_free.map(|m| m as f64 / 1024.0);
        let cache_free_gb = cache_free.map(|m| m as f64 / 1024.0);
        tracing::info!(
            driver_cache_drive = %drv_label,
            driver_cache_free_mb = drv_free.unwrap_or(0),
            app_cache_drive = %cache_label,
            app_cache_free_mb = cache_free.unwrap_or(0),
            used_only,
            "preload (XIAOHU_ARCHIVE_PRECOMPILE): optional offline shader preparation starting"
        );
        if drv_label.eq_ignore_ascii_case(&cache_label) {
            if let Some(gb) = drv_free_gb {
                println!(
                    "[preload] disk space on {drv_label} (driver + app shader cache): {gb:.1} GB free (needs about 2.5-4.0 GB; Ctrl+C cancels safely and keeps progress)."
                );
            }
        } else {
            if let Some(gb) = drv_free_gb {
                println!(
                    "[preload] driver shader cache drive {drv_label}: {gb:.1} GB free (needs about 1.5-2.5 GB)."
                );
            }
            if let Some(gb) = cache_free_gb {
                println!(
                    "[preload] Xiaohu shader cache drive {cache_label}: {gb:.1} GB free (needs about 1.0-1.5 GB; Ctrl+C cancels safely and keeps progress)."
                );
            }
        }
    }
    match assess_disk_space(cache_free, drv_free, used_only) {
        DiskSpaceAdvice::Ok => {}
        DiskSpaceAdvice::Warn(msg) => {
            println!("[preload] WARNING: {msg}");
        }
        DiskSpaceAdvice::TooLow(msg) => {
            eprintln!("[preload] ERROR: {msg}");
            anyhow::bail!("{msg}");
        }
    }

    #[cfg(windows)]
    {
        let own = crate::nvprofile::own_path();
        let own_exe = own
            .as_ref()
            .ok()
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::current_exe().ok());
        if let Some(read) = crate::nvprofile::startup_heap(own)
            && read.mb.is_none_or(|mb| mb <= 512)
        {
            let card_mb = xiaohu_gpu::dxgi::selected_adapter().map(|card| card.dedicated_vram_mb);
            let fix = crate::advisor::heap_fix_for_vram(own_exe.as_deref(), &read.target, card_mb);
            if !fix.is_empty() {
                let mb = read.mb.unwrap_or(512);
                tracing::info!(
                    heap_mb = mb,
                    target = ?read.target,
                    "preload: NVIDIA shader heap is <= 512 MiB"
                );
                println!(
                    "[preload] Advisory: NVIDIA shader heap is {mb} MiB (<= 512 MiB default)."
                );
                for line in fix {
                    println!("[preload] {line}");
                }
            }
        }
    }

    if std::env::var_os("XIAOHU_INTERNAL_PRELOAD_CHILD").is_some() {
        xiaohu_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;
        xiaohu_hle::modules::d3d12x::run_preload_child(shaders_dir)?;
        return Ok(PreloadOutcome::Completed);
    }
    // (Without the archive too: a child process of Intel's preparation is given it.)
    if let Some(dir) = game_dir {
        xiaohu_gpu::pipeline::set_game_dir(dir);
    } else if archive_on
        && let Ok(cfg) = xiaohu_core::Config::load()
        && let Some(dir) = cfg.game_dir
    {
        xiaohu_gpu::pipeline::set_game_dir(dir);
    }
    xiaohu_gpu::shader_cache::reuse_preload_entries(&shaders_dir);
    xiaohu_hle::modules::d3d12x::use_shader_cache(shaders_dir, pipelines_dir.clone());
    xiaohu_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;

    if !listed_file.is_file() && !archive_on {
        println!(
            "No pipeline list found yet ({}).",
            listed_file.display()
        );
        println!(
            "Launch the game once to the main menu so {} can record the title's pipelines, then Preload Shaders can warm or rebuild them anytime.",
            xiaohu_core::version::brand()
        );
        return Ok(PreloadOutcome::Completed);
    }

    xiaohu_loader::report_crashes();
    xiaohu_hle::modules::kernel::report_host_aborts();

    let cancel_flag = Arc::new(AtomicBool::new(false));
    #[cfg(windows)]
    install_ctrl_c_handler(Arc::clone(&cancel_flag));

    let checkpoint_dir = pipelines_dir.clone();
    let on_tier1_ready: Option<Arc<dyn Fn(usize, usize) + Send + Sync>> = if !used_only {
        Some(Arc::new(move |stage1_built: usize, stage1_total: usize| {
            let (checkpoint_key, _) = record_runtime_key(&checkpoint_dir);
            let probe = xiaohu_hle::modules::d3d12x::probe_cache(&checkpoint_dir);
            let _ = write_prebuild_state(
                &checkpoint_dir,
                &PrebuildState {
                    shader_key: checkpoint_key,
                    driver_stamp: probe.driver_stamp_hex,
                    scope: "used".to_owned(),
                    total: stage1_total,
                    built: stage1_built,
                    exe_version: env!("CARGO_PKG_VERSION").to_owned(),
                },
            );
        }))
    } else {
        None
    };

    let end = End { pipelines_dir: pipelines_dir.clone(), listed_file, used_only, again };
    let on_leave: Arc<dyn Fn(&xiaohu_hle::modules::d3d12x::PreloadReport) -> i32 + Send + Sync> = {
        let end = end.clone();
        Arc::new(move |report: &xiaohu_hle::modules::d3d12x::PreloadReport| match end.conclude(report) {
            Ok(PreloadOutcome::Completed) => 0,
            Ok(PreloadOutcome::Cancelled) => 130,
            Err(e) => {
                tracing::error!("preload: {e:#}");
                1
            }
        })
    };
    let report = xiaohu_hle::modules::d3d12x::preload_pipelines(
        xiaohu_hle::modules::d3d12x::PreloadOptions {
            jobs,
            force: again,
            used_only,
            cancel_file,
            cancel_flag: Some(cancel_flag),
            on_tier1_ready,
            on_leave: Some(on_leave),
        },
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    end.conclude(&report)
}

/// What the end of a preparation is told and stamped with.
#[derive(Clone)]
struct End {
    pipelines_dir: PathBuf,
    listed_file: PathBuf,
    used_only: bool,
    again: bool,
}

/// `println!` ends the program where nobody reads any more (the launcher was closed).
fn say(line: std::fmt::Arguments<'_>) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stdout(), "{line}");
}

impl End {
    fn conclude(&self, report: &xiaohu_hle::modules::d3d12x::PreloadReport) -> Result<PreloadOutcome> {
        let End { pipelines_dir, listed_file, used_only, again } = self;
        let (used_only, again) = (*used_only, *again);
        if report.total == 0 {
            say(format_args!(
                "Pipeline list {} had 0 entries to preload. Launch the game once to populate it.",
                listed_file.display()
            ));
            return Ok(PreloadOutcome::Completed);
        }

        if report.cancelled {
            say(format_args!(
                "[preload] cancelled after {:.1}s: kept {} cached + {} newly compiled pipelines on disk (of {} total; next start will resume).",
                report.elapsed_s, report.cached, report.compiled, report.total
            ));
            return Ok(PreloadOutcome::Cancelled);
        }

        say(format_args!(
            "Preload complete in {:.1}s: {} total ({} cached, {} compiled, {} failed).",
            report.elapsed_s, report.total, report.cached, report.compiled, report.failed
        ));
        if report.dedup_skipped > 0 {
            say(format_args!(
                "[preload] skipped {} duplicate pipelines sharing an identical driver blob.",
                report.dedup_skipped
            ));
        }
        if report.compiled == 0 && report.cached > 0 && !again {
            say(format_args!(
                "All listed pipelines are already cached on disk (pass --again after a GPU driver update to re-verify blobs)."
            ));
        }

        if report.failed > 0 && xiaohu_hle::modules::d3d12x::intel_preload_enabled() {
            anyhow::bail!("{} pipelines failed; partial cache retained for resume", report.failed);
        }
        let (key, _) = record_runtime_key(pipelines_dir);
        let probe = xiaohu_hle::modules::d3d12x::probe_cache(pipelines_dir);
        let _ = write_prebuild_state(
            pipelines_dir,
            &PrebuildState {
                shader_key: key,
                driver_stamp: probe.driver_stamp_hex,
                scope: if used_only { "used" } else { "all" }.to_owned(),
                total: report.total,
                built: report.cached + report.compiled,
                exe_version: env!("CARGO_PKG_VERSION").to_owned(),
            },
        );
        Ok(PreloadOutcome::Completed)
    }
}

/// Runs `xiaohu export-common`: regenerates a clean, sorted, deduplicated
/// `common-pipelines.txt` from one or more cache directories.
pub fn export_common(caches: Vec<PathBuf>, includes: Vec<PathBuf>, out: &Path) -> Result<()> {
    let dirs = if caches.is_empty() {
        vec![resolve_cache_dir()?]
    } else {
        caches
    };
    let (ng, nq, bytes) =
        xiaohu_hle::modules::d3d12x::export_common_pipelines(&dirs, &includes, out)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!(
        "Exported {}: {} graphics/mesh keys, {} quad-mask keys ({} bytes).",
        out.display(),
        ng,
        nq,
        bytes
    );
    Ok(())
}

/// Runs `xiaohu export-first-use`: builds a chronological, deduplicated
/// `first-use-pipelines.txt` manifest from one or more session cache folders.
pub fn export_first_use(caches: Vec<PathBuf>, includes: Vec<PathBuf>, out: &Path) -> Result<()> {
    let dirs = if caches.is_empty() {
        vec![resolve_cache_dir()?]
    } else {
        caches
    };
    let stats = xiaohu_gpu::pipeline::export_first_use_manifest(&dirs, &includes, out)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!(
        "Exported {}: {} draw keys, {} compute keys, {} quad-mask keys ({} bytes).",
        out.display(),
        stats.draws,
        stats.computes,
        stats.quads,
        stats.bytes
    );
    Ok(())
}

/// Runs `xiaohu export-archive-recipes`: builds a compact, deduplicated
/// `archive-pipelines.bin` (`XHARC001`) recipe table from one or more session
/// cache folders (`created-pipelines.bin`), containing only BLAKE3 shader
/// container hashes and standard D3D12 graphics state subobjects.
pub fn export_archive_recipes(caches: Vec<PathBuf>, out: &Path) -> Result<()> {
    let dirs = if caches.is_empty() {
        vec![resolve_cache_dir()?]
    } else {
        caches
    };
    let stats = xiaohu_gpu::pipeline::export_archive_recipes(&dirs, out)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    println!(
        "Exported {}: {} recipes, {} states, {} shader hashes ({} raw -> {} compressed bytes).",
        out.display(),
        stats.recipes,
        stats.states,
        stats.shaders,
        stats.raw_bytes,
        stats.compressed_bytes
    );
    Ok(())
}

/// Runs `xiaohu shader-key`: prints the deterministic 64-hex BLAKE3 fingerprint
/// of the shader translator sources, version, and normalized shader switches.
/// With `--probe-cache`, also reports v3 cache state, driver stamp, and disk headroom.
pub fn shader_key(
    settings_file: Option<&Path>,
    probe_cache: bool,
    explicit_keys: &std::collections::BTreeSet<String>,
) -> Result<()> {
    // Startup may already have loaded a different file from the one requested.
    let settings_file = settings_file_in_use(settings_file);
    let ini = IniRows::read(None, cleared_in(settings_file.as_deref()));
    let settings = settings_file.as_deref().map(|path| {
        let inherited = explicit_keys.iter()
            .filter_map(|k| std::env::var(k).ok().map(|v| (k.clone(), v)))
            .collect();
        read_settings_kv(path, inherited)
    });
    // As `run` does, before anything is keyed: what is counted in the cache below is named by whether rays are on. On
    // cards where they are on by themselves (RTX 50) no variable says so, and every shader built counted as none.
    // So is the list of warmed pipelines, by 16x filtering: asked without it, none counted as ready.
    ini.apply(
        settings.as_ref(),
        |on| {
            xiaohu_shader::emit::configure_hw_rt(on);
        },
        xiaohu_gpu::sampler::ask_aniso_16,
    );
    let hash = fingerprint_with_ini(KeyInputs::Requested(settings), &ini, env!("CARGO_PKG_VERSION"));
    println!("{hash}");

    if probe_cache
        && let Ok(cache_dir) = resolve_cache_dir()
    {
        let pipelines_dir = pipelines_dir_in(&cache_dir, None);
        let v3_listed = usize::from(pipelines_dir.join("created-pipelines.bin").is_file());
        let probe = xiaohu_hle::modules::d3d12x::probe_cache(&pipelines_dir);
        let state = read_prebuild_state(&pipelines_dir);
        let scope = effective_prebuild_scope(
            state.as_ref(),
            &hash,
            &probe.driver_stamp_hex,
            probe.blob_count,
            probe.driver_changed,
        );
        let common_est = xiaohu_hle::modules::d3d12x::common_key_count() + 2700;
        let common_target = if probe.listed_total > 0 {
            common_est.min(probe.listed_total)
        } else {
            common_est
        };
        let cache_free = free_disk_mb(&pipelines_dir).unwrap_or(0);
        let drv_free = active_driver_cache_root(&cache_dir)
            .and_then(|p| free_disk_mb(&p))
            .unwrap_or(0);

        println!("pipelines_dir={}", pipelines_dir.display());
        println!("v3_listed={v3_listed}");
        println!("v3_blobs={}", probe.blob_count);
        println!("legacy_hits={}", probe.blob_count);
        println!("driver_stamp={}", probe.driver_stamp_hex);
        println!("driver_changed={}", usize::from(probe.driver_changed));
        println!("prebuild_scope={scope}");
        println!("listed_total={}", probe.listed_total);
        println!("warm_count={}", probe.warm_count);
        println!("common_target={common_target}");
        println!("cache_free_mb={cache_free}");
        println!("driver_cache_free_mb={drv_free}");
    }

    Ok(())
}

/// Runs `xiaohu shader-digest-manifest`: prints `sources_digest`, merges
/// multiple per-profile `XSD1` manifests, or builds a verified `XSD1`
/// per-program output-digest manifest from `created-shaders.bin` for use with
/// `XIAOHU_SHADER_DIGEST_KEEP=1`.
pub fn build_shader_manifest(
    shaders_bin: Option<&Path>,
    out_path: Option<&Path>,
    include_quad: bool,
    jobs: Option<usize>,
    prev_sources_hex: Vec<String>,
    merge_inputs: Vec<PathBuf>,
    print_sources_digest: bool,
    sources_digest_of: Option<&Path>,
    card: Option<&str>,
    wide_heap: bool,
) -> Result<()> {
    if let Some(folder) = sources_digest_of {
        let digest = xiaohu_gpu::shader_cache::sources_digest_of_tree(folder).map_err(anyhow::Error::msg)?;
        println!("{}", digest.iter().map(|b| format!("{b:02x}")).collect::<String>());
        return Ok(());
    }
    if print_sources_digest {
        println!("{}", xiaohu_gpu::shader_cache::current_shader_sources_digest_hex());
        return Ok(());
    }
    let out_path = out_path.ok_or_else(|| {
        anyhow::anyhow!("--out <FILE> is required unless --print-sources-digest is passed")
    })?;
    if !merge_inputs.is_empty() {
        let stats = xiaohu_gpu::shader_cache::merge_manifest_files(&merge_inputs, out_path)
            .map_err(anyhow::Error::msg)?;
        println!(
            "shader-digest-manifest: merged inputs={} profiles={} entries={} prev_sources={} out={} bytes={}",
            stats.input_files,
            stats.profiles,
            stats.total_entries,
            stats.prev_sources,
            out_path.display(),
            stats.output_bytes,
        );
        return Ok(());
    }
    let mut prev_sources = Vec::with_capacity(prev_sources_hex.len());
    for raw in &prev_sources_hex {
        for tok in raw.split([',', ';']).filter(|t| !t.trim().is_empty()) {
            prev_sources.push(
                xiaohu_gpu::shader_cache::parse_hex32(tok).map_err(anyhow::Error::msg)?,
            );
        }
    }
    let card = card
        .map(xiaohu_gpu::shader_cache::HostCard::parse)
        .transpose()
        .map_err(anyhow::Error::msg)?;
    if card.is_none() && wide_heap {
        anyhow::bail!("--wide-heap needs --card");
    }
    // A list for another card is made with the translator as it ships: a switch
    // left over in this shell would make a list no player's PC matches.
    if card.is_some()
        && let Some(set) = xiaohu_shader::SWITCHES
            .iter()
            .find(|&&s| s != "XIAOHU_HW_RT" && std::env::var_os(s).is_some())
    {
        anyhow::bail!("--card needs a clean environment: {set} is set");
    }
    // Match `victory run` and `victory preload`: resolve hardware RT policy
    // (including RTX 50 defaults) and open `shader-replace/` before
    // `probe_view_limit()` so `hw_rt()` and 1M-vs-2M `view_heap_limit()` agree.
    let _ = xiaohu_hle::hwrt_policy::init(None);
    xiaohu_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;
    let source = match shaders_bin {
        Some(p) => p.to_path_buf(),
        None => resolve_cache_dir()?
            .join("pipelines")
            .join("created-shaders.bin"),
    };
    let workers = jobs.unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map_or(4, |n| n.get())
    });
    let started = std::time::Instant::now();
    let stats = xiaohu_gpu::shader_cache::build_manifest_from_shaders_file(
        &source,
        out_path,
        include_quad,
        workers,
        prev_sources,
        card,
        wide_heap,
    )
    .map_err(anyhow::Error::msg)?;
    println!(
        "shader-digest-manifest: profile={} facts=[{}] source={} out={} containers={} base_ok={} base_err={} quad_ok={} quad_err={} bytes={} elapsed_s={:.2}",
        stats.profile,
        stats.facts,
        source.display(),
        out_path.display(),
        stats.total_containers,
        stats.base_ok,
        stats.base_err,
        stats.quad_ok,
        stats.quad_err,
        stats.output_bytes,
        started.elapsed().as_secs_f64(),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xiaohu-preload-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn amd_glass_preload_key_uses_the_trimmed_override() {
        let dir = test_dir("glass");
        let file = dir.join("settings.env");
        let key = |value: &str| {
            std::fs::write(&file, format!("VICTORY_AMD_GLASS_PREPASS={value}\n")).unwrap();
            compute_shader_key(Some(&file))
        };
        assert_ne!(key("0"), key("1"));
        assert_eq!(key("1"), key("1 "));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Ray tracing chosen in `settings.ini` alone makes the key of ray tracing on, as the game's
    /// shaders are; a line in victory-settings.txt still wins, and an empty one puts the row back.
    #[test]
    fn readiness_key_takes_ray_tracing_from_settings_ini() {
        let dir = test_dir("ini-rt");
        let file = dir.join("settings.env");
        let key = |settings: &str, ini: Option<&str>| {
            std::fs::write(&file, settings).unwrap();
            let ini = IniRows { ray_tracing: ini.map(str::to_owned), ..IniRows::default() };
            fingerprint_with_ini(
                KeyInputs::Requested(Some(read_settings_kv(&file, BTreeMap::new()))),
                &ini,
                "1.0.0",
            )
        };
        let on = key("XIAOHU_HW_RT=1", None);
        let off = key("XIAOHU_HW_RT=0", None);
        assert_ne!(on, off);
        assert_eq!(key("XIAOHU_HW_RT=0", Some("on")), off);
        assert_eq!(key("", Some("on")), on);
        assert_eq!(key("", Some("off")), off);

        std::fs::write(&file, "XIAOHU_HW_RT=1\nVICTORY_HW_RT=\n").unwrap();
        assert!(cleared_in(Some(&file))(&HW_RT_KEYS));
        std::fs::write(&file, "VICTORY_HW_RT=\nVICTORY_HW_RT=1\n").unwrap();
        assert!(!cleared_in(Some(&file))(&HW_RT_KEYS));
        assert!(!cleared_in(Some(&dir.join("none.txt")))(&HW_RT_KEYS));
        assert!(!cleared_in(None)(&HW_RT_KEYS));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// 16x filtering chosen in the F1 menu and kept in `settings.ini` alone (a version unpacked into
    /// a new folder): the game makes its pipelines with it, so the status check and the preparation
    /// must name them so. Else "Shaders changed" stands there after every preparation.
    #[test]
    fn readiness_key_takes_16x_filtering_from_settings_ini() {
        let dir = test_dir("ini-aniso");
        let (file, ini) = (dir.join("settings.env"), dir.join("settings.ini"));
        let key = |settings: &str, row: &str| {
            std::fs::write(&file, settings).unwrap();
            std::fs::write(&ini, format!("[picture]\n{row}\n")).unwrap();
            let rows = IniRows::of(&ini, cleared_in(Some(&file)));
            fingerprint_with_ini(
                KeyInputs::Requested(Some(read_settings_kv(&file, BTreeMap::new()))),
                &rows,
                "1.0.0",
            )
        };
        let (on, off) = (key("XIAOHU_ANISO_16=1", ""), key("XIAOHU_ANISO_16=0", ""));
        assert_ne!(on, off);
        assert_eq!(key("", "aniso_16 = on ; sharper roads"), on);
        for row in ["", "aniso_16 = off", "aniso_16 = default"] {
            assert_eq!(key("", row), off, "{row}");
        }
        // A line goes over the row, and an empty one puts it back to its default.
        assert_eq!(key("VICTORY_ANISO_16=0", "aniso_16 = on"), off);
        assert_eq!(key("XIAOHU_ANISO_16=", "aniso_16 = on"), off);
        assert_eq!(key("XIAOHU_ANISO_16=1", "aniso_16 = off"), on);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The status check counts the warmed pipelines under the names the game gives them, so it
    /// runs with the same two choices.
    #[test]
    fn the_status_check_hands_both_rows_of_settings_ini_on() {
        let row = |word: &str| Some(word.to_owned());
        let handed = |settings: &[(&str, &str)], ini: IniRows| {
            let kv = settings.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect();
            let (mut rays, mut sixteen) = (None, None);
            ini.apply(Some(&kv), |on| rays = Some(on), |on| sixteen = Some(on));
            (rays, sixteen)
        };
        let ini = |rays: &str, sixteen: &str| IniRows { ray_tracing: row(rays), aniso_16: row(sixteen) };
        assert_eq!(handed(&[], ini("off", "on")), (Some(false), Some(true)));
        assert_eq!(handed(&[], ini("off", "default")), (Some(false), Some(false)));
        assert_eq!(handed(&[("XIAOHU_ANISO_16", "0")], ini("off", "on")).1, Some(false));
        assert_eq!(handed(&[("VICTORY_ANISO_16", "1")], IniRows::default()).1, Some(true));
    }

    #[test]
    fn the_status_check_decides_ray_tracing_as_a_start_does() {
        let kv = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect()
        };
        let on = |settings: &BTreeMap<String, String>, ini: Option<&str>| {
            requested_hw_rt(|key| requested_value(Some(settings), key), ini)
        };
        assert!(on(&kv(&[("XIAOHU_HW_RT", " 1 ")]), None));
        assert!(!on(&kv(&[("VICTORY_HW_RT", "0")]), Some("on")));
        assert!(on(&kv(&[]), Some("on")));
        assert!(!on(&kv(&[]), Some("off")));
        // Nothing chosen: the card's own default, whichever this PC has.
        assert_eq!(
            on(&kv(&[]), None),
            xiaohu_hle::hwrt_policy::resolve_with_overrides(None, None, None).enabled
        );
    }

    #[test]
    fn pipelines_are_looked_for_where_the_game_keeps_them() {
        let dir = test_dir("pipelines-dir");
        let cache = dir.join("cache");
        let (by_env, by_setting) = (dir.join("env"), dir.join("setting"));
        let setting = by_setting.to_str().unwrap();
        assert_eq!(pipelines_dir_from(&cache, None, None), cache.join("pipelines"));
        assert_eq!(pipelines_dir_from(&cache, None, Some("default")), cache.join("pipelines"));
        assert_eq!(pipelines_dir_from(&cache, None, Some(setting)), by_setting);
        assert_eq!(pipelines_dir_from(&cache, Some(by_env.as_os_str()), Some(setting)), by_env);
        // A folder that cannot be made (a file has its name): the cache's own, as in the game.
        std::fs::write(dir.join("file"), "").unwrap();
        assert_eq!(
            pipelines_dir_from(&cache, Some(dir.join("file").as_os_str()), None),
            cache.join("pipelines")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn readiness_key_tracks_effective_hoist_mask() {
        let dir = test_dir("hoist");
        let file = dir.join("settings.env");
        let key = |settings: &str| {
            std::fs::write(&file, settings).unwrap();
            fingerprint(KeyInputs::Requested(Some(read_settings_kv(&file, BTreeMap::new()))))
        };
        let off = key("");
        let on = key("XIAOHU_SHADER_HOIST=1");
        assert_ne!(off, on);
        assert_eq!(off, key("XIAOHU_SHADER_HOIST=0"));
        assert_eq!(off, key("XIAOHU_SHADER_HOIST=0\nVICTORY_SHADER_HOIST=1"));
        assert_eq!(on, key("VICTORY_SHADER_HOIST=yes"));
        assert_eq!(on, key("XIAOHU_SHADER_OPT=1279"));
        assert_eq!(on, key("XIAOHU_SHADER_HOIST=1\nXIAOHU_SHADER_HOIST= \nVICTORY_SHADER_HOIST=1"));
        assert_eq!(off, key("XIAOHU_SHADER_HOIST=0"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn readiness_key_changes_with_rayless_hits_only_while_they_are_left_out() {
        let dir = test_dir("rayless-hits");
        let file = dir.join("settings.env");
        let key = |settings: &str| {
            std::fs::write(&file, settings).unwrap();
            fingerprint(KeyInputs::Requested(Some(read_settings_kv(&file, BTreeMap::new()))))
        };
        let kept = key("XIAOHU_HW_RT=0\nXIAOHU_RAYLESS_HITS_SKIP=0");
        let left_out = key("XIAOHU_HW_RT=0\nXIAOHU_RAYLESS_HITS_SKIP=1");
        assert_ne!(kept, left_out);
        // Unset is one of the two, by the card.
        assert!([&kept, &left_out].contains(&&key("XIAOHU_HW_RT=0")));
        for skip in ["0", "1"] {
            assert_eq!(key("XIAOHU_HW_RT=1"), key(&format!("XIAOHU_HW_RT=1\nXIAOHU_RAYLESS_HITS_SKIP={skip}")));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn readiness_key_says_which_pipelines_have_the_empty_pixel_program() {
        let dir = test_dir("depth-only-pixels");
        let file = dir.join("settings.env");
        let key = |settings: &str| {
            std::fs::write(&file, settings).unwrap();
            fingerprint(KeyInputs::Requested(Some(read_settings_kv(&file, BTreeMap::new()))))
        };
        let off = key("XIAOHU_DEPTH_ONLY_PIXELS=0");
        let on = key("XIAOHU_DEPTH_ONLY_PIXELS=1");
        assert_ne!(off, on);
        assert_eq!(on, key("VICTORY_DEPTH_ONLY_PIXELS=1"));
        // Unset is one of the two, by the card.
        assert!([&off, &on].contains(&&key("")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn readiness_key_ignores_midframe_pacing_and_kept_cap() {
        let dir = test_dir("midframe-kept");
        let file = dir.join("settings.env");
        let key = |settings: &str| {
            std::fs::write(&file, settings).unwrap();
            fingerprint(KeyInputs::Requested(Some(read_settings_kv(&file, BTreeMap::new()))))
        };
        let base = key("");
        for (k, v) in [
            ("XIAOHU_FG_MIDPOINT_PACER", "1"),
            ("XIAOHU_FG_MIDPOINT_PACER", "0"),
            ("VICTORY_FG_MIDPOINT_PACER", "1"),
            ("VICTORY_FG_MIDPOINT_PACER", "0"),
            ("XIAOHU_KEPT_CAP_MB", "512"),
            ("XIAOHU_KEPT_CAP_MB", "0"),
            ("VICTORY_KEPT_CAP_MB", "512"),
            ("VICTORY_KEPT_CAP_MB", "0"),
            ("XIAOHU_ARCHIVE_PRECOMPILE", "1"),
            ("XIAOHU_ARCHIVE_PRECOMPILE", "0"),
            ("VICTORY_ARCHIVE_PRECOMPILE", "1"),
            ("VICTORY_ARCHIVE_PRECOMPILE", "0"),
            ("XIAOHU_FIRST_START", "1"),
            ("VICTORY_FIRST_START", "1"),
        ] {
            assert_eq!(key(&format!("{k}={v}")), base, "{k}={v} must not change readiness key");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn readiness_key_tracks_sampler_sec_bias() {
        let dir = test_dir("sampler-sec-bias");
        let file = dir.join("settings.env");
        let key = |settings: &str| {
            std::fs::write(&file, settings).unwrap();
            fingerprint(KeyInputs::Requested(Some(read_settings_kv(&file, BTreeMap::new()))))
        };
        let off = key("");
        let title = key("XIAOHU_SAMPLER_SEC_BIAS=title");
        let upscaler = key("XIAOHU_SAMPLER_SEC_BIAS=upscaler");
        assert_ne!(off, title);
        assert_ne!(off, upscaler);
        assert_ne!(title, upscaler);
        assert_eq!(off, key("XIAOHU_SAMPLER_SEC_BIAS=off"));
        assert_eq!(off, key("XIAOHU_SAMPLER_SEC_BIAS=0"));
        assert_eq!(off, key("VICTORY_SAMPLER_SEC_BIAS=off"));
        assert_eq!(off, key("XIAOHU_SAMPLER_SEC_BIAS=off\nVICTORY_SAMPLER_SEC_BIAS=title"));
        assert_eq!(title, key("VICTORY_SAMPLER_SEC_BIAS= TITLE "));
        assert_eq!(upscaler, key("VICTORY_SAMPLER_SEC_BIAS=upscaler"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn readiness_key_tracks_early_depth_recover() {
        let dir = test_dir("early-depth-recover");
        let file = dir.join("settings.env");
        let key = |settings: &str| {
            std::fs::write(&file, settings).unwrap();
            fingerprint(KeyInputs::Requested(Some(read_settings_kv(&file, BTreeMap::new()))))
        };
        let off = key("");
        let on = key("XIAOHU_EARLY_DEPTH_RECOVER=1");
        assert_ne!(off, on);
        assert_eq!(off, key("XIAOHU_EARLY_DEPTH_RECOVER=0"));
        assert_eq!(off, key("VICTORY_EARLY_DEPTH_RECOVER=off"));
        assert_eq!(
            off,
            key("XIAOHU_EARLY_DEPTH_RECOVER=0\nVICTORY_EARLY_DEPTH_RECOVER=1")
        );
        assert_eq!(on, key("VICTORY_EARLY_DEPTH_RECOVER=yes"));
        assert_eq!(
            on,
            key("XIAOHU_EARLY_DEPTH_RECOVER= \nVICTORY_EARLY_DEPTH_RECOVER=true")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn readiness_key_tracks_sun_tile_pack() {
        crate::agility::choose();
        let dir = test_dir("sun-tile-pack");
        let file = dir.join("settings.env");
        let key = |settings: &str| {
            std::fs::write(&file, settings).unwrap();
            fingerprint(KeyInputs::Requested(Some(read_settings_kv(&file, BTreeMap::new()))))
        };
        let off = key("");
        let on = key("XIAOHU_SUN_TILE_PACK=1");
        assert_ne!(off, on);
        assert_eq!(off, key("XIAOHU_SUN_TILE_PACK=0"));
        assert_eq!(off, key("XIAOHU_SUN_TILE_PACK=off"));
        assert_eq!(off, key("VICTORY_SUN_TILE_PACK=0"));
        assert_eq!(off, key("XIAOHU_SUN_TILE_PACK=0\nVICTORY_SUN_TILE_PACK=1"));
        assert_eq!(on, key("VICTORY_SUN_TILE_PACK=1"));
        assert_eq!(on, key("XIAOHU_SUN_TILE_PACK= on "));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn readiness_key_tracks_direct_bindings() {
        crate::agility::choose();
        let dir = test_dir("direct-bindings");
        let file = dir.join("settings.env");
        let key = |settings: &str| {
            std::fs::write(&file, settings).unwrap();
            fingerprint(KeyInputs::Requested(Some(read_settings_kv(&file, BTreeMap::new()))))
        };
        let off = key("");
        let a = key("XIAOHU_DIRECT_BINDINGS=a");
        let b = key("XIAOHU_DIRECT_BINDINGS=b");
        assert_ne!(off, a);
        assert_ne!(off, b);
        assert_ne!(a, b);
        assert_eq!(off, key("XIAOHU_DIRECT_BINDINGS=0"));
        assert_eq!(off, key("XIAOHU_DIRECT_BINDINGS=off"));
        assert_eq!(off, key("VICTORY_DIRECT_BINDINGS=0"));
        assert_eq!(off, key("XIAOHU_DIRECT_BINDINGS=0\nVICTORY_DIRECT_BINDINGS=b"));
        assert_eq!(a, key("VICTORY_DIRECT_BINDINGS= A "));
        assert_eq!(b, key("VICTORY_DIRECT_BINDINGS= B "));
        assert_eq!(b, key("XIAOHU_DIRECT_BINDINGS=1"));
        assert_eq!(b, key("XIAOHU_DIRECT_BINDINGS=on"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn readiness_key_tracks_dxil_opt() {
        crate::agility::choose();
        let dir = test_dir("dxil-opt");
        let file = dir.join("settings.env");
        let key = |settings: &str| {
            std::fs::write(&file, settings).unwrap();
            fingerprint(KeyInputs::Requested(Some(read_settings_kv(&file, BTreeMap::new()))))
        };
        let off = key("");
        let on = key("XIAOHU_DXIL_OPT=barriers");
        assert_ne!(off, on);
        assert_eq!(off, key("XIAOHU_DXIL_OPT=0"));
        assert_eq!(off, key("XIAOHU_DXIL_OPT=off"));
        assert_eq!(off, key("VICTORY_DXIL_OPT=none"));
        assert_eq!(off, key("XIAOHU_DXIL_OPT=0\nVICTORY_DXIL_OPT=barriers"));
        assert_eq!(on, key("VICTORY_DXIL_OPT=barriers"));
        assert_eq!(on, key("XIAOHU_DXIL_OPT= \nVICTORY_DXIL_OPT=BARRIERS"));
        let both = key("XIAOHU_DXIL_OPT=barriers,mul");
        assert_ne!(on, both);
        assert_eq!(both, key("XIAOHU_DXIL_OPT=mul,barriers"));
        let three = key("XIAOHU_DXIL_OPT=quad,barriers,mul");
        assert_ne!(both, three);
        let four = key("XIAOHU_DXIL_OPT=wave,quad,barriers,mul");
        let five = key("XIAOHU_DXIL_OPT=regs,wave,quad,barriers,mul");
        assert_ne!(four, five);
        assert_eq!(five, key("XIAOHU_DXIL_OPT=all"));
        // Independent from XIAOHU_DIRECT_BINDINGS: combining both differs from either alone.
        let direct_only = key("XIAOHU_DIRECT_BINDINGS=a");
        let direct_and_dxil = key("XIAOHU_DIRECT_BINDINGS=a\nXIAOHU_DXIL_OPT=all");
        assert_ne!(direct_and_dxil, direct_only);
        assert_ne!(direct_and_dxil, five);
        assert_eq!(direct_only, key("XIAOHU_DIRECT_BINDINGS=a\nXIAOHU_DXIL_OPT=off"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn readiness_key_uses_the_effective_user_layout() {
        let key = |dense: Option<&str>, words: Option<&str>| {
            let settings = [("XIAOHU_USER_DATA_DENSE", dense), ("XIAOHU_USER_TABLE_WORDS", words)]
                .into_iter()
                .filter_map(|(k, v)| v.map(|v| (k.to_owned(), v.to_owned())))
                .collect();
            fingerprint(KeyInputs::Requested(Some(settings)))
        };
        let off = key(None, None);
        assert_eq!(off, key(Some("off"), Some("1")));
        assert_eq!(off, key(None, Some("yes")));
        let dense = key(Some("1"), None);
        assert_ne!(off, dense);
        assert_eq!(dense, key(Some("true"), Some("0")));
        let words = key(Some("1"), Some("1"));
        assert_ne!(dense, words);
        assert_ne!(off, words);
        assert_eq!(words, key(Some("on"), Some("YES")));
    }

    /// The launcher's key of a settings file (its own process without the switch) is the one the game's
    /// process makes with the switch set.
    #[test]
    fn list_words_give_the_launcher_and_the_game_one_key() {
        const OUTPUT: &str = "XIAOHU_TEST_LIST_WORDS_KEY";
        if let Some(path) = std::env::var_os(OUTPUT) {
            std::fs::write(path, fingerprint(KeyInputs::Runtime)).unwrap();
            return;
        }
        let requested = |value: &str| {
            let kv = [("XIAOHU_LIST_WORDS", value), ("XIAOHU_NVIDIA_USER_ZERO", "1"), ("XIAOHU_HW_RT", "0")]
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect();
            fingerprint(KeyInputs::Requested(Some(kv)))
        };
        let dir = test_dir("list-words-key");
        let runtime = |value: &str| {
            let output = dir.join(format!("key-{value}"));
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "preload::tests::list_words_give_the_launcher_and_the_game_one_key"])
                .env(OUTPUT, &output)
                .env("XIAOHU_LIST_WORDS", value)
                .env("XIAOHU_NVIDIA_USER_ZERO", "1")
                .env("XIAOHU_HW_RT", "0")
                .output()
                .unwrap();
            assert!(child.status.success(), "{}", String::from_utf8_lossy(&child.stderr));
            std::fs::read_to_string(&output).unwrap()
        };
        assert_eq!(requested("1"), requested("on"));
        assert_eq!(requested("0"), requested(""));
        // What the switch adds is the same in both processes, whatever else their keys take in.
        let (off, on) = (requested("0") == runtime("0"), requested("1") == runtime("1"));
        assert_eq!(off, on, "the switch alone makes the two keys differ");
        let nvidia = xiaohu_gpu::dxgi::selected_adapter()
            .is_some_and(|a| a.vendor_id == xiaohu_gpu::hwrt_policy::NVIDIA_VENDOR_ID);
        assert_eq!(requested("0") != requested("replaced"), nvidia);
        assert_eq!(requested("0") != requested("translated"), nvidia);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Shift words change the key only where they do something: off however it is spelled, and
    /// with the binding promotion on, the key is the one without the switch. The switch's name
    /// is not hashed when it is off (that alone would tell every PC its shaders changed).
    #[test]
    fn readiness_key_names_shift_words_only_when_they_are_on() {
        let key = |settings: &[(&str, &str)]| {
            let settings = settings.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect();
            fingerprint(KeyInputs::Requested(Some(settings)))
        };
        let off = key(&[]);
        assert_eq!(off, key(&[("XIAOHU_SHIFT_WORDS", "0")]));
        assert_eq!(off, key(&[("XIAOHU_SHIFT_WORDS", " OFF ")]));
        let on = key(&[("XIAOHU_SHIFT_WORDS", "1")]);
        assert_ne!(off, on);
        assert_eq!(on, key(&[("XIAOHU_SHIFT_WORDS", "yes")]));
        let promoted = key(&[("XIAOHU_DIRECT_BINDINGS", "a")]);
        assert_eq!(promoted, key(&[("XIAOHU_DIRECT_BINDINGS", "a"), ("XIAOHU_SHIFT_WORDS", "1")]));
        // Every name the loop over the translator's switches takes is hashed even when unset:
        // this one has to be among those it leaves out.
        let source = include_str!("preload.rs");
        let left_out = source.split_once("let normalized_skip: &[&str] = &[").unwrap().1.split_once("];").unwrap().0;
        assert!(left_out.contains("\"XIAOHU_SHIFT_WORDS\""));
    }

    #[test]
    fn runtime_stamp_uses_process_shader_overrides() {
        const OUTPUT: &str = "XIAOHU_TEST_RUNTIME_STAMP_OUTPUT";
        if let Some(output) = std::env::var_os(OUTPUT) {
            let dir = PathBuf::from(output);
            let file = PathBuf::from(std::env::var_os("VICTORY_MENU_FILE").unwrap());
            let keys = std::env::vars().map(|(k, _)| k).collect();
            shader_key(Some(&file), false, &keys).unwrap();
            let (key, result) = record_runtime_key(&dir);
            result.unwrap();
            assert_eq!(std::fs::read_to_string(dir.join("preloaded-keys.txt")).unwrap().trim(), key);
            return;
        }
        let dir = test_dir("runtime-stamp");
        let file = dir.join("settings.env");
        std::fs::write(&file, "XIAOHU_NVIDIA_USER_ZERO=0\nXIAOHU_SHADER_HOIST=0").unwrap();
        let stamp = |user_zero: &str, hoist: &str, layout: &str| {
            let output = dir.join(format!("stamp-{user_zero}-{hoist}-{layout}"));
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "preload::tests::runtime_stamp_uses_process_shader_overrides", "--nocapture"])
                .env(OUTPUT, &output)
                .env("XIAOHU_HW_RT", "0")
                .env("VICTORY_MENU_FILE", &file)
                .env("XIAOHU_NVIDIA_USER_ZERO", user_zero)
                .env("XIAOHU_USER_DATA_DENSE", layout)
                .env("XIAOHU_USER_TABLE_WORDS", layout)
                .env_remove("XIAOHU_SHADER_OPT")
                .env("XIAOHU_SHADER_HOIST", hoist)
                .output().unwrap();
            assert!(child.status.success(), "{}", String::from_utf8_lossy(&child.stderr));
            let stamp = std::fs::read_to_string(output.join("preloaded-keys.txt")).unwrap();
            assert!(String::from_utf8_lossy(&child.stdout).split_whitespace().any(|word| word == stamp.trim()));
            stamp
        };
        let baseline = stamp("0", "0", "0");
        let zero = stamp("1", "0", "0");
        assert_ne!(baseline, zero);
        assert_ne!(baseline, stamp("0", "1", "0"));
        let words = stamp("1", "0", "1");
        assert_ne!(zero, words);
        assert_eq!(words, stamp("1", "0", "yes"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn prebuild_state_round_trip_and_no_downgrade() {
        let dir = test_dir("state");
        let key = "a".repeat(64);
        let drv = "b".repeat(64);
        let st_all = PrebuildState {
            shader_key: key.clone(),
            driver_stamp: drv.clone(),
            scope: "all".to_owned(),
            total: 80_000,
            built: 80_000,
            exe_version: "0.1.0".to_owned(),
        };
        write_prebuild_state(&dir, &st_all).unwrap();
        let read_back = read_prebuild_state(&dir).unwrap();
        assert_eq!(read_back, st_all);

        // Attempting to write "used" for the same key + driver must not downgrade "all".
        let st_used = PrebuildState {
            scope: "used".to_owned(),
            total: 7_500,
            built: 7_500,
            ..st_all.clone()
        };
        write_prebuild_state(&dir, &st_used).unwrap();
        assert_eq!(read_prebuild_state(&dir).unwrap().scope, "all");

        // Changing driver or shader key invalidates effective scope.
        assert_eq!(
            effective_prebuild_scope(Some(&st_all), &key, &drv, 1000, false),
            "all"
        );

        // Corrupt/truncated/empty prebuild-state.txt returns None without failing.
        std::fs::write(dir.join(PREBUILD_STATE_FILE), b"").unwrap();
        assert_eq!(read_prebuild_state(&dir), None);
        std::fs::write(dir.join(PREBUILD_STATE_FILE), b"shader_key=truncated\n").unwrap();
        assert_eq!(read_prebuild_state(&dir), None);

        // Failed atomic write (destination is a directory) preserves destination
        // and leaves zero `.tmp` siblings behind.
        let blocked = dir.join("blocked-stamp.txt");
        std::fs::create_dir(&blocked).unwrap();
        assert!(write_atomic_text(&blocked, b"payload").is_err());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
        assert_eq!(
            effective_prebuild_scope(Some(&st_all), &"c".repeat(64), &drv, 1000, false),
            "none"
        );
        assert_eq!(
            effective_prebuild_scope(Some(&st_all), &key, &"d".repeat(64), 1000, false),
            "none"
        );
        assert_eq!(
            effective_prebuild_scope(Some(&st_all), &key, &drv, 1000, true),
            "none"
        );
        assert_eq!(
            effective_prebuild_scope(Some(&st_all), &key, &drv, 0, false),
            "none"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_space_assessment_warns_and_blocks_plainly() {
        assert_eq!(assess_disk_space(Some(20_000), Some(20_000), false), DiskSpaceAdvice::Ok);
        assert!(matches!(
            assess_disk_space(Some(4_000), Some(20_000), false),
            DiskSpaceAdvice::Warn(_)
        ));
        assert!(matches!(
            assess_disk_space(Some(1_000), Some(20_000), false),
            DiskSpaceAdvice::TooLow(_)
        ));
        assert!(matches!(
            assess_disk_space(Some(20_000), Some(1_000), false),
            DiskSpaceAdvice::TooLow(_)
        ));
        assert_eq!(assess_disk_space(Some(2_000), Some(2_000), true), DiskSpaceAdvice::Ok);
        assert!(matches!(
            assess_disk_space(Some(300), Some(2_000), true),
            DiskSpaceAdvice::TooLow(_)
        ));
    }

    #[test]
    fn blank_preload_env_overrides_fall_through_to_alias() {
        use std::ffi::OsStr;
        use xiaohu_core::config::{PipelinesFrom, pipelines_override};

        // Whitespace XIAOHU_PIPELINE_CACHE_DIR falls through to VICTORY_PIPELINE_CACHE_DIR.
        let picked = first_non_blank_os(Some(OsStr::new("   ")), Some(OsStr::new(r"D:\pipes")));
        assert_eq!(
            pipelines_override(picked, None),
            Some((PathBuf::from(r"D:\pipes"), PipelinesFrom::Env))
        );
        // Blank primary and alias both fall through to None.
        assert_eq!(first_non_blank_os(Some(OsStr::new(" \t")), Some(OsStr::new(""))), None);
        // Correctly-set primary still wins over alias.
        assert_eq!(
            first_non_blank_os(Some(OsStr::new(r"D:\primary")), Some(OsStr::new(r"D:\alias"))),
            Some(OsStr::new(r"D:\primary"))
        );

        // Blank XIAOHU_PRELOAD_USED falls through to VICTORY_PRELOAD_USED; explicit XIAOHU_ wins.
        assert!(preload_used_from_env(Some("  "), Some("1")));
        assert!(preload_used_from_env(Some(""), Some(" 1 ")));
        assert!(!preload_used_from_env(Some("0"), Some("1")));
        assert!(preload_used_from_env(Some(" 1 "), Some("0")));
        assert!(!preload_used_from_env(None, None));
        assert!(!preload_used_from_env(Some("  "), Some("  ")));
    }

    #[test]
    fn a_card_no_list_is_made_for_goes_by_the_translators_sources() {
        assert!(!digest_list_covers(Some(0x8086)));
        assert!(xiaohu_gpu::shader_cache::digest_manifest::HostCard::parse("intel").is_err());
        for vendor in [Some(0x10de), Some(0x1002), None] {
            assert!(digest_list_covers(vendor));
        }
    }

    #[test]
    fn warm_map_carry_omits_pkg_version_from_shader_key() {
        let dir = test_dir("warm-map-carry-version");
        let file = dir.join("settings.env");
        let key_for = |settings: &str, pkg_ver: &str| {
            std::fs::write(&file, settings).unwrap();
            fingerprint_with_version(
                KeyInputs::Requested(Some(read_settings_kv(&file, BTreeMap::new()))),
                pkg_ver,
            )
        };

        // Both switches off: the package version still changes the v2 shader key, as before.
        let off = "XIAOHU_WARM_MAP_CARRY=0\nXIAOHU_SHADER_DIGEST_KEEP=0";
        assert_ne!(key_for(off, "3.3.9"), key_for(off, "3.4.0"));
        assert_eq!(
            key_for(off, "3.3.9"),
            key_for("VICTORY_WARM_MAP_CARRY=off\nVICTORY_SHADER_DIGEST_KEEP=no", "3.3.9")
        );

        // Off by default, and a word that is no answer leaves them so, as in the game. The one
        // follows the other.
        assert_eq!(key_for("", "3.3.9"), key_for(off, "3.3.9"));
        assert_eq!(key_for("XIAOHU_WARM_MAP_CARRY=maybe", "3.3.9"), key_for(off, "3.3.9"));
        assert_eq!(
            key_for("XIAOHU_SHADER_DIGEST_KEEP=1", "3.3.9"),
            key_for("XIAOHU_WARM_MAP_CARRY=1", "3.4.0")
        );

        // Switch ON (either XIAOHU_ or VICTORY_ alias): package version is omitted so
        // non-shader updates keep the exact same shader key.
        let v339 = key_for("XIAOHU_WARM_MAP_CARRY=1", "3.3.9");
        let v340 = key_for("XIAOHU_WARM_MAP_CARRY=1", "3.4.0");
        let v341_alias = key_for("VICTORY_WARM_MAP_CARRY=yes", "3.4.1");
        let scoped_339 = key_for("XIAOHU_CACHE_KEY_SCOPED=1", "3.3.9");
        let scoped_340 = key_for("VICTORY_CACHE_KEY_SCOPED=on", "3.4.0");
        assert_eq!(v339, v340);
        assert_eq!(v339, v341_alias);
        assert_eq!(v339, scoped_339);
        assert_eq!(v339, scoped_340);
        assert_eq!(
            key_for(off, "3.3.9"),
            key_for(&format!("{off}\nXIAOHU_CACHE_KEY_SCOPED=0"), "3.3.9")
        );
        // Domain-separated from v2 versioned key.
        assert_ne!(v339, key_for(off, "3.3.9"));
        // Real shader translation switches still invalidate the key.
        let hoist_on = key_for("XIAOHU_WARM_MAP_CARRY=1\nXIAOHU_SHADER_HOIST=1", "3.4.0");
        assert_ne!(v340, hoist_on);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn shader_digest_keep_uses_verified_corpus_digest_for_shader_key() {
        use xiaohu_gpu::shader_cache::digest_manifest::{
            DigestEntry, DigestManifest, DigestProfile, current_translator_sources_digest,
            encode_manifest,
        };

        let dir = test_dir("shader-digest-keep-key");
        let file = dir.join("settings.env");
        let manifest_path = dir.join("shader-digests.bin");
        let manifest_changed = dir.join("shader-digests-changed.bin");
        let manifest_stale = dir.join("shader-digests-stale.bin");

        let mk_manifest = |sources_digest: [u8; 32], digest_byte: u8| {
            let mut entries = vec![DigestEntry {
                container_hash: [0x11u8; 32],
                base_digest: Some([digest_byte; 16]),
                quad_digest: None,
            }];
            entries.sort_unstable_by_key(|e| e.container_hash);
            encode_manifest(&DigestManifest {
                sources_digest,
                prev_sources: Vec::new(),
                profiles: vec![DigestProfile {
                    settings_digest: [0x22u8; 32],
                    entries,
                }],
            })
            .unwrap()
        };

        let current_src = current_translator_sources_digest();
        std::fs::write(&manifest_path, mk_manifest(current_src, 0xAA)).unwrap();
        std::fs::write(&manifest_changed, mk_manifest(current_src, 0xBB)).unwrap();
        std::fs::write(&manifest_stale, mk_manifest([0x99u8; 32], 0xAA)).unwrap();

        let key_for = |settings: &str, pkg_ver: &str| {
            std::fs::write(&file, settings).unwrap();
            fingerprint_with_version(
                KeyInputs::Requested(Some(read_settings_kv(&file, BTreeMap::new()))),
                pkg_ver,
            )
        };

        // Switch OFF ignores manifest completely.
        assert_eq!(
            key_for("", "3.4.3"),
            key_for(
                &format!(
                    "XIAOHU_SHADER_DIGEST_KEEP=0\nXIAOHU_SHADER_DIGEST_MANIFEST={}",
                    manifest_path.display()
                ),
                "3.4.3"
            )
        );

        // Verified manifest matching current build uses v4-digest key independent of pkg_version.
        let k_v1 = key_for(
            &format!(
                "XIAOHU_SHADER_DIGEST_KEEP=1\nXIAOHU_SHADER_DIGEST_MANIFEST={}",
                manifest_path.display()
            ),
            "3.4.3",
        );
        let k_v2 = key_for(
            &format!(
                "XIAOHU_SHADER_DIGEST_KEEP=1\nXIAOHU_SHADER_DIGEST_MANIFEST={}",
                manifest_path.display()
            ),
            "3.4.5",
        );
        assert_eq!(k_v1, k_v2);

        // With dense off, asking for list words must not discard the verified manifest.
        assert_eq!(k_v1, key_for(
            &format!(
                "XIAOHU_SHADER_DIGEST_KEEP=1\nXIAOHU_SHADER_DIGEST_MANIFEST={}\nXIAOHU_USER_DATA_DENSE=0\nXIAOHU_USER_TABLE_WORDS=1",
                manifest_path.display()
            ),
            "3.4.3",
        ));

        // Nothing set, or a clear no: off, and no manifest counts.
        let manifest = format!("XIAOHU_SHADER_DIGEST_MANIFEST={}", manifest_path.display());
        assert_ne!(key_for(&manifest, "3.4.3"), k_v1);
        assert_eq!(
            key_for(&manifest, "3.4.3"),
            key_for(&format!("XIAOHU_SHADER_DIGEST_KEEP=0\n{manifest}"), "3.4.3")
        );

        // Any output digest change in the manifest invalidates the key.
        let k_changed = key_for(
            &format!(
                "XIAOHU_SHADER_DIGEST_KEEP=1\nXIAOHU_SHADER_DIGEST_MANIFEST={}",
                manifest_changed.display()
            ),
            "3.4.5",
        );
        assert_ne!(k_v1, k_changed);

        // Stale manifest (mismatched sources_digest) falls back to source-keyed v3-noversion.
        let k_stale = key_for(
            &format!(
                "XIAOHU_SHADER_DIGEST_KEEP=1\nXIAOHU_SHADER_DIGEST_MANIFEST={}",
                manifest_stale.display()
            ),
            "3.4.5",
        );
        let k_scoped = key_for("XIAOHU_CACHE_KEY_SCOPED=1", "3.4.5");
        assert_eq!(k_stale, k_scoped);
        assert_ne!(k_stale, k_v1);

        // What the launcher sets on every PC is the default: still the manifest's key.
        let digest_on = format!(
            "XIAOHU_SHADER_DIGEST_KEEP=1\nXIAOHU_SHADER_DIGEST_MANIFEST={}",
            manifest_path.display()
        );
        let k_launcher = key_for(&format!("{digest_on}\nVICTORY_NAN_SCRUB=1"), "3.4.5");
        let k_launcher_next = key_for(&format!("{digest_on}\nVICTORY_NAN_SCRUB=1"), "3.4.6");
        assert_eq!(k_launcher, k_launcher_next);
        let k_no_manifest = key_for("XIAOHU_CACHE_KEY_SCOPED=1\nVICTORY_NAN_SCRUB=1", "3.4.5");
        assert_ne!(k_launcher, k_no_manifest);
        // Another value is no default: keyed by the sources.
        assert_eq!(
            key_for(&format!("{digest_on}\nVICTORY_NAN_SCRUB=0"), "3.4.5"),
            key_for("XIAOHU_CACHE_KEY_SCOPED=1\nVICTORY_NAN_SCRUB=0", "3.4.5")
        );

        // Custom experimental translator switch falls back to source-keyed v3-noversion.
        let k_custom = key_for(
            &format!(
                "XIAOHU_SHADER_DIGEST_KEEP=1\nXIAOHU_SHADER_DIGEST_MANIFEST={}\nXIAOHU_DERIV_LANES=1",
                manifest_path.display()
            ),
            "3.4.5",
        );
        let k_custom_scoped = key_for("XIAOHU_CACHE_KEY_SCOPED=1\nXIAOHU_DERIV_LANES=1", "3.4.5");
        assert_eq!(k_custom, k_custom_scoped);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn driver_cache_root_honors_nv_dxcache_override_and_drive_label() {
        let cache = PathBuf::from(r"E:\cache");
        let local = Some(PathBuf::from(r"C:\Users\player\AppData\Local"));
        assert_eq!(
            driver_cache_root_for(&cache, None, local.clone()),
            local
        );
        assert_eq!(
            driver_cache_root_for(&cache, Some("  "), local.clone()),
            local
        );
        assert_eq!(
            driver_cache_root_for(&cache, Some("auto"), local.clone()),
            Some(cache.join("nv-dxcache"))
        );
        assert_eq!(
            driver_cache_root_for(&cache, Some(" AUTO "), local.clone()),
            Some(cache.join("nv-dxcache"))
        );
        assert_eq!(
            driver_cache_root_for(&cache, Some(r"D:\NvCache"), local),
            Some(PathBuf::from(r"D:\NvCache"))
        );
        assert_eq!(drive_label(Path::new(r"c:\Users\player\AppData\Local")), "C:");
        assert_eq!(drive_label(Path::new(r"\\?\e:\vt\cache\pipelines")), "E:");
    }
}
