//! Native mod DLL/ASI loader and MFG Unlocker loader for `xiaohu`.
//!
//! - `XIAOHU_MFG_UNLOCKER=1` (or `true`/`on`) or `XIAOHU_MFG_UNLOCKER_DLL=<path>`: enables the
//!   built-in native MFG unlocker (`2x`–`6x` on RTX 40 Ada / RTX 50 Blackwell) and also loads
//!   an external MFG Unlocker DLL (`winmm.dll` or `MFGUnlocker.dll`) before the D3D12 device or
//!   Streamline initializes when present (picking Streamline automatically if external proxy +
//!   Streamline files exist on RTX 30/20-series GPUs via `fg_choice`).
//! - Built-in `mods\` loader: loads every `.dll` / `.asi` in `<xiaohu-root>\mods`, `<exe-dir>\mods`,
//!   `%LOCALAPPDATA%\victory\mods` (this program's home folder: where installers of mods made for
//!   that folder put their files) and `%LOCALAPPDATA%\xiaohu\mods` (deduplicated by filename).
//!   Set `XIAOHU_NO_MODS=1` to disable. When a recognized script-hook plugin host DLL
//!   ([`ASI_HOSTS`]) is present and loads, `.asi` files beside it are left to that host; if the
//!   host fails to load, xiaohu loads them as without it.
//! - With OptiScaler or MFG Unlocker as an `.asi` in a mods folder and its switch off, a plugin
//!   host beside it stays out too (it would load that `.asi` itself), and the log says so.
//! - A `winmm.dll` proxy beside `victory.exe`: `victory.exe` imports `winmm.dll`, so Windows has
//!   loaded the proxy before the program's first line, whatever the switches say (the log and
//!   the run summary say which `winmm.dll` was loaded and from where).
//! - `XIAOHU_HOST_NAME=<file name>` (`host_name`): the main module goes by that name while all of
//!   the above load, for mods that only start in a host program they know.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Non-system `winmm.dll` proxy loaded beside `xiaohu.exe` by [`load_winmm`].
static WINMM_PROXY: OnceLock<PathBuf> = OnceLock::new();
/// File names (never folder paths) of `.dll` / `.asi` mods loaded from `mods\`.
static LOADED_MOD_FILES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
/// File name (never folder path) of an external MFG unlocker DLL if loaded.
static MFG_FILE_NAME: OnceLock<String> = OnceLock::new();

/// Read-only summary of loaded mods (file names only, no folders).
#[derive(Debug, Clone, Default)]
pub struct ModsSummary {
    pub no_mods: bool,
    pub loaded_files: Vec<String>,
    pub mfg_external_file: Option<String>,
    pub winmm_proxy_file: Option<String>,
}

pub fn summary() -> ModsSummary {
    let no_mods = std::env::var("XIAOHU_NO_MODS")
        .or_else(|_| std::env::var("VICTORY_NO_MODS"))
        .is_ok_and(|v| v.trim() == "1");
    let loaded_files = LOADED_MOD_FILES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mfg_external_file = MFG_FILE_NAME.get().cloned();
    let winmm_proxy_file = WINMM_PROXY
        .get()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned());
    ModsSummary {
        no_mods,
        loaded_files,
        mfg_external_file,
        winmm_proxy_file,
    }
}

/// Whether a mod that failed to load with the Windows error `code` is tried
/// once more with its own folder first among those searched for what it
/// imports: Windows looks beside `victory.exe`, not beside the mod, so a mod
/// with a helper DLL next to it failed with 126 (module not found). The
/// search needs a full path.
#[cfg_attr(not(windows), allow(dead_code))]
fn try_beside_the_mod(code: u32, path: &Path) -> bool {
    code == 126 && path.is_absolute()
}

#[cfg(windows)]
fn load_library(path: &Path) -> Result<(), u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::LibraryLoader::{
        LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW, LoadLibraryW,
    };

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: NUL-terminated UTF-16 path.
    let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
    if !handle.is_null() {
        return Ok(());
    }
    // SAFETY: plain query.
    let code = unsafe { GetLastError() };
    if !try_beside_the_mod(code, path) {
        return Err(code);
    }
    // SAFETY: NUL-terminated full UTF-16 path.
    let handle = unsafe {
        LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH)
    };
    if handle.is_null() {
        // SAFETY: plain query.
        return Err(unsafe { GetLastError() });
    }
    tracing::info!(path = %path.display(), "mods: loaded with a DLL from its own folder");
    Ok(())
}

#[cfg(not(windows))]
fn load_library(_path: &Path) -> Result<(), u32> {
    Err(0)
}

/// Loads the DLL at the full `path` with its own folder the first one searched for what it imports.
#[cfg(windows)]
pub fn load_from_its_folder(path: &Path) -> Result<(), u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::LibraryLoader::{LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: NUL-terminated full UTF-16 path.
    let handle = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
    // SAFETY: plain query.
    if handle.is_null() { Err(unsafe { GetLastError() }) } else { Ok(()) }
}

#[cfg(not(windows))]
pub fn load_from_its_folder(_path: &Path) -> Result<(), u32> {
    Err(0)
}

/// Whether an external MFG Unlocker DLL was loaded.
#[allow(dead_code)]
pub fn mfg_loaded() -> bool {
    xiaohu_hle::mfg::external_loaded()
}

/// Whether MFG Unlocker is asked for: `XIAOHU_MFG_UNLOCKER=1`/`true`/`on` or
/// `VICTORY_MFG_UNLOCKER=1`/`true`/`on` (the environment's, or the settings
/// menu's start option) or `XIAOHU_MFG_UNLOCKER_DLL` / `VICTORY_MFG_UNLOCKER_DLL`.
fn mfg_asked() -> bool {
    std::env::var_os("XIAOHU_MFG_UNLOCKER_DLL").is_some_and(|v| !v.is_empty())
        || std::env::var_os("VICTORY_MFG_UNLOCKER_DLL").is_some_and(|v| !v.is_empty())
        || xiaohu_hle::mfg::enabled()
}

/// The frame generator asked for at start, when it is one that is not DLSS:
/// `XIAOHU_FRAME_GENERATOR` / `VICTORY_FRAME_GENERATOR`, else the menu's
/// `VICTORY_MENU_FG_TYPE` (`fsr`/`fsr3`/`fsr4`/`2` = FSR, `mvfg`/`vfg`/`3` =
/// MVFG). `None` for DLSS, automatic or unset.
fn generator_not_dlss() -> Option<&'static str> {
    let named = ["XIAOHU_FRAME_GENERATOR", "VICTORY_FRAME_GENERATOR", "VICTORY_MENU_FG_TYPE"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()));
    not_dlss(named.as_deref())
}

fn not_dlss(generator: Option<&str>) -> Option<&'static str> {
    match generator?.trim().to_ascii_lowercase().as_str() {
        "fsr" | "fsr3" | "fsr4" | "2" => Some("FSR"),
        "mvfg" | "vfg" | "3" => Some("MVFG"),
        _ => None,
    }
}

/// Since 3.1.11: with MFG Unlocker asked for but a generator other than DLSS
/// chosen (FSR, MVFG), the external unlocker is not loaded and Streamline is
/// not picked: the unlocker only opens DLSS frame generation, and Streamline's
/// swap chain then paced every present for a generator it did not run (3.1.9:
/// MVFG on an RTX 3070 showed no generated frames, with DLSS-G's frame timer
/// resets in the log). `XIAOHU_MFG_ANY_GENERATOR=1` brings the 3.1.9-3.1.10
/// behaviour back (for an A/B).
fn mfg_any_generator() -> bool {
    ["XIAOHU_MFG_ANY_GENERATOR", "VICTORY_MFG_ANY_GENERATOR"].iter().any(|k| {
        std::env::var(k)
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    })
}

