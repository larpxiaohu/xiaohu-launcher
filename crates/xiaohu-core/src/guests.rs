//! Other programs' DLLs inside this process: overlays, frame counters,
//! filters, and sound and colour tools load themselves into every game, and
//! what they do there looks like a fault of ours. The log names those that
//! are in at the swap chain and later, the crash log those the looks so far
//! found. A crash takes no look of its own: that asks Windows' loader, which
//! may be held for good by the time a game crashes.
//!
//! What is said is a file name of [`KNOWN`], as it is written here, or that
//! a `dxgi.dll` or `d3d12.dll` is not Windows' own ([`OWN_OF_WINDOWS`]: how
//! filters and upscaler tools are put beside a game). Nothing else is: no
//! folder, no DLL this list does not know, nothing of a program that is not
//! in this process. `scripts/report.ps1` takes the same names over.

use std::sync::{Mutex, TryLockError};

/// RivaTuner Statistics Server's, which MSI Afterburner shows its numbers with.
pub const RTSS_HOOKS: &str = "RTSSHooks64.dll";

/// File names of DLLs that draw into games, count or hold their frames, or
/// change their picture or sound.
pub const KNOWN: [&str; 23] = [
    // Overlays and recorders: Steam, Discord, Epic, EA, Overwolf, Medal, OBS,
    // NVIDIA's, AMD's, Fraps, Bandicam, Mumble.
    "GameOverlayRenderer64.dll",
    "DiscordHook64.dll",
    "EOSOVH-Win64-Shipping.dll",
    "igo64.dll",
    "OWClient.dll",
    "medal-hook64.dll",
    "graphics-hook64.dll",
    "nvspcap64.dll",
    "amdihk64.dll",
    "fraps64.dll",
    "bdcap64.dll",
    "mumble_ol_x64.dll",
    // Counters and limiters.
    RTSS_HOOKS,
    "SpecialK64.dll",
    // Filters, HDR and upscaler tools.
    "NvCamera64.dll",
    "nvngx_truehdr.dll",
    "ReShade64.dll",
    "OptiScaler.dll",
    "MochizukiNrRuntime.dll",
    "LmxxfNrRuntime.dll",
    // Sound tools with a display of their own.
    "NahimicOSD.dll",
    "Nahimic2OSD.dll",
    "SS2OSD.dll",
];

/// Windows' own DLLs a tool takes the place of, and what is said where one
/// that is loaded lies outside Windows' folder.
const OWN_OF_WINDOWS: [(&str, &str); 2] = [
    ("dxgi.dll", "dxgi.dll (not Windows' own)"),
    ("d3d12.dll", "d3d12.dll (not Windows' own)"),
];

/// Whether the full `path` lies in Windows' folder `windows`.
fn in_windows(path: &str, windows: &str) -> bool {
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    let windows = windows.trim_end_matches('\\');
    path.get(..windows.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(windows))
        && path[windows.len()..].starts_with('\\')
}

/// Those of the loaded modules (`paths`) that are said, each once. `windows`
/// is Windows' folder; empty (not known), no DLL is called foreign.
#[cfg_attr(not(windows), allow(dead_code))]
fn named<'a>(paths: impl IntoIterator<Item = &'a str>, windows: &str) -> Vec<&'static str> {
    let mut found: Vec<&'static str> = Vec::new();
    for path in paths {
        let Some((_, file)) = path.rsplit_once('\\') else {
            continue;
        };
        let known = KNOWN
            .into_iter()
            .find(|name| file.eq_ignore_ascii_case(name));
        let said = known.or_else(|| {
            let (_, said) = OWN_OF_WINDOWS
                .into_iter()
                .find(|(name, _)| file.eq_ignore_ascii_case(name))?;
            (!windows.is_empty() && !in_windows(path, windows)).then_some(said)
        });
        if let Some(name) = said
            && !found.contains(&name)
        {
            found.push(name);
        }
    }
    found
}

/// The other programs' modules in this process now.
#[cfg(windows)]
fn inside() -> Vec<&'static str> {
    use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

    let mut buf = [0u16; 260];
    // SAFETY: our own buffer and its length.
    let len = unsafe { GetSystemWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let windows = if len < buf.len() {
        String::from_utf16_lossy(&buf[..len])
    } else {
        String::new()
    };
    let paths: Vec<String> = modules().into_iter().filter_map(module_path).collect();
    named(paths.iter().map(String::as_str), &windows)
}

#[cfg(not(windows))]
fn inside() -> Vec<&'static str> {
    Vec::new()
}

