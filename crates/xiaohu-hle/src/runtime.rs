//! Process-wide state the implementations need.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

static MAIN_IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);

/// Records where the title's main image is mapped. The title expects
/// `GetModuleHandle(NULL)` and friends to return this, not our own exe.
pub fn set_main_image(base: usize) {
    MAIN_IMAGE_BASE.store(base, Ordering::Release);
}

pub fn main_image() -> Option<usize> {
    match MAIN_IMAGE_BASE.load(Ordering::Acquire) {
        0 => None,
        base => Some(base),
    }
}

/// Original file of each title image we mapped, by base address.
static IMAGE_PATHS: Mutex<Vec<(usize, PathBuf)>> = Mutex::new(Vec::new());

/// Records the file a title image was mapped from: the title asks for its
/// own path (`GetModuleFileName`) to find its data, and must not get our
/// cache copy.
pub fn set_image_path(base: usize, path: &Path) {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let mut paths = IMAGE_PATHS.lock().unwrap_or_else(|e| e.into_inner());
    paths.retain(|(b, _)| *b != base);
    paths.push((base, path));
}

/// Forgets a title image that was unmapped again.
pub fn forget_image(base: usize) {
    let mut paths = IMAGE_PATHS.lock().unwrap_or_else(|e| e.into_inner());
    paths.retain(|(b, _)| *b != base);
}

pub fn image_path(base: usize) -> Option<PathBuf> {
    let paths = IMAGE_PATHS.lock().unwrap_or_else(|e| e.into_inner());
    paths
        .iter()
        .find(|(b, _)| *b == base)
        .map(|(_, p)| p.clone())
}

/// The title image whose original file is called `file` (any case).
pub fn image_named(file: &str) -> Option<usize> {
    let paths = IMAGE_PATHS.lock().unwrap_or_else(|e| e.into_inner());
    paths
        .iter()
        .find(|(_, p)| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(file)))
        .map(|(b, _)| *b)
}

/// Maps a title DLL the title loads itself (`LoadLibrary`) and returns its
/// base; `Ok(None)` if `file` is not one of the title's DLLs.
pub type TitleDllLoader = Box<dyn Fn(&str) -> Result<Option<usize>, String> + Send + Sync>;

static TITLE_DLL_LOADER: std::sync::OnceLock<TitleDllLoader> = std::sync::OnceLock::new();

/// Set once, by whoever mapped the title (it knows the folders and the
/// resolver); later calls are ignored.
pub fn set_title_dll_loader(loader: TitleDllLoader) {
    let _ = TITLE_DLL_LOADER.set(loader);
}

pub fn load_title_dll(file: &str) -> Result<Option<usize>, String> {
    TITLE_DLL_LOADER.get().map_or(Ok(None), |load| load(file))
}

/// What the title's manifest (`MicrosoftGame.config` beside its executable)
/// says about it, and where its persistent local storage lives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Title {
    pub id: u32,
    /// The store's product id (empty if the manifest has none).
    pub store_id: String,
    /// Persistent local storage: our folder for it and the title's quota.
    /// Game saves live beside it ([`Title::saves`]).
    pub storage: PathBuf,
    pub storage_bytes: u64,
    /// The title folder of the playthrough being played, when it is not the first
    /// (`crate::playthroughs`): its saves are there.
    pub playthrough: Option<PathBuf>,
}

impl Title {
    /// Id, store id and storage quota from the manifest (zero or empty
    /// where it has none); the storage folder is left for the caller.
    pub fn from_manifest(text: &str) -> Title {
        let elements = elements(text);
        let get = |path: &str| {
            elements
                .iter()
                .find(|(p, _)| p == path)
                .map(|(_, text)| text.as_str())
        };
        // The manifest may spell the id with a `0x` prefix or with spaces
        // inside it (`0x0000 1234`); both used to fail the parse and the
        // title silently became id 0.
        let id = get("Game/TitleId").and_then(|v| {
            let digits: String = v.chars().filter(|c| !c.is_whitespace()).collect();
            let digits = digits
                .strip_prefix("0x")
                .or_else(|| digits.strip_prefix("0X"))
                .unwrap_or(&digits);
            (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| u32::from_str_radix(digits, 16).ok())
                .flatten()
        });
        let storage_mb = get("Game/PersistentLocalStorage/SizeMB").and_then(|v| v.parse().ok());
        Title {
            id: id.unwrap_or(0),
            store_id: get("Game/StoreId").unwrap_or_default().to_owned(),
            storage: PathBuf::new(),
            // Saturating: `SizeMB * 1 MiB` wraps in u64 once SizeMB >= 2^44
            // (for example 2^44 wraps to 0). Clamp overflowing manifests to
            // the largest MiB-aligned value below u64::MAX.
            storage_bytes: storage_mb
                .unwrap_or(0_u64)
                .checked_mul(1_u64 << 20)
                .unwrap_or(u64::MAX & !((1_u64 << 20) - 1)),
            playthrough: None,
        }
    }