/// Where an external MFG Unlocker DLL (`winmm.dll` or `MFGUnlocker.dll`) is
/// looked for, in order: `XIAOHU_MFG_UNLOCKER_DLL` / `VICTORY_MFG_UNLOCKER_DLL`
/// alone when set, else the `mfg` folders, falling back to a `winmm.dll` proxy
/// beside `victory.exe`.
fn mfg_candidates() -> Vec<PathBuf> {
    if let Some(explicit) = std::env::var_os("XIAOHU_MFG_UNLOCKER_DLL")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("VICTORY_MFG_UNLOCKER_DLL").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
    {
        return vec![explicit];
    }
    let mut dirs = Vec::new();
    let mut bin_winmm = None;
    if let Ok(exe) = std::env::current_exe() {
        if let Some(bin_dir) = exe.parent() {
            dirs.push(bin_dir.join("mfg"));
            if let Some(root) = bin_dir.parent() {
                dirs.push(root.join("mfg"));
            }
            bin_winmm = Some(bin_dir.join("winmm.dll"));
        }
    }
    if let Some(home) = std::env::var_os("XIAOHU_HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("VICTORY_HOME").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
    {
        dirs.push(home.join("mfg-unlocker"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        dirs.push(local.join("victory").join("mfg-unlocker"));
        dirs.push(local.join("xiaohu").join("mfg"));
        dirs.push(local.join("xiaohu").join("mfg-unlocker"));
        dirs.push(local.join("darner").join("mfg"));
        // Darner's packaged layout uses `mfg-unlocker\` (not only `mfg\`).
        dirs.push(local.join("darner").join("mfg-unlocker"));
    }
    let mut candidates: Vec<PathBuf> = dirs
        .into_iter()
        .flat_map(|dir| [dir.join("winmm.dll"), dir.join("MFGUnlocker.dll")])
        .collect();
    if let Some(beside) = bin_winmm {
        candidates.push(beside);
    }
    candidates
}

/// What MFG Unlocker needs that is not there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Missing {
    /// Streamline's files (`xiaohu_hle::slfg::find_runtime`).
    Streamline,
    /// The unlocker's own `winmm.dll`.
    Proxy,
    Both,
}

/// What is done about the frame generation backend at the start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FgChoice {
    /// The Streamline backend is picked for the unlocker
    /// (`xiaohu_hle::slfg::prefer`); else the backend is as without it.
    streamline: bool,
    /// What the one warning is of, if there is one.
    warn: Option<Missing>,
}

/// The frame generation backend with MFG Unlocker. The unlocker lets DLSS
/// frame generation through only once Streamline has started; on xiaohu's own
/// NGX path it refuses every creation (`0xBAD00001`). So with the unlocker
/// asked for (`unlocker`), no backend named by the user (`backend_named`:
/// `XIAOHU_FG_BACKEND` is set), Streamline's files found (`streamline`) and
/// the unlocker's `winmm.dll` found (`proxy`), Streamline is picked. A
/// backend the user named stands; without the unlocker nothing is done.
/// Whatever is missing is warned of once and the backend left as it was.
fn fg_choice(unlocker: bool, backend_named: bool, streamline: bool, proxy: bool) -> FgChoice {
    let leave = |warn| FgChoice { streamline: false, warn };
    if !unlocker {
        return leave(None);
    }
    if backend_named {
        // Streamline's own start says what it misses.
        return leave((!proxy).then_some(Missing::Proxy));
    }
    match (streamline, proxy) {
        (true, true) => FgChoice { streamline: true, warn: None },
        (false, true) => leave(Some(Missing::Streamline)),
        (true, false) => leave(Some(Missing::Proxy)),
        (false, false) => leave(Some(Missing::Both)),
    }
}

/// [`fg_choice`] with another generator than DLSS chosen (`other`): Streamline
/// is not picked, and nothing of it is missed. Also with the unlocker's
/// `winmm.dll` beside the program, which Windows has loaded already.
fn for_generator(choice: FgChoice, other: Option<&str>) -> FgChoice {
    if other.is_some() { FgChoice { streamline: false, warn: None } } else { choice }
}

fn folders(paths: &[PathBuf]) -> String {
    let shown: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
    if shown.is_empty() { "no folder".to_owned() } else { shown.join(", ") }
}

/// The one warning of [`fg_choice`]: each file missing, where it was looked
/// for and what follows, then what to do on a line of its own. `streamline` is what
/// `xiaohu_hle::slfg::find_runtime` missed, `proxy` every path tried for the
/// unlocker's `winmm.dll`.
fn fg_warning(missing: Missing, streamline: Option<&xiaohu_hle::slfg::MissingFile>, proxy: &[PathBuf]) -> String {
    let mut lines = Vec::new();
    if matches!(missing, Missing::Proxy | Missing::Both) {
        lines.push(format!(
            "MFG Unlocker: its winmm.dll was not found (looked for: {}), so it is not loaded",
            folders(proxy)
        ));
        lines.push("put it in the mfg folder beside xiaohu.exe, or set XIAOHU_MFG_UNLOCKER_DLL to the file".to_owned());
    }
    if matches!(missing, Missing::Streamline | Missing::Both) {
        let nowhere: &[PathBuf] = &[];
        let (file, searched) = streamline.map_or(("sl.interposer.dll", nowhere), |m| (m.file, m.searched.as_slice()));
        lines.push(format!(
            "MFG Unlocker: Streamline's {file} was not found (looked in: {}), so frame generation stays on the ngx \
             backend, where the unlocker refuses DLSS frame generation",
            folders(searched)
        ));
        lines.push(
            "put sl.interposer.dll, sl.common.dll, sl.dlss_g.dll, sl.reflex.dll and sl.pcl.dll in the streamline \
             folder beside xiaohu.exe, or set XIAOHU_STREAMLINE_DIR to their folder"
                .to_owned(),
        );
    }
    lines.join("\n  ")
}

fn should_use_builtin_unlocker(has_dll: bool, explicit_dll: bool, arch: xiaohu_hle::mfg::Arch) -> bool {
    !has_dll && !explicit_dll && arch != xiaohu_hle::mfg::Arch::AmpereTuring
}

/// Loads MFG Unlocker before D3D12 / Streamline initialization when
/// requested, and picks the frame generation backend it works with
/// ([`fg_choice`]).
pub fn load_mfg() {
    if !mfg_asked() {
        return;
    }
    let explicit_dll = std::env::var_os("XIAOHU_MFG_UNLOCKER_DLL").is_some_and(|v| !v.is_empty())
        || std::env::var_os("VICTORY_MFG_UNLOCKER_DLL").is_some_and(|v| !v.is_empty());
    let mut searched = mfg_candidates();
    if !explicit_dll && let Some(found) = &crate::fgtools::found().unlocker {
        searched.retain(|p| p != found);
        searched.insert(0, found.clone());
    }
    let dll = searched.iter().find(|p| p.is_file()).cloned();
    let beside_proxy = (!explicit_dll).then(|| WINMM_PROXY.get().cloned()).flatten();
    let arch = xiaohu_hle::mfg::arch();
    if should_use_builtin_unlocker(dll.is_some() || beside_proxy.is_some(), explicit_dll, arch) {
        tracing::info!(
            ?arch,
            "XIAOHU_MFG_UNLOCKER=1: built-in native MFG unlocker active (no external mfg\\winmm.dll needed on RTX 40/50)"
        );
        return;
    }
    let backend_named = std::env::var_os("XIAOHU_FG_BACKEND")
        .is_some_and(|v| !v.to_string_lossy().trim().is_empty())
        || std::env::var_os("VICTORY_FG_BACKEND")
            .is_some_and(|v| !v.to_string_lossy().trim().is_empty());
    let any_generator = mfg_any_generator();
    let other = (!backend_named && !any_generator).then(generator_not_dlss).flatten();
    if beside_proxy.is_none()
        && let Some(generator) = other
    {
        tracing::info!(
            generator,
            "MFG Unlocker not loaded and Streamline not picked: the frame generator is {generator}, which the unlocker does not open (XIAOHU_MFG_ANY_GENERATOR=1 loads it anyway)"
        );
        return;
    }
    let streamline = xiaohu_hle::slfg::find_runtime();
    let has_proxy = dll.is_some() || beside_proxy.is_some();
    let choice = for_generator(fg_choice(true, backend_named, streamline.is_ok(), has_proxy), other);
    if let Some(generator) = other {
        tracing::info!(
            generator,
            "Streamline not picked: the frame generator is {generator}, which Streamline does not run (XIAOHU_MFG_ANY_GENERATOR=1 picks it anyway)"
        );
    }
    if let Some(missing) = choice.warn {
        tracing::warn!("{}", fg_warning(missing, streamline.as_ref().err(), &searched));
    }
    let already_loaded_beside = beside_proxy.as_ref().is_some_and(|proxy| {
        dll.as_ref().is_none_or(|d| {
            d.to_string_lossy()
                .eq_ignore_ascii_case(&proxy.to_string_lossy())
        })
    });
    if already_loaded_beside
        && let Some(proxy) = beside_proxy
    {
        xiaohu_hle::mfg::set_external_loaded(true);
        if let Some(fname) = proxy.file_name() {
            let _ = MFG_FILE_NAME.set(fname.to_string_lossy().into_owned());
        }
        if choice.streamline
            && let Ok(dir) = &streamline
        {
            xiaohu_hle::slfg::prefer(any_generator);
            tracing::info!(
                streamline = %dir.display(),
                "frame generation: Streamline backend picked for MFG Unlocker (XIAOHU_FG_BACKEND is not set)"
            );
        }
        tracing::info!(
            path = %proxy.display(),
            "MFG Unlocker active via winmm.dll proxy already loaded beside xiaohu.exe (Backspace opens its menu)"
        );
        eprintln!("MFG Unlocker active ({}). Backspace opens its menu.", proxy.display());
        warn_ampere_external_unlocker_dlss();
        return;
    }
    if other.is_some() {
        return;
    }
    let Some(dll) = dll else { return };
    if streamline.is_err() && !backend_named {
        tracing::warn!(
            path = %dll.display(),
            "MFG Unlocker DLL not loaded because Streamline runtime is missing (avoids 0xBAD00001 on NGX)"
        );
        return;
    }
    match load_library(&dll) {
        Ok(()) => {
            xiaohu_hle::mfg::set_external_loaded(true);
            if let Some(fname) = dll.file_name() {
                let _ = MFG_FILE_NAME.set(fname.to_string_lossy().into_owned());
            }
            if choice.streamline
                && let Ok(dir) = &streamline
            {
                xiaohu_hle::slfg::prefer(any_generator);
                tracing::info!(
                    streamline = %dir.display(),
                    "frame generation: Streamline backend picked for MFG Unlocker (XIAOHU_FG_BACKEND is not set)"
                );
            }
            tracing::info!(path = %dll.display(), "MFG Unlocker loaded (Backspace opens its menu)");
            eprintln!("MFG Unlocker loaded ({}). Backspace opens its menu.", dll.display());
            warn_ampere_external_unlocker_dlss();
        }
        Err(code) => {
            tracing::warn!(path = %dll.display(), error = code, "MFG Unlocker failed to load");
            eprintln!("MFG Unlocker did not load (Windows error {code}): running without it.");
        }
    }
}

fn optiscaler_enabled() -> bool {
    std::env::var("XIAOHU_OPTISCALER")
        .or_else(|_| std::env::var("VICTORY_OPTISCALER"))
        .is_ok_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

fn note_fg_tools() {
    let opted_in = optiscaler_enabled();
    if !opted_in && !mfg_asked() {
        return;
    }
    let found = crate::fgtools::found();
    let optiscaler = found.optiscaler.as_ref().filter(|_| opted_in);
    let unlocker = xiaohu_hle::mfg::external_loaded();
    if optiscaler.is_none() && !unlocker {
        return;
    }
    if let Some((_, ini)) = optiscaler {
        tracing::info!(ini = ini.is_some(), "OptiScaler found beside victory.exe (not part of xiaohu; docs/frame-generation.md)");
    }
    let backend = std::env::var("XIAOHU_FG_BACKEND").or_else(|_| std::env::var("VICTORY_FG_BACKEND")).ok().filter(|v| !v.trim().is_empty());
    let streamline = xiaohu_hle::slfg::find_runtime();
    let plan = crate::fgtools::plan(
        optiscaler.map(|(_, ini)| ini.as_ref()),
        crate::fgtools::Run {
            unlocker,
            arch: xiaohu_hle::mfg::arch(),
            backend: backend.as_deref(),
            streamline: streamline.as_ref().map(|_| ()),
        },
    );
    for (level, line) in &plan.lines {
        match level {
            crate::fgtools::Level::Info => tracing::info!("{line}"),
            crate::fgtools::Level::Warn => tracing::warn!("{line}"),
        }
    }
    if plan.streamline {
        // For OptiScaler, whatever the frame generator's row says.
        xiaohu_hle::slfg::prefer(true);
    }
    if let Some(note) = plan.note {
        xiaohu_hle::mfg::set_optiscaler(note, plan.external_frames);
    }
}

/// External MFG Unlocker detours NGX; on Ampere/Turing that often breaks xiaohu's
/// direct DLSS SuperSampling init (`0xBAD00004`) while Streamline FG still works
/// (#818, #1080). Ada/Blackwell use the built-in unlocker path above and skip this.
fn warn_ampere_external_unlocker_dlss() {
    if !matches!(xiaohu_hle::mfg::arch(), xiaohu_hle::mfg::Arch::AmpereTuring) {
        return;
    }
    tracing::warn!(
        "MFG Unlocker (external): on RTX 20/30 the unlocker's NGX detours often make xiaohu's DLSS \
         upscaler fail with 0xBAD00004; Streamline frame generation still works. For DLSS \
         SuperSampling without that error, unset XIAOHU_MFG_UNLOCKER or remove the unlocker DLL \
         (see #818 / #1080)."
    );
}

/// Lowercase file names of script-hook plugin hosts that load every `.asi` in
/// their own folder themselves.
const ASI_HOSTS: &[&str] = &["vicehook.dll"];

/// Whether a mod of this file name is one of [`ASI_HOSTS`].
fn is_asi_host(file_name: &str) -> bool {
    ASI_HOSTS.iter().any(|host| file_name.eq_ignore_ascii_case(host))
}

/// What happened to one mod file in [`load_folders`].
#[derive(Debug, PartialEq, Eq)]
enum ModEvent {
    /// xiaohu loaded it.
    Loaded(PathBuf),
    /// xiaohu's `LoadLibraryW` failed with this Windows error.
    Failed(PathBuf, u32),
    /// An `.asi` beside a plugin host ([`ASI_HOSTS`]) that xiaohu loaded: the
    /// host loads it. Loaded by xiaohu as well, it would run twice (once from the
    /// mods folder, once from the host's copy), or fail with error 126 when it
    /// sorts before the host DLL it imports.
    LeftToHost { asi: PathBuf, host: PathBuf },
}

fn has_ext(path: &Path, ext: &str) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

fn file_stem(path: &Path) -> String {
    path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn vendor_allowed(path: &Path, mfg: bool, optiscaler: bool) -> bool {
    let name = path.file_name().unwrap_or_default();
    if name.eq_ignore_ascii_case("MFGUnlocker.dll") && !mfg {
        return false;
    }
    if (name.eq_ignore_ascii_case("OptiScaler.dll") || name.eq_ignore_ascii_case("OptiScaler.asi")) && !optiscaler {
        return false;
    }
    match crate::fgtools::identify(path) {
        Some(crate::fgtools::Tool::MfgUnlocker) => mfg,
        Some(crate::fgtools::Tool::OptiScaler) => optiscaler,
        None => true,
    }
}

/// Takes the tools whose own switch is off out of a folder's mods. With one
/// that is an `.asi`, a plugin host ([`ASI_HOSTS`]) beside it goes too, as it
/// loads every `.asi` of its folder itself: the warning that says so.
fn filter_vendor_mods(files: &mut Vec<PathBuf>, mfg: bool, optiscaler: bool) -> Option<String> {
    let name = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut blocked_asi = None;
    files.retain(|p| {
        let allowed = vendor_allowed(p, mfg, optiscaler);
        if !allowed && blocked_asi.is_none() && has_ext(p, "asi") {
            blocked_asi = Some(name(p));
        }
        allowed
    });
    let blocked = blocked_asi?;
    let mut host = None;
    files.retain(|p| {
        let file = name(p);
        let keep = !is_asi_host(&file);
        if !keep {
            host = Some(file);
        }
        keep
    });
    let host = host?;
    Some(format!(
        "{host} is not loaded: {blocked} lies beside it and is not switched on, and {host} would load it all the \
         same. The other .asi mods of this folder are loaded without {host}; those that need it fail (Windows error \
         126). Take {blocked} out of the folder, or switch it on (OptiScaler: XIAOHU_OPTISCALER=1, MFG Unlocker: \
         XIAOHU_MFG_UNLOCKER=1)"
    ))
}

/// Loads the mods of `folders` (each one's `.dll` and `.asi` files, the
/// folders in search order) with `load`, by file name within a folder, a file
/// name already seen in an earlier folder skipped, and tells `event` what
/// happened to each. In a folder with a plugin host xiaohu loads (one that is
/// not a duplicate of a host in an earlier folder), the `.asi` files wait for
/// the host's result: left to the host once it has loaded, else loaded by
/// xiaohu after it, as without a host.
fn load_folders(
    folders: Vec<Vec<PathBuf>>,
    mut load: impl FnMut(&Path) -> Result<(), u32>,
    mut event: impl FnMut(ModEvent),
) {
    let lower = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase());
    let mut seen: HashSet<String> = HashSet::new();
    let mut load_one = |path: PathBuf, event: &mut dyn FnMut(ModEvent)| -> bool {
        match load(&path) {
            Ok(()) => {
                event(ModEvent::Loaded(path));
                true
            }
            Err(code) => {
                event(ModEvent::Failed(path, code));
                false
            }
        }
    };
    for mut files in folders {
        files.sort();
        let host = files
            .iter()
            .find(|p| lower(p).is_some_and(|n| ASI_HOSTS.contains(&n.as_str()) && !seen.contains(&n)))
            .cloned();
        let mut waiting: Vec<PathBuf> = Vec::new();
        let mut host_loaded = false;
        for path in files {
            let Some(name) = lower(&path) else { continue };
            if !seen.insert(name) {
                continue;
            }
            if host.is_some() && has_ext(&path, "asi") {
                waiting.push(path);
            } else if host.as_ref() == Some(&path) {
                host_loaded = load_one(path, &mut event);
            } else {
                load_one(path, &mut event);
            }
        }
        for asi in waiting {
            match &host {
                Some(host) if host_loaded => event(ModEvent::LeftToHost { asi, host: host.clone() }),
                _ => {
                    load_one(asi, &mut event);
                }
            }
        }
    }
}

/// Loads `.dll` and `.asi` mods from `<xiaohu-root>\mods`, `<exe-dir>\mods`, the release
/// folder's own `mods` (two above `target\release`), `%LOCALAPPDATA%\victory\mods` and
/// `%LOCALAPPDATA%\xiaohu\mods` ([`load_folders`]). Says in the log which folders were
/// looked in when none holds a mod, so a mod put in the wrong folder shows at once. With
/// `amdnr`, the player's AMDNR is loaded: no MFG Unlocker and no second OptiScaler then.
pub fn load_mods(amdnr: bool) {
    if std::env::var("XIAOHU_NO_MODS").is_ok_and(|v| v.trim() == "1") {
        return;
    }
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(bin_dir) = exe.parent() {
            if let Some(root) = bin_dir.parent() {
                dirs.push(root.join("mods"));
            }
            dirs.push(bin_dir.join("mods"));
            // A release keeps the program in `<folder>\target\release`: the folder a player
            // sees, the one with the start scripts, is two above, and `mods` there is found too.
            if bin_dir.ends_with(Path::new("target").join("release"))
                && let Some(top) = bin_dir.parent().and_then(Path::parent)
            {
                dirs.push(top.join("mods"));
            }
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
        // This program's home is `%LOCALAPPDATA%\victory` (settings, logs, cache): mods kept there
        // are found too, as the installers of mods made for that folder expect.
        dirs.push(local.join("victory").join("mods"));
        dirs.push(local.join("xiaohu").join("mods"));
    }

    let looked_in = folders(&dirs);
    let mfg = mfg_asked() && !amdnr;
    let optiscaler = optiscaler_enabled() && !amdnr;
    let mod_folders: Vec<Vec<PathBuf>> = dirs
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .map(|entries| {
            let mut files = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && (has_ext(p, "dll") || has_ext(p, "asi")))
                .collect();
            if let Some(warning) = filter_vendor_mods(&mut files, mfg, optiscaler) {
                tracing::warn!("mods: {warning}");
                eprintln!("Mods: {warning}.");
            }
            files
        })
        .collect();

    if mod_folders.iter().all(Vec::is_empty) {
        tracing::info!(looked_in = %looked_in, "mods: none found");
        return;
    }
    load_folders(mod_folders, load_library, |event| match event {
        ModEvent::Loaded(dll) => {
            let name = file_stem(&dll);
            let file_name = dll
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| name.clone());
            if is_asi_host(&file_name) {
                xiaohu_hle::modules::gameinput::hook_keys::host_loaded();
            }
            LOADED_MOD_FILES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(file_name);
            tracing::info!(mod_name = %name, path = %dll.display(), "mod loaded");
            eprintln!("Mod {name} loaded ({}).", dll.display());
        }
        ModEvent::Failed(dll, code) => {
            let name = file_stem(&dll);
            tracing::warn!(mod_name = %name, path = %dll.display(), error = code, "mod failed to load");
            eprintln!("Mod {name} did not load (Windows error {code}): running without it.");
        }
        ModEvent::LeftToHost { asi, host } => {
            let name = file_stem(&asi);
            let host_file = host.file_name().unwrap_or_default().to_string_lossy();
            tracing::info!(
                mod_name = %name,
                path = %asi.display(),
                host = %host.display(),
                "mod left to its plugin host"
            );
            eprintln!("Mod {name}: left to {host_file}, which loads the .asi files beside it.");
        }
    });
}