/// Every module of this process; none where Windows does not say.
#[cfg(windows)]
fn modules() -> Vec<windows_sys::Win32::Foundation::HMODULE> {
    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::ProcessStatus::K32EnumProcessModules;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut modules: Vec<HMODULE> = vec![std::ptr::null_mut(); 512];
    // Once more with the room asked for, where 512 were not enough.
    for _ in 0..2 {
        let mut needed = 0u32;
        let room = (modules.len() * size_of::<HMODULE>()) as u32;
        // SAFETY: the process' pseudo handle, and `room` writable bytes.
        let ok = unsafe {
            K32EnumProcessModules(GetCurrentProcess(), modules.as_mut_ptr(), room, &mut needed)
        };
        if ok == 0 {
            return Vec::new();
        }
        let count = needed as usize / size_of::<HMODULE>();
        let fits = count <= modules.len();
        modules.resize(count, std::ptr::null_mut());
        if fits {
            break;
        }
    }
    modules.retain(|m| !m.is_null());
    modules
}

/// Where a loaded module lies; `None` for one that has gone meanwhile, or
/// whose path does not fit.
#[cfg(windows)]
fn module_path(module: windows_sys::Win32::Foundation::HMODULE) -> Option<String> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;

    let mut buf = [0u16; 1024];
    // SAFETY: a handle Windows looks up, our own buffer and its length.
    let len = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    (len > 0 && len < buf.len()).then(|| String::from_utf16_lossy(&buf[..len]))
}

/// The file name of the module loaded at `address`, for a line of the log;
/// the address where there is none.
pub fn file_name_at(address: usize) -> String {
    // (For no module Windows names the program itself.)
    #[cfg(windows)]
    if address != 0
        && let Some(path) = module_path(address as windows_sys::Win32::Foundation::HMODULE)
        && let Some(file) = path.rsplit('\\').next()
    {
        return file.to_owned();
    }
    format!("{address:#x}")
}

/// What the looks so far found; `None` before the first.
static SEEN: Mutex<Option<Vec<&'static str>>> = Mutex::new(None);

/// Looks at the process' modules: the line for the log, `None` where nothing
/// came since the look before.
pub fn look() -> Option<String> {
    let now = inside();
    news(&mut SEEN.lock().unwrap_or_else(|e| e.into_inner()), now)
}

fn news(seen: &mut Option<Vec<&'static str>>, now: Vec<&'static str>) -> Option<String> {
    // (`scripts/report.ps1` reads the line from its start to the semicolon.)
    const HEAD: &str = "other programs' modules in the game's process";
    let first = seen.is_none();
    let before = seen.get_or_insert_with(Vec::new);
    let new: Vec<&'static str> = now
        .into_iter()
        .filter(|name| !before.contains(name))
        .collect();
    before.extend(&new);
    let names = new.join(", ");
    match (first, new.is_empty()) {
        (true, true) => Some(format!(
            "{HEAD}: none of the overlays and filters this program knows"
        )),
        (true, false) => Some(format!(
            "{HEAD}: {names}; colours in bands, bright edges, uneven frames and crashes can be \
             theirs: look once without them"
        )),
        (false, true) => None,
        (false, false) => Some(format!("{HEAD}: {names}; loaded since the look before")),
    }
}

fn crash_line_of(names: &[&str]) -> String {
    let names = if names.is_empty() {
        "none of the known ones".to_owned()
    } else {
        names.join(", ")
    };
    format!("  other programs' modules in the process: {names}\n")
}

