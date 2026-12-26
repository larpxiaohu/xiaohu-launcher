//! Xiaohu configuration: user paths and `victory-settings.txt` compatibility.
//!
//! Resolution order for each path:
//! 1. `XIAOHU_*` environment variable
//! 2. `VICTORY_*` environment variable alias (from process env or `victory-settings.txt`)
//! 3. Xiaohu v3 defaults under `VICTORY_HOME` (or `%LOCALAPPDATA%\victory`):
//!    - `data_dir`  -> `<home>\data` (100% compatible with Xiaohu v2.3 saves)
//!    - `cache_dir` -> `<home>\cache-v3` (cleanly separated from v2.3 cache)
//!    - `logs_dir`  -> `<home>\logs` (`xiaohu-v3-*.log`)

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::policy::{ROOT_MARKER, ensure_outside_repo, is_within};

/// Whether an opt-in (default-off) flag is enabled: `1`, `on`, `true`, or `yes`
/// after trimming ASCII whitespace.
pub fn flag_on_default_off(value: Option<&OsStr>) -> bool {
    value
        .and_then(|v| v.to_str())
        .map(str::trim)
        .is_some_and(|v| {
            v == "1"
                || v.eq_ignore_ascii_case("on")
                || v.eq_ignore_ascii_case("true")
                || v.eq_ignore_ascii_case("yes")
        })
}

/// Name of the Xiaohu v2.3 / v3 settings file loaded at startup.
pub const SETTINGS_FILE_NAME: &str = "victory-settings.txt";

/// Resolve the glass prepass override for both pipeline selection and preload readiness.
pub fn amd_glass_prepass_with(get: impl Fn(&str) -> Option<String>) -> bool {
    ["XIAOHU_AMD_GLASS_PREPASS", "VICTORY_AMD_GLASS_PREPASS"]
        .into_iter()
        .filter_map(get)
        .find(|value| !value.trim().is_empty())
        .is_some_and(|value| value.trim() == "1")
}

pub fn amd_glass_prepass() -> bool {
    amd_glass_prepass_with(|key| std::env::var(key).ok())
}

#[derive(Debug, Default, Clone)]
pub struct Config {
    /// The user's dump of the title (`XIAOHU_GAME_DIR` / `VICTORY_GAME_DIR`).
    pub game_dir: Option<PathBuf>,
    /// Preferred root for all derived data (`XIAOHU_CACHE_DIR` / `VICTORY_CACHE_DIR`).
    /// Always outside the repository when used. Defaults to `<home>/cache-v3`,
    /// or `<game>.xiaohu-cache` when `XIAOHU_CACHE_ON_GAME_VOLUME=1` on Windows
    /// and `<home>/cache-v3` does not already hold a cache.
    pub cache_dir: PathBuf,
    /// Per-user cache root to fall back to when `cache_dir` is the opt-in
    /// game-volume path and cannot be created or written. Decided at load:
    /// `None` by default, when `XIAOHU_CACHE_DIR` chose the cache, when an
    /// existing per-user cache was kept, or off Windows.
    pub cache_fallback: Option<PathBuf>,
    /// What titles write and must keep, persistent local storage
    /// (`XIAOHU_DATA_DIR` / `VICTORY_DATA_DIR`). Never inside the cache, which
    /// may be deleted at any time. Defaults to `<home>/data` for full Xiaohu
    /// v2.3 save compatibility.
    pub data_dir: PathBuf,
    /// Directory for Xiaohu v3 run logs (`XIAOHU_LOGS_DIR` / `VICTORY_LOGS_DIR`).
    /// Defaults to `<home>/logs`.
    pub logs_dir: PathBuf,
}

impl Config {
    /// Loads configuration from the environment (honoring both `XIAOHU_*` and
    /// `VICTORY_*` aliases).
    pub fn load() -> Result<Self> {
        #[cfg(any(test, feature = "test-support"))]
        {
            let home = crate::test_home::require("Config::load");
            Self::load_with(|k| match k {
                "VICTORY_HOME" => Some(home.clone().into_os_string()),
                _ => None,
            })
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            Self::load_with(|k| std::env::var_os(k))
        }
    }

    fn load_with(env: impl Fn(&str) -> Option<OsString>) -> Result<Self> {
        let env_path = |primary: &str, alias: &str| {
            env(primary)
                .and_then(|v| env_path_value(&v))
                .or_else(|| env(alias).and_then(|v| env_path_value(&v)))
        };
        let game_dir = env_path("XIAOHU_GAME_DIR", "VICTORY_GAME_DIR")
            .as_deref()
            .map(absolute_root)
            .transpose()?;
        let explicit_cache = env_path("XIAOHU_CACHE_DIR", "VICTORY_CACHE_DIR");
        let on_game_volume = cache_on_game_volume_with(&env);
        let (cache_dir, cache_fallback) = match explicit_cache {
            Some(path) => (path, None),
            None => {
                let user_cache = default_dir_with("cache-v3", &env)?;
                resolve_default_cache_dir(game_dir.as_deref(), user_cache, on_game_volume)
            }
        };
        let cache_dir = absolute_root(&cache_dir)?;
        let cache_fallback = cache_fallback.as_deref().map(absolute_root).transpose()?;
        let data_dir = absolute_root(
            &env_path("XIAOHU_DATA_DIR", "VICTORY_DATA_DIR")
                .map_or_else(|| default_dir_with("data", &env), Ok)?,
        )?;
        let logs_dir = absolute_root(
            &env_path("XIAOHU_LOGS_DIR", "VICTORY_LOGS_DIR")
                .map_or_else(|| default_dir_with("logs", &env), Ok)?,
        )?;
        if is_within(&data_dir, &cache_dir)? {
            anyhow::bail!(
                "data_dir ({}) must not be the cache_dir ({}) or inside it: the cache may be \
                 deleted at any time",
                data_dir.display(),
                cache_dir.display()
            );
        }
        if let Some(ref fallback) = cache_fallback
            && is_within(&data_dir, fallback)?
        {
            anyhow::bail!(
                "data_dir ({}) must not be the fallback cache_dir ({}) or inside it: the cache \
                 may be deleted at any time",
                data_dir.display(),
                fallback.display()
            );
        }
        Ok(Config {
            game_dir,
            cache_dir,
            cache_fallback,
            data_dir,
            logs_dir,
        })
    }

    /// Returns `<cache>/<sub>`, creating it on first use, after checking that
    /// it is outside the source tree. Uses only what `load` recorded; falls
    /// back to `cache_fallback` when the opt-in game-volume root is unavailable.
    pub fn cache_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir_with_fallback(&self.cache_dir, self.cache_fallback.as_deref(), sub)
    }

    /// Returns `<data>/<sub>`, creating it, after checking that it is outside the source tree.
    pub fn data_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir(&self.data_dir, sub)
    }

    /// Returns the effective cache root without creating any directory,
    /// falling back when the opt-in game-volume root is blocked or unwritable.
    pub fn effective_cache_dir(&self) -> &Path {
        match self.cache_fallback.as_deref() {
            Some(fallback) if can_use_dir(&self.cache_dir).is_err() => fallback,
            _ => &self.cache_dir,
        }
    }

    /// Returns the effective `<cache>/<sub>` folder that [`Self::cache_subdir`]
    /// would open, checking writability without creating any directory.
    pub fn effective_cache_subdir(&self, sub: &str) -> PathBuf {
        let preferred = self.cache_dir.join(sub);
        match self.cache_fallback.as_deref() {
            Some(fallback) if can_use_dir(&preferred).is_err() => fallback.join(sub),
            _ => preferred,
        }
    }
}

fn absolute_root(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).with_context(|| format!("resolving {}", path.display()))
}

fn subdir(root: &Path, sub: &str) -> Result<PathBuf> {
    let dir = root.join(sub);
    ensure_outside_repo(&dir)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// Creates a cache subdirectory, falling back when the preferred root is
/// inside the source tree, cannot be created, or cannot be written to.
fn subdir_with_fallback(root: &Path, fallback: Option<&Path>, sub: &str) -> Result<PathBuf> {
    let Some(fallback) = fallback else {
        return subdir(root, sub);
    };
    let error = match subdir(root, sub).and_then(|dir| probe_writable(&dir).map(|()| dir)) {
        Ok(dir) => return Ok(dir),
        Err(error) => error,
    };
    tracing::warn!(
        cache_dir = %root.display(),
        fallback = %fallback.display(),
        error = %format!("{error:#}"),
        "game-volume cache is unavailable; using the per-user cache"
    );
    subdir(fallback, sub)
}

/// Creates and removes a unique probe file in `dir` (`File::create_new`),
/// ensuring an existing folder is actually writable without ever touching an
/// existing file or hardlink.
fn probe_writable(dir: &Path) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut taken = std::io::Error::from(std::io::ErrorKind::AlreadyExists);
    for _ in 0..8 {
        let name = format!(
            ".xiaohu-write-probe-{}-{stamp:x}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Relaxed)
        );
        let probe = dir.join(name);
        match std::fs::File::create_new(&probe) {
            Ok(file) => {
                drop(file);
                if let Err(error) = std::fs::remove_file(&probe) {
                    tracing::warn!(
                        probe = %probe.display(),
                        %error,
                        "the cache folder's write probe was not removed"
                    );
                }
                return Ok(());
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => taken = error,
            Err(error) => return Err(error).with_context(|| format!("writing to {}", dir.display())),
        }
    }
    Err(taken).with_context(|| format!("writing to {}: every probe name taken", dir.display()))
}

/// Checks whether `dir` is outside the source tree and usable (already a
/// writable directory, or missing under a writable directory) without creating
/// any directory.
fn can_use_dir(dir: &Path) -> Result<()> {
    ensure_outside_repo(dir)?;
    match std::fs::symlink_metadata(dir) {
        Ok(_) => {
            let meta = std::fs::metadata(dir)
                .with_context(|| format!("inspecting {}", dir.display()))?;
            anyhow::ensure!(meta.is_dir(), "{} is not a directory", dir.display());
            probe_writable(dir)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let mut cur = dir.parent();
            while let Some(parent) = cur {
                match std::fs::symlink_metadata(parent) {
                    Ok(_) => {
                        let meta = std::fs::metadata(parent)
                            .with_context(|| format!("inspecting {}", parent.display()))?;
                        anyhow::ensure!(meta.is_dir(), "{} is not a directory", parent.display());
                        return probe_writable(parent);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        cur = parent.parent();
                    }
                    Err(e) => {
                        return Err(e).with_context(|| format!("inspecting {}", parent.display()));
                    }
                }
            }
            Err(err).with_context(|| format!("finding parent of {}", dir.display()))
        }
        Err(err) => Err(err).with_context(|| format!("inspecting {}", dir.display())),
    }
}

/// Whether `XIAOHU_CACHE_ON_GAME_VOLUME` (alias `VICTORY_CACHE_ON_GAME_VOLUME`)
/// opts in to placing new Windows caches on the game volume. Default OFF.
fn cache_on_game_volume_with(env: impl Fn(&str) -> Option<OsString>) -> bool {
    let non_empty = |v: &OsString| v.to_str().is_none_or(|s| !s.trim().is_empty());
    let raw = env("XIAOHU_CACHE_ON_GAME_VOLUME")
        .filter(non_empty)
        .or_else(|| env("VICTORY_CACHE_ON_GAME_VOLUME").filter(non_empty));
    flag_on_default_off(raw.as_deref())
}

/// Returns `true` when `dir` already exists and holds cached data (any file
/// inside `dir`, or any non-empty cache subdirectory such as `shaders` or
/// `pipelines`). Used to keep existing per-user caches intact instead of
/// forcing a shader rebuild when `XIAOHU_CACHE_ON_GAME_VOLUME` is enabled.
fn holds_existing_cache(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() {
            return true;
        }
        if ft.is_dir()
            && std::fs::read_dir(&path)
                .ok()
                .and_then(|mut it| it.next())
                .is_some()
        {
            return true;
        }
    }
    false
}

/// Resolves the default derived-data root when `XIAOHU_CACHE_DIR` is unset.
///
/// By default (`on_game_volume == false`), returns `(user_cache, None)` —
/// preserving `%LOCALAPPDATA%\victory\cache-v3` unchanged.
///
/// When `on_game_volume == true` on Windows:
/// - If `user_cache` already holds an existing cache, keeps `(user_cache, None)`
///   so players never rebuild existing shaders.
/// - Otherwise, when `game_dir` is an existing directory and its sibling
///   `<game>.xiaohu-cache` is outside the source tree, returns
///   `(candidate, Some(user_cache))` without creating the folder yet.
fn resolve_default_cache_dir(
    game_dir: Option<&Path>,
    user_cache: PathBuf,
    on_game_volume: bool,
) -> (PathBuf, Option<PathBuf>) {
    #[cfg(not(windows))]
    let _ = (game_dir, on_game_volume);

    #[cfg(windows)]
    if on_game_volume {
        if holds_existing_cache(&user_cache) {
            tracing::info!(
                cache_dir = %user_cache.display(),
                "XIAOHU_CACHE_ON_GAME_VOLUME=1: keeping existing per-user cache"
            );
            return (user_cache, None);
        }
        if let Some(game_dir) = game_dir.filter(|p| p.is_dir())
            && let Some(candidate) = game_cache_dir(game_dir)
        {
            match ensure_outside_repo(&candidate) {
                Ok(()) => return (candidate, Some(user_cache)),
                Err(error) => tracing::warn!(
                    game_dir = %game_dir.display(),
                    cache_dir = %candidate.display(),
                    %error,
                    "game-volume cache is unavailable; using the per-user cache"
                ),
            }
        }
    }

    (user_cache, None)
}

/// A cache sibling named after the game directory, outside the game files.
#[cfg(windows)]
fn game_cache_dir(game_dir: &Path) -> Option<PathBuf> {
    // Resolve junctions/symlinks so the sibling cache follows the volume that actually holds the game.
    let game_dir = std::fs::canonicalize(game_dir).ok()?;
    let name = game_dir.file_name()?.to_string_lossy();
    Some(game_dir.with_file_name(format!("{name}.xiaohu-cache")))
}

/// What asked for a pipelines folder other than `<cache>/pipelines`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelinesFrom {
    /// `XIAOHU_PIPELINE_CACHE_DIR` / `VICTORY_PIPELINE_CACHE_DIR`.
    Env,
    /// `pipeline_cache_dir` in the title's settings file.
    Settings,
}

/// The pipelines folder asked for and what asked: the environment's
/// (`XIAOHU_PIPELINE_CACHE_DIR` / `VICTORY_PIPELINE_CACHE_DIR`) before the
/// settings file's (`pipeline_cache_dir`). An empty value, or `default` in
/// the file, asks for none: `<cache>/pipelines` is then the folder.
pub fn pipelines_override(env: Option<&OsStr>, setting: Option<&str>) -> Option<(PathBuf, PipelinesFrom)> {
    // Surrounding spaces and quotes go, as cmd keeps them (`set X="D:\a b"`);
    // a value that is no Unicode is taken as it is.
    let env = env.map(|v| v.to_str().map_or(v, |s| OsStr::new(unquoted(s))));
    if let Some(dir) = env.filter(|v| !v.is_empty()) {
        return Some((PathBuf::from(dir), PipelinesFrom::Env));
    }
    let dir = setting
        .map(unquoted)
        .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("default"))?;
    Some((PathBuf::from(dir), PipelinesFrom::Settings))
}

fn unquoted(value: &str) -> &str {
    value.trim().trim_matches('"').trim()
}

/// The path variable `name` as [`Config::load`] reads it ([`env_path_value`]):
/// `None` when unset, or empty once its spaces and quotes are gone.
pub fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).and_then(|v| env_path_value(&v))
}

/// An environment value as a path: surrounding spaces and quotes go, as cmd
/// keeps them (`set XIAOHU_CACHE_DIR="D:\my cache"`); a value that is no
/// Unicode is taken as it is. Empty after that, as unset.
fn env_path_value(v: &OsStr) -> Option<PathBuf> {
    let v = v.to_str().map_or(v, |s| OsStr::new(unquoted(s)));
    if v.is_empty() { None } else { Some(PathBuf::from(v)) }
}

/// A non-negative decimal integer, saturating at `u128::MAX`: a positive
/// value past the width is still an enormous value (callers cap it to
/// their own bound), not malformed input. Malformed (empty, negative,
/// non-digit) reads as `None`, so the caller falls back to its default.
/// Surrounding whitespace and one leading `+` go, as elsewhere.
pub fn parse_saturating_u128(raw: &str) -> Option<u128> {
    let v = raw.trim();
    let v = v.strip_prefix('+').unwrap_or(v);
    if v.is_empty() {
        return None;
    }
    let mut acc: u128 = 0;
    for b in v.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        acc = acc.saturating_mul(10).saturating_add(u128::from(b - b'0'));
    }
    Some(acc)
}

/// Returns `dir` as an absolute path, creating it, after checking that it is
/// outside the source tree and writable: a cache folder kept elsewhere than
/// under the cache's root.
pub fn cache_dir_at(dir: &Path) -> Result<PathBuf> {
    let dir = absolute_root(dir)?;
    ensure_outside_repo(&dir)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    probe_writable(&dir)?;
    Ok(dir)
}

/// Resolves `dir` as an absolute path and verifies it is outside the source
/// tree and usable without creating any directory.
pub fn cache_dir_usable(dir: &Path) -> Result<PathBuf> {
    let dir = absolute_root(dir)?;
    can_use_dir(&dir)?;
    Ok(dir)
}

/// Explicit Xiaohu/Victory home folder when `VICTORY_HOME` (or `XIAOHU_HOME`) is set.
pub fn home_override() -> Option<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    {
        crate::test_home::current()
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        home_override_with(|k| std::env::var_os(k))
    }
}

fn home_override_with(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    env("XIAOHU_HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| env("VICTORY_HOME").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

/// `%LOCALAPPDATA%\victory` (elsewhere `$XDG_CACHE_HOME/victory` or
/// `$HOME/.cache/victory`), or the folder named by `VICTORY_HOME` / `XIAOHU_HOME`.
pub fn home_dir() -> Result<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    {
        Ok(crate::test_home::require("home_dir"))
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        home_dir_with(|k| std::env::var_os(k))
    }
}

fn home_dir_with(env: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf> {
    if let Some(home) = home_override_with(&env) {
        return Ok(home);
    }
    let base = default_base(
        env("LOCALAPPDATA").as_deref(),
        env("XDG_CACHE_HOME").as_deref(),
        env("HOME").as_deref(),
    )
    .context(
        "cannot determine a user directory; set VICTORY_HOME or XIAOHU_CACHE_DIR and XIAOHU_DATA_DIR",
    )?;
    Ok(base.join("victory"))
}

/// The folder [`home_dir_with`] is under: `LOCALAPPDATA`, else
/// `XDG_CACHE_HOME`, else `.cache` in `HOME`. A value that is empty or not
/// absolute is as unset (the XDG base directory rule), so the folders are
/// never made relative to whatever folder xiaohu was started in.
fn default_base(
    local: Option<&OsStr>,
    xdg: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    let absolute = |v: Option<&OsStr>| v.map(PathBuf::from).filter(|p| p.is_absolute());
    absolute(local)
        .or_else(|| absolute(xdg))
        .or_else(|| absolute(home).map(|h| h.join(".cache")))
}

fn default_dir_with(name: &str, env: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf> {
    Ok(home_dir_with(env)?.join(name))
}

/// Summary of startup `victory-settings.txt` loading and `VICTORY_*` -> `XIAOHU_*` aliasing.
#[derive(Debug, Default, Clone)]
pub struct SettingsLoadReport {
    /// The `victory-settings.txt` file that was loaded, if any.
    pub file: Option<PathBuf>,
    /// Number of valid `KEY=VALUE` lines parsed from the settings file.
    pub file_entries: usize,
    /// Number of environment variables populated (without overriding explicit process env).
    pub env_applied: usize,
    /// Keys that were already set (non-empty) in the process environment before startup loading.
    pub explicit_env_keys: BTreeSet<String>,
    /// Keys populated from `victory-settings.txt` (including aliases derived from it).
    pub file_applied_keys: BTreeSet<String>,
    /// Unknown / non-`VICTORY_*`/`XIAOHU_*` `key = value` keys ignored in `victory-settings.txt`.
    pub ignored_keys: Vec<String>,
}

/// Where an active environment variable's value originated at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvSource {
    /// Not set (built-in default).
    Default,
    /// Loaded from `victory-settings.txt` (saved by F1 menu or edited by the user).
    SettingsFile,
    /// Already present in the process environment or passed by the launcher / CLI.
    EnvOrLauncher,
    /// Forced by an automatic or CLI hardware profile (8/10 GB VRAM or 16 GB RAM).
    Profile,
}

impl EnvSource {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::SettingsFile => "F1 menu / settings.ini",
            Self::EnvOrLauncher => "environment / launcher",
            Self::Profile => "forced by profile",
        }
    }
}