/// Loads the player's AMDNR (`crate::amdnr`) or MFG Unlocker, never both, then `winmm.dll` (a proxy
/// beside `victory.exe`, else Windows' own), and `mods\`, in that order. `host` (from `host_name::apply`,
/// called before anything else that can load a mod) is dropped, and the main
/// module's real name back, when they are loaded.
pub fn load_all(host: crate::host_name::Guard) {
    let amdnr = crate::amdnr::load();
    if !amdnr {
        load_mfg();
    } else if mfg_asked() {
        tracing::warn!("MFG Unlocker not loaded: AMDNR is, and the two never run together (XIAOHU_AMDNR=0 brings it back)");
        eprintln!("MFG Unlocker stays out: AMDNR is loaded, and the two never run together.");
    }
    note_fg_tools();
    load_winmm(host.shown_as());
    load_mods(amdnr);
    drop(host);
}

/// Whether `path` lives under the system directory `system`. An empty
/// `system` (e.g. `GetSystemDirectoryW` failed) is unknown, so nothing
/// is classified as a system path.
fn is_system_path(path: &str, system: &str) -> bool {
    !system.is_empty() && path.to_ascii_lowercase().starts_with(&system.to_ascii_lowercase())
}

/// Loads (or finds) `winmm.dll` and says which one it is: the proxy beside
/// `victory.exe`, loaded by its full path, or Windows' own. Skips loading if
/// an external MFG Unlocker already loaded.
#[cfg(windows)]
fn load_winmm(host_name: Option<&str>) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, LoadLibraryW};
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

    if xiaohu_hle::mfg::external_loaded() {
        let name: Vec<u16> = "winmm.dll\0".encode_utf16().collect();
        // SAFETY: NUL-terminated name.
        let module = unsafe { GetModuleHandleW(name.as_ptr()) };
        if !module.is_null() {
            let mut path = [0u16; 520];
            let path = module_file_name_string(module, &mut path);
            let host = host_name.map_or("real name".to_owned(), |n| format!("shown as {n}"));
            tracing::info!(path = %path, host = %host, "winmm.dll already loaded by MFG Unlocker");
            println!("mods           winmm.dll: {path} (MFG Unlocker, already loaded); program {host} while it loaded");
        } else {
            tracing::debug!("mods: skipping load_winmm (external MFG Unlocker already active)");
        }
        return;
    }

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join("winmm.dll")))
        .filter(|p| p.is_file());
    let name = wide("winmm.dll".as_ref());
    // SAFETY: NUL-terminated name.
    let mut module = unsafe { GetModuleHandleW(name.as_ptr()) };
    let already = !module.is_null();
    if module.is_null() {
        if beside.as_deref().is_some_and(|p| !vendor_allowed(p, mfg_asked(), optiscaler_enabled())) {
            // Keep the normal Windows library available when the adjacent proxy is disabled.
            use windows_sys::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
            unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
            return;
        }
        let target = beside.as_ref().map_or(name.clone(), |p| wide(p.as_os_str()));
        // SAFETY: NUL-terminated path or name.
        module = unsafe { LoadLibraryW(target.as_ptr()) };
    }
    if module.is_null() {
        tracing::warn!("winmm.dll did not load");
        eprintln!("mods: winmm.dll did not load.");
        return;
    }
    let mut path = [0u16; 520];
    let path = module_file_name_string(module, &mut path);
    let mut system = [0u16; 260];
    // SAFETY: our own buffer and its length.
    let n = unsafe { GetSystemDirectoryW(system.as_mut_ptr(), system.len() as u32) };
    let system = String::from_utf16_lossy(&system[..n as usize]);
    let is_system = is_system_path(&path, &system);
    if !is_system {
        let _ = WINMM_PROXY.set(PathBuf::from(&path));
    }
    let kind = if is_system { "Windows' own" } else { "proxy beside xiaohu" };
    let when = if already { "already loaded at startup" } else { "loaded now" };
    let host = host_name.map_or("real name".to_owned(), |n| format!("shown as {n}"));
    tracing::info!(path = %path, kind, when, host = %host, "winmm.dll");
    println!("mods           winmm.dll: {path} ({kind}, {when}); program {host} while it loaded");
    if !is_system && !mfg_asked() {
        tracing::info!(
            "if this winmm.dll is MFG Unlocker, enable MFG Unlocker under Frame Gen / Performance in the settings menu (or XIAOHU_MFG_UNLOCKER=1) and place Streamline DLLs in bin\\streamline\\"
        );
    }
    if is_system && beside.is_some() {
        tracing::warn!("a winmm.dll beside victory.exe exists, but Windows' own is the one loaded");
        println!("mods           winmm.dll beside victory.exe NOT in use: Windows' own was loaded first");
    }
}