    /// Where game saves live: next to persistent local storage, under the
    /// data directory, never the cache.
    pub fn saves(&self) -> PathBuf {
        match &self.playthrough {
            Some(folder) => folder.join("saves"),
            None => self.storage.with_file_name("saves"),
        }
    }

    /// Where the containers are that all playthroughs share, when that is not in
    /// [`Title::saves`].
    pub fn common_saves(&self) -> Option<PathBuf> {
        self.playthrough.is_some().then(|| self.storage.with_file_name("saves"))
    }

    /// The layer's settings file for the title (`crate::settings`): beside
    /// the saves, unless `XIAOHU_SETTINGS_INI` overrides its path.
    pub fn settings_file(&self) -> PathBuf {
        if let Some(p) = std::env::var_os("XIAOHU_SETTINGS_INI").filter(|v| !v.is_empty()) {
            return PathBuf::from(p);
        }
        self.storage.with_file_name("settings.ini")
    }

    /// The achievement progress the title reported (`crate::achievements`):
    /// beside the settings.
    pub fn achievements_file(&self) -> PathBuf {
        self.storage.with_file_name(crate::achievements::FILE)
    }
}

#[cfg(test)]
mod title_id_tests {
    use super::*;

    /// A `TitleId` spelled with a `0x` prefix (or with spaces inside it) is
    /// still the id it names, not 0.
    #[test]
    fn a_prefixed_or_spaced_title_id_is_the_id_it_names() {
        let prefixed = Title::from_manifest("<Game><TitleId>0x00001234</TitleId></Game>");
        assert_eq!(prefixed.id, 0x1234);
        assert_eq!(format!("{:08X}", prefixed.id), "00001234");

        let spaced = Title::from_manifest("<Game><TitleId>0x0000 1234</TitleId></Game>");
        assert_eq!(spaced.id, 0x1234);

        let upper = Title::from_manifest("<Game><TitleId>0X00001234</TitleId></Game>");
        assert_eq!(upper.id, 0x1234);

        // A well-formed manifest is unchanged.
        let plain = Title::from_manifest("<Game><TitleId>00001234</TitleId></Game>");
        assert_eq!(plain.id, 0x1234);

        // A body that is not hex at all still leaves the id 0.
        let junk = Title::from_manifest("<Game><TitleId>not hex</TitleId></Game>");
        assert_eq!(junk.id, 0);
    }
}

/// Each element of an XML text as its path from the root (`Game/TitleId`)
/// and its trimmed text up to the first child, the predefined entities
/// decoded; comments, CDATA sections, declarations and attributes are
/// skipped.
fn elements(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut path: Vec<&str> = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        rest = &rest[open..];
        let end = if rest.starts_with("<!--") {
            rest.find("-->").map(|e| e + 3)
        } else if rest.starts_with("<![CDATA[") {
            rest.find("]]>").map(|e| e + 3)
        } else {
            rest.find('>').map(|e| e + 1)
        };
        let Some(end) = end else { break };
        let tag = &rest[1..end - 1];
        rest = &rest[end..];
        if tag.starts_with(['!', '?']) {
            continue;
        }
        if let Some(name) = tag.strip_prefix('/') {
            if let Some(at) = path.iter().rposition(|n| *n == name.trim()) {
                path.truncate(at);
            }
            continue;
        }
        let closed = tag.ends_with('/');
        let name = tag
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");
        path.push(name);
        let body = rest[..rest.find('<').unwrap_or(rest.len())].trim();
        let body = [("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&apos;", "'"), ("&amp;", "&")]
            .iter()
            .fold(body.to_owned(), |b, (entity, c)| b.replace(entity, c));
        out.push((path.join("/"), body));
        if closed {
            path.pop();
        }
    }
    out
}

static TITLE: Mutex<Option<Title>> = Mutex::new(None);

pub fn set_title(title: Title) {
    *TITLE.lock().unwrap_or_else(|e| e.into_inner()) = Some(title);
}

