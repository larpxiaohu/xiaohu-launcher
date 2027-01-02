//! Sees when another loaded module hooks Direct3D 12's `Present` or `CreateSwapChain*`.
//!
//! Read-only inspection: installs no hook, spawns no thread of its own (reuses `strangers`'
//! background thread for all memory/module/signature checks so frames pay nothing), allocates
//! nothing while clean, and makes no change at all when no mod hook is present.
//!
//! Care and the `F1 > Mods` notice apply ONLY when mods are on AND the hooking module lies in
//! `mods\`, in `VISE\`, was loaded by `crate::mods`, or lies beside our program while not being
//! one of ours or our signed SDKs. A `dxgi.dll` beside our program (ReShade goes in so) counts
//! as such with mods off too ([`watches`]). Any other overlay outside those places gets at most one log
//! line and never alters frame generation, sharpening, or `F1 > Mods`.
//!
//! Controlled by `XIAOHU_NATIVE_PRESENT_HOOK_CARE`:
//! - unset / `on` / `1` / `auto` (default): keep frame generation on Xiaohu Native's own
//!   non-proxy path (avoids Streamline / XeSS swap-chain proxy clashes) when a mod hooks Present.
//! - `all`: also pause Native's sharpening and frame generation when a mod hooks Present (off by default).
//! - `0` / `off` / `none` / `false`: leave everything as before (no hold-backs).
use std::ffi::{CStr, OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIFactory2, IDXGISwapChain3};
use windows::core::Interface;
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW, GetModuleHandleW, GetProcAddress,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
    PAGE_WRITECOPY, VirtualQuery,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::core::w;

use super::fsr::files as fsr_files;
use super::generate::{self, Generator};
use super::nvidia_files::signed;
use super::streamline;

/// Environment switch for present-hook care (`auto` / `on` default, `all` strict, `0` / `off` none).
pub(crate) const SWITCH: &str = "XIAOHU_NATIVE_PRESENT_HOOK_CARE";

/// Maximum jump hops followed from a DXGI entry point.
const MAX_HOPS: usize = 4;

/// How often (in frames, only while mods are active) the present path snapshots raw vtable pointers (~2 ns).
const SNAPSHOT_EVERY: u64 = 120;

/// Short off-frame polling window after startup or mod activation to catch libraries that hook a few seconds late.
const EARLY_WINDOW: Duration = Duration::from_secs(30);
const EARLY_POLL: Duration = Duration::from_secs(3);

// COM vtable slots on Windows x64 (`dxgi.h` / `dxgi1_2.h`).
const SLOT_CREATE_SWAP_CHAIN: usize = 10;
const SLOT_CREATE_SWAP_CHAIN_FOR_HWND: usize = 15;
const SLOT_CREATE_SWAP_CHAIN_FOR_COMPOSITION: usize = 24;
const SLOT_PRESENT: usize = 8;
const SLOT_RESIZE_BUFFERS: usize = 13;
const SLOT_PRESENT1: usize = 22;

const ENTRY_SITES: [&str; 6] = [
    "CreateSwapChain",
    "CreateSwapChainForHwnd",
    "CreateSwapChainForComposition",
    "Present",
    "Present1",
    "ResizeBuffers",
];

/// How much care Native takes once a mod-owned module hooking `Present` or `CreateSwapChain*` is seen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Care {
    /// No hold-backs at all.
    Off,
    /// Default: only hold back what surely clashes and cannot do harm (proxy-swap-chain FG).
    Safe,
    /// Opt-in: also pause Native's sharpening and frame generation.
    All,
}

/// Where a loaded module that hooks DXGI comes from, judged by folder and signature rather than name alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    /// Windows OS/driver store, our own binaries in our program folder, or our signed FG/upscaler SDKs in their expected folders.
    Expected,
    /// Lies in `mods\`, in `VISE\`, was loaded by our mods loader, or lies directly beside our program and is not ours.
    Mod,
    /// Any other external module installed elsewhere on the PC (overlays, capture tools, hardware monitors).
    Other,
}

/// Policy outcome for a hooking module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Outcome {
    log: bool,
    f1_notice: bool,
    avoid_proxy_fg: bool,
    hold_back_fg: bool,
    hold_back_sharpen: bool,
}

fn parse_care(said: Option<&str>) -> Care {
    match said.unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "no" | "false" | "none" => Care::Off,
        "all" => Care::All,
        _ => Care::Safe,
    }
}

fn care() -> Care {
    static CARE: OnceLock<Care> = OnceLock::new();
    *CARE.get_or_init(|| parse_care(std::env::var(SWITCH).ok().as_deref()))
}

fn decide(origin: Origin, mods_on: bool, mode: Care) -> Outcome {
    match origin {
        Origin::Expected => Outcome { log: false, f1_notice: false, avoid_proxy_fg: false, hold_back_fg: false, hold_back_sharpen: false },
        Origin::Other => Outcome { log: true, f1_notice: false, avoid_proxy_fg: false, hold_back_fg: false, hold_back_sharpen: false },
        Origin::Mod if !mods_on => Outcome { log: true, f1_notice: false, avoid_proxy_fg: false, hold_back_fg: false, hold_back_sharpen: false },
        Origin::Mod => Outcome {
            log: true,
            f1_notice: true,
            avoid_proxy_fg: mode != Care::Off,
            hold_back_fg: mode == Care::All,
            hold_back_sharpen: mode == Care::All,
        },
    }
}