#[derive(Default)]
struct StartupSources {
    loaded_file: Option<PathBuf>,
    explicit_env_keys: BTreeSet<String>,
    file_applied_keys: BTreeSet<String>,
    cleared_file_keys: BTreeSet<String>,
    profile_keys: BTreeSet<String>,
    ignored_keys: Vec<String>,
    /// What the start set in the environment: the file's lines, and names taken over from other names.
    applied: BTreeMap<String, String>,
}

static STARTUP_SOURCES: std::sync::Mutex<Option<StartupSources>> = std::sync::Mutex::new(None);

/// Returns the `victory-settings.txt` path loaded at startup, if any.
pub fn loaded_settings_file() -> Option<PathBuf> {
    let guard = STARTUP_SOURCES.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().and_then(|s| s.loaded_file.clone())
}

/// Computes the set of keys whose last entry in `victory-settings.txt` was
/// explicitly empty (`KEY=`), meaning the player reset that setting to default.
pub fn cleared_settings_keys(file_entries: &[(String, String)]) -> BTreeSet<String> {
    let mut cleared = BTreeSet::new();
    for (k, v) in file_entries {
        let upper = k.to_ascii_uppercase();
        if v.trim().is_empty() {
            cleared.insert(upper);
        } else {
            cleared.remove(&upper);
        }
    }
    cleared
}

/// Returns whether any key in `keys` was explicitly cleared (`KEY=`) in
/// `victory-settings.txt` at startup.
pub fn settings_file_cleared_any(keys: &[&str]) -> bool {
    let guard = STARTUP_SOURCES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = guard.as_ref() else {
        return false;
    };
    keys.iter()
        .any(|k| s.cleared_file_keys.contains(&k.to_ascii_uppercase()))
}

/// Records keys forced by a startup hardware profile (e.g. 8/10 GB VRAM or 16 GB RAM).
pub fn record_profile_env_keys(keys: impl IntoIterator<Item = String>) {
    let mut guard = STARTUP_SOURCES.lock().unwrap_or_else(|e| e.into_inner());
    let s = guard.get_or_insert_with(StartupSources::default);
    s.profile_keys.extend(keys);
}

/// Returns the startup source for `key`, checking whether it is currently set non-empty.
pub fn env_source(key: &str) -> EnvSource {
    let is_set = std::env::var_os(key).is_some_and(|v| !v.to_string_lossy().trim().is_empty());
    if !is_set {
        return EnvSource::Default;
    }
    let guard = STARTUP_SOURCES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = guard.as_ref() else {
        return EnvSource::EnvOrLauncher;
    };
    if s.profile_keys.contains(key) {
        EnvSource::Profile
    } else if s.explicit_env_keys.contains(key) {
        EnvSource::EnvOrLauncher
    } else if s.file_applied_keys.contains(key) {
        EnvSource::SettingsFile
    } else {
        EnvSource::EnvOrLauncher
    }
}

/// Returns the startup source for the first non-empty key in `keys`, or [`EnvSource::Default`].
pub fn env_source_any(keys: &[&str]) -> EnvSource {
    for &k in keys {
        if std::env::var_os(k).is_some_and(|v| !v.to_string_lossy().trim().is_empty()) {
            return env_source(k);
        }
    }
    EnvSource::Default
}

/// Returns unknown keys ignored while parsing `victory-settings.txt` at startup.
pub fn startup_ignored_settings_keys() -> Vec<String> {
    let guard = STARTUP_SOURCES.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().map_or_else(Vec::new, |s| s.ignored_keys.clone())
}

/// Returns any `key = value` keys in `victory-settings.txt` that are not valid
/// `VICTORY_*` / `XIAOHU_*` settings keys (e.g. a misspelled key or a `settings.ini`
/// key placed in `victory-settings.txt` by mistake). Paths are never returned.
pub fn parse_ignored_settings_keys(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.strip_prefix('\u{FEFF}').unwrap_or(text).lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with(';')
            || (trimmed.starts_with('[') && trimmed.ends_with(']'))
        {
            continue;
        }
        let Some((raw_k, _)) = trimmed.split_once('=') else {
            continue;
        };
        let k = raw_k.trim();
        if k.is_empty() || is_settings_key(k) {
            continue;
        }
        // Reject path-like or suspicious keys so no path can ever leak through key names.
        if k.contains('\\') || k.contains('/') || k.contains(':') || k.len() > 64 {
            continue;
        }
        if k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
            && !out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(k))
        {
            out.push(k.to_owned());
        }
    }
    out
}

/// Decodes raw bytes of `victory-settings.txt` into a UTF-8 `String`:
/// UTF-16LE / UTF-16BE when a matching BOM is present (e.g. PowerShell 5.1 `>`
/// or Notepad Unicode), otherwise UTF-8 with lossy replacement for any stray
/// non-UTF-8 byte (e.g. an accented ANSI comment), and strips any leading BOM.
pub fn decode_settings_bytes(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], word: fn([u8; 2]) -> u16| -> String {
        let words = rest.chunks_exact(2).map(|c| word([c[0], c[1]]));
        char::decode_utf16(words)
            .map(|c| c.unwrap_or('\u{FFFD}'))
            .collect()
    };
    let text = match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    };
    match text.strip_prefix('\u{FEFF}') {
        Some(rest) => rest.to_owned(),
        None => text,
    }
}

/// Reads `victory-settings.txt` using [`decode_settings_bytes`], retrying
/// briefly on transient Windows antivirus/scanner sharing locks and returning
/// real I/O errors (such as `NotFound` or permission errors) untouched so
/// callers never mistake a read failure for an empty file.
pub fn read_settings_text(path: &Path) -> std::io::Result<String> {
    let bytes = crate::host_files::read_held(path, crate::host_files::SHORT_WAITS_MS)?;
    Ok(decode_settings_bytes(&bytes))
}

/// Parses `KEY=VALUE` lines from `victory-settings.txt`.
///
/// Strips an optional UTF-8 BOM, skips blank lines and `#`/`;` comments, trims
/// surrounding whitespace (and optional matching quotes around values), and
/// accepts `VICTORY_*` and `XIAOHU_*` keys (case-insensitive, normalized to
/// uppercase).
pub fn parse_settings_file(text: &str) -> Vec<(String, String)> {
    text.strip_prefix('\u{FEFF}')
        .unwrap_or(text)
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                return None;
            }
            let (raw_k, raw_v) = trimmed.split_once('=')?;
            let k = raw_k.trim();
            if !is_settings_key(k) {
                return None;
            }
            let v = unquote(raw_v.trim());
            Some((k.to_ascii_uppercase(), v.to_owned()))
        })
        .collect()
}

fn is_settings_key(k: &str) -> bool {
    let upper_prefix = k.is_ascii() && k.len() >= 7
        && (k[..7].eq_ignore_ascii_case("XIAOHU_")
            || (k.len() >= 8 && k[..8].eq_ignore_ascii_case("VICTORY_")));
    upper_prefix
        && k.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn unquote(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"'))
            || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

/// Candidate locations for `victory-settings.txt`, in priority order:
/// 1. Explicit `VICTORY_SETTINGS_FILE` / `XIAOHU_SETTINGS_FILE` / `VICTORY_MENU_FILE`
/// 2. Beside the executable (`<exe_dir>/victory-settings.txt`)
/// 3. Parent of the executable folder (`<exe_dir>/../victory-settings.txt`)
/// 4. Current working directory and enclosing repo root (if any)
/// 5. Xiaohu home directory (`%LOCALAPPDATA%\victory\victory-settings.txt`)
pub fn candidate_settings_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !out.contains(&p) {
            out.push(p);
        }
    };

    for var in ["XIAOHU_SETTINGS_FILE", "VICTORY_SETTINGS_FILE", "VICTORY_MENU_FILE"] {
        if let Some(p) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            push_unique(PathBuf::from(p));
        }
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        push_unique(exe_dir.join(SETTINGS_FILE_NAME));
        if let Some(parent) = exe_dir.parent() {
            push_unique(parent.join(SETTINGS_FILE_NAME));
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        push_unique(cwd.join(SETTINGS_FILE_NAME));
        for anc in cwd.ancestors().skip(1) {
            if anc.join(ROOT_MARKER).is_file()
                || anc.join(".victory-root").is_file()
                || anc.join(".xiaohu-root").is_file()
            {
                push_unique(anc.join(SETTINGS_FILE_NAME));
                break;
            }
        }
    }

    if let Ok(home) = home_dir() {
        push_unique(home.join(SETTINGS_FILE_NAME));
    }

    out
}

/// Finds the first existing `victory-settings.txt` among [`candidate_settings_paths`].
pub fn find_settings_file() -> Option<PathBuf> {
    candidate_settings_paths().into_iter().find(|p| p.is_file())
}