#[cfg(not(windows))]
fn load_winmm(_host_name: Option<&str>) {}

/// The longest path Windows supports, in UTF-16 units: the cap for buffer growth.
const MAX_PATH_UNITS: usize = 32_768;

/// The full path of `module` as a `String`, starting with a buffer of `buf.len()` units.
/// `GetModuleFileNameW` truncates a path that does not fit and returns the buffer size (with
/// `ERROR_INSUFFICIENT_BUFFER`), so the result would silently be a cut-off path. On that, the
/// buffer is grown until the whole path fits.
#[cfg(windows)]
fn module_file_name_string(module: windows_sys::Win32::Foundation::HMODULE, buf: &mut [u16]) -> String {
    use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;

    module_path_growing(buf, |b| {
        // SAFETY: our own buffer and its length.
        unsafe { GetModuleFileNameW(module, b.as_mut_ptr(), b.len() as u32) as usize }
    })
}

/// The retry loop behind `module_file_name_string`, with the Win32 call injected as `get`.
/// `get` fills the slice it is given and returns the units written: less than the slice length
/// on success, exactly the slice length when the path was truncated, 0 on failure.
///
/// A truncated first result is returned only if growing fails (`get` returns 0) or the path is
/// longer than `MAX_PATH_UNITS`.
#[cfg_attr(not(windows), allow(dead_code))]
fn module_path_growing(buf: &mut [u16], mut get: impl FnMut(&mut [u16]) -> usize) -> String {
    let n = get(buf);
    if n < buf.len() {
        return String::from_utf16_lossy(&buf[..n]);
    }
    // n == buf.len(): the path was cut off at the buffer size, and Windows put a NUL in the
    // buffer's last unit, which the fallback text must not keep.
    let truncated = String::from_utf16_lossy(buf).trim_end_matches('\0').to_owned();
    let mut cap = buf.len();
    while cap < MAX_PATH_UNITS {
        cap = (cap.max(1) * 2).min(MAX_PATH_UNITS);
        let mut big = vec![0u16; cap];
        let n = get(&mut big);
        if n == 0 {
            break;
        }
        if n < cap {
            return String::from_utf16_lossy(&big[..n]);
        }
    }
    truncated
}