/// Snapshot of raw COM vtable pointers (3 factory + 3 swap-chain) updated with zero syscalls on the present path.
static ENTRIES: [AtomicUsize; 6] = [const { AtomicUsize::new(0) }; 6];
/// True ONLY when mods are active AND a mod-origin module hooks DXGI.
static MOD_DETECTED: AtomicBool = AtomicBool::new(false);
/// True when the presenting thread should retire Streamline / XeSS proxy FG on its next frame.
static PENDING_RETIRE: AtomicBool = AtomicBool::new(false);
/// Sanitized file name and hook site of the detected mod hook (for `F1 > Mods` and retire messages).
static FOUND_MOD: Mutex<Option<(String, &'static str)>> = Mutex::new(None);
/// Lowercased file names already logged once (prevents log spam across periodic off-frame checks).
static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

static SNAPSHOT_ASKED: AtomicU64 = AtomicU64::new(0);
static SNAPSHOT_DONE: AtomicU64 = AtomicU64::new(0);

static WAKE_STATE: Mutex<(u64, Option<Instant>)> = Mutex::new((0, None));
static WAKE_CV: Condvar = Condvar::new();

/// Whether hooks are looked for and minded at all: while mods are on, or where the process has a `dxgi.dll` from beside our program in the place of Windows'
/// own. Windows takes that one for `xiaohu_native.dll` whatever "Load mods" says (ReShade and its add-ons go in so), and it has the window's buffers in hand
/// from the first picture on.
fn watches() -> bool {
    crate::mods::any_active() || has_anothers_dxgi()
}

/// That second one: asked once, for our own library brings `dxgi.dll` with it before anything of ours runs.
fn has_anothers_dxgi() -> bool {
    static IS: OnceLock<bool> = OnceLock::new();
    *IS.get_or_init(|| {
        // SAFETY: plain query for an already-loaded module.
        let dxgi = unsafe { GetModuleHandleW(w!("dxgi.dll")) };
        let program = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_owned));
        let is = !dxgi.is_null() && module_path(dxgi).zip(program).is_some_and(|(path, program)| lies_in(&path, &program));
        if is {
            tracing::info!("PC renderer: dxgi.dll is not Windows' own but lies beside the program: it is minded like a mod that draws into the window ({SWITCH}=0: not)");
        }
        is
    })
}

/// Whether `file` lies in `folder` itself.
fn lies_in(file: &Path, folder: &Path) -> bool {
    !folder.as_os_str().is_empty() && parent_is(&norm_path(file), folder)
}

/// Whether a mod-origin Present/CreateSwapChain hook is active while they are minded ([`watches`]).
pub(crate) fn detected() -> bool {
    MOD_DETECTED.load(Relaxed)
}

/// Sanitized file name of a mod-origin hooking module, for `F1 > Mods`; `None` for non-mod overlays or when mods are off.
pub(crate) fn module_name() -> Option<String> {
    if !detected() {
        return None;
    }
    FOUND_MOD.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|(file, _)| file.clone())
}

/// Whether proxy-swap-chain frame generators (Streamline, XeSS) should yield to Native's own path.
pub(super) fn avoid_proxy_fg() -> bool {
    decide(Origin::Mod, detected(), care()).avoid_proxy_fg
}

/// Whether Native's own frame generation (separate high-priority queue + pacer thread) is paused (`=all`).
pub(super) fn hold_back_fg() -> bool {
    decide(Origin::Mod, detected(), care()).hold_back_fg
}

/// Whether Native's own post-upscale sharpening is paused (`=all`).
pub(super) fn hold_back_sharpen() -> bool {
    decide(Origin::Mod, detected(), care()).hold_back_sharpen
}

/// Whether the window's queue is the last that was given a list before each present: by itself while mods are on, and never without. `=0` leaves it out.
///
/// DXGI does not tell a library that hooks `Present` which queue a window's buffers belong to. Some take the queue that was given a list last, once and for
/// good, and send what they draw into the window's buffer there. While we make pictures the window has a queue of its own: taken for the window's, the
/// engine's would write into a buffer that is shown already, and Windows takes the card away for that (0x887A002B). (Not only once such a library was seen here:
/// that is looked for every [`SNAPSHOT_EVERY`] frames, and the queue may be taken before.)
pub(super) fn queue_last() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    speaks_last(watches(), || {
        *ASKED.get_or_init(|| {
            let on = parse_care(std::env::var(QUEUE_LAST).ok().as_deref()) != Care::Off;
            tracing::info!("PC renderer: mods are on, or another's dxgi.dll is: the window's queue {} the last before each present ({QUEUE_LAST})", if on { "is" } else { "need not be" });
            on
        })
    })
}

const QUEUE_LAST: &str = "XIAOHU_NATIVE_PRESENT_QUEUE_LAST";

/// Whether the window keeps the queue it has: a mod that hooks its present has taken that one, and goes on with it if the window gets another.
pub(super) fn keeps_queue() -> bool {
    detected() && queue_last()
}

/// The window lies on the engine's queue and stays there: pictures of ours need one of its own.
static STAYS_OUT: AtomicBool = AtomicBool::new(false);
/// Why there are none then.
pub(super) const WHY_OUT: &str = "a mod draws into the window and began before frame generation was on; it comes with the next start of the game";

pub(super) fn stay_out(is: bool) {
    if STAYS_OUT.swap(is, Relaxed) != is && is {
        tracing::info!("PC renderer: a mod hooks the present: the window stays on the engine's queue until the next start ({QUEUE_LAST}=0: it does not)");
    }
}

pub(super) fn stays_out() -> bool {
    STAYS_OUT.load(Relaxed)
}

fn speaks_last(mods_on: bool, asked: impl FnOnce() -> bool) -> bool {
    mods_on && asked()
}

/// Wakes the off-frame inspector (`strangers`' background thread) and optionally extends its short early-poll window.
fn wake(extend_early: bool) {
    let mut state = WAKE_STATE.lock().unwrap_or_else(PoisonError::into_inner);
    state.0 = state.0.wrapping_add(1);
    if extend_early {
        state.1 = Some(Instant::now() + EARLY_WINDOW);
    }
    WAKE_CV.notify_one();
}