/// Pure resolver that computes which environment variables to set from
/// `file_entries` and `VICTORY_*` -> `XIAOHU_*` toggle mappings without EVER
/// overriding a non-empty key already present in `process_env`.
pub fn resolve_settings_updates(
    process_env: &BTreeMap<String, String>,
    file_entries: &[(String, String)],
) -> BTreeMap<String, String> {
    // Last line wins within the file; empty/blank value clears an earlier line from the file.
    let mut file_map: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in file_entries {
        if v.trim().is_empty() {
            file_map.remove(k);
        } else {
            file_map.insert(k.clone(), v.clone());
        }
    }
    // One switch has two names. Where the environment gives the old one, the file's line under the new one, which
    // every reader asks first, would win over it: the launcher takes such a line out when the player chose
    // otherwise (`Clear-ShadowedXiaohuSettings`), and here it came back.
    file_map.retain(|k, _| {
        k.strip_prefix("XIAOHU_").is_none_or(|rest| !has_non_empty(process_env, &format!("VICTORY_{rest}")))
    });

    // Effective view: explicit non-blank process env always wins over file entries.
    // A blank variable (empty or whitespace-only, e.g. cmd's `set VAR= && ...`)
    // is treated as unset so the saved F1/victory-settings.txt choice applies.
    let mut effective: BTreeMap<String, String> = file_map.clone();
    for (k, v) in process_env {
        if !v.trim().is_empty() {
            effective.insert(k.clone(), v.clone());
        }
    }

    // Start with all non-empty file entries that do not override process_env.
    // Do not promote saved V-Sync entries from victory-settings.txt over an
    // explicit process-env tearing override (`XIAOHU_TEARING` / `VICTORY_TEARING`
    // / `XIAOHU_NO_TEARING` / `VICTORY_NO_TEARING`).
    let explicit_tearing_env = has_non_empty(process_env, "XIAOHU_TEARING")
        || has_non_empty(process_env, "VICTORY_TEARING")
        || has_non_empty(process_env, "XIAOHU_NO_TEARING")
        || has_non_empty(process_env, "VICTORY_NO_TEARING");
    let explicit_mfg_env = has_non_empty(process_env, "XIAOHU_MFG_UNLOCKER")
        || has_non_empty(process_env, "VICTORY_MFG_UNLOCKER");
    let explicit_skip_intro_env = has_non_empty(process_env, "XIAOHU_SKIP_INTRO")
        || has_non_empty(process_env, "VICTORY_SKIP_INTRO");
    let mut updates: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in &file_map {
        // Test-only process-env switches must never be loaded from victory-settings.txt.
        if k == "XIAOHU_TEST_FREE_RAM_MB"
            || k == "VICTORY_TEST_FREE_RAM_MB"
            || k == "XIAOHU_SIMULATE_CPUS"
            || k == "XIAOHU_SIMULATE_RAM_MB"
            || k == "XIAOHU_SIMULATE_CORES"
            || k == "XIAOHU_TEST_HEAP_PASS_STALL_MS"
            || k == "XIAOHU_TEST_FRAME_COUNT_HOLD_MS"
            || k == "XIAOHU_TEST_FRESH_VIEWS_HOLD_MS"
            || k == "XIAOHU_TEST_FEED_HANDOVER_STALL_MS"
            || k == "XIAOHU_TEST_STALE_PAGES"
            || k == "XIAOHU_TEST_UPLOAD_REFUSE"
            || k == "XIAOHU_TEST_REFUSE_PIPELINES"
            || k == "XIAOHU_TEST_COLD_PIPELINES"
            || k == "XIAOHU_TEST_PIECE_ZERO"
            || k == "XIAOHU_TEST_SMALL_COPY_FILL"
            || k == "XIAOHU_TEST_SUBMIT_STALL_MS"
            || k == "XIAOHU_TEST_THIN_STALL_MS"
            || k == "XIAOHU_TEST_RT_REFUSE_TOPS"
            || k == "XIAOHU_TEST_DRIVE"
            || k == "XIAOHU_TEST_SCENE"
        {
            continue;
        }
        if explicit_tearing_env && (k == "XIAOHU_VSYNC" || k == "VICTORY_VSYNC") {
            continue;
        }
        if explicit_mfg_env && (k == "XIAOHU_MFG_UNLOCKER" || k == "VICTORY_MFG_UNLOCKER") {
            continue;
        }
        if explicit_skip_intro_env && (k == "XIAOHU_SKIP_INTRO" || k == "VICTORY_SKIP_INTRO") {
            continue;
        }
        if !has_non_empty(process_env, k) {
            updates.insert(k.clone(), v.clone());
        }
    }

    // Helper: set target `XIAOHU_*` var only if not already set in process_env or explicitly in file_map.
    let set_mapped = |updates: &mut BTreeMap<String, String>, target: &str, value: String| {
        if value.is_empty() {
            return;
        }
        if has_non_empty(process_env, target)
            || has_non_empty(&file_map, target)
            || updates.contains_key(target)
        {
            return;
        }
        updates.insert(target.to_owned(), value);
    };

    // 1. Direct 1:1 aliases (`VICTORY_*` -> `XIAOHU_*`).
    const DIRECT_ALIASES: &[(&str, &str)] = &[
        ("VICTORY_GAME_DIR", "XIAOHU_GAME_DIR"),
        ("VICTORY_CACHE_DIR", "XIAOHU_CACHE_DIR"),
        ("VICTORY_DATA_DIR", "XIAOHU_DATA_DIR"),
        ("VICTORY_LOGS_DIR", "XIAOHU_LOGS_DIR"),
        ("VICTORY_LOG", "XIAOHU_LOG"),
        ("VICTORY_LOG_FILE", "XIAOHU_LOG_FILE"),
        ("VICTORY_LOG_THREAD", "XIAOHU_LOG_THREAD"),
        ("VICTORY_LANGUAGE", "XIAOHU_LANGUAGE"),
        ("VICTORY_HOST_NAME", "XIAOHU_HOST_NAME"),
        ("VICTORY_NO_ADVISOR", "XIAOHU_NO_ADVISOR"),
        ("VICTORY_NO_MODS", "XIAOHU_NO_MODS"),
        ("VICTORY_ALLOW_DIRECT_START", "XIAOHU_ALLOW_DIRECT_START"),
        ("VICTORY_WINE_START", "XIAOHU_WINE_START"),
        ("VICTORY_MFG_UNLOCKER", "XIAOHU_MFG_UNLOCKER"),
        ("VICTORY_MFG_UNLOCKER_DLL", "XIAOHU_MFG_UNLOCKER_DLL"),
        ("VICTORY_HW_RT", "XIAOHU_HW_RT"),
        ("VICTORY_HW_RT_DEFAULT", "XIAOHU_HW_RT_DEFAULT"),
        ("VICTORY_HW_RT_FORCE_RTX50", "XIAOHU_HW_RT_FORCE_RTX50"),
        ("VICTORY_CARD_BUDGET", "XIAOHU_CARD_BUDGET"),
        ("VICTORY_SIMULATE_VRAM_MB", "XIAOHU_SIMULATE_VRAM_MB"),
        ("VICTORY_BVH_MISS", "XIAOHU_BVH_MISS"),
        ("VICTORY_RAYLESS_HITS_SKIP", "XIAOHU_RAYLESS_HITS_SKIP"),
        ("VICTORY_PREPARE_QUICK_FIRST", "XIAOHU_PREPARE_QUICK_FIRST"),
        ("VICTORY_PREPARE_FREE_HUNG", "XIAOHU_PREPARE_FREE_HUNG"),
        ("VICTORY_PREPARE_LET_LIST_GO", "XIAOHU_PREPARE_LET_LIST_GO"),
        ("VICTORY_BOOST_ONLY_WORKER", "XIAOHU_BOOST_ONLY_WORKER"),
        ("VICTORY_HW_RT_LIFT", "XIAOHU_HW_RT_LIFT"),
        ("VICTORY_HWRT_MIN_T", "XIAOHU_HWRT_MIN_T"),
        ("VICTORY_DLSS_PRESET", "XIAOHU_DLSS_PRESET"),
        ("VICTORY_DLSS_PATH", "XIAOHU_DLSS_PATH"),
        ("VICTORY_STREAMLINE_DIR", "XIAOHU_STREAMLINE_DIR"),
        // Intentional fallback matching `scripts/launch-checks.ps1` `Get-DlssDir`:
        // NVIDIA's Streamline bundle folder also holds `nvngx_dlss*.dll`, so
        // `VICTORY_STREAMLINE_DIR` feeds `XIAOHU_DLSS_PATH` when unset without
        // overriding an explicit `XIAOHU_DLSS_PATH`.
        ("VICTORY_STREAMLINE_DIR", "XIAOHU_DLSS_PATH"),
        ("VICTORY_ANTILAG2", "XIAOHU_ANTILAG2"),
        ("VICTORY_FSR_PATH", "XIAOHU_FSR_PATH"),
        ("VICTORY_FSR_DIR", "XIAOHU_FSR_PATH"),
        ("VICTORY_LEAVE_OUT", "XIAOHU_LEAVE_OUT"),
        ("VICTORY_AMD_GLASS_PREPASS", "XIAOHU_AMD_GLASS_PREPASS"),
        ("VICTORY_AMD_HEAP_INDEX_SPLIT", "XIAOHU_AMD_HEAP_INDEX_SPLIT"),
        ("VICTORY_AMD_HEAP_FIRST_LANE", "XIAOHU_AMD_HEAP_FIRST_LANE"),
        ("VICTORY_NO_LIVE_QUADS", "XIAOHU_NO_LIVE_QUADS"),
        ("VICTORY_NO_LIVE_QUADS_EXCEPT", "XIAOHU_NO_LIVE_QUADS_EXCEPT"),
        ("VICTORY_AMD_NO_LIVE_QUADS", "XIAOHU_AMD_NO_LIVE_QUADS"),
        ("VICTORY_AMD_COHERENT_VIEWS", "XIAOHU_AMD_COHERENT_VIEWS"),
        ("VICTORY_AMD_BVH_FENCES", "XIAOHU_AMD_BVH_FENCES"),
        ("VICTORY_AMD_WAVE32_FALLBACK", "XIAOHU_AMD_WAVE32_FALLBACK"),
        ("VICTORY_AMD_WAVE32_LANE_MASK", "XIAOHU_AMD_WAVE32_LANE_MASK"),
        ("VICTORY_AMD_LOOP_EXIT", "XIAOHU_AMD_LOOP_EXIT"),
        ("VICTORY_AMD_JOIN_EDGES", "XIAOHU_AMD_JOIN_EDGES"),
        ("VICTORY_RT_BROKEN_POINTS", "XIAOHU_RT_BROKEN_POINTS"),
        ("VICTORY_FIRST_MOVE", "XIAOHU_FIRST_MOVE"),
        ("VICTORY_HAIR_SUN_SHADOWS", "XIAOHU_HAIR_SUN_SHADOWS"),
        ("VICTORY_MESH_ORDER", "XIAOHU_MESH_ORDER"),
        ("VICTORY_COMMITTED_GUARD", "XIAOHU_COMMITTED_GUARD"),
        ("VICTORY_SHADER_PLAIN_BRANCH", "XIAOHU_SHADER_PLAIN_BRANCH"),
        ("VICTORY_FSR_RESOLVE_ORDER", "XIAOHU_FSR_RESOLVE_ORDER"),
        ("VICTORY_FSR_VERSION", "XIAOHU_FSR_VERSION"),
        ("VICTORY_NGX_GTX_SKIP", "XIAOHU_NGX_GTX_SKIP"),
        ("VICTORY_RT_CARD_CHECK", "XIAOHU_RT_CARD_CHECK"),
        ("VICTORY_FSR_TRY_AGAIN", "XIAOHU_FSR_TRY_AGAIN"),
        ("VICTORY_UPSCALER_HISTORY_GAP", "XIAOHU_UPSCALER_HISTORY_GAP"),
        ("VICTORY_UPSCALER_INPUT_ORDER", "XIAOHU_UPSCALER_INPUT_ORDER"),
        ("VICTORY_XESS_TRY_AGAIN", "XIAOHU_XESS_TRY_AGAIN"),
        ("VICTORY_FSR_KEEP_TO_VERSION", "XIAOHU_FSR_KEEP_TO_VERSION"),
        ("VICTORY_SL_RESET_AT_PRESENT", "XIAOHU_SL_RESET_AT_PRESENT"),
        ("VICTORY_INDIRECT_CLAMP_FLUSH", "XIAOHU_INDIRECT_CLAMP_FLUSH"),
        ("VICTORY_INDIRECT_OVER_EXTRA", "XIAOHU_INDIRECT_OVER_EXTRA"),
        ("VICTORY_AMD_SCALAR_CLAMP", "XIAOHU_AMD_SCALAR_CLAMP"),
        ("VICTORY_AMD_RQ_LANE_GUARD", "XIAOHU_AMD_RQ_LANE_GUARD"),
        ("VICTORY_RT_TLAS_FENCE_RETIRE", "XIAOHU_RT_TLAS_FENCE_RETIRE"),
        ("VICTORY_AMD_WORKER_CAP", "XIAOHU_AMD_WORKER_CAP"),
        ("VICTORY_AMD_CAP_LAUNCHER", "XIAOHU_AMD_CAP_LAUNCHER"),
        ("VICTORY_AMD_COMPILER_GUARD", "XIAOHU_AMD_COMPILER_GUARD"),
        ("VICTORY_AMD_GUARD_WAITS", "XIAOHU_AMD_GUARD_WAITS"),
        ("VICTORY_AMD_WHOLE_TILES", "XIAOHU_AMD_WHOLE_TILES"),
        ("VICTORY_RT_MAX_BATCH", "XIAOHU_RT_MAX_BATCH"),
        ("VICTORY_AMD_SAMPLER_GUARD", "XIAOHU_AMD_SAMPLER_GUARD"),
        ("VICTORY_AMD_COMPARE_SPLIT", "XIAOHU_AMD_COMPARE_SPLIT"),
        ("VICTORY_AMD_LEAVE_OUT", "XIAOHU_AMD_LEAVE_OUT"),
        ("VICTORY_INTEL_NO_BACKGROUND_WORK", "XIAOHU_INTEL_NO_BACKGROUND_WORK"),
        ("VICTORY_DRIVER_BG", "XIAOHU_DRIVER_BG"),
        ("VICTORY_INTEL_IGC_LOCK", "XIAOHU_INTEL_IGC_LOCK"),
        ("VICTORY_INTEL_MAX_CS_DXIL_KB", "XIAOHU_INTEL_MAX_CS_DXIL_KB"),
        ("VICTORY_INTEL_SINGLE_SUBMIT", "XIAOHU_INTEL_SINGLE_SUBMIT"),
        ("VICTORY_INTEL_FRAME_COMPILES", "XIAOHU_INTEL_FRAME_COMPILES"),
        ("VICTORY_INTEL_CLAMP_RESTS", "XIAOHU_INTEL_CLAMP_RESTS"),
        ("VICTORY_INTEL_ALLOCATOR_HOMES", "XIAOHU_INTEL_ALLOCATOR_HOMES"),
        ("VICTORY_INTEL_COPY_GUARD", "XIAOHU_INTEL_COPY_GUARD"),
        ("VICTORY_INTEL_CMD_SIG_UNLOCK", "XIAOHU_INTEL_CMD_SIG_UNLOCK"),
        ("VICTORY_INTEL_MESH_REST", "XIAOHU_INTEL_MESH_REST"),
        ("VICTORY_MESH_REST", "XIAOHU_INTEL_MESH_REST"),
        ("VICTORY_DISPATCH_OVERLAP", "XIAOHU_DISPATCH_OVERLAP"),
        ("VICTORY_INTEL_INDIRECT_CUT", "XIAOHU_INTEL_INDIRECT_CUT"),
        ("VICTORY_INTEL_HEAP_RETIRE", "XIAOHU_INTEL_HEAP_RETIRE"),
        ("VICTORY_INTEL_REFIT_FAST_BUILD", "XIAOHU_INTEL_REFIT_FAST_BUILD"),
        ("VICTORY_INTEL_EVERY_THREAD_WAITS", "XIAOHU_INTEL_EVERY_THREAD_WAITS"),
        ("VICTORY_INTEL_MESH_FOLD", "XIAOHU_INTEL_MESH_FOLD"),
        ("VICTORY_INTEL_SHARED_ROOTS", "XIAOHU_INTEL_SHARED_ROOTS"),
        ("VICTORY_INTEL_RAY_BINS", "XIAOHU_INTEL_RAY_BINS"),
        ("VICTORY_DEPTH_ONLY_PIXELS", "XIAOHU_DEPTH_ONLY_PIXELS"),
        ("VICTORY_HEAP_PASS_OWN_FRAME", "XIAOHU_HEAP_PASS_OWN_FRAME"),
        ("VICTORY_PIPELINE_LATER", "XIAOHU_PIPELINE_LATER"),
        ("VICTORY_TEST_VENDOR", "XIAOHU_TEST_VENDOR"),
        ("VICTORY_PIPELINE_TRACE", "XIAOHU_PIPELINE_TRACE"),
        ("VICTORY_NVIDIA_SHADOW_REPLACE", "XIAOHU_NVIDIA_SHADOW_REPLACE"),
        ("VICTORY_FORCE_191ECAED", "XIAOHU_FORCE_191ECAED"),
        ("VICTORY_CONTROLS", "XIAOHU_CONTROLS"),
        ("VICTORY_MNK_BINDINGS", "XIAOHU_CONTROLS_INI"),
        ("VICTORY_MNK_PRESET", "XIAOHU_MNK_PRESET"),
        ("VICTORY_AUDIO_RETRY", "XIAOHU_AUDIO_RETRY"),
        ("VICTORY_AUDIO_51", "XIAOHU_AUDIO_51"),
        ("VICTORY_AUDIO_HELD", "XIAOHU_AUDIO_HELD"),
        ("VICTORY_AUDIO_NULL_PACE", "XIAOHU_AUDIO_NULL_PACE"),
        ("VICTORY_AUDIO_STAND_IN_WATCH", "XIAOHU_AUDIO_STAND_IN_WATCH"),
        ("VICTORY_DSP_SILENT_FIT", "XIAOHU_DSP_SILENT_FIT"),
        ("VICTORY_XMA_DECODER_POOL", "XIAOHU_XMA_DECODER_POOL"),
        ("VICTORY_XMA_CORES", "XIAOHU_XMA_CORES"),
        ("VICTORY_CORES", "XIAOHU_CORES"),
        ("VICTORY_KEEP_ONE_SHOT_YIELD", "XIAOHU_KEEP_ONE_SHOT_YIELD"),
        ("VICTORY_KEEP_LIGHT_PRIORITY", "XIAOHU_KEEP_LIGHT_PRIORITY"),
        ("VICTORY_MAP_LOCK_CEILING", "XIAOHU_MAP_LOCK_CEILING"),
        ("VICTORY_DSTORAGE_LATENESS", "XIAOHU_DSTORAGE_LATENESS"),
        ("VICTORY_FEW_CORES_COMPILERS", "XIAOHU_FEW_CORES_COMPILERS"),
        ("VICTORY_FEW_CORES_QUIET", "XIAOHU_FEW_CORES_QUIET"),
        ("VICTORY_FEW_CORES_RECORDERS", "XIAOHU_FEW_CORES_RECORDERS"),
        ("VICTORY_FEW_CORES_READERS", "XIAOHU_FEW_CORES_READERS"),
        ("VICTORY_FEW_CORES_BURSTS", "XIAOHU_FEW_CORES_BURSTS"),
        ("VICTORY_DSTORAGE_LOAD_PRIORITY", "XIAOHU_DSTORAGE_LOAD_PRIORITY"),
        ("VICTORY_HYBRID_PIN_ROOM", "XIAOHU_HYBRID_PIN_ROOM"),
        ("VICTORY_TEX_LEND", "XIAOHU_TEX_LEND"),
        ("VICTORY_TEX_WORKER_ROOM", "XIAOHU_TEX_WORKER_ROOM"),
        ("VICTORY_BORDERLESS_FOLLOW", "XIAOHU_BORDERLESS_FOLLOW"),
        ("VICTORY_BORDERLESS_FOLLOW_CORNER", "XIAOHU_BORDERLESS_FOLLOW_CORNER"),
        ("VICTORY_TEARING_REFUSALS", "XIAOHU_TEARING_REFUSALS"),
        ("VICTORY_CLIP_REAL_PIXELS", "XIAOHU_CLIP_REAL_PIXELS"),
        ("VICTORY_DLSS_NR", "XIAOHU_DLSS_NR"),
        ("VICTORY_AMDNR", "XIAOHU_AMDNR"),
        ("VICTORY_DLSS_NR_SCALE", "XIAOHU_DLSS_NR_SCALE"),
        ("VICTORY_MINIMISED_FPS", "XIAOHU_MINIMISED_FPS"),
        ("VICTORY_LOADING_FPS", "XIAOHU_LOADING_FPS"),
        ("VICTORY_FULL_POOL_GUARD", "XIAOHU_FULL_POOL_GUARD"),
        ("VICTORY_PHONE_LIGHT", "XIAOHU_PHONE_LIGHT"),
        ("VICTORY_HANDBRAKE_PROMPTS", "XIAOHU_HANDBRAKE_PROMPTS"),
        ("VICTORY_COVER_FOLLOW", "XIAOHU_COVER_FOLLOW"),
        ("VICTORY_SL_SAME_CARD", "XIAOHU_SL_SAME_CARD"),
        ("VICTORY_SESSION_END", "XIAOHU_SESSION_END"),
        ("VICTORY_HYBRID_POOLS", "XIAOHU_HYBRID_POOLS"),
        ("VICTORY_HYBRID_JOB_ROOM", "XIAOHU_HYBRID_JOB_ROOM"),
        ("VICTORY_HYBRID_ANY_PROCESSOR", "XIAOHU_HYBRID_ANY_PROCESSOR"),
        ("VICTORY_ANY_PROCESSOR_WRAP", "XIAOHU_ANY_PROCESSOR_WRAP"),
        ("VICTORY_ACCESS_KEYS_GUARD", "XIAOHU_ACCESS_KEYS_GUARD"),
        ("VICTORY_SAVE_ASYNC", "XIAOHU_SAVE_ASYNC"),
        ("VICTORY_PHONE_PHOTOS", "XIAOHU_PHONE_PHOTOS"),
        ("VICTORY_ONE_GAME", "XIAOHU_ONE_GAME"),
        ("VICTORY_PLAYTHROUGHS", "XIAOHU_PLAYTHROUGHS"),
        ("VICTORY_CONTROLS_SAVE_SOON", "XIAOHU_CONTROLS_SAVE_SOON"),
        ("VICTORY_WINDOW_GHOST", "XIAOHU_WINDOW_GHOST"),
        ("VICTORY_WINDOW_HOLD_FEED", "XIAOHU_WINDOW_HOLD_FEED"),
        ("VICTORY_DUALSENSE", "XIAOHU_DUALSENSE"),
        ("VICTORY_DUALSENSE_TRIGGERS", "XIAOHU_DS_TRIGGERS"),
        ("VICTORY_DS5_TRIGGERS", "XIAOHU_DS_TRIGGERS"),
        ("VICTORY_DS_TRIGGERS", "XIAOHU_DS_TRIGGERS"),
        ("VICTORY_DUALSENSE_LIGHTBAR", "XIAOHU_DS_LIGHTBAR"),
        ("VICTORY_DS5_LIGHTBAR", "XIAOHU_DS_LIGHTBAR"),
        ("VICTORY_DS_LIGHTBAR", "XIAOHU_DS_LIGHTBAR"),
        ("VICTORY_PAD_BINDINGS", "XIAOHU_PAD_BINDINGS"),
        ("VICTORY_PAD_LEFT_SENS", "XIAOHU_PAD_LEFT_SENS"),
        ("VICTORY_PAD_LEFT_CURVE", "XIAOHU_PAD_LEFT_CURVE"),
        ("VICTORY_PAD_LEFT_DEADZONE", "XIAOHU_PAD_LEFT_DEADZONE"),
        ("VICTORY_PAD_RIGHT_SENS", "XIAOHU_PAD_RIGHT_SENS"),
        ("VICTORY_PAD_RIGHT_CURVE", "XIAOHU_PAD_RIGHT_CURVE"),
        ("VICTORY_PAD_RIGHT_DEADZONE", "XIAOHU_PAD_RIGHT_DEADZONE"),
        ("VICTORY_PAD_TRIGGER_DEADZONE", "XIAOHU_PAD_TRIGGER_DEADZONE"),
        ("VICTORY_PAD_VIBRATION", "XIAOHU_PAD_VIBRATION"),
        ("VICTORY_DS_TRIGGER_STRENGTH", "XIAOHU_DS_TRIGGER_STRENGTH"),
        ("VICTORY_PAD_BIND_A", "XIAOHU_PAD_BIND_A"),
        ("VICTORY_PAD_BIND_B", "XIAOHU_PAD_BIND_B"),
        ("VICTORY_PAD_BIND_X", "XIAOHU_PAD_BIND_X"),
        ("VICTORY_PAD_BIND_Y", "XIAOHU_PAD_BIND_Y"),
        ("VICTORY_PAD_BIND_LB", "XIAOHU_PAD_BIND_LB"),
        ("VICTORY_PAD_BIND_RB", "XIAOHU_PAD_BIND_RB"),
        ("VICTORY_PAD_BIND_LT", "XIAOHU_PAD_BIND_LT"),
        ("VICTORY_PAD_BIND_RT", "XIAOHU_PAD_BIND_RT"),
        ("VICTORY_PAD_BIND_LS", "XIAOHU_PAD_BIND_LS"),
        ("VICTORY_PAD_BIND_RS", "XIAOHU_PAD_BIND_RS"),
        ("VICTORY_PAD_BIND_VIEW", "XIAOHU_PAD_BIND_VIEW"),
        ("VICTORY_PAD_BIND_MENU", "XIAOHU_PAD_BIND_MENU"),
        ("VICTORY_PAD_BIND_UP", "XIAOHU_PAD_BIND_UP"),
        ("VICTORY_PAD_BIND_DOWN", "XIAOHU_PAD_BIND_DOWN"),
        ("VICTORY_PAD_BIND_LEFT", "XIAOHU_PAD_BIND_LEFT"),
        ("VICTORY_PAD_BIND_RIGHT", "XIAOHU_PAD_BIND_RIGHT"),
        ("VICTORY_PAD_BIND_CREATE", "XIAOHU_PAD_BIND_CREATE"),
        ("VICTORY_PAD_BIND_TOUCHPAD", "XIAOHU_PAD_BIND_TOUCHPAD"),
        ("VICTORY_PAD_BIND_GUIDE", "XIAOHU_PAD_BIND_GUIDE"),
        ("VICTORY_PAD_BIND_MISC", "XIAOHU_PAD_BIND_MISC"),
        ("VICTORY_PAD_BIND_PADDLE_R1", "XIAOHU_PAD_BIND_PADDLE_R1"),
        ("VICTORY_PAD_BIND_PADDLE_L1", "XIAOHU_PAD_BIND_PADDLE_L1"),
        ("VICTORY_PAD_BIND_PADDLE_R2", "XIAOHU_PAD_BIND_PADDLE_R2"),
        ("VICTORY_PAD_BIND_PADDLE_L2", "XIAOHU_PAD_BIND_PADDLE_L2"),
        ("VICTORY_PERF_OVERLAY", "XIAOHU_PERF_OVERLAY"),
        ("VICTORY_PANEL", "XIAOHU_PERF_OVERLAY"),
        ("VICTORY_DSTORAGE_STAGING_MB", "XIAOHU_DSTORAGE_STAGING_MB"),
        ("VICTORY_DSTORAGE_STAGING_YIELDS", "XIAOHU_DSTORAGE_STAGING_YIELDS"),
        ("VICTORY_DSTORAGE_STAGING_CAP_MB", "XIAOHU_DSTORAGE_STAGING_CAP_MB"),
        ("VICTORY_DISPLAY_MODE", "XIAOHU_DISPLAY_MODE"),
        ("VICTORY_PIPELINE_WORKERS", "XIAOHU_PRELOAD_THREADS"),
        ("VICTORY_CVV", "XIAOHU_CVV"),
        ("VICTORY_RESET_NEXT_START", "XIAOHU_RESET_NEXT_START"),
        ("VICTORY_CARRY_CHOICES", "XIAOHU_CARRY_CHOICES"),
        ("VICTORY_UPSCALER_REST_MS", "XIAOHU_UPSCALER_REST_MS"),
        ("VICTORY_UPSCALER_STAND_IN", "XIAOHU_UPSCALER_STAND_IN"),
        ("VICTORY_MENU_ROWS_CHECKED", "XIAOHU_MENU_ROWS_CHECKED"),
        ("VICTORY_PASSES_ASIDE", "XIAOHU_PASSES_ASIDE"),
        ("VICTORY_ANISO_16", "XIAOHU_ANISO_16"),
        ("VICTORY_POINT_SAMPLERS", "XIAOHU_POINT_SAMPLERS"),
        ("VICTORY_HDR", "XIAOHU_HDR"),
        ("VICTORY_VSYNC", "XIAOHU_VSYNC"),
        ("VICTORY_FLIP_COVER", "XIAOHU_FLIP_COVER"),
        ("VICTORY_FLIP_COVER_BUDGET", "XIAOHU_FLIP_COVER_BUDGET"),
        ("VICTORY_BORDERLESS_MATCH", "XIAOHU_BORDERLESS_MATCH"),
        ("VICTORY_STREAM_BUDGET", "XIAOHU_STREAM_BUDGET"),
        ("VICTORY_RT_COUNTERS", "XIAOHU_RT_COUNTERS"),
        ("VICTORY_WEATHER", "XIAOHU_WEATHER"),
        ("VICTORY_SKIP_INTRO", "XIAOHU_SKIP_INTRO"),
        ("VICTORY_LOAD_TIP", "XIAOHU_LOAD_TIP"),
        ("VICTORY_SAVED_PLACE", "XIAOHU_SAVED_PLACE"),
        ("VICTORY_FG_AUTO", "XIAOHU_FG_AUTO"),
        ("VICTORY_FG_EVEN_ALL", "XIAOHU_FG_EVEN_ALL"),
        ("VICTORY_FG_EVEN_KEEP", "XIAOHU_FG_EVEN_KEEP"),
        ("VICTORY_FG_EVEN_MVFG", "XIAOHU_FG_EVEN_MVFG"),
        ("VICTORY_FG_EVEN_MISSED", "XIAOHU_FG_EVEN_MISSED"),
        ("VICTORY_FG_EVEN_FOLLOW", "XIAOHU_FG_EVEN_FOLLOW"),
        ("VICTORY_FG_BESIDE", "XIAOHU_FG_BESIDE"),
        ("VICTORY_VIS_AUDIT", "XIAOHU_VIS_AUDIT"),
        ("VICTORY_REFLEX_FG_REST", "XIAOHU_REFLEX_FG_REST"),
        ("VICTORY_FG_HOLD", "XIAOHU_FG_HOLD"),
        ("VICTORY_HOLD_RULE", "XIAOHU_HOLD_RULE"),
        ("VICTORY_LIMIT_AT_TICK", "XIAOHU_LIMIT_AT_TICK"),
        ("VICTORY_TICK_TRACE", "XIAOHU_TICK_TRACE"),
        ("VICTORY_LATE_FRAMES", "XIAOHU_LATE_FRAMES"),
        ("VICTORY_LOAD_GOVERNOR", "XIAOHU_LOAD_GOVERNOR"),
        ("VICTORY_BRAIN", "XIAOHU_BRAIN"),
        ("VICTORY_BRAIN_PARTS", "XIAOHU_BRAIN_PARTS"),
        ("VICTORY_BRAIN_NEURAL", "XIAOHU_BRAIN_NEURAL"),
        ("VICTORY_SKIP_HIDDEN", "XIAOHU_SKIP_HIDDEN"),
        ("VICTORY_TUNE", "XIAOHU_TUNE"),
        ("VICTORY_FRESH_AUTOSAVE", "XIAOHU_FRESH_AUTOSAVE"),
        ("VICTORY_FRESH_AUTOSAVE_MINUTES", "XIAOHU_FRESH_AUTOSAVE_MINUTES"),
        ("VICTORY_FRESH_AUTOSAVE_AT_START", "XIAOHU_FRESH_AUTOSAVE_AT_START"),
        ("VICTORY_MVFG_FEWER_PASSES", "XIAOHU_MVFG_FEWER_PASSES"),
        ("VICTORY_CLEAR_BARS_ONLY", "XIAOHU_CLEAR_BARS_ONLY"),
        ("VICTORY_EMPTY_INTERFACE", "XIAOHU_EMPTY_INTERFACE"),
        ("VICTORY_UNSEEN_WHERE", "XIAOHU_UNSEEN_WHERE"),
        ("VICTORY_UNSEEN_CHECK", "XIAOHU_UNSEEN_CHECK"),
        ("VICTORY_TIGHT_WHERE", "XIAOHU_TIGHT_WHERE"),
        ("VICTORY_TIGHT_CHECK", "XIAOHU_TIGHT_CHECK"),
        ("VICTORY_FAST_DETAIL", "XIAOHU_FAST_DETAIL"),
        ("VICTORY_MOMENT_GUARD", "XIAOHU_MOMENT_GUARD"),
        ("VICTORY_MOMENT_PROBE", "XIAOHU_MOMENT_PROBE"),
        ("VICTORY_ROAD_AHEAD", "XIAOHU_ROAD_AHEAD"),
        ("VICTORY_BIND_SCOUT", "XIAOHU_BIND_SCOUT"),
        ("VICTORY_FENCE_WAIT_IN_HAND", "XIAOHU_FENCE_WAIT_IN_HAND"),
        ("VICTORY_REST_SKY_CUBE", "XIAOHU_REST_SKY_CUBE"),
        ("VICTORY_REST_SKY_AMBIENT", "XIAOHU_REST_SKY_AMBIENT"),
        ("VICTORY_REST_LOCAL_CONTRAST", "XIAOHU_REST_LOCAL_CONTRAST"),
        ("VICTORY_REST_COLOUR_TABLE", "XIAOHU_REST_COLOUR_TABLE"),
        ("VICTORY_LIGHT_CACHE_SURFACE_CELLS", "XIAOHU_LIGHT_CACHE_SURFACE_CELLS"),
        ("VICTORY_LITE_CACHE", "XIAOHU_LITE_CACHE"),
        ("VICTORY_LONG_FIRST", "XIAOHU_LONG_FIRST"),
        ("VICTORY_WIND_HZ", "XIAOHU_WIND_HZ"),
        ("VICTORY_LOADED_TEX_BG", "XIAOHU_LOADED_TEX_BG"),
        ("VICTORY_TEX_AHEAD_EARLY", "XIAOHU_TEX_AHEAD_EARLY"),
        ("VICTORY_BG_TEX_RETRY", "XIAOHU_BG_TEX_RETRY"),
        ("VICTORY_MIP_TEX_WAIT", "XIAOHU_MIP_TEX_WAIT"),
        ("VICTORY_PRESSURE_STEP_TIME", "XIAOHU_PRESSURE_STEP_TIME"),
        ("VICTORY_PRESSURE_NEW_SPELL", "XIAOHU_PRESSURE_NEW_SPELL"),
        ("VICTORY_RT_DROP_STALE", "XIAOHU_RT_DROP_STALE"),
        ("VICTORY_SLOT_FREE_APART", "XIAOHU_SLOT_FREE_APART"),
        ("VICTORY_TEX_SKIP_IDLE", "XIAOHU_TEX_SKIP_IDLE"),
        ("VICTORY_MIP_MAKE_APART", "XIAOHU_MIP_MAKE_APART"),
        ("VICTORY_WINDOW_MAKE_APART", "XIAOHU_WINDOW_MAKE_APART"),
        ("VICTORY_WRITE_PIN", "XIAOHU_WRITE_PIN"),
        ("VICTORY_POOL_MAKE_APART", "XIAOHU_POOL_MAKE_APART"),
        ("VICTORY_PREPARE_SAME_NAMES", "XIAOHU_PREPARE_SAME_NAMES"),
        ("VICTORY_TITLE_DEPTH_KEYS", "XIAOHU_TITLE_DEPTH_KEYS"),
        ("VICTORY_STREAM_RING_WAIT", "XIAOHU_STREAM_RING_WAIT"),
        ("VICTORY_PAGER_WARM_SMALL", "XIAOHU_PAGER_WARM_SMALL"),
        ("VICTORY_TIMER_CARRY", "XIAOHU_TIMER_CARRY"),
        ("VICTORY_SHORT_STEPS", "XIAOHU_SHORT_STEPS"),
        ("VICTORY_TIMED_CALLS_SHARE", "XIAOHU_TIMED_CALLS_SHARE"),
        ("VICTORY_TITLE_LIMIT_COUNTS", "XIAOHU_TITLE_LIMIT_COUNTS"),
        ("VICTORY_SAVE_WAIT", "XIAOHU_SAVE_WAIT"),
        ("VICTORY_SOUND_AGE", "XIAOHU_SOUND_AGE"),
        ("VICTORY_MATERIAL_POOL_MIB", "XIAOHU_MATERIAL_POOL_MIB"),
        ("VICTORY_NGX_PRIORITY", "XIAOHU_NGX_PRIORITY"),
        ("VICTORY_REUSE_TITLE_IMAGE", "XIAOHU_REUSE_TITLE_IMAGE"),
        ("VICTORY_LOAD_POLLS_FIRST", "XIAOHU_LOAD_POLLS_FIRST"),
        ("VICTORY_RUMBLE_IDLE_PAD", "XIAOHU_RUMBLE_IDLE_PAD"),
        ("VICTORY_RUMBLE_STOP_AT_EXIT", "XIAOHU_RUMBLE_STOP_AT_EXIT"),
        ("VICTORY_PAD_FOCUS_ONLY", "XIAOHU_PAD_FOCUS_ONLY"),
        ("VICTORY_PAD_IN_EDITORS", "XIAOHU_PAD_IN_EDITORS"),
        ("VICTORY_DUALSENSE_BESIDE_XBOX", "XIAOHU_DUALSENSE_BESIDE_XBOX"),
        ("VICTORY_KEY_PLACES", "XIAOHU_KEY_PLACES"),
        ("VICTORY_INPUT_LONG_FRAMES", "XIAOHU_INPUT_LONG_FRAMES"),
        ("VICTORY_INPUT_PRIORITY", "XIAOHU_INPUT_PRIORITY"),
        ("VICTORY_PAD_TAPS", "XIAOHU_PAD_TAPS"),
        ("VICTORY_MENU_KEY_LATE", "XIAOHU_MENU_KEY_LATE"),
        ("VICTORY_CLICK_TO_FRONT", "XIAOHU_CLICK_TO_FRONT"),
        ("VICTORY_PS_SILENT_USB", "XIAOHU_PS_SILENT_USB"),
        ("VICTORY_MOD_KEYS", "XIAOHU_MOD_KEYS"),
        ("VICTORY_BVH_FULL_ROOM", "XIAOHU_BVH_FULL_ROOM"),
        ("VICTORY_ALLOC_PACE", "XIAOHU_ALLOC_PACE"),
        ("VICTORY_MIP_RELEASE_APART", "XIAOHU_MIP_RELEASE_APART"),
        ("VICTORY_RAM_LEAVE_START", "XIAOHU_RAM_LEAVE_START"),
        ("VICTORY_UPLOAD_AHEAD_SHORT", "XIAOHU_UPLOAD_AHEAD_SHORT"),
        ("VICTORY_STAGING_KEEP", "XIAOHU_STAGING_KEEP"),
        ("VICTORY_KEEP_OVER_LOADS", "XIAOHU_KEEP_OVER_LOADS"),
        ("VICTORY_AHEAD_ON_EVERY_CARD", "XIAOHU_AHEAD_ON_EVERY_CARD"),
        ("VICTORY_MVFG_HUDLESS", "XIAOHU_MVFG_HUDLESS"),
        ("VICTORY_SL_CUT_CAMERA", "XIAOHU_SL_CUT_CAMERA"),
        ("VICTORY_WIDE_FADES", "XIAOHU_WIDE_FADES"),
        ("VICTORY_FOV_PLAY_ONLY", "XIAOHU_FOV_PLAY_ONLY"),
        ("VICTORY_VIEW_MENU", "XIAOHU_VIEW_MENU"),
        ("VICTORY_UPLOAD_STOCK_EARLY", "XIAOHU_UPLOAD_STOCK_EARLY"),
        ("VICTORY_HEAP_GIVE_BACK", "XIAOHU_HEAP_GIVE_BACK"),
        ("VICTORY_PLACED_PAGES_RESET", "XIAOHU_PLACED_PAGES_RESET"),
        ("VICTORY_PLACED_FAULT_WAIT", "XIAOHU_PLACED_FAULT_WAIT"),
        ("VICTORY_RELAY_FETCH_TRIM", "XIAOHU_RELAY_FETCH_TRIM"),
        ("VICTORY_IDLE_RELEASE_APART", "XIAOHU_IDLE_RELEASE_APART"),
        ("VICTORY_RELEASE_OVERFLOW_APART", "XIAOHU_RELEASE_OVERFLOW_APART"),
        ("VICTORY_PLACED_FREE_UNLOCKED", "XIAOHU_PLACED_FREE_UNLOCKED"),
        ("VICTORY_PAGER_COMMIT_APART", "XIAOHU_PAGER_COMMIT_APART"),
        ("VICTORY_WC_HEAP_APART", "XIAOHU_WC_HEAP_APART"),
        ("VICTORY_CARD_CLOCK_LEAN", "XIAOHU_CARD_CLOCK_LEAN"),
        ("VICTORY_XMEM_SEARCH_RESUME", "XIAOHU_XMEM_SEARCH_RESUME"),
        ("VICTORY_CPU_MEMORY_UNWATCHED", "XIAOHU_CPU_MEMORY_UNWATCHED"),
        ("VICTORY_DSTORAGE_POOL_DRAIN", "XIAOHU_DSTORAGE_POOL_DRAIN"),
        ("VICTORY_DSTORAGE_GROUP_SPREAD", "XIAOHU_DSTORAGE_GROUP_SPREAD"),
        ("VICTORY_DSTORAGE_JOIN_PACKED", "XIAOHU_DSTORAGE_JOIN_PACKED"),
        ("VICTORY_DSTORAGE_CACHE_HDD", "XIAOHU_DSTORAGE_CACHE_HDD"),
        ("VICTORY_PAGE_COMMIT_WAIT", "XIAOHU_PAGE_COMMIT_WAIT"),
        ("VICTORY_SLEEP_GUARD", "XIAOHU_SLEEP_GUARD"),
        ("VICTORY_COMPILE_JOURNAL", "XIAOHU_COMPILE_JOURNAL"),
        ("VICTORY_DRED_AFTER_HANG", "XIAOHU_DRED_AFTER_HANG"),
        ("VICTORY_INDIRECT_CPU_GATE", "XIAOHU_INDIRECT_CPU_GATE"),
        ("VICTORY_READ_BOUNCE", "XIAOHU_READ_BOUNCE"),
        ("VICTORY_READ_REFUSED_NAP", "XIAOHU_READ_REFUSED_NAP"),
        ("VICTORY_INSN_STUB_UNWIND", "XIAOHU_INSN_STUB_UNWIND"),
        ("VICTORY_INDIRECT_BATCH_CLAMP", "XIAOHU_INDIRECT_BATCH_CLAMP"),
        ("VICTORY_INDIRECT_BATCH_CLAMP_LIGHT", "XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT"),
        ("VICTORY_CACHE_ON_GAME_VOLUME", "XIAOHU_CACHE_ON_GAME_VOLUME"),
        ("VICTORY_COPY_ENHANCED_BARRIER", "XIAOHU_COPY_ENHANCED_BARRIER"),
        ("VICTORY_TEXTURE_ROOM", "XIAOHU_TEXTURE_ROOM"),
    ];
    for &(src, dst) in DIRECT_ALIASES {
        if explicit_tearing_env
            && dst == "XIAOHU_VSYNC"
            && !has_non_empty(process_env, src)
        {
            continue;
        }
        if explicit_mfg_env
            && dst == "XIAOHU_MFG_UNLOCKER"
            && !has_non_empty(process_env, src)
        {
            continue;
        }
        if explicit_skip_intro_env
            && dst == "XIAOHU_SKIP_INTRO"
            && !has_non_empty(process_env, src)
        {
            continue;
        }
        if let Some(v) = effective.get(src) {
            set_mapped(&mut updates, dst, v.clone());
        }
    }

    // 2. Upscaler & DLSS (`VICTORY_PC_FSR`, `VICTORY_DLSS`, `VICTORY_MENU_DLSS`, `VICTORY_DLSS_MODE`).
    let dlss_scale_for = |raw: &str| -> Option<&'static str> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ultraquality" | "ultra_quality" | "ultra quality" | "ultra-quality" => Some("0.77"),
            "quality" => Some("0.6667"),
            "balanced" => Some("0.58"),
            "performance" => Some("0.5"),
            "ultraperformance" | "ultra_performance" | "ultra performance" | "ultra-performance" => {
                Some("0.3333")
            }
            "dlaa" | "native" => Some("1.0"),
            _ => None,
        }
    };
    let pc_fsr_on = effective
        .get("VICTORY_PC_FSR")
        .is_some_and(|v| is_truthy(v));
    if pc_fsr_on {
        set_mapped(&mut updates, "XIAOHU_UPSCALER", "fsr".to_owned());
        if let Some(scale) = effective
            .get("VICTORY_MENU_DLSS")
            .and_then(|v| dlss_scale_for(v))
            .or_else(|| {
                effective
                    .get("VICTORY_DLSS_MODE")
                    .and_then(|v| dlss_scale_for(v))
            })
        {
            set_mapped(&mut updates, "XIAOHU_UPSCALER_SCALE", scale.to_owned());
        }
    } else if let Some(v) = effective.get("VICTORY_MENU_DLSS") {
        let lc = v.trim().to_ascii_lowercase();
        if matches!(lc.as_str(), "off" | "0") {
            set_mapped(&mut updates, "XIAOHU_UPSCALER", "off".to_owned());
        } else if let Some(scale) = dlss_scale_for(&lc) {
            set_mapped(&mut updates, "XIAOHU_UPSCALER", "dlss".to_owned());
            set_mapped(&mut updates, "XIAOHU_UPSCALER_SCALE", scale.to_owned());
        }
    } else if let Some(v) = effective.get("VICTORY_DLSS") {
        if is_falsy(v) {
            set_mapped(&mut updates, "XIAOHU_UPSCALER", "off".to_owned());
        } else if is_truthy(v) {
            set_mapped(&mut updates, "XIAOHU_UPSCALER", "dlss".to_owned());
            if let Some(scale) = effective
                .get("VICTORY_DLSS_MODE")
                .and_then(|m| dlss_scale_for(m))
            {
                set_mapped(&mut updates, "XIAOHU_UPSCALER_SCALE", scale.to_owned());
            }
        }
    }

    // 3. Frame generation (`VICTORY_FRAMEGEN`, `VICTORY_FRAMEGEN_X`,
    //    `VICTORY_MENU_FRAMEGEN`, `VICTORY_FSR_FRAMEGEN`, `VICTORY_MENU_FG_TYPE`,
    //    `VICTORY_MVFG`, `VICTORY_VFG_X`).
    let explicit_fg_type = effective
        .get("VICTORY_MENU_FG_TYPE")
        .map(|v| v.trim().to_ascii_lowercase());
    if let Some(ref fg_type) = explicit_fg_type {
        match fg_type.as_str() {
            "dlss" => set_mapped(&mut updates, "XIAOHU_FRAME_GENERATOR", "dlss".to_owned()),
            "fsr" | "fsr3" | "fsr4" => {
                set_mapped(&mut updates, "XIAOHU_FRAME_GENERATOR", "fsr".to_owned())
            }
            "mvfg" | "vfg" => set_mapped(&mut updates, "XIAOHU_FRAME_GENERATOR", "mvfg".to_owned()),
            _ => {}
        }
    }
    let dlss_fg_asked = effective
        .get("VICTORY_FRAMEGEN")
        .is_some_and(|v| is_framegen_enabled(v));
    let fg_falsy = effective
        .get("VICTORY_FRAMEGEN")
        .is_some_and(|v| is_falsy(v));
    let fsr_fg_on = effective
        .get("VICTORY_FSR_FRAMEGEN")
        .is_some_and(|v| !is_falsy(v));
    let explicit_mvfg = explicit_fg_type
        .as_deref()
        .is_some_and(|t| matches!(t, "mvfg" | "vfg"));
    let explicit_dlss_or_fsr = explicit_fg_type
        .as_deref()
        .is_some_and(|t| matches!(t, "dlss" | "fsr" | "fsr3" | "fsr4"));
    let mvfg_allowed = explicit_mvfg || (!explicit_dlss_or_fsr && !dlss_fg_asked);
    let vfg_allowed = explicit_mvfg || (!explicit_dlss_or_fsr && !dlss_fg_asked && !fsr_fg_on);

    if mvfg_allowed
        && effective
            .get("VICTORY_MVFG")
            .is_some_and(|v| is_framegen_enabled(v))
    {
        set_mapped(&mut updates, "XIAOHU_FRAME_GENERATOR", "mvfg".to_owned());
    }
    if fsr_fg_on && !dlss_fg_asked {
        set_mapped(&mut updates, "XIAOHU_FRAME_GENERATOR", "fsr".to_owned());
    }
    if vfg_allowed
        && effective
            .get("VICTORY_VFG_X")
            .is_some_and(|v| is_framegen_enabled(v))
    {
        set_mapped(&mut updates, "XIAOHU_FRAME_GENERATOR", "mvfg".to_owned());
    }

    let mvfg_present_on = mvfg_allowed
        && effective
            .get("VICTORY_MVFG")
            .is_some_and(|v| !is_falsy(v));
    let vfg_x_present_on = vfg_allowed
        && effective
            .get("VICTORY_VFG_X")
            .is_some_and(|v| !is_falsy(v));

    let fg_mapped = if fg_falsy && !fsr_fg_on && !mvfg_present_on && !vfg_x_present_on {
        Some("off")
    } else if !fg_falsy
        && let Some(mapped) = effective
            .get("VICTORY_FRAMEGEN_X")
            .and_then(|v| map_framegen_value(v))
    {
        Some(mapped)
    } else if mvfg_allowed
        && let Some(mapped) = effective
            .get("VICTORY_MVFG")
            .and_then(|v| map_framegen_value(v))
    {
        Some(mapped)
    } else if vfg_allowed
        && let Some(mapped) = effective
            .get("VICTORY_VFG_X")
            .and_then(|v| map_framegen_value(v))
    {
        Some(mapped)
    } else if let Some(mapped) = effective
        .get("VICTORY_FRAMEGEN")
        .filter(|v| is_framegen_multiplier(v))
        .and_then(|v| map_framegen_value(v))
    {
        Some(mapped)
    } else if let Some(mapped) = effective
        .get("VICTORY_MENU_FRAMEGEN")
        .and_then(|v| map_framegen_value(v))
    {
        Some(mapped)
    } else if effective
        .get("VICTORY_FRAMEGEN")
        .is_some_and(|v| is_truthy(v))
    {
        Some("2x")
    } else if fsr_fg_on {
        // NOTE: VICTORY_FSR_FRAMEGEN=4 selects FSR 4 ML, not a 4x multiplier; FSR FG is always 2x.
        Some("2x")
    } else {
        None
    };
    if let Some(mapped) = fg_mapped {
        set_mapped(&mut updates, "XIAOHU_FRAME_GENERATION", mapped.to_owned());
    }

    // 4. NVIDIA Reflex (`VICTORY_REFLEX`, `VICTORY_REFLEX_BOOST`).
    if let Some(r) = effective.get("VICTORY_REFLEX") {
        let mapped = match r.to_ascii_lowercase().as_str() {
            "0" | "off" | "false" => Some("off"),
            "1" | "on" | "true" => Some("on"),
            "2" | "boost" => Some("boost"),
            _ => None,
        };
        if let Some(m) = mapped {
            set_mapped(&mut updates, "XIAOHU_REFLEX", m.to_owned());
        }
    }
    // Not where the player does without the sleep before the tick (`XIAOHU_REFLEX_SLEEP=0`): named under
    // `XIAOHU_REFLEX` the launcher's boost counts as the player's own choice, and `xiaohu_gpu::reflex` then keeps
    // the low latency mode, which waits inside Present. It reads `VICTORY_REFLEX_BOOST` itself.
    let without_sleep = ["XIAOHU_REFLEX_SLEEP", "VICTORY_REFLEX_SLEEP"]
        .into_iter()
        .find_map(|k| effective.get(k).filter(|v| !v.trim().is_empty()))
        .is_some_and(|v| is_falsy(v));
    if let Some(boost) = effective.get("VICTORY_REFLEX_BOOST").filter(|_| !without_sleep) {
        if is_truthy(boost) || boost.eq_ignore_ascii_case("boost") {
            set_mapped(&mut updates, "XIAOHU_REFLEX", "boost".to_owned());
        } else if is_falsy(boost) {
            set_mapped(&mut updates, "XIAOHU_REFLEX", "on".to_owned());
        }
    }

    // 5. Mouse & Keyboard (`VICTORY_MNK`).
    // Preserve `VICTORY_MNK` (`foxhound`, `mapper`, `1`, `0`, `off`, etc.) so
    // `gameinput::mouse` selects the exact backend without losing the mode name.
    if let Some(mnk) = effective.get("VICTORY_MNK") {
        let lc = mnk.trim().to_ascii_lowercase();
        let mapped = match lc.as_str() {
            "foxhound" => Some("foxhound"),
            "mapper" => Some("mapper"),
            "1" | "on" | "true" | "mnk" | "kbm" | "direct" => Some("mnk"),
            "0" | "off" | "false" | "pad" | "controller" => Some("pad"),
            "auto" => Some("auto"),
            _ => None,
        };
        if let Some(m) = mapped {
            set_mapped(&mut updates, "XIAOHU_CONTROLS", m.to_owned());
        }
    }

    // 6. Hybrid CPU P-Core scheduling (`VICTORY_HYBRID_PCORE`).
    // Map to `hybrid` so `placement::resolve_mode` activates `Mode::Hybrid` soft
    // CPU-sets on hybrid Intel CPUs (and falls back cleanly to `Mode::Fast` on
    // homogeneous CPUs) instead of pinning all title threads onto only the P-cores.
    if let Some(pcore) = effective.get("VICTORY_HYBRID_PCORE") {
        if is_truthy(pcore) || pcore.eq_ignore_ascii_case("hybrid") {
            set_mapped(&mut updates, "XIAOHU_CORES", "hybrid".to_owned());
        } else if pcore.eq_ignore_ascii_case("fast") {
            // The launcher always sends `fast` without frame generation. A pool policy the player asked for only
            // works in `hybrid`, so it would do nothing; processors with one kind of core read `hybrid` as `fast`.
            // Only the words the placement knows: with any other it would keep `legacy` pools, which bind the
            // recording threads to the slow cores.
            const POLICIES: [&str; 10] =
                ["pcore-first", "pcore_first", "pcore", "1", "on", "true", "soft", "cpuset", "cpusets", "wide"];
            let pools_asked = match ["XIAOHU_HYBRID_POOLS", "VICTORY_HYBRID_POOLS"]
                .iter()
                .filter_map(|key| effective.get(*key))
                .map(|v| v.trim())
                .find(|v| !v.is_empty())
            {
                Some(v) => POLICIES.iter().any(|word| v.eq_ignore_ascii_case(word)),
                None => effective.get("XIAOHU_HYBRID_WORKERS").is_some_and(|v| is_truthy(v)),
            };
            let cores = if pools_asked { "hybrid" } else { "fast" };
            set_mapped(&mut updates, "XIAOHU_CORES", cores.to_owned());
        } else if is_falsy(pcore) || pcore.eq_ignore_ascii_case("free") {
            set_mapped(&mut updates, "XIAOHU_CORES", "free".to_owned());
        }
    }

    // 7. FPS cap (`VICTORY_FPS_CAP`, `VICTORY_MENU_FPS`).
    // Reject absurdly low caps (< 10 fps) so a typo or mis-wired mode number (e.g. 3) cannot lock the game to 3 fps.
    if let Some(fps) = effective
        .get("VICTORY_FPS_CAP")
        .or_else(|| effective.get("VICTORY_MENU_FPS"))
        && let Ok(n) = fps.parse::<u32>()
    {
        if (10..1000).contains(&n) {
            set_mapped(&mut updates, "XIAOHU_FRAME_RATE", n.to_string());
        } else if (1..10).contains(&n) {
            tracing::warn!(
                fps = n,
                "VICTORY_FPS_CAP / VICTORY_MENU_FPS refused: absurdly low FPS cap (<10 fps); ignored"
            );
        }
    }

    // 8. NIS sharpening (`VICTORY_NIS_SHARPEN`).
    if let Some(sharp) = effective.get("VICTORY_NIS_SHARPEN") {
        let lc = sharp.to_ascii_lowercase();
        if lc == "off" || lc == "0" || lc == "0.0" {
            set_mapped(&mut updates, "XIAOHU_SHARPENING", "off".to_owned());
        } else if lc == "on" {
            set_mapped(&mut updates, "XIAOHU_SHARPENING", "0.5".to_owned());
        } else if let Ok(v) = sharp.parse::<f64>()
            && (0.0..=1.0).contains(&v)
        {
            if v == 0.0 {
                set_mapped(&mut updates, "XIAOHU_SHARPENING", "off".to_owned());
            } else {
                set_mapped(&mut updates, "XIAOHU_SHARPENING", sharp.clone());
            }
        }
    }

    // 9. PlayStation / DualSense button prompts (`VICTORY_DUALSENSE_ICONS`,
    //    `VICTORY_DUALSENSE_PROMPTS`, `VICTORY_DS5_ICONS`, `VICTORY_PROMPTS`).
    if let Some(prompts) = effective
        .get("VICTORY_PROMPTS")
        .or_else(|| effective.get("VICTORY_DUALSENSE_PROMPTS"))
        .or_else(|| effective.get("VICTORY_DUALSENSE_ICONS"))
        .or_else(|| effective.get("VICTORY_DS5_ICONS"))
    {
        let mapped = match prompts.to_ascii_lowercase().as_str() {
            "1" | "on" | "true" | "ps" | "playstation" | "dualsense" => Some("playstation"),
            "0" | "off" | "false" | "xbox" => Some("xbox"),
            "auto" => Some("auto"),
            "keys" | "keycaps" | "keyboard" | "kb" => Some("keys"),
            _ => None,
        };
        if let Some(m) = mapped {
            set_mapped(&mut updates, "XIAOHU_PROMPTS", m.to_owned());
        }
    }

    // 10. Resolution (`XIAOHU_RESOLUTION`, `VICTORY_RESOLUTION`, `VICTORY_NATIVE_1440P`, `VICTORY_MENU_RES`).
    // Explicit resolution switches (`XIAOHU_RESOLUTION`, `VICTORY_RESOLUTION`, or
    // `XIAOHU_NATIVE_OUTPUT`/`XIAOHU_NATIVE_SIZE` + `VICTORY_*` aliases) always
    // take precedence over legacy `VICTORY_NATIVE_1440P` and `VICTORY_MENU_RES`.
    // Series S modes (Mode 3, 5, 7, 16) default to native 1920x1080 — never let a
    // default Series X `VICTORY_MENU_RES=1440` silently force Series S up to 1440p.
    let map_res = |raw: &str| -> Option<&'static str> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "5120x1440" => Some("5120x1440"),
            "3840x2400" => Some("3840x2400"),
            "4k" | "2160" | "2160p" | "3840x2160" => Some("3840x2160"),
            "3840x1600" => Some("3840x1600"),
            "3840x1200" => Some("3840x1200"),
            "3840x1080" => Some("3840x1080"),
            "3440x1440" => Some("3440x1440"),
            "2880x1920" => Some("2880x1920"),
            "2880x1800" => Some("2880x1800"),
            "2560x1600" => Some("2560x1600"),
            "1440" | "1440p" | "1080to1440" | "2560x1440" => Some("2560x1440"),
            "2560x1080" => Some("2560x1080"),
            "2160x1440" => Some("2160x1440"),
            "1920x1200" => Some("1920x1200"),
            "1080" | "1080p" | "1920x1080" => Some("1920x1080"),
            "1680x1050" => Some("1680x1050"),
            "936" | "936p" | "1664x936" => Some("1664x936"),
            "1600x1200" => Some("1600x1200"),
            "1600x900" => Some("1600x900"),
            "1440x1080" => Some("1440x1080"),
            "1440x900" => Some("1440x900"),
            "1280x960" => Some("1280x960"),
            "1280x800" => Some("1280x800"),
            "720" | "720p" | "1280x720" => Some("1280x720"),
            _ => None,
        }
    };
    let is_series_s = effective
        .get("VICTORY_MENU_CONSOLE")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("series-s"));
    let explicit_native_output = [
        "XIAOHU_NATIVE_OUTPUT",
        "VICTORY_NATIVE_OUTPUT",
        "XIAOHU_NATIVE_SIZE",
        "VICTORY_NATIVE_SIZE",
    ]
    .iter()
    .any(|k| has_non_empty(&effective, k));
    if let Some(res) = effective.get("XIAOHU_RESOLUTION")
        && let Some(m) = map_res(res)
    {
        set_mapped(&mut updates, "XIAOHU_RESOLUTION", m.to_owned());
    } else if let Some(res) = effective.get("VICTORY_RESOLUTION")
        && let Some(m) = map_res(res)
    {
        set_mapped(&mut updates, "XIAOHU_RESOLUTION", m.to_owned());
    } else if !explicit_native_output {
        if effective.get("VICTORY_NATIVE_1440P").is_some_and(|v| is_truthy(v)) {
            set_mapped(&mut updates, "XIAOHU_RESOLUTION", "2560x1440".to_owned());
        } else if let Some(res) = effective.get("VICTORY_MENU_RES") {
            let lc = res.trim().to_ascii_lowercase();
            if !(is_series_s && lc == "1440")
                && let Some(m) = map_res(&lc)
            {
                set_mapped(&mut updates, "XIAOHU_RESOLUTION", m.to_owned());
            }
        }
    }

    updates
}