/// The running title; the default (id 0, no storage) until set.
pub fn title() -> Title {
    TITLE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

/// Parses `XIAOHU_NO_ECOQOS`: ON by default (opt-out applied), OFF when
/// explicitly set to `0`, `off`, `false`, or `no`.
fn parse_no_ecoqos(raw: Option<&str>) -> bool {
    match raw.map(str::trim) {
        Some(v)
            if v == "0"
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("no") =>
        {
            false
        }
        _ => true,
    }
}

/// Whether Windows EcoQoS / execution-speed power-throttling opt-out is
/// enabled (`XIAOHU_NO_ECOQOS`, default ON; `0` disables).
pub fn no_ecoqos_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_NO_ECOQOS")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_NO_ECOQOS")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        parse_no_ecoqos(raw.as_deref())
    })
}

fn process_power_throttling_state(
    control_mask: u32,
) -> windows_sys::Win32::System::Threading::PROCESS_POWER_THROTTLING_STATE {
    windows_sys::Win32::System::Threading::PROCESS_POWER_THROTTLING_STATE {
        Version: windows_sys::Win32::System::Threading::PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: control_mask,
        StateMask: 0,
    }
}

fn thread_ecoqos_opt_out_state() -> windows_sys::Win32::System::Threading::THREAD_POWER_THROTTLING_STATE {
    windows_sys::Win32::System::Threading::THREAD_POWER_THROTTLING_STATE {
        Version: windows_sys::Win32::System::Threading::THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: windows_sys::Win32::System::Threading::THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    }
}

fn apply_process_power_throttling(control_mask: u32) -> bool {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation,
    };
    let state = process_power_throttling_state(control_mask);
    // SAFETY: plain process settings; `state` outlives the call.
    unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw const state).cast(),
            size_of_val(&state) as u32,
        ) != 0
    }
}

/// The bits Windows holds for this process now (`ControlMask`); `None` where
/// it does not tell.
fn process_power_control_mask() -> Option<u32> {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessInformation, ProcessPowerThrottling,
    };
    let mut state = process_power_throttling_state(0);
    // SAFETY: plain query of our own process; `state` outlives the call.
    let read = unsafe {
        GetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw mut state).cast(),
            size_of_val(&state) as u32,
        ) != 0
    };
    read.then_some(state.ControlMask)
}

/// Asks for exact timers and, with `speed`, full processor speed. Windows
/// takes each call as the whole state (a bit left out goes back to "the
/// system decides"), so both go in one call. Windows 10 does not know the
/// timer bit and refuses a call that carries it: then speed alone. Returns the
/// bits taken.
fn ask_process_power(speed: bool, mut apply: impl FnMut(u32) -> bool) -> u32 {
    use windows_sys::Win32::System::Threading::{
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED as SPEED,
        PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION as TIMER,
    };
    let asks: &[u32] = if speed { &[SPEED | TIMER, SPEED, TIMER] } else { &[TIMER] };
    asks.iter().copied().find(|&mask| apply(mask)).unwrap_or(0)
}

fn apply_current_thread_ecoqos_opt_out() -> bool {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadInformation, ThreadPowerThrottling,
    };
    let state = thread_ecoqos_opt_out_state();
    // SAFETY: plain thread settings on our own thread; `state` outlives the call.
    unsafe {
        SetThreadInformation(
            GetCurrentThread(),
            ThreadPowerThrottling,
            (&raw const state).cast(),
            size_of_val(&state) as u32,
        ) != 0
    }
}

/// Opts the calling thread out of Windows 11 EcoQoS execution-speed throttling
/// when `XIAOHU_NO_ECOQOS` is enabled (default ON). Fails harmlessly on
/// Windows versions that do not support `ThreadPowerThrottling`.
pub fn disable_current_thread_ecoqos() -> bool {
    if !no_ecoqos_enabled() {
        return false;
    }
    apply_current_thread_ecoqos_opt_out()
}

/// Asks Windows for the processor's full speed for this process, unless
/// `XIAOHU_NO_ECOQOS=0`: for a preparation of shaders, which has no window and
/// runs below normal priority. Windows may slow such a process down or keep it
/// on the efficiency cores. Its priority stays as it is, so other programs still
/// go first. Returns whether it was applied.
pub fn use_full_speed() -> bool {
    use windows_sys::Win32::System::Threading::PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
    no_ecoqos_enabled() && apply_process_power_throttling(PROCESS_POWER_THROTTLING_EXECUTION_SPEED)
}