/// Called from `F1 > Mods` when mods are switched on or a plain mod is loaded live; costs nothing on the UI or render thread.
pub(crate) fn on_mod_changed() {
    if crate::mods::any_active() {
        super::strangers::watch();
        crate::engine::threads_async::mod_came();
    }
    SNAPSHOT_ASKED.fetch_add(1, Release);
    wake(true);
}

/// Fast-path gate on the presenting thread: one relaxed atomic load when mods are off (~0.5 ns).
#[inline]
pub(super) fn should_snapshot(frame: u64) -> bool {
    if !watches() {
        return false;
    }
    let asked = SNAPSHOT_ASKED.load(Acquire);
    if asked != SNAPSHOT_DONE.load(Relaxed) {
        SNAPSHOT_DONE.store(asked, Relaxed);
        return true;
    }
    frame.is_multiple_of(SNAPSHOT_EVERY)
}

/// Copies the raw `IDXGIFactory2` vtable pointers into lock-free atomics (zero syscalls, zero locks on the frame path).
pub(super) fn note_factory(factory: &IDXGIFactory2) {
    let raw = factory.as_raw();
    if raw.is_null() {
        return;
    }
    // SAFETY: `factory` is a live COM `IDXGIFactory2` held by the caller (vtable slots 0..=24).
    let entries = unsafe {
        let vtable = *(raw as *const *const usize);
        if vtable.is_null() {
            return;
        }
        [
            *vtable.add(SLOT_CREATE_SWAP_CHAIN),
            *vtable.add(SLOT_CREATE_SWAP_CHAIN_FOR_HWND),
            *vtable.add(SLOT_CREATE_SWAP_CHAIN_FOR_COMPOSITION),
        ]
    };
    let mut changed = false;
    for (i, addr) in entries.into_iter().enumerate() {
        if ENTRIES[i].swap(addr, Release) != addr {
            changed = true;
        }
    }
    if changed {
        wake(false);
    }
}

/// Copies the raw `IDXGISwapChain3` vtable pointers into lock-free atomics (3 L1 loads, zero syscalls/locks/crypto).
pub(super) fn note_swapchain(swap: &IDXGISwapChain3) {
    let raw = swap.as_raw();
    if raw.is_null() {
        return;
    }
    // SAFETY: `swap` is a live COM `IDXGISwapChain3` held by the caller (vtable slots 0..=28).
    let entries = unsafe {
        let vtable = *(raw as *const *const usize);
        if vtable.is_null() {
            return;
        }
        [*vtable.add(SLOT_PRESENT), *vtable.add(SLOT_PRESENT1), *vtable.add(SLOT_RESIZE_BUFFERS)]
    };
    let mut changed = false;
    for (i, addr) in entries.into_iter().enumerate() {
        if ENTRIES[3 + i].swap(addr, Release) != addr {
            changed = true;
        }
    }
    if changed {
        wake(false);
    }
}

/// Runs on the presenting thread: one relaxed load when nothing is pending; retires proxy FG only if a mod hook was detected off-frame.
#[inline]
pub(super) fn apply_pending_care(through: bool, intel: bool) {
    if !PENDING_RETIRE.load(Relaxed) {
        return;
    }
    if !PENDING_RETIRE.swap(false, AcqRel) || !avoid_proxy_fg() {
        return;
    }
    let Some((file, site)) = FOUND_MOD.lock().unwrap_or_else(PoisonError::into_inner).clone() else {
        return;
    };
    if through || streamline::has_reflex() {
        streamline::retire(format!("{file} hooks {site} ({SWITCH})"));
    }
    if intel {
        generate::give_up(Generator::Xess, format!("{file} hooks {site}; frame generation uses Xiaohu Native's own path ({SWITCH})"));
    }
}

/// Startup check right after `mods::start()` (before frame 1): does nothing at all when mods are off and `dxgi.dll` is Windows' own.
pub(crate) fn look_after_mods() {
    if !watches() {
        return;
    }
    // Reuse `strangers`' existing background thread so delayed hooks are caught off-frame.
    super::strangers::watch();
    wake(true);
    // SAFETY: plain temporary factory before frame 1; dropped immediately after reading its vtable pointers.
    if let Ok(factory) = unsafe { CreateDXGIFactory2::<IDXGIFactory2>(DXGI_CREATE_FACTORY_FLAGS(0)) } {
        note_factory(&factory);
    }
    poll_off_frame();
    // Before frame 1 Streamline is at most in READY (no swap chain yet), so retiring here avoids building its swap chain.
    if PENDING_RETIRE.load(Relaxed) && avoid_proxy_fg() && streamline::has_reflex() {
        apply_pending_care(false, false);
    }
}