fn has_non_empty(map: &BTreeMap<String, String>, key: &str) -> bool {
    map.get(key).is_some_and(|v| !v.trim().is_empty())
}

fn is_truthy(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
}

fn is_falsy(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no")
}

fn is_framegen_multiplier(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "2" | "2x" | "3" | "3x" | "4" | "4x" | "5" | "5x" | "6" | "6x"
    )
}

fn is_framegen_enabled(v: &str) -> bool {
    is_truthy(v) || is_framegen_multiplier(v)
}

fn map_framegen_value(v: &str) -> Option<&'static str> {
    match v.trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Some("off"),
        "1" | "2" | "2x" | "on" | "true" | "yes" => Some("2x"),
        "3" | "3x" => Some("3x"),
        "4" | "4x" => Some("4x"),
        "5" | "5x" => Some("5x"),
        "6" | "6x" => Some("6x"),
        _ => None,
    }
}

/// Loads `victory-settings.txt` (if found) and maps `VICTORY_*` toggles into
/// `XIAOHU_*` environment variables at single-threaded process startup, never
/// overriding explicit process environment variables.
///
/// # Safety
/// Must be called on the main thread at process startup before spawning any
/// background threads (including logging or tracing subscribers).
pub unsafe fn load_victory_settings_at_startup() -> SettingsLoadReport {
    let process_env: BTreeMap<String, String> = std::env::vars().collect();
    let explicit_env_keys: BTreeSet<String> = process_env
        .iter()
        .filter(|(_, v)| !v.trim().is_empty())
        .map(|(k, _)| k.clone())
        .collect();

    let file = find_settings_file();
    let file_text = file.as_ref().and_then(|p| match read_settings_text(p) {
        Ok(text) => Some(text),
        Err(error) => {
            tracing::warn!(
                path = %p.display(),
                %error,
                "victory-settings.txt could not be read at startup; continuing with defaults/environment"
            );
            None
        }
    });
    let entries = file_text
        .as_deref()
        .map(parse_settings_file)
        .unwrap_or_default();
    let ignored_keys = file_text
        .as_deref()
        .map(parse_ignored_settings_keys)
        .unwrap_or_default();

    let env_only_updates = resolve_settings_updates(&process_env, &[]);
    let updates = resolve_settings_updates(&process_env, &entries);
    let mut file_applied_keys = BTreeSet::new();
    for (k, v) in &updates {
        if env_only_updates.get(k) != Some(v) {
            file_applied_keys.insert(k.clone());
        }
        // SAFETY: caller guarantees single-threaded startup before threads exist.
        unsafe { std::env::set_var(k, v) };
    }

    let cleared_file_keys = cleared_settings_keys(&entries);
    {
        let mut guard = STARTUP_SOURCES.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(StartupSources {
            loaded_file: file.clone(),
            explicit_env_keys: explicit_env_keys.clone(),
            file_applied_keys: file_applied_keys.clone(),
            cleared_file_keys,
            profile_keys: BTreeSet::new(),
            ignored_keys: ignored_keys.clone(),
            applied: updates.clone(),
        });
    }

    SettingsLoadReport {
        file,
        file_entries: entries.len(),
        env_applied: updates.len(),
        explicit_env_keys,
        file_applied_keys,
        ignored_keys,
    }
}