/// The crash log's line by the looks so far ([`look`]), empty without one.
/// Asks Windows nothing and waits for nobody.
pub fn remembered_crash_line() -> String {
    let seen = match SEEN.try_lock() {
        Ok(seen) => seen,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return String::new(),
    };
    seen.as_deref().map(crash_line_of).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOWS: &str = r"C:\WINDOWS";

    #[test]
    fn only_known_names_are_said_and_never_a_folder() {
        let paths = [
            r"D:\Games\Jane Example\victory.exe",
            r"C:\Program Files (x86)\RivaTuner Statistics Server\rtsshooks64.DLL",
            r"C:\Users\Jane Example\AppData\Local\Discord\modules\DiscordHook64.dll",
            r"C:\Users\Jane Example\private-tool.dll",
            r"C:\Program Files\Steam\GameOverlayRenderer64.dll.bak",
            r"C:\Other\RTSSHooks64.dll",
        ];
        assert_eq!(
            named(paths, WINDOWS),
            ["RTSSHooks64.dll", "DiscordHook64.dll"]
        );
    }

    #[test]
    fn a_dxgi_or_d3d12_outside_windows_is_said_and_windows_own_is_not() {
        let own = [
            r"C:\Windows\System32\dxgi.dll",
            r"\\?\c:\windows\SYSTEM32\d3d12.dll",
        ];
        assert!(named(own, WINDOWS).is_empty());
        // Both are loaded where a tool's passes the calls on.
        let both = [
            r"C:\Windows\System32\dxgi.dll",
            r"D:\Xiaohu\DXGI.dll",
            r"D:\Xiaohu\d3d12.dll",
        ];
        assert_eq!(
            named(both, WINDOWS),
            [
                "dxgi.dll (not Windows' own)",
                "d3d12.dll (not Windows' own)"
            ]
        );
        // A folder that only begins like Windows' is another.
        assert_eq!(named([r"C:\Windows.old\dxgi.dll"], WINDOWS).len(), 1);
        // Not known where Windows is, or where the DLL is: nothing is claimed.
        assert!(named([r"D:\Xiaohu\dxgi.dll"], "").is_empty());
        assert!(named(["dxgi.dll"], WINDOWS).is_empty());
        // The version of Direct3D this program brings is no tool's.
        assert!(named([r"D:\Xiaohu\D3D12\D3D12Core.dll"], WINDOWS).is_empty());
    }

    #[test]
    fn the_log_says_the_first_look_and_then_only_what_came() {
        let mut seen = None;
        let first = news(&mut seen, vec!["RTSSHooks64.dll"]).expect("the first look");
        let start = "other programs' modules in the game's process: RTSSHooks64.dll; ";
        assert!(first.starts_with(start), "{first}");
        assert_eq!(news(&mut seen, vec!["RTSSHooks64.dll"]), None);
        assert_eq!(news(&mut seen, vec![]), None);
        let later =
            news(&mut seen, vec!["DiscordHook64.dll", "RTSSHooks64.dll"]).expect("one came");
        assert!(
            later.contains(": DiscordHook64.dll; ") && !later.contains("RTSS"),
            "{later}"
        );
        assert_eq!(news(&mut seen, vec!["DiscordHook64.dll"]), None);

        let none = news(&mut None, vec![]).expect("the first look says that there is none");
        assert!(
            none.contains(": none of the ") && !none.contains(';'),
            "{none}"
        );
    }

    #[test]
    fn a_crash_record_names_them_in_one_line() {
        assert_eq!(
            crash_line_of(&["dxgi.dll (not Windows' own)", "OWClient.dll"]),
            "  other programs' modules in the process: dxgi.dll (not Windows' own), OWClient.dll\n"
        );
        assert_eq!(
            crash_line_of(&[]),
            "  other programs' modules in the process: none of the known ones\n"
        );
    }

    /// (The only test that touches what the looks remember.)
    #[test]
    fn a_crash_says_what_was_remembered_and_waits_for_no_look() {
        assert_eq!(
            remembered_crash_line(),
            "",
            "no look yet, and none is taken"
        );
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        *seen = Some(vec!["OWClient.dll"]);
        assert_eq!(
            remembered_crash_line(),
            "",
            "another thread notes its names"
        );
        drop(seen);
        assert_eq!(
            remembered_crash_line(),
            "  other programs' modules in the process: OWClient.dll\n"
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_modules_of_this_process_are_found_by_name() {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        let name: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
        // SAFETY: a NUL-terminated name of a module that is always there.
        let kernel = unsafe { GetModuleHandleW(name.as_ptr()) };
        assert!(modules().contains(&kernel));
        assert!(file_name_at(kernel as usize).eq_ignore_ascii_case("kernel32.dll"));
        assert_eq!(file_name_at(0x10), "0x10");
        assert_eq!(file_name_at(0), "0x0", "no module is not this program");
        // Whatever is in the test's process, only names of the list come out.
        let said = |name: &&str| {
            KNOWN.contains(name) || OWN_OF_WINDOWS.iter().any(|(_, said)| said == name)
        };
        assert!(inside().iter().all(said));
    }

    /// The report shows no name of the log's that it does not know itself.
    #[test]
    fn the_report_knows_every_name() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/report.ps1");
        let report = std::fs::read_to_string(path).expect(path);
        for name in KNOWN {
            assert!(report.contains(&format!("'{name}'")), "{name}");
        }
        for (_, said) in OWN_OF_WINDOWS {
            assert!(report.contains(&format!("\"{said}\"")), "{said}");
        }
    }
}