#[cfg(test)]
mod load_folders_tests {
    use super::*;

    fn folder(dir: &str, files: &[&str]) -> Vec<PathBuf> {
        files.iter().map(|f| Path::new(dir).join(f)).collect()
    }

    /// Runs [`load_folders`] with a stand-in loader that fails with error 126
    /// for the file names in `failing`: the paths it was asked to load, in
    /// order, and the events.
    fn run(folders: Vec<Vec<PathBuf>>, failing: &[&str]) -> (Vec<PathBuf>, Vec<ModEvent>) {
        let mut asked = Vec::new();
        let mut events = Vec::new();
        load_folders(
            folders,
            |path| {
                asked.push(path.to_path_buf());
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if failing.iter().any(|f| f.eq_ignore_ascii_case(&name)) { Err(126) } else { Ok(()) }
            },
            |event| events.push(event),
        );
        (asked, events)
    }

    #[test]
    fn port2512_scanned_vendor_requires_its_own_switch_even_with_a_host() {
        let candidates = paths(&["mfgunlocker.DLL", "OptiScaler.asi", ASI_HOSTS[0], "ordinary.dll"]);
        for (mfg, opti) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut files = candidates.clone();
            let warning = filter_vendor_mods(&mut files, mfg, opti);
            assert_eq!(warning.is_none(), opti, "{warning:?}");
            let (loaded, events) = run(vec![files], &[]);
            assert_eq!(loaded.contains(&candidates[0]), mfg);
            assert_eq!(loaded.contains(&candidates[2]), opti);
            assert_eq!(events.iter().any(|e| matches!(e, ModEvent::LeftToHost { asi, .. } if asi == &candidates[1])), opti);
            assert!(loaded.contains(&candidates[3]));
        }
    }

    #[test]
    fn a_host_left_out_for_a_tool_beside_it_is_told_with_both_names() {
        let host = ASI_HOSTS[0];
        let mut files = folder(r"C:\Jane Example\mods", &["OptiScaler.asi", "trainer.asi", host]);
        let told = filter_vendor_mods(&mut files, false, false).expect("the host is left out");
        assert_eq!(files, folder(r"C:\Jane Example\mods", &["trainer.asi"]));
        assert!(told.starts_with(&format!("{host} is not loaded: OptiScaler.asi ")), "{told}");
        assert!(told.contains("126") && told.contains("XIAOHU_OPTISCALER=1"), "{told}");
        assert!(!told.contains("Jane"), "file names only: {told}");
        // No host there, a tool that is no .asi, or nothing blocked: nothing to say.
        for (names, optiscaler) in
            [(["OptiScaler.asi", "a.asi"], false), (["OptiScaler.dll", host], false), (["OptiScaler.asi", host], true)]
        {
            assert_eq!(filter_vendor_mods(&mut folder(r"C:\mods", &names), false, optiscaler), None, "{names:?}");
        }
    }

    fn loaded(path: &str) -> ModEvent {
        ModEvent::Loaded(PathBuf::from(path))
    }

    fn left(asi: &str, host: &str) -> ModEvent {
        ModEvent::LeftToHost { asi: PathBuf::from(asi), host: PathBuf::from(host) }
    }

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    fn host_path(dir: &str, name: &str) -> String {
        format!(r"{dir}\{name}")
    }

    #[test]
    fn asi_beside_a_loaded_host_are_left_to_it_whatever_their_name_sorts_as() {
        // One plugin sorts before the host DLL (would fail with error 126);
        // another sorts after it (would be loaded twice).
        let host = ASI_HOSTS[0];
        let mods = folder(r"C:\Xiaohu\mods", &["zeta.asi", host, "Alpha.asi"]);
        let (asked, events) = run(vec![mods], &[]);
        let host_full = host_path(r"C:\Xiaohu\mods", host);
        assert_eq!(asked, paths(&[&host_full]));
        assert_eq!(
            events,
            [
                loaded(&host_full),
                left(r"C:\Xiaohu\mods\Alpha.asi", &host_full),
                left(r"C:\Xiaohu\mods\zeta.asi", &host_full),
            ]
        );
    }

    #[test]
    fn when_host_fails_to_load_xiaohu_loads_the_asi_itself_as_before() {
        // Host DLL missing a dependency (126): nothing will load its folder's
        // .asi, so xiaohu tries each, after the host, as it did without a host.
        let host = ASI_HOSTS[0];
        let mods = folder(r"C:\Xiaohu\mods", &["zeta.asi", host, "Alpha.asi"]);
        let (asked, events) = run(vec![mods], &[host]);
        let host_full = host_path(r"C:\Xiaohu\mods", host);
        assert_eq!(
            asked,
            paths(&[&host_full, r"C:\Xiaohu\mods\Alpha.asi", r"C:\Xiaohu\mods\zeta.asi"])
        );
        assert_eq!(
            events,
            [
                ModEvent::Failed(PathBuf::from(&host_full), 126),
                loaded(r"C:\Xiaohu\mods\Alpha.asi"),
                loaded(r"C:\Xiaohu\mods\zeta.asi"),
            ]
        );
    }

    #[test]
    fn the_dlls_of_a_host_folder_still_load_in_name_order() {
        let host = ASI_HOSTS[0];
        let mods = folder(r"C:\Xiaohu\mods", &["zeta.dll", "Alpha.asi", host, "Beta.dll", "alpha.dll"]);
        let (asked, _) = run(vec![mods], &[]);
        let host_full = host_path(r"C:\Xiaohu\mods", host);
        // Byte order, as before: upper case sorts before lower case.
        assert_eq!(
            asked,
            paths(&[r"C:\Xiaohu\mods\Beta.dll", r"C:\Xiaohu\mods\alpha.dll", &host_full, r"C:\Xiaohu\mods\zeta.dll"])
        );
    }

    #[test]
    fn only_a_missing_module_is_looked_for_beside_the_mod() {
        let here = std::env::temp_dir().join("a.dll");
        assert!(try_beside_the_mod(126, &here));
        // Not a program for this Windows, start-up of the mod failed.
        assert!(!try_beside_the_mod(193, &here));
        assert!(!try_beside_the_mod(1114, &here));
        assert!(!try_beside_the_mod(126, Path::new("a.dll")));
    }

    #[test]
    fn only_a_plugin_host_takes_our_keys() {
        assert!(is_asi_host(&ASI_HOSTS[0].to_ascii_uppercase()));
        assert!(!is_asi_host("helper.dll"));
        assert!(!is_asi_host(&ASI_HOSTS[0].replace(".dll", ".asi")));
    }

    #[test]
    fn the_host_is_found_whatever_its_case() {
        let host_upper = ASI_HOSTS[0].to_ascii_uppercase();
        let mods = folder(r"C:\Xiaohu\mods", &[&host_upper, "Plugin.ASI"]);
        let (_, events) = run(vec![mods], &[]);
        let host_full = host_path(r"C:\Xiaohu\mods", &host_upper);
        assert_eq!(
            events,
            [loaded(&host_full), left(r"C:\Xiaohu\mods\Plugin.ASI", &host_full)]
        );
    }

    #[test]
    fn without_a_host_every_dll_and_asi_is_loaded_as_before() {
        let mods = folder(r"C:\Xiaohu\mods", &["helper.dll", "Trainer.asi"]);
        let (asked, events) = run(vec![mods], &["helper.dll"]);
        assert_eq!(asked, paths(&[r"C:\Xiaohu\mods\Trainer.asi", r"C:\Xiaohu\mods\helper.dll"]));
        assert_eq!(
            events,
            [loaded(r"C:\Xiaohu\mods\Trainer.asi"), ModEvent::Failed(PathBuf::from(r"C:\Xiaohu\mods\helper.dll"), 126)]
        );
    }

    #[test]
    fn a_host_leaves_only_the_asi_of_its_own_folder() {
        // The plugin host loads .asi beside it, not those of the other mods folders.
        let host = ASI_HOSTS[0];
        let root = folder(r"C:\Xiaohu\mods", &[host, "Plugin.asi", "helper.dll"]);
        let local = folder(r"C:\Users\me\AppData\Local\xiaohu\mods", &["Other.asi"]);
        let (_, events) = run(vec![root, local], &[]);
        let host_full = host_path(r"C:\Xiaohu\mods", host);
        assert_eq!(
            events,
            [
                loaded(r"C:\Xiaohu\mods\helper.dll"),
                loaded(&host_full),
                left(r"C:\Xiaohu\mods\Plugin.asi", &host_full),
                loaded(r"C:\Users\me\AppData\Local\xiaohu\mods\Other.asi"),
            ]
        );
    }

    #[test]
    fn a_duplicate_host_xiaohu_skips_does_not_leave_its_folders_asi() {
        // The second host DLL is skipped as a duplicate, so it loads nothing:
        // the .asi beside it is loaded by xiaohu.
        let host = ASI_HOSTS[0];
        let root = folder(r"C:\Xiaohu\mods", &[host]);
        let bin = folder(r"C:\Xiaohu\bin\mods", &[host, "Plugin.asi"]);
        let (_, events) = run(vec![root, bin], &[]);
        let root_host = host_path(r"C:\Xiaohu\mods", host);
        assert_eq!(events, [loaded(&root_host), loaded(r"C:\Xiaohu\bin\mods\Plugin.asi")]);
    }

    #[test]
    fn a_file_name_seen_in_an_earlier_folder_is_skipped() {
        let host = ASI_HOSTS[0];
        let root = folder(r"C:\Xiaohu\mods", &[host, "Plugin.asi"]);
        let local = folder(r"C:\Users\me\AppData\Local\xiaohu\mods", &["plugin.asi", "helper.dll"]);
        let (_, events) = run(vec![root, local], &[]);
        let host_full = host_path(r"C:\Xiaohu\mods", host);
        assert_eq!(
            events,
            [
                loaded(&host_full),
                left(r"C:\Xiaohu\mods\Plugin.asi", &host_full),
                loaded(r"C:\Users\me\AppData\Local\xiaohu\mods\helper.dll"),
            ]
        );
    }
}