/// Off-frame inspection called on `strangers`' background thread (never on a render/present frame).
pub(super) fn poll_off_frame() {
    let mods_on = watches();
    // (Without mods and with Windows' own `dxgi.dll` nobody goes by it: then neither the libraries of others nor their code are looked at.)
    if !mods_on {
        return;
    }
    let places = Places::current();
    let mut found_mod: Option<(String, &'static str)> = None;
    let mut found_other: Option<(String, &'static str)> = None;

    let mut consider = |origin: Origin, raw_file: String, site: &'static str| match origin {
        Origin::Expected => {}
        Origin::Mod => {
            if found_mod.is_none() {
                found_mod = Some((raw_file, site));
            }
        }
        Origin::Other => {
            if found_other.is_none() {
                found_other = Some((raw_file, site));
            }
        }
    };

    if let Some((origin, file, site)) = check_dxgi_exports(&places) {
        consider(origin, file, site);
    }
    for (i, site) in ENTRY_SITES.into_iter().enumerate() {
        let addr = ENTRIES[i].load(Acquire);
        if addr != 0
            && let Some((origin, file)) = inspect_entry(addr, &places)
        {
            consider(origin, file, site);
        }
    }

    if let Some((raw_file, site)) = found_mod {
        handle_finding(Origin::Mod, raw_file, site, mods_on);
    } else if let Some((raw_file, site)) = found_other {
        handle_finding(Origin::Other, raw_file, site, mods_on);
    }
}

/// Sleeps `strangers`' background thread until the next check (`EARLY_POLL` during the first 30s with mods on, else `normal`), waking early on [`wake`].
pub(super) fn wait_next(normal: Duration) {
    let state = WAKE_STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let ticket = state.0;
    let wait = if watches() && !detected() && state.1.is_some_and(|until| Instant::now() < until) {
        EARLY_POLL.min(normal)
    } else {
        normal
    };
    let (guard, _) = WAKE_CV.wait_timeout_while(state, wait, |s| s.0 == ticket).unwrap_or_else(PoisonError::into_inner);
    drop(guard);
}

fn handle_finding(origin: Origin, raw_file: String, site: &'static str, mods_on: bool) {
    let mode = care();
    let outcome = decide(origin, mods_on, mode);
    if !outcome.log {
        return;
    }
    let file = crate::mods::shown(&raw_file);
    let first_log = {
        let mut logged = LOGGED.lock().unwrap_or_else(PoisonError::into_inner);
        let low = file.to_ascii_lowercase();
        if logged.contains(&low) {
            false
        } else {
            logged.push(low);
            true
        }
    };
    if outcome.f1_notice {
        let mut guard = FOUND_MOD.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.is_none() {
            *guard = Some((file.clone(), site));
        }
        drop(guard);
        MOD_DETECTED.store(true, Release);
        if outcome.avoid_proxy_fg {
            PENDING_RETIRE.store(true, Release);
        }
    }
    if first_log {
        if !outcome.f1_notice {
            tracing::info!("PC renderer: {file} hooks {site} (outside mods: leaving frame generation and settings as is)");
        } else {
            match mode {
                Care::Off => tracing::info!("PC renderer: {file} hooks {site} ({SWITCH}=0: leaving all as is)"),
                Care::Safe => tracing::info!(
                    "PC renderer: {file} hooks {site}; keeping frame generation on Xiaohu Native's own path ({SWITCH}; set =all to also pause sharpening and frame generation, or =0 to leave all as is)"
                ),
                Care::All => tracing::info!("PC renderer: {file} hooks {site}; pausing sharpening and frame generation ({SWITCH}=all)"),
            }
        }
    }
}

// ---- Folder + signature classification ----------------------------------------------------------------------------------------------------

/// Known folders and loaded-mod paths used to classify a hooking module by place and signature (never by name alone).
struct Places {
    windows: PathBuf,
    program: PathBuf,
    own_exe: PathBuf,
    mods_dir: Option<PathBuf>,
    vise_dir: Option<PathBuf>,
    loaded_mods: Vec<PathBuf>,
    sdk_dirs: Vec<PathBuf>,
}

impl Places {
    fn current() -> Places {
        let windows = std::env::var_os("SystemRoot").filter(|v| !v.is_empty()).map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        let own_exe = std::env::current_exe().unwrap_or_default();
        let program = own_exe.parent().map(Path::to_owned).unwrap_or_default();
        let mods_dir = crate::mods::folder();
        let vise_dir = crate::vise::folder().ok();
        let loaded_mods = crate::mods::loaded_paths();
        let sdk_dirs = streamline::folders().into_iter().chain(fsr_files::sdk_folders()).collect();
        Places { windows, program, own_exe, mods_dir, vise_dir, loaded_mods, sdk_dirs }
    }
}

fn norm_path(path: &Path) -> String {
    let raw = path.to_string_lossy().to_lowercase().replace('/', "\\");
    raw.strip_prefix(r"\\?\").unwrap_or(&raw).trim_end_matches('\\').to_owned()
}

fn under_dir(full: &str, dir: &Path) -> bool {
    let base = norm_path(dir);
    !base.is_empty() && full.strip_prefix(&base).is_some_and(|rest| rest.starts_with('\\'))
}

fn parent_is(full: &str, dir: &Path) -> bool {
    let base = norm_path(dir);
    if base.is_empty() {
        return false;
    }
    full.strip_prefix(&base).and_then(|rest| rest.strip_prefix('\\')).is_some_and(|tail| !tail.contains('\\'))
}

fn is_expected_sdk_file(file_low: &str) -> bool {
    file_low.starts_with("sl.")
        || file_low.starts_with("nvngx")
        || [super::xess::PART, super::xess::LATENCY].contains(&file_low)
        || file_low.starts_with("amd_fidelityfx_")
}

/// Classifies `path` by folder and signature of place, never by file name alone.
fn classify_origin(path: &Path, places: &Places, is_signed: impl Fn(&Path) -> bool) -> Origin {
    let full = norm_path(path);
    if full.is_empty() {
        return Origin::Expected;
    }
    // 1. Windows OS & driver store (by system folders, not arbitrary folders under Windows).
    for sub in ["system32", "syswow64", "winsxs"] {
        if under_dir(&full, &places.windows.join(sub)) {
            return Origin::Expected;
        }
    }
    let file_low = full.rsplit('\\').next().unwrap_or(&full);
    // 2. Our own executable and binaries in our program folder (and signed D3D12 redist in `D3D12\`).
    if !places.own_exe.as_os_str().is_empty() && full == norm_path(&places.own_exe) {
        return Origin::Expected;
    }
    if parent_is(&full, &places.program) {
        if ["xiaohu-native.exe", "nxiaohu.exe", "xiaohu_native.dll"].contains(&file_low) {
            return Origin::Expected;
        }
        if ["sdl3.dll", "dxcompiler.dll", "dxil.dll"].contains(&file_low) && is_signed(path) {
            return Origin::Expected;
        }
    }
    if parent_is(&full, &places.program.join("D3D12"))
        && ["d3d12core.dll", "d3d12sdklayers.dll"].contains(&file_low)
        && is_signed(path)
    {
        return Origin::Expected;
    }
    // 3. Our own FG & upscaler SDK libraries: must live in a configured SDK folder AND carry a valid signature.
    if is_expected_sdk_file(file_low)
        && places.sdk_dirs.iter().any(|dir| under_dir(&full, dir))
        && is_signed(path)
    {
        return Origin::Expected;
    }
    // 4. Mod-origin: explicitly loaded by `mods.rs`, inside `mods\` or `VISE\`, or directly beside our program.
    if places.loaded_mods.iter().any(|loaded| norm_path(loaded) == full)
        || places.mods_dir.as_ref().is_some_and(|dir| under_dir(&full, dir))
        || places.vise_dir.as_ref().is_some_and(|dir| under_dir(&full, dir))
        || parent_is(&full, &places.program)
    {
        return Origin::Mod;
    }
    // 5. Any other external module (overlays, capture tools, hardware monitors installed elsewhere).
    Origin::Other
}

fn display_file_name(path: &Path) -> Option<String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned())?;
    (!name.is_empty()).then_some(name)
}