/// Applies `VICTORY_*` -> `XIAOHU_*` alias mappings for the current process
/// environment after the command line set the names `set_now` in it
/// (`--set VICTORY_...=...`), which win over what the start took from
/// `victory-settings.txt`.
///
/// # Safety
/// Must be called on the main thread before spawning worker threads.
pub unsafe fn apply_victory_env_aliases(set_now: &[String]) {
    let process_env: BTreeMap<String, String> = std::env::vars().collect();
    let mut guard = STARTUP_SOURCES.lock().unwrap_or_else(|e| e.into_inner());
    let mut none = StartupSources::default();
    let sources = guard.as_mut().unwrap_or(&mut none);
    let (updates, dropped) = resolve_set_now(&process_env, set_now, &sources.applied);
    for (k, v) in &updates {
        // SAFETY: caller guarantees single-threaded startup before threads exist.
        unsafe { std::env::set_var(k, v) };
    }
    for k in &dropped {
        // SAFETY: as above.
        unsafe { std::env::remove_var(k) };
    }
    // They are the command line's now, not the file's.
    for k in updates.keys().chain(&dropped).chain(set_now) {
        sources.file_applied_keys.remove(k);
    }
}

/// The variables to set, and those to remove, once the command line gave the
/// names `set_now` their values in `process_env`. The start had mapped the
/// file's lines before that (`applied`), so `--set VICTORY_HW_RT=0` met an
/// `XIAOHU_HW_RT=1` that looked like the player's own and was silently
/// ignored. A name the start set, and that still has that value, gives way to
/// a `VICTORY_*` name on the command line that means the same; one the player
/// gave from outside stays.
fn resolve_set_now(
    process_env: &BTreeMap<String, String>,
    set_now: &[String],
    applied: &BTreeMap<String, String>,
) -> (BTreeMap<String, String>, Vec<String>) {
    let mut env = process_env.clone();
    let mut given_up = Vec::new();
    for key in set_now {
        let Some(rest) = key.strip_prefix("VICTORY_") else { continue };
        let twin = format!("XIAOHU_{rest}");
        // Set to nothing (`--set VICTORY_...=`): what the file's value stood for goes, and nothing takes its place.
        let value = process_env.get(key);
        let alone: BTreeMap<_, _> =
            value.or_else(|| applied.get(key)).map(|v| (key.clone(), v.clone())).into_iter().collect();
        for name in resolve_settings_updates(&alone, &[]).into_keys().chain([twin.clone()]) {
            // (The folder of Streamline is only a second place to look for DLSS: a path named for it stays.)
            let second_place = name == "XIAOHU_DLSS_PATH" && name != twin;
            let ours = applied.get(&name).is_some_and(|v| env.get(&name) == Some(v));
            if ours && !second_place && !set_now.contains(&name) {
                env.remove(&name);
                if name == twin || value.is_none() {
                    given_up.push(name);
                }
            }
        }
    }
    let updates = resolve_settings_updates(&env, &[]);
    // Most switches have no line in the table of names: their readers ask for both, the new one first.
    given_up.retain(|name| !updates.contains_key(name));
    (updates, given_up)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_dirs_use_victory_saves_and_separated_v3_cache() {
        let local = std::env::temp_dir().join("xiaohu-cfg-test");
        let env = |k: &str| match k {
            "LOCALAPPDATA" => Some(local.clone().into_os_string()),
            _ => None,
        };
        let cfg = Config::load_with(env).unwrap();
        assert_eq!(cfg.data_dir, local.join("victory").join("data"));
        assert_eq!(cfg.cache_dir, local.join("victory").join("cache-v3"));
        assert_eq!(cfg.logs_dir, local.join("victory").join("logs"));
        assert!(cfg.game_dir.is_none());
    }

    #[test]
    fn victory_home_and_dir_aliases_work() {
        let home = std::env::temp_dir().join("xiaohu-home-test");
        let game = std::env::temp_dir().join("xiaohu-game-test");
        let env = |k: &str| match k {
            "VICTORY_HOME" => Some(home.clone().into_os_string()),
            "VICTORY_GAME_DIR" => Some(game.clone().into_os_string()),
            _ => None,
        };
        let cfg = Config::load_with(env).unwrap();
        assert_eq!(cfg.data_dir, home.join("data"));
        assert_eq!(cfg.cache_dir, home.join("cache-v3"));
        assert_eq!(cfg.logs_dir, home.join("logs"));
        assert_eq!(cfg.game_dir.as_deref(), Some(game.as_path()));
    }

    #[test]
    fn xiaohu_vars_take_precedence_over_victory_aliases() {
        let base = std::env::temp_dir().join("xiaohu-prec-test");
        let xiaohu_data = base.join("xiaohu-data");
        let vic_data = base.join("vic-data");
        let vic_cache = base.join("vic-cache");
        let env = |k: &str| match k {
            "XIAOHU_DATA_DIR" => Some(xiaohu_data.clone().into_os_string()),
            "VICTORY_DATA_DIR" => Some(vic_data.clone().into_os_string()),
            "VICTORY_CACHE_DIR" => Some(vic_cache.clone().into_os_string()),
            "LOCALAPPDATA" => Some(base.clone().into_os_string()),
            _ => None,
        };
        let cfg = Config::load_with(env).unwrap();
        assert_eq!(cfg.data_dir, xiaohu_data);
        assert_eq!(cfg.cache_dir, vic_cache);
    }

    #[test]
    fn non_ascii_keys_are_skipped_by_both_settings_parsers() {
        let text = "分辨率=1\nVICTORY_FPS_CAP=60\nBAD_KEY=1\n";
        assert_eq!(
            parse_settings_file(text),
            vec![("VICTORY_FPS_CAP".to_owned(), "60".to_owned())]
        );
        assert_eq!(parse_ignored_settings_keys(text), vec!["BAD_KEY".to_owned()]);
    }

    #[test]
    fn parse_settings_handles_bom_comments_quotes_and_prefixes() {
        let text = "\u{FEFF}# comment\r\n; another\r\nVICTORY_HW_RT=1\r\nXIAOHU_DLSS_PRESET = \"K\"\r\nBAD_KEY=1\r\nVICTORY_FPS_CAP=60\r\n";
        let parsed = parse_settings_file(text);
        assert_eq!(
            parsed,
            vec![
                ("VICTORY_HW_RT".to_owned(), "1".to_owned()),
                ("XIAOHU_DLSS_PRESET".to_owned(), "K".to_owned()),
                ("VICTORY_FPS_CAP".to_owned(), "60".to_owned()),
            ]
        );
    }

    #[test]
    fn resolve_maps_victory_toggles_without_overriding_explicit_process_env() {
        let process_env = BTreeMap::from([
            ("XIAOHU_DLSS_PRESET".to_owned(), "M".to_owned()),
            ("VICTORY_FPS_CAP".to_owned(), "120".to_owned()),
        ]);
        let entries = parse_settings_file(
            "VICTORY_HW_RT=1\n\
             VICTORY_FRAMEGEN=3\n\
             VICTORY_FSR_FRAMEGEN=1\n\
             VICTORY_DLSS_PRESET=K\n\
             VICTORY_REFLEX_BOOST=1\n\
             VICTORY_MNK=1\n\
             VICTORY_HYBRID_PCORE=1\n\
             VICTORY_FPS_CAP=60\n\
             VICTORY_NIS_SHARPEN=0.4\n\
             VICTORY_DUALSENSE_TRIGGERS=1\n\
             VICTORY_DUALSENSE_LIGHTBAR=amber\n\
             VICTORY_PAD_RIGHT_CURVE=quadratic\n\
             VICTORY_PAD_BIND_A=pad:b\n\
             VICTORY_DUALSENSE_ICONS=1\n",
        );
        let updates = resolve_settings_updates(&process_env, &entries);

        // Explicit process env wins: XIAOHU_DLSS_PRESET stays M (not overwritten with K),
        // and VICTORY_FPS_CAP=120 from process env wins over 60 in file.
        assert_eq!(updates.get("XIAOHU_DLSS_PRESET"), None);
        assert_eq!(updates.get("VICTORY_FPS_CAP"), None);
        assert_eq!(updates.get("XIAOHU_FRAME_RATE").map(String::as_str), Some("120"));

        // Mapped toggles from victory-settings.txt:
        assert_eq!(updates.get("VICTORY_HW_RT").map(String::as_str), Some("1"));
        assert_eq!(updates.get("XIAOHU_HW_RT").map(String::as_str), Some("1"));
        // VICTORY_FRAMEGEN=3 counts as DLSS FG enabled, so VICTORY_FSR_FRAMEGEN=1
        // keeps generator auto (None) and does NOT clobber 3x down to 2x.
        assert_eq!(updates.get("XIAOHU_FRAME_GENERATOR"), None);
        assert_eq!(updates.get("XIAOHU_FRAME_GENERATION").map(String::as_str), Some("3x"));
        assert_eq!(updates.get("XIAOHU_REFLEX").map(String::as_str), Some("boost"));
        assert_eq!(updates.get("XIAOHU_CONTROLS").map(String::as_str), Some("mnk"));
        assert_eq!(updates.get("XIAOHU_CORES").map(String::as_str), Some("hybrid"));
        assert_eq!(updates.get("XIAOHU_SHARPENING").map(String::as_str), Some("0.4"));
        assert_eq!(updates.get("XIAOHU_DS_TRIGGERS").map(String::as_str), Some("1"));
        assert_eq!(updates.get("XIAOHU_DS_LIGHTBAR").map(String::as_str), Some("amber"));
        assert_eq!(updates.get("XIAOHU_PAD_RIGHT_CURVE").map(String::as_str), Some("quadratic"));
        assert_eq!(updates.get("XIAOHU_PAD_BIND_A").map(String::as_str), Some("pad:b"));
        assert_eq!(updates.get("XIAOHU_PROMPTS").map(String::as_str), Some("playstation"));
    }

    #[test]
    fn a_hybrid_pool_policy_is_not_lost_to_the_launchers_fast_cores() {
        let launcher = BTreeMap::from([("VICTORY_HYBRID_PCORE".to_owned(), "fast".to_owned())]);
        let cores = |file: &str| {
            resolve_settings_updates(&launcher, &parse_settings_file(file)).get("XIAOHU_CORES").cloned()
        };
        assert_eq!(cores("").as_deref(), Some("fast"));
        assert_eq!(cores("XIAOHU_HYBRID_POOLS=legacy\n").as_deref(), Some("fast"));
        assert_eq!(cores("XIAOHU_HYBRID_POOLS=0\n").as_deref(), Some("fast"));
        assert_eq!(cores("XIAOHU_HYBRID_POOLS=wide\n").as_deref(), Some("hybrid"));
        assert_eq!(cores("XIAOHU_HYBRID_POOLS=widee\n").as_deref(), Some("fast"), "an unknown word changes nothing");
        assert_eq!(
            cores("XIAOHU_HYBRID_POOLS=legacy\nXIAOHU_HYBRID_WORKERS=1\n").as_deref(),
            Some("fast"),
            "a named policy wins over the workers' one"
        );
        assert_eq!(cores("VICTORY_HYBRID_POOLS=soft\n").as_deref(), Some("hybrid"));
        assert_eq!(cores("XIAOHU_HYBRID_WORKERS=1\n").as_deref(), Some("hybrid"));
        // The player's own placement wins over both.
        assert_eq!(cores("XIAOHU_CORES=fast\nXIAOHU_HYBRID_POOLS=wide\n").as_deref(), Some("fast"));
    }

    #[test]
    fn resolve_maps_ultraperformance_for_dlss_and_pc_fsr_and_explicit_reflex_wins() {
        let empty = BTreeMap::new();
        let dlss_up = parse_settings_file("VICTORY_MENU_DLSS=ultraperformance\n");
        let u_dlss = resolve_settings_updates(&empty, &dlss_up);
        assert_eq!(u_dlss.get("XIAOHU_UPSCALER").map(String::as_str), Some("dlss"));
        assert_eq!(u_dlss.get("XIAOHU_UPSCALER_SCALE").map(String::as_str), Some("0.3333"));

        let fsr_up = parse_settings_file("VICTORY_PC_FSR=1\nVICTORY_MENU_DLSS=ultraperformance\n");
        let u_fsr = resolve_settings_updates(&empty, &fsr_up);
        assert_eq!(u_fsr.get("XIAOHU_UPSCALER").map(String::as_str), Some("fsr"));
        assert_eq!(u_fsr.get("XIAOHU_UPSCALER_SCALE").map(String::as_str), Some("0.3333"));

        for alias in ["ultraquality", "ultra_quality", "ultra quality", "ultra-quality", "Ultra-Quality"] {
            let dlss_uq = parse_settings_file(&format!("VICTORY_MENU_DLSS={alias}\n"));
            let u_dlss_uq = resolve_settings_updates(&empty, &dlss_uq);
            assert_eq!(u_dlss_uq.get("XIAOHU_UPSCALER").map(String::as_str), Some("dlss"), "{alias}");
            assert_eq!(u_dlss_uq.get("XIAOHU_UPSCALER_SCALE").map(String::as_str), Some("0.77"), "{alias}");

            let fsr_uq = parse_settings_file(&format!("VICTORY_PC_FSR=1\nVICTORY_DLSS_MODE={alias}\n"));
            let u_fsr_uq = resolve_settings_updates(&empty, &fsr_uq);
            assert_eq!(u_fsr_uq.get("XIAOHU_UPSCALER").map(String::as_str), Some("fsr"), "{alias}");
            assert_eq!(u_fsr_uq.get("XIAOHU_UPSCALER_SCALE").map(String::as_str), Some("0.77"), "{alias}");
        }

        for alias in ["dlaa", "native", "DLAA"] {
            let dlss_nat = parse_settings_file(&format!("VICTORY_MENU_DLSS={alias}\n"));
            let u_dlss_nat = resolve_settings_updates(&empty, &dlss_nat);
            assert_eq!(u_dlss_nat.get("XIAOHU_UPSCALER").map(String::as_str), Some("dlss"), "{alias}");
            assert_eq!(u_dlss_nat.get("XIAOHU_UPSCALER_SCALE").map(String::as_str), Some("1.0"), "{alias}");
        }

        let reflex_on = parse_settings_file("VICTORY_REFLEX=on\nVICTORY_REFLEX_BOOST=1\n");
        let u_reflex = resolve_settings_updates(&empty, &reflex_on);
        assert_eq!(u_reflex.get("XIAOHU_REFLEX").map(String::as_str), Some("on"));

        // The launcher's boost is no choice of the player's where the sleep before the tick is off.
        let reflex = |env: &[(&str, &str)], file: &str| {
            let env = env.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect();
            resolve_settings_updates(&env, &parse_settings_file(file)).get("XIAOHU_REFLEX").cloned()
        };
        let launcher = ("VICTORY_REFLEX_BOOST", "1");
        assert_eq!(reflex(&[launcher], "").as_deref(), Some("boost"));
        assert_eq!(reflex(&[launcher], "XIAOHU_REFLEX_SLEEP=1\n").as_deref(), Some("boost"));
        for off in ["XIAOHU_REFLEX_SLEEP=0\n", "VICTORY_REFLEX_SLEEP= Off \n"] {
            assert_eq!(reflex(&[launcher], off), None, "{off:?}");
            assert_eq!(reflex(&[("VICTORY_REFLEX_BOOST", "0")], off), None, "{off:?}");
            assert_eq!(reflex(&[launcher], &format!("{off}VICTORY_REFLEX=boost\n")).as_deref(), Some("boost"));
        }
        assert_eq!(reflex(&[launcher, ("XIAOHU_REFLEX_SLEEP", "0")], ""), None);

        let al2_file = parse_settings_file("VICTORY_ANTILAG2=1\n");
        let u_al2 = resolve_settings_updates(&empty, &al2_file);
        assert_eq!(u_al2.get("XIAOHU_ANTILAG2").map(String::as_str), Some("1"));
        let mut env_off = BTreeMap::new();
        env_off.insert("XIAOHU_ANTILAG2".to_owned(), "0".to_owned());
        let u_al2_env = resolve_settings_updates(&env_off, &al2_file);
        assert_eq!(u_al2_env.get("XIAOHU_ANTILAG2"), None);
    }

    #[test]
    fn resolve_maps_framegen_multipliers_cleanly() {
        let empty = BTreeMap::new();
        let entries = parse_settings_file("VICTORY_FRAMEGEN=3\n");
        let updates = resolve_settings_updates(&empty, &entries);
        assert_eq!(updates.get("XIAOHU_FRAME_GENERATION").map(String::as_str), Some("3x"));

        // VICTORY_FRAMEGEN=1 + VICTORY_FRAMEGEN_X=4 + VICTORY_FSR_FRAMEGEN=1 must stay 4x (auto).
        let combo_4x = parse_settings_file(
            "VICTORY_FRAMEGEN=1\nVICTORY_FRAMEGEN_X=4\nVICTORY_FSR_FRAMEGEN=1\n",
        );
        let u_combo = resolve_settings_updates(&empty, &combo_4x);
        assert_eq!(u_combo.get("XIAOHU_FRAME_GENERATION").map(String::as_str), Some("4x"));
        assert_eq!(u_combo.get("XIAOHU_FRAME_GENERATOR"), None);

        // VICTORY_FRAMEGEN=1 + VICTORY_FRAMEGEN_X=0 (ready, off) -> "off".
        let ready_off = parse_settings_file("VICTORY_FRAMEGEN=1\nVICTORY_FRAMEGEN_X=0\n");
        let u_ready_off = resolve_settings_updates(&empty, &ready_off);
        assert_eq!(u_ready_off.get("XIAOHU_FRAME_GENERATION").map(String::as_str), Some("off"));

        // Boolean VICTORY_FRAMEGEN=1 must not clobber VICTORY_MENU_FRAMEGEN=4.
        let menu_4x = parse_settings_file("VICTORY_FRAMEGEN=1\nVICTORY_MENU_FRAMEGEN=4\n");
        let u_menu4 = resolve_settings_updates(&empty, &menu_4x);
        assert_eq!(u_menu4.get("XIAOHU_FRAME_GENERATION").map(String::as_str), Some("4x"));

        // 5x and 6x must NOT be clamped down to 4x.
        let x5 = parse_settings_file("VICTORY_FRAMEGEN_X=5\n");
        let u_x5 = resolve_settings_updates(&empty, &x5);
        assert_eq!(u_x5.get("XIAOHU_FRAME_GENERATION").map(String::as_str), Some("5x"));
        let x6 = parse_settings_file("VICTORY_FRAMEGEN_X=6\n");
        let u_x6 = resolve_settings_updates(&empty, &x6);
        assert_eq!(u_x6.get("XIAOHU_FRAME_GENERATION").map(String::as_str), Some("6x"));

        // VICTORY_FSR_FRAMEGEN=4 means FSR 4 ML (NOT 4x multiplier) -> "2x" + "fsr".
        let fsr4 = parse_settings_file("VICTORY_FSR_FRAMEGEN=4\n");
        let u_fsr4 = resolve_settings_updates(&empty, &fsr4);
        assert_eq!(u_fsr4.get("XIAOHU_FRAME_GENERATION").map(String::as_str), Some("2x"));
        assert_eq!(u_fsr4.get("XIAOHU_FRAME_GENERATOR").map(String::as_str), Some("fsr"));

        // VICTORY_MENU_FG_TYPE=vfg and mvfg + VICTORY_VFG_X=4 -> "mvfg" + "4x".
        for fg_type in ["vfg", "mvfg"] {
            let vfg = parse_settings_file(&format!(
                "VICTORY_MENU_FG_TYPE={fg_type}\nVICTORY_VFG_X=4\n"
            ));
            let u_vfg = resolve_settings_updates(&empty, &vfg);
            assert_eq!(u_vfg.get("XIAOHU_FRAME_GENERATOR").map(String::as_str), Some("mvfg"));
            assert_eq!(u_vfg.get("XIAOHU_FRAME_GENERATION").map(String::as_str), Some("4x"));
        }

        // VICTORY_MVFG=3x (without explicit dlss/fsr or VICTORY_FRAMEGEN) -> "mvfg" + "3x".
        let mvfg = parse_settings_file("VICTORY_MVFG=3x\n");
        let u_mvfg = resolve_settings_updates(&empty, &mvfg);
        assert_eq!(u_mvfg.get("XIAOHU_FRAME_GENERATOR").map(String::as_str), Some("mvfg"));
        assert_eq!(u_mvfg.get("XIAOHU_FRAME_GENERATION").map(String::as_str), Some("3x"));

        // Explicit falsy VICTORY_FRAMEGEN=0 with no FSR/VFG -> "off".
        let fg_off = parse_settings_file("VICTORY_FRAMEGEN=0\nVICTORY_FRAMEGEN_X=4\n");
        let u_off = resolve_settings_updates(&empty, &fg_off);
        assert_eq!(u_off.get("XIAOHU_FRAME_GENERATION").map(String::as_str), Some("off"));

        // 0 and 1000 mean uncapped in Xiaohu and must not set XIAOHU_FRAME_RATE.
        let uncapped = parse_settings_file("VICTORY_FPS_CAP=0\nVICTORY_MENU_FPS=1000\n");
        let updates = resolve_settings_updates(&empty, &uncapped);
        assert_eq!(updates.get("XIAOHU_FRAME_RATE"), None);

        // Absurdly low FPS caps (< 10, e.g. 3) must be refused and never set XIAOHU_FRAME_RATE.
        let low_cap = parse_settings_file("VICTORY_FPS_CAP=3\nVICTORY_MENU_FPS=3\n");
        let u_low = resolve_settings_updates(&empty, &low_cap);
        assert_eq!(u_low.get("XIAOHU_FRAME_RATE"), None);

        let low_menu = parse_settings_file("VICTORY_MENU_FPS=9\n");
        let u_low_menu = resolve_settings_updates(&empty, &low_menu);
        assert_eq!(u_low_menu.get("XIAOHU_FRAME_RATE"), None);

        let valid_min = parse_settings_file("VICTORY_MENU_FPS=10\n");
        let u_min = resolve_settings_updates(&empty, &valid_min);
        assert_eq!(u_min.get("XIAOHU_FRAME_RATE").map(String::as_str), Some("10"));
    }

    #[test]
    fn mode3_series_s_stays_1080p_while_series_x_keeps_1440p() {
        let empty = BTreeMap::new();
        // Mode 3 with explicit 1080 -> 1920x1080
        let s1080 = parse_settings_file("VICTORY_MENU_CONSOLE=series-s\nVICTORY_MENU_RES=1080\n");
        let u = resolve_settings_updates(&empty, &s1080);
        assert_eq!(u.get("XIAOHU_RESOLUTION").map(String::as_str), Some("1920x1080"));

        // Stale/default VICTORY_MENU_RES=1440 on Series S must NOT force 2560x1440
        let stale = parse_settings_file("VICTORY_MENU_CONSOLE=series-s\nVICTORY_MENU_RES=1440\n");
        let u2 = resolve_settings_updates(&empty, &stale);
        assert_eq!(u2.get("XIAOHU_RESOLUTION"), None);

        // Series X Mode 1 with VICTORY_NATIVE_1440P=1 or VICTORY_MENU_RES=1440 -> 2560x1440
        let x1440 = parse_settings_file("VICTORY_MENU_CONSOLE=series-x\nVICTORY_NATIVE_1440P=1\nVICTORY_MENU_RES=1440\n");
        let u3 = resolve_settings_updates(&empty, &x1440);
        assert_eq!(u3.get("XIAOHU_RESOLUTION").map(String::as_str), Some("2560x1440"));

        // Explicit XIAOHU_RESOLUTION / VICTORY_RESOLUTION (including new aspect-grouped sizes)
        // must take precedence over VICTORY_NATIVE_1440P and VICTORY_MENU_RES.
        let explicit_v = parse_settings_file(
            "VICTORY_RESOLUTION=2560x1600\nVICTORY_NATIVE_1440P=1\nVICTORY_MENU_RES=1080\n",
        );
        let u4 = resolve_settings_updates(&empty, &explicit_v);
        assert_eq!(u4.get("XIAOHU_RESOLUTION").map(String::as_str), Some("2560x1600"));

        let explicit_x = parse_settings_file(
            "XIAOHU_RESOLUTION=3840x1600\nVICTORY_RESOLUTION=1920x1080\nVICTORY_NATIVE_1440P=1\n",
        );
        let u5 = resolve_settings_updates(&empty, &explicit_x);
        assert_eq!(u5.get("XIAOHU_RESOLUTION").map(String::as_str), Some("3840x1600"));

        // Explicit XIAOHU_NATIVE_OUTPUT must not be shadowed by legacy VICTORY_MENU_RES.
        let native_out = parse_settings_file(
            "XIAOHU_NATIVE_OUTPUT=3840x1200\nVICTORY_NATIVE_1440P=1\nVICTORY_MENU_RES=1080\n",
        );
        let u6 = resolve_settings_updates(&empty, &native_out);
        assert_eq!(u6.get("XIAOHU_RESOLUTION"), None);
    }

    fn vars(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect()
    }

    /// The old name in the environment and the new one in the file are one
    /// switch, and the environment wins, whichever name it uses.
    #[test]
    fn a_line_of_the_file_does_not_beat_the_environment_under_its_other_name() {
        let file = parse_settings_file("XIAOHU_HW_RT=1\nXIAOHU_FRAME_INTERVAL_US=33333\nXIAOHU_ANISO_16=1\n");
        let updates = resolve_settings_updates(
            &vars(&[("VICTORY_HW_RT", "0"), ("VICTORY_FRAME_INTERVAL_US", "16667"), ("VICTORY_ANISO_16", " ")]),
            &file,
        );
        assert_eq!(updates.get("XIAOHU_HW_RT").map(String::as_str), Some("0"));
        assert_eq!(updates.get("XIAOHU_FRAME_INTERVAL_US"), None, "its reader finds the environment's");
        assert_eq!(updates.get("XIAOHU_ANISO_16").map(String::as_str), Some("1"), "a blank value says nothing");
        // The launcher hands the file's line on beside a value of its own: as before, the new name is asked first.
        let updates = resolve_settings_updates(&vars(&[("VICTORY_HW_RT", "0"), ("XIAOHU_HW_RT", "1")]), &file);
        assert_eq!(updates.get("XIAOHU_HW_RT"), None);
    }

    #[test]
    fn a_name_set_on_the_command_line_beats_what_the_start_took_from_the_file() {
        // What `--set` does, on what the start made of `file` and `shell`.
        let after = |file: &str, shell: &[(&str, &str)], set: &[(&str, &str)]| {
            let mut env = vars(shell);
            let applied = resolve_settings_updates(&env, &parse_settings_file(file));
            env.extend(applied.clone());
            for &(k, v) in set {
                if v.is_empty() { env.remove(k) } else { env.insert(k.to_owned(), v.to_owned()) };
            }
            let named: Vec<String> = set.iter().map(|(k, _)| (*k).to_owned()).collect();
            let (updates, dropped) = resolve_set_now(&env, &named, &applied);
            env.extend(updates);
            for k in &dropped {
                env.remove(k);
            }
            move |name: &str| env.get(name).cloned().unwrap_or_default()
        };
        for file in ["VICTORY_HW_RT=1", "XIAOHU_HW_RT=1"] {
            assert_eq!(after(file, &[], &[("VICTORY_HW_RT", "0")])("XIAOHU_HW_RT"), "0", "{file}");
            assert_eq!(after(file, &[], &[("XIAOHU_HW_RT", "0")])("XIAOHU_HW_RT"), "0", "{file}");
        }
        // A name that is worked out from others.
        let fg = after("VICTORY_FRAMEGEN=3", &[], &[("VICTORY_FRAMEGEN", "0")]);
        assert_eq!(fg("XIAOHU_FRAME_GENERATION"), "off");
        // A switch without a line in the table: its reader asks for XIAOHU_ first.
        let plain = after("XIAOHU_NO_SUCH_SWITCH=1", &[], &[("VICTORY_NO_SUCH_SWITCH", "0")]);
        assert_eq!((plain("XIAOHU_NO_SUCH_SWITCH"), plain("VICTORY_NO_SUCH_SWITCH")), (String::new(), "0".to_owned()));
        // Set to nothing: back to the default.
        assert_eq!(after("VICTORY_HW_RT=1", &[], &[("VICTORY_HW_RT", "")])("XIAOHU_HW_RT"), "");
        let fg = after("VICTORY_FRAMEGEN=3", &[], &[("VICTORY_FRAMEGEN", "")]);
        assert_eq!(fg("XIAOHU_FRAME_GENERATION"), "");
        // What the player gave from outside stays, and so does the file where nothing was set.
        assert_eq!(after("", &[("XIAOHU_HW_RT", "1")], &[("VICTORY_HW_RT", "0")])("XIAOHU_HW_RT"), "1");
        assert_eq!(after("VICTORY_HW_RT=1", &[], &[("VICTORY_ANISO_16", "0")])("XIAOHU_HW_RT"), "1");
        // Both names on the command line: the new one is asked first, as everywhere.
        let both = after("XIAOHU_HW_RT=1", &[], &[("XIAOHU_HW_RT", "1"), ("VICTORY_HW_RT", "0")]);
        assert_eq!(both("XIAOHU_HW_RT"), "1");
        // The folder of Streamline does not take the place of a path named for DLSS.
        let path = after("XIAOHU_DLSS_PATH=D:\\dlss", &[], &[("VICTORY_STREAMLINE_DIR", "D:\\sl")]);
        assert_eq!((path("XIAOHU_DLSS_PATH"), path("XIAOHU_STREAMLINE_DIR")), ("D:\\dlss".to_owned(), "D:\\sl".to_owned()));
    }

    #[test]
    fn rt_shader_key_aliases_map_cleanly_without_overriding_xiaohu() {
        let process_env = BTreeMap::from([("XIAOHU_HWRT_MIN_T".to_owned(), "0".to_owned())]);
        let entries = parse_settings_file(
            "VICTORY_BVH_MISS=1\n\
             VICTORY_HW_RT_LIFT=0\n\
             VICTORY_HWRT_MIN_T=1\n",
        );
        let updates = resolve_settings_updates(&process_env, &entries);
        assert_eq!(updates.get("XIAOHU_BVH_MISS").map(String::as_str), Some("1"));
        assert_eq!(updates.get("XIAOHU_HW_RT_LIFT").map(String::as_str), Some("0"));
        // Explicit XIAOHU_HWRT_MIN_T in process_env must not be overwritten.
        assert_eq!(updates.get("XIAOHU_HWRT_MIN_T"), None);
    }

    #[test]
    fn resolve_preserves_victory_mnk_backends_and_off_state() {
        let empty = BTreeMap::new();
        for (raw, want_controls) in [
            ("foxhound", "foxhound"),
            ("mapper", "mapper"),
            ("1", "mnk"),
            ("0", "pad"),
            ("off", "pad"),
        ] {
            let entries = parse_settings_file(&format!("VICTORY_MNK={raw}\n"));
            let updates = resolve_settings_updates(&empty, &entries);
            assert_eq!(updates.get("VICTORY_MNK").map(String::as_str), Some(raw));
            assert_eq!(
                updates.get("XIAOHU_CONTROLS").map(String::as_str),
                Some(want_controls)
            );
        }
        // Empty VICTORY_MNK= in victory-settings.txt does not force mnk.
        let cleared = parse_settings_file("VICTORY_MNK=\n");
        let updates = resolve_settings_updates(&empty, &cleared);
        assert_eq!(updates.get("VICTORY_MNK"), None);
        assert_eq!(updates.get("XIAOHU_CONTROLS"), None);
    }
}