/// Gives the process the console's millisecond timers and, unless
/// `XIAOHU_NO_ECOQOS=0`, opts it out of Windows background execution-speed
/// throttling (EcoQoS). Titles pace themselves with short waits (the title's
/// audio mixer sleeps about 4 ms per 5.3 ms block) and cannot tune the timer
/// on the console; a desktop process waits in 15.6 ms ticks unless it asks for
/// finer ones, and Windows 11 drops both timer resolution and CPU execution
/// speed while the window is unfocused or occluded unless the process opts
/// out. Process-wide, for the whole run.
pub fn use_console_timers() {
    use windows_sys::Win32::Media::timeBeginPeriod;
    use windows_sys::Win32::System::Threading::{
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
    };
    let speed = no_ecoqos_enabled();
    let taken = ask_process_power(speed, apply_process_power_throttling);
    // What Windows says it holds, not what was asked for.
    let held = process_power_control_mask();
    let in_force = held.unwrap_or(taken);
    tracing::info!(
        exact_timers = in_force & PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION != 0,
        full_speed = in_force & PROCESS_POWER_THROTTLING_EXECUTION_SPEED != 0,
        read_back = held.is_some(),
        "power throttling: what Windows holds for a covered or minimised window"
    );
    if speed {
        let _ = apply_current_thread_ecoqos_opt_out();
        if taken & PROCESS_POWER_THROTTLING_EXECUTION_SPEED != 0 {
            tracing::info!("power throttling: Windows EcoQoS opt-out active (XIAOHU_NO_ECOQOS=1)");
        } else {
            tracing::info!(
                "power throttling: Windows EcoQoS opt-out not supported by OS (XIAOHU_NO_ECOQOS=1)"
            );
        }
    } else {
        tracing::info!("power throttling: Windows EcoQoS opt-out disabled (XIAOHU_NO_ECOQOS=0)");
    }
    // SAFETY: process-wide timer resolution request.
    unsafe {
        timeBeginPeriod(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Threading::{
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, THREAD_POWER_THROTTLING_CURRENT_VERSION,
        THREAD_POWER_THROTTLING_EXECUTION_SPEED,
    };

    #[test]
    fn no_ecoqos_defaults_on_and_honors_disable_words() {
        assert!(parse_no_ecoqos(None));
        assert!(parse_no_ecoqos(Some("")));
        assert!(parse_no_ecoqos(Some("1")));
        assert!(parse_no_ecoqos(Some(" on ")));
        assert!(parse_no_ecoqos(Some("TRUE")));
        for off in ["0", " 0 ", "off", "OFF", "false", "False", "no", " NO "] {
            assert!(!parse_no_ecoqos(Some(off)), "{off:?} should disable EcoQoS opt-out");
        }
    }

    #[test]
    fn power_throttling_states_keep_separate_control_masks_and_zero_state() {
        let speed = process_power_throttling_state(PROCESS_POWER_THROTTLING_EXECUTION_SPEED);
        let timer = process_power_throttling_state(PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION);
        assert_eq!(speed.Version, PROCESS_POWER_THROTTLING_CURRENT_VERSION);
        assert_eq!(speed.ControlMask, PROCESS_POWER_THROTTLING_EXECUTION_SPEED);
        assert_eq!(speed.StateMask, 0);
        assert_eq!(timer.Version, PROCESS_POWER_THROTTLING_CURRENT_VERSION);
        assert_eq!(timer.ControlMask, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION);
        assert_eq!(timer.StateMask, 0);
        assert_eq!(speed.ControlMask & timer.ControlMask, 0);

        let thread = thread_ecoqos_opt_out_state();
        assert_eq!(thread.Version, THREAD_POWER_THROTTLING_CURRENT_VERSION);
        assert_eq!(thread.ControlMask, THREAD_POWER_THROTTLING_EXECUTION_SPEED);
        assert_eq!(thread.StateMask, 0);
    }

    #[test]
    fn speed_and_timers_are_asked_for_in_one_call_and_singly_only_where_refused() {
        const SPEED: u32 = PROCESS_POWER_THROTTLING_EXECUTION_SPEED;
        const TIMER: u32 = PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;
        let ask = |speed: bool, knows: u32| {
            let mut asked = Vec::new();
            let taken = ask_process_power(speed, |mask| {
                asked.push(mask);
                mask & !knows == 0
            });
            (taken, asked)
        };
        // Windows 11: one call, nothing after it that would undo it.
        assert_eq!(ask(true, SPEED | TIMER), (SPEED | TIMER, vec![SPEED | TIMER]));
        // Windows 10 knows no timer bit.
        assert_eq!(ask(true, SPEED), (SPEED, vec![SPEED | TIMER, SPEED]));
        assert_eq!(ask(true, 0), (0, vec![SPEED | TIMER, SPEED, TIMER]));
        // `XIAOHU_NO_ECOQOS=0`: the timers only.
        assert_eq!(ask(false, SPEED | TIMER), (TIMER, vec![TIMER]));
        assert_eq!(ask(false, SPEED), (0, vec![TIMER]));
    }

    #[test]
    fn process_and_thread_ecoqos_opt_out_calls_succeed_or_fail_harmlessly() {
        let _ = apply_process_power_throttling(PROCESS_POWER_THROTTLING_EXECUTION_SPEED);
        let _ = apply_current_thread_ecoqos_opt_out();
    }

    #[test]
    fn from_manifest_storage_mb_sane_values_unchanged() {
        let manifest = "<Game><PersistentLocalStorage><SizeMB>2048</SizeMB></PersistentLocalStorage></Game>";
        let title = Title::from_manifest(manifest);
        assert_eq!(title.storage_bytes, 2048 * (1_u64 << 20));

        let empty = "<Game></Game>";
        assert_eq!(Title::from_manifest(empty).storage_bytes, 0);
    }

    #[test]
    fn from_manifest_storage_mb_overflow_saturates() {
        const MAX_ALIGNED: u64 = 18_446_744_073_708_503_040; // 0xfffffffffff00000

        // Highest non-overflowing value: (1 << 44) - 1.
        let at_limit =
            "<Game><PersistentLocalStorage><SizeMB>17592186044415</SizeMB></PersistentLocalStorage></Game>";
        assert_eq!(Title::from_manifest(at_limit).storage_bytes, MAX_ALIGNED);

        // First overflowing value: 1 << 44 (wrapping `<< 20` produced 0).
        let first_overflow =
            "<Game><PersistentLocalStorage><SizeMB>17592186044416</SizeMB></PersistentLocalStorage></Game>";
        assert_eq!(
            Title::from_manifest(first_overflow).storage_bytes,
            MAX_ALIGNED
        );

        // Value above the boundary: (1 << 44) + 1 (wrapping `<< 20` produced 1 MiB).
        let above_overflow =
            "<Game><PersistentLocalStorage><SizeMB>17592186044417</SizeMB></PersistentLocalStorage></Game>";
        assert_eq!(
            Title::from_manifest(above_overflow).storage_bytes,
            MAX_ALIGNED
        );

        // u64::MAX also saturates to the largest MiB-aligned value.
        let max_u64 =
            "<Game><PersistentLocalStorage><SizeMB>18446744073709551615</SizeMB></PersistentLocalStorage></Game>";
        assert_eq!(Title::from_manifest(max_u64).storage_bytes, MAX_ALIGNED);
    }

    #[test]
    fn console_timers_leave_idle_sleep_enabled() {
        use windows_sys::Win32::System::Power::{ES_CONTINUOUS, SetThreadExecutionState};

        // Isolate the process-wide timer and throttling settings from other tests.
        const CHILD: &str = "XIAOHU_TEST_CONSOLE_TIMERS_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let current = std::thread::current();
            let name = current.name().expect("named libtest thread");
            let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
                .args(["--exact", name])
                .env(CHILD, "1")
                .output()
                .expect("run the timer test in isolation");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("test result: ok. 1 passed"),
                "{stdout} {}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        // SAFETY: ES_CONTINUOUS alone clears this test thread's requests and
        // returns its previous flags. Zero would mean the query failed.
        let clear = || unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        assert_ne!(clear(), 0);
        use_console_timers();
        assert_eq!(clear(), ES_CONTINUOUS, "timer setup left a sleep inhibitor active");
        // What Windows holds now is all of what it takes when asked again.
        let held = process_power_control_mask();
        let taken = ask_process_power(no_ecoqos_enabled(), apply_process_power_throttling);
        if let Some(held) = held {
            assert_eq!(held, taken, "a later power call wiped out an earlier one");
        }
    }

    #[test]
    fn manifest_title_id_rejects_signed_hex_values() {
        assert_eq!(Title::from_manifest("<Game><TitleId>0x1234abcd</TitleId></Game>").id, 0x1234_abcd);
        assert_eq!(Title::from_manifest("<Game><TitleId>+1234</TitleId></Game>").id, 0);
        assert_eq!(Title::from_manifest("<Game><TitleId>0x+1234</TitleId></Game>").id, 0);
    }
}