// ---- DXGI export & entry probing (off-frame only) -----------------------------------------------------------------------------------------

fn check_dxgi_exports(places: &Places) -> Option<(Origin, String, &'static str)> {
    // SAFETY: plain query for an already-loaded module.
    let dxgi = unsafe { GetModuleHandleW(w!("dxgi.dll")) };
    if dxgi.is_null() {
        return None;
    }
    if let Some(path) = module_path(dxgi) {
        let origin = classify_origin(&path, places, signed);
        if origin != Origin::Expected
            && let Some(file) = display_file_name(&path)
        {
            return Some((origin, file, "dxgi.dll"));
        }
    }
    for (export, site) in [(c"CreateDXGIFactory2", "CreateDXGIFactory2"), (c"CreateDXGIFactory1", "CreateDXGIFactory1")] {
        if let Some(addr) = proc_addr(dxgi, export)
            && let Some((origin, file)) = inspect_entry(addr, places)
        {
            return Some((origin, file, site));
        }
    }
    None
}

fn inspect_entry(entry: usize, places: &Places) -> Option<(Origin, String)> {
    if let Some(found) = classify_address(entry, places) {
        return Some(found);
    }
    let landed = follow_jump(entry);
    if landed != entry {
        return classify_address(landed, places);
    }
    None
}

fn classify_address(addr: usize, places: &Places) -> Option<(Origin, String)> {
    let module = module_from_address(addr)?;
    if module == our_module() {
        return None;
    }
    let path = module_path(module)?;
    let origin = classify_origin(&path, places, signed);
    if origin == Origin::Expected {
        return None;
    }
    display_file_name(&path).map(|file| (origin, file))
}

fn proc_addr(module: HMODULE, name: &CStr) -> Option<usize> {
    // SAFETY: `module` is a live handle and `name` is NUL-terminated.
    unsafe { GetProcAddress(module, name.as_ptr().cast()) }.map(|f| f as usize).filter(|&a| a != 0)
}

fn our_module() -> HMODULE {
    let mut module = std::ptr::null_mut();
    // SAFETY: queries the module containing this function without altering refcount.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            our_module as *const () as *const u16,
            &mut module,
        );
    }
    module
}

fn module_from_address(addr: usize) -> Option<HMODULE> {
    if addr == 0 {
        return None;
    }
    let mut module = std::ptr::null_mut();
    // SAFETY: plain read-only query; refcount unchanged.
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            addr as *const u16,
            &mut module,
        )
    };
    (ok != 0 && !module.is_null()).then_some(module)
}

fn module_path(module: HMODULE) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    // SAFETY: `buf` has room for `buf.len()` UTF-16 code units.
    let len = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    (len > 0 && len < buf.len()).then(|| PathBuf::from(OsString::from_wide(&buf[..len])))
}

// ---- Safe memory reads & x86-64 jump following --------------------------------------------------------------------------------------------

fn is_readable_protect(protect: u32) -> bool {
    if protect & (PAGE_GUARD | PAGE_NOACCESS) != 0 {
        return false;
    }
    matches!(
        protect & 0xff,
        PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY
    )
}

/// Reads up to `out.len()` committed, readable bytes starting at `at` without crossing region bounds.
fn read_prefix(at: usize, out: &mut [u8]) -> usize {
    if at == 0 || out.is_empty() {
        return 0;
    }
    // SAFETY: plain zeroed struct filled by VirtualQuery.
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: read-only address space query.
    if unsafe { VirtualQuery(at as *const c_void, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
        return 0;
    }
    if mbi.State != MEM_COMMIT || !is_readable_protect(mbi.Protect) {
        return 0;
    }
    let base = mbi.BaseAddress as usize;
    let end = base.saturating_add(mbi.RegionSize);
    if at < base || at >= end {
        return 0;
    }
    let n = out.len().min(end - at);
    let mut got = 0usize;
    // SAFETY: a read of our own process, into `n` bytes of ours: what another library gives back just now only makes it fail.
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const c_void, out.as_mut_ptr().cast(), n, &mut got) };
    if ok != 0 { got.min(n) } else { 0 }
}

fn read_u64(at: usize) -> Option<u64> {
    let mut buf = [0u8; 8];
    (read_prefix(at, &mut buf) == 8).then(|| u64::from_le_bytes(buf))
}