#[cfg(test)]
mod pipeline_dir_tests {
    use super::*;

    fn env(v: &str) -> Option<&OsStr> {
        Some(OsStr::new(v))
    }

    #[test]
    fn saturating_decimal_parse_saturates_and_rejects_malformed() {
        assert_eq!(parse_saturating_u128("0"), Some(0));
        assert_eq!(parse_saturating_u128("  +42 "), Some(42));
        assert_eq!(parse_saturating_u128("18446744073709551615"), Some(u64::MAX as u128));
        // Past the width is still enormous, never a fallback.
        assert_eq!(parse_saturating_u128("18446744073709551616"), Some(18446744073709551616));
        assert_eq!(
            parse_saturating_u128("340282366920938463463374607431768211455"),
            Some(u128::MAX)
        );
        assert_eq!(
            parse_saturating_u128("340282366920938463463374607431768211456"),
            Some(u128::MAX)
        );
        for bad in ["", " ", "+", "-1", "1.5", "12x", "x12"] {
            assert_eq!(parse_saturating_u128(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn neither_asks_for_no_pipelines_folder() {
        assert_eq!(pipelines_override(None, None), None);
    }

    #[test]
    fn the_environment_names_the_pipelines_folder() {
        assert_eq!(
            pipelines_override(env(r"D:\pso"), None),
            Some((PathBuf::from(r"D:\pso"), PipelinesFrom::Env))
        );
    }

    #[test]
    fn the_settings_file_names_the_pipelines_folder() {
        assert_eq!(
            pipelines_override(None, Some(r"E:\xiaohu\pipelines")),
            Some((PathBuf::from(r"E:\xiaohu\pipelines"), PipelinesFrom::Settings))
        );
    }

    #[test]
    fn the_environment_wins_over_the_settings_file() {
        assert_eq!(
            pipelines_override(env(r"D:\pso"), Some(r"E:\xiaohu\pipelines")),
            Some((PathBuf::from(r"D:\pso"), PipelinesFrom::Env))
        );
    }

    #[test]
    fn an_empty_environment_value_is_as_unset() {
        assert_eq!(pipelines_override(env(""), None), None);
        assert_eq!(
            pipelines_override(env(""), Some(r"E:\xiaohu\pipelines")),
            Some((PathBuf::from(r"E:\xiaohu\pipelines"), PipelinesFrom::Settings))
        );
    }

    #[test]
    fn default_or_nothing_in_the_settings_file_is_as_unset() {
        for nothing in ["", "   ", "default", "Default", " default ", "\"\""] {
            assert_eq!(pipelines_override(None, Some(nothing)), None, "{nothing:?}");
        }
        assert_eq!(
            pipelines_override(env(r"D:\pso"), Some("default")),
            Some((PathBuf::from(r"D:\pso"), PipelinesFrom::Env))
        );
    }

    #[test]
    fn the_settings_file_value_is_trimmed_and_unquoted() {
        assert_eq!(
            pipelines_override(None, Some("  \"E:\\my cache\\pipelines\" ")),
            Some((PathBuf::from(r"E:\my cache\pipelines"), PipelinesFrom::Settings))
        );
    }

    /// cmd keeps the quotes of `set XIAOHU_PIPELINE_CACHE_DIR="D:\my pso"` and
    /// the space before `&&`; the variable is read as the file's value is.
    #[test]
    fn the_environment_value_is_trimmed_and_unquoted() {
        for value in ["\"D:\\my pso\"", "D:\\my pso ", " \"D:\\my pso\" "] {
            assert_eq!(
                pipelines_override(env(value), None),
                Some((PathBuf::from(r"D:\my pso"), PipelinesFrom::Env)),
                "{value:?}"
            );
        }
        // Quotes alone are as unset.
        assert_eq!(pipelines_override(env("\"\""), None), None);
    }

    /// A plain, unquoted value passes through byte-identical.
    #[test]
    fn a_plain_environment_value_is_taken_as_it_is() {
        assert_eq!(env_path_value(OsStr::new(r"D:\pso")), Some(PathBuf::from(r"D:\pso")));
    }

    /// cmd keeps the quotes of `set XIAOHU_CACHE_DIR="D:\my pso"`; the value is
    /// read as `pipelines_override` reads it, and quotes alone are as unset.
    #[test]
    fn an_environment_path_value_is_trimmed_and_unquoted() {
        assert_eq!(
            env_path_value(OsStr::new("\"D:\\my pso\"")),
            Some(PathBuf::from(r"D:\my pso"))
        );
        assert_eq!(env_path_value(OsStr::new("\"\"")), None);
    }

    /// A folder of this test's own under the system's temporary folder.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xiaohu-core-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_cache_folder_elsewhere_is_created_and_absolute() {
        let root = scratch("made");
        let made = cache_dir_at(&root.join("a").join("pipelines")).expect("a folder under the temporary folder");
        assert!(made.is_absolute());
        assert!(made.is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_cache_folder_that_cannot_be_made_is_refused() {
        let root = scratch("refused");
        std::fs::create_dir_all(&root).expect("the scratch folder");
        let file = root.join("a-file");
        std::fs::write(&file, b"").expect("the scratch file");
        assert!(cache_dir_at(&file.join("pipelines")).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An empty `XDG_CACHE_HOME` (exported blank by some session scripts)
    /// or `LOCALAPPDATA` is as unset, and a relative one is ignored, as the
    /// XDG base directory rule asks: the folders must not land relative to
    /// the current folder.
    #[cfg(unix)]
    #[test]
    fn an_empty_or_relative_base_folder_is_as_unset() {
        let home = env("/home/u");
        let cache = Some(PathBuf::from("/home/u/.cache"));
        assert_eq!(default_base(None, env(""), home), cache);
        assert_eq!(default_base(env(""), None, home), cache);
        assert_eq!(default_base(env(""), env(""), home), cache);
        assert_eq!(default_base(None, env("cache"), home), cache);
        assert_eq!(default_base(None, None, env("")), None);
        assert_eq!(
            default_base(None, env("/xdg"), home),
            Some(PathBuf::from("/xdg"))
        );
        assert_eq!(
            default_base(env("/local"), env("/xdg"), home),
            Some(PathBuf::from("/local"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn an_empty_or_relative_base_folder_is_as_unset_windows() {
        let home = env(r"D:\users\u");
        let cache = Some(PathBuf::from(r"D:\users\u\.cache"));
        assert_eq!(default_base(None, env(""), home), cache);
        assert_eq!(default_base(env(""), None, home), cache);
        assert_eq!(default_base(env(""), env(""), home), cache);
        assert_eq!(default_base(env(r"relative\local"), env("cache"), home), cache);
        assert_eq!(default_base(None, None, env("")), None);
        assert_eq!(
            default_base(None, env(r"D:\xdg"), home),
            Some(PathBuf::from(r"D:\xdg"))
        );
        assert_eq!(
            default_base(env(r"D:\local"), env(r"D:\xdg"), home),
            Some(PathBuf::from(r"D:\local"))
        );
    }

    /// Relative and drive-relative Windows paths are as unset, so defaults
    /// never depend on the current folder.
    #[cfg(windows)]
    #[test]
    fn windows_default_base_ignores_relative_paths_and_uses_priority_order() {
        let home = env(r"C:\Users\u");
        let home_cache = Some(PathBuf::from(r"C:\Users\u\.cache"));
        assert_eq!(default_base(None, env("cache"), home), home_cache);
        assert_eq!(default_base(None, env(r"E:xdg"), home), home_cache);
        assert_eq!(
            default_base(env("cache"), env(r"E:\xdg"), home),
            Some(PathBuf::from(r"E:\xdg"))
        );
        assert_eq!(
            default_base(None, env(r"E:\xdg"), home),
            Some(PathBuf::from(r"E:\xdg"))
        );
        assert_eq!(
            default_base(env(r"D:\local"), env(r"E:\xdg"), home),
            Some(PathBuf::from(r"D:\local"))
        );
    }
    #[test]
    fn a_cache_folder_inside_the_source_tree_is_refused() {
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("pipelines-never-made");
        assert!(cache_dir_at(&inside).is_err());
        assert!(!inside.exists());
    }

    #[test]
    #[should_panic(expected = "TestHome")]
    fn home_dir_refuses_real_profile_without_test_home() {
        let _ = home_dir();
    }

    #[test]
    fn config_load_and_home_dir_resolve_inside_test_home() {
        let home = crate::test_home::TestHome::new("core-config");
        assert_eq!(home_dir().unwrap(), home.path());
        assert_eq!(home_override().as_deref(), Some(home.path()));
        let cfg = Config::load().unwrap();
        assert_eq!(cfg.data_dir, home.data_dir());
        assert_eq!(cfg.cache_dir, home.cache_dir());
        assert_eq!(cfg.logs_dir, home.logs_dir());
    }

    #[test]
    fn victory_vsync_maps_to_xiaohu_vsync_and_shell_tearing_beats_file_vsync() {
        let env_empty: BTreeMap<String, String> = BTreeMap::new();
        let from_file = vec![("VICTORY_VSYNC".to_owned(), "1".to_owned())];
        let u = resolve_settings_updates(&env_empty, &from_file);
        assert_eq!(u.get("XIAOHU_VSYNC").map(String::as_str), Some("1"));

        // Explicit shell XIAOHU_TEARING=0 must not be overridden by a saved XIAOHU_VSYNC=0 in victory-settings.txt.
        let mut env_tearing = BTreeMap::new();
        env_tearing.insert("XIAOHU_TEARING".to_owned(), "0".to_owned());
        let file_vsync_off = vec![("XIAOHU_VSYNC".to_owned(), "0".to_owned())];
        let u2 = resolve_settings_updates(&env_tearing, &file_vsync_off);
        assert_eq!(u2.get("XIAOHU_VSYNC"), None);

        // Explicit shell VICTORY_VSYNC=0 still maps to XIAOHU_VSYNC=0 even when XIAOHU_TEARING=0 is set.
        let mut env_both = BTreeMap::new();
        env_both.insert("XIAOHU_TEARING".to_owned(), "0".to_owned());
        env_both.insert("VICTORY_VSYNC".to_owned(), "0".to_owned());
        let u3 = resolve_settings_updates(&env_both, &[]);
        assert_eq!(u3.get("XIAOHU_VSYNC").map(String::as_str), Some("0"));
    }

    #[test]
    fn mfg_unlocker_env_wins_over_saved_file_across_both_aliases() {
        let env_empty: BTreeMap<String, String> = BTreeMap::new();
        let from_file_victory = vec![("VICTORY_MFG_UNLOCKER".to_owned(), "1".to_owned())];
        let u = resolve_settings_updates(&env_empty, &from_file_victory);
        assert_eq!(u.get("XIAOHU_MFG_UNLOCKER").map(String::as_str), Some("1"));

        // Explicit shell VICTORY_MFG_UNLOCKER=1 must not be overridden by saved XIAOHU_MFG_UNLOCKER=0.
        let mut env_vic = BTreeMap::new();
        env_vic.insert("VICTORY_MFG_UNLOCKER".to_owned(), "1".to_owned());
        let file_off = vec![("XIAOHU_MFG_UNLOCKER".to_owned(), "0".to_owned())];
        let u2 = resolve_settings_updates(&env_vic, &file_off);
        assert_eq!(u2.get("XIAOHU_MFG_UNLOCKER").map(String::as_str), Some("1"));

        // Explicit shell XIAOHU_MFG_UNLOCKER=0 must not be overridden by saved VICTORY_MFG_UNLOCKER=1.
        let mut env_xh = BTreeMap::new();
        env_xh.insert("XIAOHU_MFG_UNLOCKER".to_owned(), "0".to_owned());
        let u3 = resolve_settings_updates(&env_xh, &from_file_victory);
        assert_eq!(u3.get("XIAOHU_MFG_UNLOCKER"), None);
        assert_eq!(u3.get("VICTORY_MFG_UNLOCKER"), None);
    }

    #[test]
    fn victory_wine_start_aliases_to_xiaohu() {
        let entries = parse_settings_file("VICTORY_WINE_START=0\n");
        let updates = resolve_settings_updates(&BTreeMap::new(), &entries);
        assert_eq!(updates.get("XIAOHU_WINE_START").map(String::as_str), Some("0"));
    }

    #[test]
    fn launch_gate_victory_allow_direct_start_maps_to_xiaohu_alias() {
        let mut proc_env = BTreeMap::new();
        proc_env.insert("VICTORY_ALLOW_DIRECT_START".to_owned(), "1".to_owned());
        let u = resolve_settings_updates(&proc_env, &[]);
        assert_eq!(
            u.get("XIAOHU_ALLOW_DIRECT_START").map(String::as_str),
            Some("1")
        );
    }

    #[test]
    fn decode_and_parse_handle_utf16_bom_ansi_and_lowercase_hand_added_keys() {
        let raw = "# hand-added switches\r\nxiaohu_rt_counters=1\r\nXIAOHU_STREAM_BUDGET=\"2200\"\r\nvictory_ram16_profile=1\r\n";
        let mut utf16le = vec![0xFFu8, 0xFE];
        utf16le.extend(raw.encode_utf16().flat_map(u16::to_le_bytes));
        let mut utf16be = vec![0xFEu8, 0xFF];
        utf16be.extend(raw.encode_utf16().flat_map(u16::to_be_bytes));

        for bytes in [utf16le.as_slice(), utf16be.as_slice()] {
            let decoded = decode_settings_bytes(bytes);
            let parsed = parse_settings_file(&decoded);
            assert_eq!(
                parsed,
                vec![
                    ("XIAOHU_RT_COUNTERS".to_owned(), "1".to_owned()),
                    ("XIAOHU_STREAM_BUDGET".to_owned(), "2200".to_owned()),
                    ("VICTORY_RAM16_PROFILE".to_owned(), "1".to_owned()),
                ]
            );
            assert!(parse_ignored_settings_keys(&decoded).is_empty());
        }

        // Stray non-UTF-8 byte in an ANSI comment must not drop valid keys.
        let ansi = b"# r\xE9glages\r\nXIAOHU_RT_COUNTERS=1\r\n";
        let decoded_ansi = decode_settings_bytes(ansi);
        assert_eq!(
            parse_settings_file(&decoded_ansi),
            vec![("XIAOHU_RT_COUNTERS".to_owned(), "1".to_owned())]
        );
    }

    #[test]
    fn cleared_settings_keys_tracks_explicit_empty_last_line_only() {
        let entries = parse_settings_file(
            "VICTORY_HW_RT=1\n\
             VICTORY_HW_RT=\n\
             XIAOHU_HW_RT=\n\
             XIAOHU_HW_RT=0\n\
             VICTORY_MENU_FRAMEGEN=\n",
        );
        let cleared = cleared_settings_keys(&entries);
        assert!(cleared.contains("VICTORY_HW_RT"));
        assert!(!cleared.contains("XIAOHU_HW_RT"));
        assert!(cleared.contains("VICTORY_MENU_FRAMEGEN"));
    }

    #[test]
    fn blank_process_env_leaves_choice_to_settings_file() {
        let entries = parse_settings_file(
            "XIAOHU_CONTROLS=mnk\n\
             VICTORY_DLSS_PRESET=K\n\
             VICTORY_HW_RT=1\n",
        );
        for blank in ["", " ", "\t", " \r"] {
            let process_env = BTreeMap::from([
                ("XIAOHU_CONTROLS".to_owned(), blank.to_owned()),
                ("XIAOHU_DLSS_PRESET".to_owned(), blank.to_owned()),
                ("VICTORY_HW_RT".to_owned(), blank.to_owned()),
            ]);
            let updates = resolve_settings_updates(&process_env, &entries);
            assert_eq!(
                updates.get("XIAOHU_CONTROLS").map(String::as_str),
                Some("mnk"),
                "blank {blank:?} should not block XIAOHU_CONTROLS from settings file"
            );
            assert_eq!(
                updates.get("XIAOHU_DLSS_PRESET").map(String::as_str),
                Some("K"),
                "blank {blank:?} should not block mapped VICTORY_DLSS_PRESET"
            );
            assert_eq!(
                updates.get("XIAOHU_HW_RT").map(String::as_str),
                Some("1"),
                "blank {blank:?} should not block VICTORY_HW_RT"
            );
        }

        // Non-blank process env values still win over victory-settings.txt.
        let explicit = BTreeMap::from([
            ("XIAOHU_CONTROLS".to_owned(), " pad ".to_owned()),
            ("XIAOHU_HW_RT".to_owned(), "0".to_owned()),
        ]);
        let updates = resolve_settings_updates(&explicit, &entries);
        assert_eq!(updates.get("XIAOHU_CONTROLS"), None);
        assert_eq!(updates.get("XIAOHU_HW_RT"), None);
    }

    #[test]
    fn victory_dred_after_hang_aliases_to_xiaohu() {
        let entries = parse_settings_file("VICTORY_DRED_AFTER_HANG=0\n");
        let updates = resolve_settings_updates(&BTreeMap::new(), &entries);
        assert_eq!(
            updates.get("XIAOHU_DRED_AFTER_HANG").map(String::as_str),
            Some("0")
        );

        let explicit = BTreeMap::from([("XIAOHU_DRED_AFTER_HANG".to_owned(), "1".to_owned())]);
        let updates = resolve_settings_updates(&explicit, &entries);
        assert_eq!(updates.get("XIAOHU_DRED_AFTER_HANG"), None);
    }

    /// The old name outside, the new one in the file: what is set outside wins.
    #[test]
    fn victory_rt_max_batch_outside_wins_over_the_file() {
        let outside = BTreeMap::from([("VICTORY_RT_MAX_BATCH".to_owned(), "0".to_owned())]);
        let entries = parse_settings_file("XIAOHU_RT_MAX_BATCH=4\n");
        let updates = resolve_settings_updates(&outside, &entries);
        assert_eq!(updates.get("XIAOHU_RT_MAX_BATCH").map(String::as_str), Some("0"));

        let entries = parse_settings_file("VICTORY_RT_MAX_BATCH=8\n");
        let updates = resolve_settings_updates(&BTreeMap::new(), &entries);
        assert_eq!(updates.get("XIAOHU_RT_MAX_BATCH").map(String::as_str), Some("8"));
    }

    /// The launcher sets the old name on Windows 10.
    #[test]
    fn victory_read_bounce_aliases_to_xiaohu() {
        let process = BTreeMap::from([("VICTORY_READ_BOUNCE".to_owned(), "1".to_owned())]);
        let updates = resolve_settings_updates(&process, &parse_settings_file(""));
        assert_eq!(updates.get("XIAOHU_READ_BOUNCE").map(String::as_str), Some("1"));

        let off = BTreeMap::from([
            ("VICTORY_READ_BOUNCE".to_owned(), "1".to_owned()),
            ("XIAOHU_READ_BOUNCE".to_owned(), "0".to_owned()),
        ]);
        let updates = resolve_settings_updates(&off, &parse_settings_file(""));
        assert_eq!(updates.get("XIAOHU_READ_BOUNCE"), None);
    }

    #[test]
    fn victory_indirect_cpu_gate_aliases_to_xiaohu() {
        let entries = parse_settings_file("VICTORY_INDIRECT_CPU_GATE=0\n");
        let updates = resolve_settings_updates(&BTreeMap::new(), &entries);
        assert_eq!(
            updates.get("XIAOHU_INDIRECT_CPU_GATE").map(String::as_str),
            Some("0")
        );

        let explicit = BTreeMap::from([("XIAOHU_INDIRECT_CPU_GATE".to_owned(), "1".to_owned())]);
        let updates = resolve_settings_updates(&explicit, &entries);
        assert_eq!(updates.get("XIAOHU_INDIRECT_CPU_GATE"), None);
    }

    #[test]
    fn victory_indirect_batch_clamp_aliases_to_xiaohu() {
        let entries = parse_settings_file("VICTORY_INDIRECT_BATCH_CLAMP=0\n");
        let updates = resolve_settings_updates(&BTreeMap::new(), &entries);
        assert_eq!(
            updates
                .get("XIAOHU_INDIRECT_BATCH_CLAMP")
                .map(String::as_str),
            Some("0")
        );

        let explicit = BTreeMap::from([("XIAOHU_INDIRECT_BATCH_CLAMP".to_owned(), "1".to_owned())]);
        let updates = resolve_settings_updates(&explicit, &entries);
        assert_eq!(updates.get("XIAOHU_INDIRECT_BATCH_CLAMP"), None);
    }

    #[test]
    fn victory_indirect_batch_clamp_light_aliases_to_xiaohu() {
        let entries = parse_settings_file("VICTORY_INDIRECT_BATCH_CLAMP_LIGHT=1\n");
        let updates = resolve_settings_updates(&BTreeMap::new(), &entries);
        assert_eq!(
            updates
                .get("XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT")
                .map(String::as_str),
            Some("1")
        );

        let explicit = BTreeMap::from([("XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT".to_owned(), "0".to_owned())]);
        let updates = resolve_settings_updates(&explicit, &entries);
        assert_eq!(updates.get("XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT"), None);
    }

    fn game_vol_scratch(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xiaohu-cfg-gamevol-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn cache_on_game_volume_defaults_off_and_respects_alias_precedence() {
        assert!(!cache_on_game_volume_with(|_| None));
        assert!(cache_on_game_volume_with(|k| match k {
            "XIAOHU_CACHE_ON_GAME_VOLUME" => Some(OsString::from("1")),
            _ => None,
        }));
        assert!(cache_on_game_volume_with(|k| match k {
            "VICTORY_CACHE_ON_GAME_VOLUME" => Some(OsString::from(" on ")),
            _ => None,
        }));
        assert!(!cache_on_game_volume_with(|k| match k {
            "XIAOHU_CACHE_ON_GAME_VOLUME" => Some(OsString::from("0")),
            "VICTORY_CACHE_ON_GAME_VOLUME" => Some(OsString::from("1")),
            _ => None,
        }));
        assert!(cache_on_game_volume_with(|k| match k {
            "XIAOHU_CACHE_ON_GAME_VOLUME" => Some(OsString::from("   ")),
            "VICTORY_CACHE_ON_GAME_VOLUME" => Some(OsString::from("true")),
            _ => None,
        }));
    }

    #[test]
    fn victory_cache_on_game_volume_aliases_to_xiaohu() {
        let entries = parse_settings_file("VICTORY_CACHE_ON_GAME_VOLUME=1\n");
        let updates = resolve_settings_updates(&BTreeMap::new(), &entries);
        assert_eq!(
            updates.get("XIAOHU_CACHE_ON_GAME_VOLUME").map(String::as_str),
            Some("1")
        );

        let explicit = BTreeMap::from([("XIAOHU_CACHE_ON_GAME_VOLUME".to_owned(), "0".to_owned())]);
        let updates = resolve_settings_updates(&explicit, &entries);
        assert_eq!(updates.get("XIAOHU_CACHE_ON_GAME_VOLUME"), None);
    }

    #[cfg(windows)]
    #[test]
    fn default_off_keeps_per_user_cache_even_with_existing_game_dir() {
        let root = game_vol_scratch("default-off");
        let home = root.join("home");
        let game = root.join("Game");
        std::fs::create_dir_all(&game).unwrap();
        let cfg = Config::load_with(|k| match k {
            "VICTORY_HOME" => Some(home.clone().into_os_string()),
            "XIAOHU_GAME_DIR" => Some(game.clone().into_os_string()),
            _ => None,
        })
        .unwrap();
        assert_eq!(cfg.cache_dir, home.join("cache-v3"));
        assert_eq!(cfg.cache_fallback, None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn opt_in_game_volume_cache_is_sibling_without_creating_it_and_explicit_cache_wins() {
        let root = game_vol_scratch("opt-in-sibling");
        let home = root.join("home");
        let game = root.join("Game");
        std::fs::create_dir_all(&game).unwrap();
        let expected = std::fs::canonicalize(&game)
            .unwrap()
            .with_file_name("Game.xiaohu-cache");

        let cfg = Config::load_with(|k| match k {
            "VICTORY_HOME" => Some(home.clone().into_os_string()),
            "XIAOHU_GAME_DIR" => Some(game.clone().into_os_string()),
            "XIAOHU_CACHE_ON_GAME_VOLUME" => Some(OsString::from("1")),
            _ => None,
        })
        .unwrap();
        assert_eq!(cfg.cache_dir, expected);
        assert_eq!(cfg.cache_fallback, Some(home.join("cache-v3")));
        assert!(!expected.exists(), "loading configuration must not create the cache");

        // Explicit XIAOHU_CACHE_DIR always wins over XIAOHU_CACHE_ON_GAME_VOLUME.
        let explicit = root.join("explicit-cache");
        let cfg_explicit = Config::load_with(|k| match k {
            "VICTORY_HOME" => Some(home.clone().into_os_string()),
            "XIAOHU_GAME_DIR" => Some(game.clone().into_os_string()),
            "XIAOHU_CACHE_DIR" => Some(explicit.clone().into_os_string()),
            "XIAOHU_CACHE_ON_GAME_VOLUME" => Some(OsString::from("1")),
            _ => None,
        })
        .unwrap();
        assert_eq!(cfg_explicit.cache_dir, explicit);
        assert_eq!(cfg_explicit.cache_fallback, None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn opt_in_game_volume_keeps_existing_per_user_cache_intact() {
        let root = game_vol_scratch("existing-cache");
        let home = root.join("home");
        let game = root.join("Game");
        let user_cache = home.join("cache-v3");
        std::fs::create_dir_all(&game).unwrap();
        // Empty subdir does not count as an existing cache.
        std::fs::create_dir_all(user_cache.join("shaders")).unwrap();
        assert!(!holds_existing_cache(&user_cache));

        let expected_game_cache = std::fs::canonicalize(&game)
            .unwrap()
            .with_file_name("Game.xiaohu-cache");
        let cfg_empty = Config::load_with(|k| match k {
            "VICTORY_HOME" => Some(home.clone().into_os_string()),
            "XIAOHU_GAME_DIR" => Some(game.clone().into_os_string()),
            "VICTORY_CACHE_ON_GAME_VOLUME" => Some(OsString::from("1")),
            _ => None,
        })
        .unwrap();
        assert_eq!(cfg_empty.cache_dir, expected_game_cache);
        assert_eq!(cfg_empty.cache_fallback, Some(user_cache.clone()));

        // Once the per-user cache holds a cached file, keep the old place (no rebuild).
        std::fs::write(user_cache.join("shaders").join("entry.dxil"), b"cached").unwrap();
        assert!(holds_existing_cache(&user_cache));
        let cfg_existing = Config::load_with(|k| match k {
            "VICTORY_HOME" => Some(home.clone().into_os_string()),
            "XIAOHU_GAME_DIR" => Some(game.clone().into_os_string()),
            "XIAOHU_CACHE_ON_GAME_VOLUME" => Some(OsString::from("1")),
            _ => None,
        })
        .unwrap();
        assert_eq!(cfg_existing.cache_dir, user_cache);
        assert_eq!(cfg_existing.cache_fallback, None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn game_volume_cache_inside_source_tree_falls_back_to_user_cache() {
        let root = game_vol_scratch("inside-repo");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(ROOT_MARKER), b"").unwrap();
        let game = root.join("Game");
        std::fs::create_dir_all(&game).unwrap();
        let user_cache = std::env::temp_dir().join(format!(
            "xiaohu-cfg-gamevol-user-outside-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&user_cache);
        let (cache, fallback) = resolve_default_cache_dir(Some(&game), user_cache.clone(), true);
        assert_eq!(cache, user_cache);
        assert_eq!(fallback, None);
        assert!(!game.with_file_name("Game.xiaohu-cache").exists());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&user_cache);
    }

    #[test]
    fn unwritable_game_volume_cache_falls_back_and_write_probe_leaves_files_alone() {
        let root = game_vol_scratch("fallback-and-probe");
        std::fs::create_dir_all(&root).unwrap();
        let blocked = root.join("Game.xiaohu-cache");
        std::fs::write(&blocked, b"not a directory").unwrap();
        let fallback = root.join("user-cache");
        let cfg = Config {
            game_dir: None,
            cache_dir: blocked.clone(),
            cache_fallback: Some(fallback.clone()),
            data_dir: root.join("data"),
            logs_dir: root.join("logs"),
        };
        assert_eq!(cfg.effective_cache_dir(), fallback.as_path());
        assert_eq!(cfg.effective_cache_subdir("pipelines"), fallback.join("pipelines"));
        let opened = cfg.cache_subdir("pipelines").unwrap();
        assert_eq!(opened, fallback.join("pipelines"));
        assert!(opened.is_dir());

        // Write probe preserves existing files and hardlinks and leaves no probe behind.
        let outside = root.join("elsewhere.bin");
        std::fs::write(&outside, b"kept").unwrap();
        let link = opened.join(format!(".xiaohu-write-probe-{}", std::process::id()));
        std::fs::hard_link(&outside, &link).unwrap();
        probe_writable(&opened).unwrap();
        assert_eq!(std::fs::read(&outside).unwrap(), b"kept");
        assert_eq!(std::fs::read(&link).unwrap(), b"kept");
        assert_eq!(std::fs::read_dir(&opened).unwrap().count(), 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn relative_roots_are_made_absolute_at_load() {
        let cwd = std::env::current_dir().unwrap();
        let rel_game = PathBuf::from("relative").join("game");
        let rel_cache = PathBuf::from("relative").join("cache");
        let rel_data = PathBuf::from("relative").join("data");
        let rel_logs = PathBuf::from("relative").join("logs");
        let cfg = Config::load_with(|k| match k {
            "XIAOHU_GAME_DIR" => Some(rel_game.clone().into_os_string()),
            "XIAOHU_CACHE_DIR" => Some(rel_cache.clone().into_os_string()),
            "XIAOHU_DATA_DIR" => Some(rel_data.clone().into_os_string()),
            "XIAOHU_LOGS_DIR" => Some(rel_logs.clone().into_os_string()),
            _ => None,
        })
        .unwrap();
        assert_eq!(cfg.game_dir, Some(cwd.join(&rel_game)));
        assert_eq!(cfg.cache_dir, cwd.join(&rel_cache));
        assert_eq!(cfg.cache_fallback, None);
        assert_eq!(cfg.data_dir, cwd.join(&rel_data));
        assert_eq!(cfg.logs_dir, cwd.join(&rel_logs));
    }

    #[test]
    fn dstorage_staging_cap_streamline_dir_and_display_mode_aliases_map_to_right_targets() {
        let empty = BTreeMap::new();
        let entries = parse_settings_file(
            "VICTORY_DSTORAGE_STAGING_CAP_MB=0\n\
             VICTORY_STREAMLINE_DIR=D:\\nvidia-sdk\\Streamline\n\
             VICTORY_DISPLAY_MODE=borderless\n",
        );
        let updates = resolve_settings_updates(&empty, &entries);
        // VICTORY_DSTORAGE_STAGING_CAP_MB maps to XIAOHU_DSTORAGE_STAGING_CAP_MB, NOT XIAOHU_DSTORAGE_STAGING_MB.
        assert_eq!(
            updates.get("XIAOHU_DSTORAGE_STAGING_CAP_MB").map(String::as_str),
            Some("0")
        );
        assert_eq!(updates.get("XIAOHU_DSTORAGE_STAGING_MB"), None);
        // VICTORY_STREAMLINE_DIR populates both XIAOHU_STREAMLINE_DIR and fallback XIAOHU_DLSS_PATH when unset.
        assert_eq!(
            updates.get("XIAOHU_STREAMLINE_DIR").map(String::as_str),
            Some(r"D:\nvidia-sdk\Streamline")
        );
        assert_eq!(
            updates.get("XIAOHU_DLSS_PATH").map(String::as_str),
            Some(r"D:\nvidia-sdk\Streamline")
        );
        // VICTORY_DISPLAY_MODE maps to XIAOHU_DISPLAY_MODE (windowed/borderless/fullscreen).
        assert_eq!(
            updates.get("XIAOHU_DISPLAY_MODE").map(String::as_str),
            Some("borderless")
        );

        // Explicit XIAOHU_DLSS_PATH and XIAOHU_STREAMLINE_DIR are never overwritten by VICTORY_STREAMLINE_DIR.
        let explicit = BTreeMap::from([
            ("XIAOHU_DLSS_PATH".to_owned(), r"D:\custom-dlss".to_owned()),
            ("XIAOHU_STREAMLINE_DIR".to_owned(), r"D:\custom-sl".to_owned()),
        ]);
        let updates2 = resolve_settings_updates(&explicit, &entries);
        assert_eq!(updates2.get("XIAOHU_DLSS_PATH"), None);
        assert_eq!(updates2.get("XIAOHU_STREAMLINE_DIR"), None);

        // XIAOHU_* takes precedence over VICTORY_* in amd_glass_prepass_with and home_override_with.
        assert!(!amd_glass_prepass_with(|k| match k {
            "XIAOHU_AMD_GLASS_PREPASS" => Some("0".to_owned()),
            "VICTORY_AMD_GLASS_PREPASS" => Some("1".to_owned()),
            _ => None,
        }));
        assert!(amd_glass_prepass_with(|k| match k {
            "XIAOHU_AMD_GLASS_PREPASS" => Some("1".to_owned()),
            "VICTORY_AMD_GLASS_PREPASS" => Some("0".to_owned()),
            _ => None,
        }));
        assert_eq!(
            home_override_with(|k| match k {
                "XIAOHU_HOME" => Some(OsString::from(r"D:\xiaohu-home")),
                "VICTORY_HOME" => Some(OsString::from(r"D:\victory-home")),
                _ => None,
            }),
            Some(PathBuf::from(r"D:\xiaohu-home"))
        );
    }

    #[test]
    fn settings_file_never_imports_test_free_ram_mb() {
        let entries = vec![
            ("XIAOHU_TEST_FREE_RAM_MB".to_owned(), "900".to_owned()),
            ("VICTORY_TEST_FREE_RAM_MB".to_owned(), "900".to_owned()),
            ("XIAOHU_SIMULATE_CPUS".to_owned(), "12".to_owned()),
            ("XIAOHU_SIMULATE_RAM_MB".to_owned(), "16259".to_owned()),
            ("XIAOHU_SIMULATE_CORES".to_owned(), "6+4".to_owned()),
            ("XIAOHU_TEST_STALE_PAGES".to_owned(), "1".to_owned()),
            ("XIAOHU_TEST_REFUSE_PIPELINES".to_owned(), "40".to_owned()),
            ("XIAOHU_TEST_COLD_PIPELINES".to_owned(), "4".to_owned()),
            ("XIAOHU_TEST_FRESH_VIEWS_HOLD_MS".to_owned(), "8".to_owned()),
            ("XIAOHU_TEST_DRIVE".to_owned(), "city".to_owned()),
            ("XIAOHU_TEST_SCENE".to_owned(), "rain".to_owned()),
            ("XIAOHU_UPLOAD_HEAP_KEEP".to_owned(), "0".to_owned()),
        ];
        let updates = resolve_settings_updates(&BTreeMap::new(), &entries);
        assert_eq!(updates.get("XIAOHU_TEST_FREE_RAM_MB"), None);
        assert_eq!(updates.get("VICTORY_TEST_FREE_RAM_MB"), None);
        assert_eq!(updates.get("XIAOHU_SIMULATE_CPUS"), None);
        assert_eq!(updates.get("XIAOHU_SIMULATE_RAM_MB"), None);
        assert_eq!(updates.get("XIAOHU_SIMULATE_CORES"), None);
        assert_eq!(updates.get("XIAOHU_TEST_STALE_PAGES"), None);
        assert_eq!(updates.get("XIAOHU_TEST_REFUSE_PIPELINES"), None);
        assert_eq!(updates.get("XIAOHU_TEST_COLD_PIPELINES"), None);
        assert_eq!(updates.get("XIAOHU_TEST_FRESH_VIEWS_HOLD_MS"), None);
        assert_eq!(updates.get("XIAOHU_TEST_DRIVE"), None);
        assert_eq!(updates.get("XIAOHU_TEST_SCENE"), None);
        assert_eq!(updates.get("XIAOHU_UPLOAD_HEAP_KEEP").map(String::as_str), Some("0"));
    }

    #[test]
    fn read_settings_text_handles_empty_truncated_and_locked_files() {
        let root = std::env::temp_dir().join(format!(
            "xiaohu-config-read-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let empty = root.join("empty.txt");
        std::fs::write(&empty, b"").unwrap();
        let empty_text = read_settings_text(&empty).unwrap();
        assert!(parse_settings_file(&empty_text).is_empty());

        let truncated = root.join("truncated.txt");
        std::fs::write(
            &truncated,
            b"VICTORY_FPS_CAP=60\nVICTORY_HALF_WRITTEN_LINE_NO_EQUALS",
        )
        .unwrap();
        let trunc_text = read_settings_text(&truncated).unwrap();
        assert_eq!(
            parse_settings_file(&trunc_text),
            vec![("VICTORY_FPS_CAP".to_owned(), "60".to_owned())]
        );

        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;

            // Transient AV-style exclusive lock released within the retry window.
            let transient = root.join("transient.txt");
            std::fs::write(&transient, b"VICTORY_FPS_CAP=120\n").unwrap();
            let guard = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&transient)
                .unwrap();
            let release = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(10));
                drop(guard);
            });
            let recovered = read_settings_text(&transient).unwrap();
            release.join().unwrap();
            assert_eq!(
                parse_settings_file(&recovered),
                vec![("VICTORY_FPS_CAP".to_owned(), "120".to_owned())]
            );

            // Sustained exclusive lock returns Err instead of silently looking empty.
            let locked = root.join("locked.txt");
            std::fs::write(&locked, b"VICTORY_FPS_CAP=90\n").unwrap();
            let _held = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&locked)
                .unwrap();
            assert!(
                read_settings_text(&locked).is_err(),
                "sustained exclusive lock must return Err"
            );
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn skip_intro_alias_maps_and_respects_explicit_process_env() {
        let from_alias = resolve_settings_updates(
            &BTreeMap::new(),
            &[("VICTORY_SKIP_INTRO".to_owned(), "1".to_owned())],
        );
        assert_eq!(from_alias.get("XIAOHU_SKIP_INTRO").map(String::as_str), Some("1"));

        // Explicit shell VICTORY_SKIP_INTRO=0 must not be shadowed by XIAOHU_SKIP_INTRO=on in file.
        let explicit_alias = BTreeMap::from([("VICTORY_SKIP_INTRO".to_owned(), "0".to_owned())]);
        let updates = resolve_settings_updates(
            &explicit_alias,
            &[("XIAOHU_SKIP_INTRO".to_owned(), "on".to_owned())],
        );
        assert_eq!(updates.get("XIAOHU_SKIP_INTRO").map(String::as_str), Some("0"), "the shell's own 0");
    }
}