#[cfg(test)]
mod fg_choice_tests {
    use super::*;

    const LEFT: FgChoice = FgChoice { streamline: false, warn: None };

    #[test]
    fn without_the_unlocker_nothing_is_picked_or_warned_of() {
        for backend_named in [false, true] {
            for streamline in [false, true] {
                for proxy in [false, true] {
                    assert_eq!(
                        fg_choice(false, backend_named, streamline, proxy),
                        LEFT,
                        "backend named {backend_named}, Streamline {streamline}, proxy {proxy}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_backend_the_user_named_is_never_replaced() {
        for streamline in [false, true] {
            assert_eq!(fg_choice(true, true, streamline, true), LEFT, "Streamline {streamline}");
            assert_eq!(
                fg_choice(true, true, streamline, false),
                FgChoice { streamline: false, warn: Some(Missing::Proxy) },
                "Streamline {streamline}"
            );
        }
    }

    #[test]
    fn streamline_is_picked_with_the_unlocker_when_both_are_found() {
        assert_eq!(fg_choice(true, false, true, true), FgChoice { streamline: true, warn: None });
    }

    #[test]
    fn what_is_missing_is_warned_of_and_the_backend_left() {
        assert_eq!(fg_choice(true, false, false, true), FgChoice { streamline: false, warn: Some(Missing::Streamline) });
        assert_eq!(fg_choice(true, false, true, false), FgChoice { streamline: false, warn: Some(Missing::Proxy) });
        assert_eq!(fg_choice(true, false, false, false), FgChoice { streamline: false, warn: Some(Missing::Both) });
    }

    #[test]
    fn only_fsr_and_mvfg_count_as_not_dlss() {
        for g in ["fsr", "FSR3", " fsr4 ", "2"] {
            assert_eq!(not_dlss(Some(g)), Some("FSR"), "{g}");
        }
        for g in ["mvfg", "VFG", "3"] {
            assert_eq!(not_dlss(Some(g)), Some("MVFG"), "{g}");
        }
        for g in [None, Some(""), Some("auto"), Some("dlss"), Some("1"), Some("other")] {
            assert_eq!(not_dlss(g), None, "{g:?}");
        }
    }

    #[test]
    fn with_fsr_or_mvfg_chosen_streamline_is_not_picked_nor_missed() {
        for bits in 0..8u32 {
            let on = |bit: u32| bits & (1 << bit) != 0;
            let choice = fg_choice(true, on(0), on(1), on(2));
            for generator in ["fsr", "mvfg"] {
                assert_eq!(for_generator(choice, not_dlss(Some(generator))), LEFT, "{bits:03b} {generator}");
            }
            assert_eq!(for_generator(choice, not_dlss(Some("dlss"))), choice, "{bits:03b}");
            assert_eq!(for_generator(choice, not_dlss(None)), choice, "{bits:03b}");
        }
    }

    #[test]
    fn streamline_is_picked_in_one_combination_of_sixteen() {
        let mut picked = 0;
        for bits in 0..16u32 {
            let on = |bit: u32| bits & (1 << bit) != 0;
            let choice = fg_choice(on(0), on(1), on(2), on(3));
            // Never both a pick and a warning.
            assert!(!(choice.streamline && choice.warn.is_some()), "{bits:04b}");
            picked += u32::from(choice.streamline);
        }
        assert_eq!(picked, 1);
    }

    fn missed(file: &'static str, searched: &[&str]) -> xiaohu_hle::slfg::MissingFile {
        xiaohu_hle::slfg::MissingFile { file, searched: searched.iter().map(PathBuf::from).collect() }
    }

    #[test]
    fn the_warning_names_the_missing_streamline_file_and_its_folders() {
        let streamline = missed("sl.interposer.dll", &[r"C:\xiaohu\bin\streamline", r"C:\xiaohu\bin\dlss"]);
        let text = fg_warning(Missing::Streamline, Some(&streamline), &[]);
        assert!(text.contains("Streamline's sl.interposer.dll was not found"), "{text}");
        assert!(text.contains(r"C:\xiaohu\bin\streamline, C:\xiaohu\bin\dlss"), "{text}");
        assert!(text.contains("XIAOHU_STREAMLINE_DIR"), "{text}");
        assert!(!text.contains("winmm.dll"), "{text}");
        assert_eq!(text.lines().count(), 2, "{text}");
    }

    #[test]
    fn the_warning_names_a_missing_plugin_in_the_folder_found() {
        let streamline = missed("sl.dlss_g.dll", &[r"D:\sl"]);
        let text = fg_warning(Missing::Streamline, Some(&streamline), &[]);
        assert!(text.contains(r"Streamline's sl.dlss_g.dll was not found (looked in: D:\sl)"), "{text}");
    }

    #[test]
    fn the_warning_names_the_missing_proxy_and_where_it_was_looked_for() {
        let proxy = [PathBuf::from(r"C:\xiaohu\bin\mfg\winmm.dll"), PathBuf::from(r"C:\xiaohu\mfg\winmm.dll")];
        let text = fg_warning(Missing::Proxy, None, &proxy);
        assert!(text.contains(r"looked for: C:\xiaohu\bin\mfg\winmm.dll, C:\xiaohu\mfg\winmm.dll"), "{text}");
        assert!(text.contains("XIAOHU_MFG_UNLOCKER_DLL"), "{text}");
        assert!(!text.contains("Streamline"), "{text}");
        assert_eq!(text.lines().count(), 2, "{text}");
    }

    #[test]
    fn the_warning_of_both_says_each_and_what_to_do_on_indented_lines() {
        let streamline = missed("sl.interposer.dll", &[r"C:\xiaohu\bin\streamline"]);
        let proxy = [PathBuf::from(r"C:\xiaohu\bin\mfg\winmm.dll")];
        let text = fg_warning(Missing::Both, Some(&streamline), &proxy);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[0].contains("winmm.dll") && lines[2].contains("Streamline's sl.interposer.dll"), "{text}");
        assert!(!lines[0].starts_with(' ') && lines[1..].iter().all(|l| l.starts_with("  ")), "{text}");
    }

    #[test]
    fn builtin_short_circuit_respects_explicit_dll_and_ampere_turing() {
        use xiaohu_hle::mfg::Arch;
        assert!(should_use_builtin_unlocker(false, false, Arch::Ada));
        assert!(should_use_builtin_unlocker(false, false, Arch::Blackwell));
        assert!(!should_use_builtin_unlocker(false, false, Arch::AmpereTuring));
        assert!(!should_use_builtin_unlocker(false, true, Arch::Ada));
        assert!(!should_use_builtin_unlocker(false, true, Arch::Blackwell));
        assert!(!should_use_builtin_unlocker(true, false, Arch::Ada));
    }

    #[test]
    fn is_system_path_classifies_the_system_dir_and_rejects_other_paths() {
        assert!(is_system_path(
            r"c:\windows\system32\winmm.dll",
            r"c:\windows\system32"
        ));
        assert!(!is_system_path(
            r"c:\games\xiaohu\bin\winmm.dll",
            r"c:\windows\system32"
        ));
    }

    #[test]
    fn an_empty_system_directory_classifies_nothing_as_a_system_path() {
        assert!(!is_system_path(r"c:\games\xiaohu\bin\winmm.dll", ""));
    }

    #[test]
    fn mfg_candidates_falls_back_to_winmm_beside_exe() {
        if std::env::var_os("XIAOHU_MFG_UNLOCKER_DLL").is_some_and(|v| !v.is_empty()) {
            return;
        }
        let cands = mfg_candidates();
        if let Ok(exe) = std::env::current_exe()
            && let Some(bin_dir) = exe.parent()
        {
            assert_eq!(cands.last(), Some(&bin_dir.join("winmm.dll")));
        }
    }
}

#[cfg(all(test, windows))]
mod module_file_name_tests {
    use super::module_file_name_string;
    use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;

    /// The current module's handle (`GetModuleFileNameW(NULL)`).
    fn current_module() -> windows_sys::Win32::Foundation::HMODULE {
        std::ptr::null_mut()
    }

    /// With the normal 520-unit buffer the helper returns the same full path
    /// the inline logic used to return: the whole path, no truncation.
    #[test]
    fn short_path_output_is_unchanged() {
        let mut buf = [0u16; 520];
        let via_helper = module_file_name_string(current_module(), &mut buf);
        // The old inline logic, for comparison: slice the buffer to n.
        // SAFETY: our own buffer and its length.
        let n = unsafe { GetModuleFileNameW(current_module(), buf.as_mut_ptr(), buf.len() as u32) };
        assert!(n > 0 && (n as usize) < buf.len(), "test exe path must fit in 520 units");
        let inline = String::from_utf16_lossy(&buf[..n as usize]);
        assert_eq!(via_helper, inline);
        assert!(!via_helper.is_empty());
    }

    /// A buffer too small for the path makes `GetModuleFileNameW` truncate and
    /// return the buffer size; the helper must still return the complete path.
    #[test]
    fn small_buffer_returns_the_full_path_without_truncation() {
        let mut small = [0u16; 8];
        let via_helper = module_file_name_string(current_module(), &mut small);
        // The complete path, from a buffer big enough to hold it.
        let mut big = [0u16; 1024];
        // SAFETY: our own buffer and its length.
        let required = unsafe { GetModuleFileNameW(current_module(), big.as_mut_ptr(), big.len() as u32) };
        assert!(required > 8, "test exe path must exceed the 8-unit buffer");
        let full = String::from_utf16_lossy(&big[..required as usize]);
        assert_eq!(via_helper, full);
        assert_eq!(via_helper.encode_utf16().count(), required as usize);
    }
}

#[cfg(test)]
mod module_path_growing_tests {
    use super::{MAX_PATH_UNITS, module_path_growing};

    /// A fake `GetModuleFileNameW` for a path of `len` units: it needs `len + 1` units (the
    /// NUL). When the buffer is smaller it truncates, NUL-terminates in the last unit and
    /// returns the buffer size, like the real call. Records every buffer size it is called with.
    fn fake(len: usize, sizes: &mut Vec<usize>) -> impl FnMut(&mut [u16]) -> usize + '_ {
        move |buf| {
            sizes.push(buf.len());
            let n = len.min(buf.len());
            buf[..n].fill(u16::from(b'a'));
            if len + 1 > buf.len() {
                buf[buf.len() - 1] = 0;
                buf.len()
            } else {
                len
            }
        }
    }

    #[test]
    fn a_path_that_fits_is_returned_after_one_call() {
        let mut sizes = Vec::new();
        let mut buf = [0u16; 520];
        let path = module_path_growing(&mut buf, fake(519, &mut sizes));
        assert_eq!(path.len(), 519);
        assert_eq!(sizes, [520]);
    }

    #[test]
    fn a_truncated_path_grows_the_buffer_and_returns_the_whole_path() {
        // 520 units is the first call's buffer: it truncates and returns 520 (== nSize).
        let mut sizes = Vec::new();
        let mut buf = [0u16; 520];
        let path = module_path_growing(&mut buf, fake(520, &mut sizes));
        assert_eq!(path.len(), 520);
        assert_eq!(sizes, [520, 1040]);

        let mut sizes = Vec::new();
        let mut buf = [0u16; 520];
        let path = module_path_growing(&mut buf, fake(3000, &mut sizes));
        assert_eq!(path.len(), 3000);
        assert_eq!(sizes, [520, 1040, 2080, 4160]);
    }

    #[test]
    fn growth_stops_at_the_longest_windows_path_and_keeps_the_truncated_text() {
        let mut sizes = Vec::new();
        let mut buf = [0u16; 520];
        let path = module_path_growing(&mut buf, fake(40_000, &mut sizes));
        assert_eq!(path.len(), 519, "falls back to the first, truncated result");
        assert!(!path.contains('\0'), "without the NUL Windows wrote in the last unit");
        assert_eq!(*sizes.last().unwrap(), MAX_PATH_UNITS);
        assert!(sizes.iter().all(|&n| n <= MAX_PATH_UNITS));
    }

    #[test]
    fn a_failed_retry_keeps_the_truncated_text() {
        let mut calls = 0;
        let mut buf = [b'x' as u16; 4];
        let path = module_path_growing(&mut buf, |b| {
            calls += 1;
            if calls == 1 { b.len() } else { 0 }
        });
        assert_eq!(path, "xxxx");
        assert_eq!(calls, 2);
    }
}