fn follow_jump(start: usize) -> usize {
    follow_jump_with(start, read_prefix, read_u64)
}

fn follow_jump_with(
    start: usize,
    mut read_code: impl FnMut(usize, &mut [u8]) -> usize,
    mut read_ptr: impl FnMut(usize) -> Option<u64>,
) -> usize {
    let mut cur = start;
    let mut seen = [0usize; MAX_HOPS];
    for hop in 0..MAX_HOPS {
        seen[hop] = cur;
        let mut buf = [0u8; 16];
        let n = read_code(cur, &mut buf);
        let Some(next) = decode_jump(cur, &buf[..n], &mut read_ptr) else {
            break;
        };
        if next == 0 || seen[..=hop].contains(&next) {
            break;
        }
        cur = next;
    }
    cur
}

/// Decodes common x86-64 unconditional jump / trampoline stubs at `at`.
fn decode_jump(at: usize, b: &[u8], mut read_ptr: impl FnMut(usize) -> Option<u64>) -> Option<usize> {
    // E9 rel32: jmp rel32
    if b.len() >= 5 && b[0] == 0xE9 {
        let rel = i32::from_le_bytes([b[1], b[2], b[3], b[4]]) as isize;
        return Some(at.wrapping_add(5).wrapping_add(rel as usize));
    }
    // EB rel8: short jmp (e.g. hotpatch EB F9 to E9 rel32)
    if b.len() >= 2 && b[0] == 0xEB {
        let rel = (b[1] as i8) as isize;
        return Some(at.wrapping_add(2).wrapping_add(rel as usize));
    }
    // FF 25 disp32: jmp qword ptr [rip + disp32]
    if b.len() >= 6 && b[0] == 0xFF && b[1] == 0x25 {
        let disp = i32::from_le_bytes([b[2], b[3], b[4], b[5]]) as isize;
        let slot = at.wrapping_add(6).wrapping_add(disp as usize);
        return read_ptr(slot).map(|v| v as usize);
    }
    // 48 FF 25 disp32: REX.W jmp qword ptr [rip + disp32]
    if b.len() >= 7 && b[0] == 0x48 && b[1] == 0xFF && b[2] == 0x25 {
        let disp = i32::from_le_bytes([b[3], b[4], b[5], b[6]]) as isize;
        let slot = at.wrapping_add(7).wrapping_add(disp as usize);
        return read_ptr(slot).map(|v| v as usize);
    }
    // 48 B8..BF imm64; (FF E0..E7 | 50 C3): mov reg, imm64; jmp reg / push rax; ret
    if b.len() >= 12 && b[0] == 0x48 && (0xB8..=0xBF).contains(&b[1]) {
        let reg = b[1] - 0xB8;
        let jmp_reg = b[10] == 0xFF && b[11] == 0xE0 + reg;
        let push_ret = reg == 0 && b[10] == 0x50 && b[11] == 0xC3;
        if jmp_reg || push_ret {
            let target = u64::from_le_bytes([b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9]]);
            return Some(target as usize);
        }
    }
    // 49 B8..BF imm64; 41 FF E0..E7: mov r8..r15, imm64; jmp r8..r15
    if b.len() >= 13 && b[0] == 0x49 && (0xB8..=0xBF).contains(&b[1]) {
        let reg = b[1] - 0xB8;
        if b[10] == 0x41 && b[11] == 0xFF && b[12] == 0xE0 + reg {
            let target = u64::from_le_bytes([b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9]]);
            return Some(target as usize);
        }
    }
    // 68 lo32; C7 44 24 04 hi32; C3: push lo32; mov [rsp+4], hi32; ret
    if b.len() >= 14 && b[0] == 0x68 && b[5] == 0xC7 && b[6] == 0x44 && b[7] == 0x24 && b[8] == 0x04 && b[13] == 0xC3 {
        let lo = u64::from(u32::from_le_bytes([b[1], b[2], b[3], b[4]]));
        let hi = u64::from(u32::from_le_bytes([b[9], b[10], b[11], b[12]]));
        return Some(((hi << 32) | lo) as usize);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_places() -> Places {
        Places {
            windows: PathBuf::from(r"C:\Windows"),
            program: PathBuf::from(r"D:\Game\native"),
            own_exe: PathBuf::from(r"D:\Game\native\nxiaohu.exe"),
            mods_dir: Some(PathBuf::from(r"D:\Game\native\mods")),
            vise_dir: Some(PathBuf::from(r"D:\Game\native\VISE")),
            loaded_mods: vec![PathBuf::from(r"D:\Custom\loaded_mod.dll")],
            sdk_dirs: vec![
                PathBuf::from(r"D:\Game\native\streamline"),
                PathBuf::from(r"D:\Game\native\xess"),
                PathBuf::from(r"D:\Game\native\fsr"),
            ],
        }
    }

    #[test]
    fn care_switch_defaults_to_safe_and_parses_all_and_off() {
        assert_eq!(parse_care(None), Care::Safe);
        for word in ["", "1", "on", "ON", "auto", "true", "own", "unknown"] {
            assert_eq!(parse_care(Some(word)), Care::Safe, "{word}");
        }
        for word in ["0", "off", "OFF", "no", "false", "none"] {
            assert_eq!(parse_care(Some(word)), Care::Off, "{word}");
        }
        assert_eq!(parse_care(Some("all")), Care::All);
        assert_eq!(parse_care(Some(" ALL ")), Care::All);
    }

    #[test]
    fn the_windows_queue_speaks_last_with_mods_alone_and_unless_refused() {
        assert!(speaks_last(true, || true));
        assert!(!speaks_last(true, || false));
        assert!(!speaks_last(false, || panic!("without mods nobody asks")));
        // By itself, and off for each word that is a no.
        assert!(parse_care(None) != Care::Off && parse_care(Some("1")) != Care::Off);
        assert!(["0", "off", "no", "false"].iter().all(|no| parse_care(Some(no)) == Care::Off));
    }

    #[test]
    fn a_dxgi_beside_the_program_is_anothers() {
        let program = Path::new(r"D:\Game\native");
        assert!(lies_in(Path::new(r"D:\Game\native\dxgi.dll"), program) && lies_in(Path::new(r"d:\game\NATIVE\DXGI.dll"), program));
        for elsewhere in [r"C:\Windows\System32\dxgi.dll", r"D:\Game\dxgi.dll", r"D:\Game\native\mods\dxgi.dll"] {
            assert!(!lies_in(Path::new(elsewhere), program), "{elsewhere}");
        }
        assert!(!lies_in(Path::new(r"D:\Game\native\dxgi.dll"), Path::new("")));
        // It is a mod's by its place, and then the generators that wrap the window's buffers keep away.
        let origin = classify_origin(Path::new(r"D:\Game\native\dxgi.dll"), &sample_places(), |_| false);
        assert!(origin == Origin::Mod && decide(origin, true, Care::Safe).avoid_proxy_fg);
        // (Tests run with Windows' own.)
        assert!(!has_anothers_dxgi());
    }

    /// Scenario 1: Game-client overlay loaded while mods are off -> at most one log line; no care, no F1 > Mods sentence.
    #[test]
    fn external_client_overlay_with_mods_off_triggers_no_care_or_f1_notice() {
        let places = sample_places();
        let overlay = Path::new(r"C:\Program Files (x86)\GameClient\client_overlay64.dll");
        let origin = classify_origin(overlay, &places, |_| true);
        assert_eq!(origin, Origin::Other);
        for mode in [Care::Off, Care::Safe, Care::All] {
            assert_eq!(
                decide(origin, false, mode),
                Outcome { log: true, f1_notice: false, avoid_proxy_fg: false, hold_back_fg: false, hold_back_sharpen: false }
            );
        }
    }

    /// Scenario 2: Frame-limiter / hardware-monitor overlay loaded while mods are ON -> still no care and no F1 > Mods sentence.
    #[test]
    fn external_monitor_overlay_with_mods_on_triggers_no_care_or_f1_notice() {
        let places = sample_places();
        let overlay = Path::new(r"C:\Program Files (x86)\MonitorTool\Hooks64.dll");
        let origin = classify_origin(overlay, &places, |_| true);
        assert_eq!(origin, Origin::Other);
        for mode in [Care::Off, Care::Safe, Care::All] {
            assert_eq!(
                decide(origin, true, mode),
                Outcome { log: true, f1_notice: false, avoid_proxy_fg: false, hold_back_fg: false, hold_back_sharpen: false }
            );
        }
    }

    /// Scenario 3: A mod's library (in `mods\`, `VISE\`, loaded by `mods.rs`, or beside our program) triggers care & F1 notice ONLY when mods are on.
    #[test]
    fn mod_library_triggers_care_and_f1_notice_only_with_mods_on() {
        let places = sample_places();
        let mod_paths = [
            r"D:\Game\native\mods\filter.asi",
            r"D:\Game\native\VISE\plugins\filter.asi",
            r"D:\Custom\loaded_mod.dll",
            r"D:\Game\native\dxgi.dll",
        ];
        for raw in mod_paths {
            let origin = classify_origin(Path::new(raw), &places, |_| false);
            assert_eq!(origin, Origin::Mod, "{raw}");
            // With mods off: no care, no F1 notice.
            assert_eq!(
                decide(origin, false, Care::Safe),
                Outcome { log: true, f1_notice: false, avoid_proxy_fg: false, hold_back_fg: false, hold_back_sharpen: false },
                "{raw}"
            );
            // With mods on + default Safe: F1 notice + proxy-FG handoff only (sharpening & Native FG stay on).
            assert_eq!(
                decide(origin, true, Care::Safe),
                Outcome { log: true, f1_notice: true, avoid_proxy_fg: true, hold_back_fg: false, hold_back_sharpen: false },
                "{raw}"
            );
            // With mods on + opt-in All: also pauses sharpening & Native FG.
            assert_eq!(
                decide(origin, true, Care::All),
                Outcome { log: true, f1_notice: true, avoid_proxy_fg: true, hold_back_fg: true, hold_back_sharpen: true },
                "{raw}"
            );
            // With mods on + Off: F1 notice & log only, zero hold-backs.
            assert_eq!(
                decide(origin, true, Care::Off),
                Outcome { log: true, f1_notice: true, avoid_proxy_fg: false, hold_back_fg: false, hold_back_sharpen: false },
                "{raw}"
            );
        }
    }

    /// Scenario 4: Streamline, XeSS, Windows, and our own files are trusted by BOTH folder AND signature, never by name alone.
    #[test]
    fn streamline_xess_windows_and_ours_are_trusted_by_folder_and_signature_not_name_alone() {
        let places = sample_places();
        let signed_in_expected = |p: &Path| {
            let low = norm_path(p);
            low.starts_with(r"d:\game\native\streamline\")
                || low.starts_with(r"d:\game\native\xess\")
                || low.starts_with(r"d:\game\native\d3d12\")
        };
        // Genuine Streamline, XeSS, Windows, D3D12 redist, and our own binaries -> Expected (silent, no care, no notice).
        for ok in [
            r"D:\Game\native\streamline\sl.interposer.dll",
            r"D:\Game\native\xess\libxess_fg.dll",
            r"D:\Game\native\D3D12\D3D12Core.dll",
            r"D:\Game\native\xiaohu_native.dll",
            r"D:\Game\native\nxiaohu.exe",
            r"C:\WINDOWS\System32\dxgi.dll",
            r"\\?\C:\Windows\System32\DriverStore\FileRepository\nv\nvwgf2umx.dll",
        ] {
            let origin = classify_origin(Path::new(ok), &places, signed_in_expected);
            assert_eq!(origin, Origin::Expected, "{ok}");
            assert_eq!(
                decide(origin, true, Care::All),
                Outcome { log: false, f1_notice: false, avoid_proxy_fg: false, hold_back_fg: false, hold_back_sharpen: false },
                "{ok}"
            );
        }
        // Spoofing by name alone is rejected: unsigned SDK, SDK dropped into `mods\`, unsigned D3D12Core, `xiaohu_native.dll` inside `mods\`.
        assert_eq!(classify_origin(Path::new(r"D:\Game\native\streamline\sl.interposer.dll"), &places, |_| false), Origin::Other);
        assert_eq!(classify_origin(Path::new(r"D:\Game\native\mods\sl.interposer.dll"), &places, |_| true), Origin::Mod);
        assert_eq!(classify_origin(Path::new(r"D:\Game\native\sl.interposer.dll"), &places, |_| false), Origin::Mod);
        assert_eq!(classify_origin(Path::new(r"D:\Game\native\mods\xiaohu_native.dll"), &places, |_| true), Origin::Mod);
        assert_eq!(classify_origin(Path::new(r"D:\Game\native\D3D12\D3D12Core.dll"), &places, |_| false), Origin::Other);
        // Arbitrary folder under C:\Windows (outside System32/SysWOW64/WinSxS) is not trusted as Windows.
        assert_eq!(classify_origin(Path::new(r"C:\Windows\Temp\dxgi.dll"), &places, |_| false), Origin::Other);
    }

    #[test]
    fn decode_jump_handles_common_x64_jumps_and_bounds() {
        let no_mem = |_| None;
        assert_eq!(decode_jump(0x1000, &[0x48, 0x89, 0x5C, 0x24, 0x08], no_mem), None);
        assert_eq!(decode_jump(0x1000, &[], no_mem), None);
        assert_eq!(decode_jump(0x1000, &[0xE9, 0x01, 0x02], no_mem), None);
        assert_eq!(decode_jump(0x1000, &[0xE9, 0x10, 0x00, 0x00, 0x00], no_mem), Some(0x1015));
        assert_eq!(decode_jump(0x1000, &[0xE9, 0xF0, 0xFF, 0xFF, 0xFF], no_mem), Some(0x0FF5));
        assert_eq!(decode_jump(0x1005, &[0xEB, 0xF9], no_mem), Some(0x1000));
        let mut target_slot = 0usize;
        let got = decode_jump(0x2000, &[0xFF, 0x25, 0x00, 0x00, 0x00, 0x00], |slot| {
            target_slot = slot;
            Some(0x7FF8_1234_5678)
        });
        assert_eq!((target_slot, got), (0x2006, Some(0x7FF8_1234_5678)));
        let got = decode_jump(0x2000, &[0x48, 0xFF, 0x25, 0x01, 0x00, 0x00, 0x00], |slot| (slot == 0x2008).then_some(0x7FF8_ABCD_0000));
        assert_eq!(got, Some(0x7FF8_ABCD_0000));
        let mut mov_jmp = [0u8; 12];
        mov_jmp[0] = 0x48;
        mov_jmp[1] = 0xB8;
        mov_jmp[2..10].copy_from_slice(&0x0000_7FF9_1122_3344u64.to_le_bytes());
        mov_jmp[10] = 0xFF;
        mov_jmp[11] = 0xE0;
        assert_eq!(decode_jump(0x3000, &mov_jmp, no_mem), Some(0x0000_7FF9_1122_3344));
        mov_jmp[10] = 0x50;
        mov_jmp[11] = 0xC3;
        assert_eq!(decode_jump(0x3000, &mov_jmp, no_mem), Some(0x0000_7FF9_1122_3344));
        let mut r11_jmp = [0u8; 13];
        r11_jmp[0] = 0x49;
        r11_jmp[1] = 0xBB;
        r11_jmp[2..10].copy_from_slice(&0x0000_7FFA_CAFE_BABEu64.to_le_bytes());
        r11_jmp[10..13].copy_from_slice(&[0x41, 0xFF, 0xE3]);
        assert_eq!(decode_jump(0x3000, &r11_jmp, no_mem), Some(0x0000_7FFA_CAFE_BABE));
        let mut push_ret = [0u8; 14];
        push_ret[0] = 0x68;
        push_ret[1..5].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        push_ret[5..9].copy_from_slice(&[0xC7, 0x44, 0x24, 0x04]);
        push_ret[9..13].copy_from_slice(&0x0000_7FFBu32.to_le_bytes());
        push_ret[13] = 0xC3;
        assert_eq!(decode_jump(0x3000, &push_ret, no_mem), Some(0x0000_7FFB_1234_5678));
    }

    #[test]
    fn follow_jump_chains_hotpatch_and_stops_on_cycles() {
        let landed = follow_jump_with(
            0x1005,
            |at, out| match at {
                0x1005 => {
                    out[..2].copy_from_slice(&[0xEB, 0xF9]);
                    2
                }
                0x1000 => {
                    out[..5].copy_from_slice(&[0xE9, 0xFB, 0x00, 0x00, 0x00]);
                    5
                }
                _ => 0,
            },
            |_| None,
        );
        assert_eq!(landed, 0x1100);
        let cycled = follow_jump_with(
            0x2000,
            |_, out| {
                out[..2].copy_from_slice(&[0xEB, 0xFE]);
                2
            },
            |_| None,
        );
        assert_eq!(cycled, 0x2000);
    }
}
