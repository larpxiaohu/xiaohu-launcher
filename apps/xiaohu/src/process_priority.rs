//! Startup process priority class opt-in (`XIAOHU_PROCESS_PRIORITY` /
//! `VICTORY_PROCESS_PRIORITY`).
//!
//! Unset it is `auto` (see below). Set to `0`, `off`, `normal`, or an unknown
//! word, no OS priority API is called at all.
//!
//! Measured on 24 Dec 2026 on a PC with 16 logical processors, 14 busy programs
//! beside the game: one frame in a hundred over 28 and 29 ms with the class
//! kept against 78 without, the longest 33 and 35 against 219.
//!
//! When it is on, the class is also kept. In the runs of 24 Dec 2026 Windows
//! confirmed ABOVE_NORMAL at startup and every thread of the game was back at
//! the normal class in play, so the switch did nothing there. A thread of its
//! own looks once a second and gives the class back.
//!
//! `auto` is the careful form: above normal only on a PC with at least
//! [`AUTO_LEAST_PROCESSORS`] logical processors, only while a window of the
//! game is in front, and only once the world is reached. Before that our shader
//! workers fill every processor, and raised they would stand before a voice
//! chat or a recorder for minutes.

use std::ffi::OsStr;
use std::sync::Once;

/// Primary environment variable name (`XIAOHU_*` wins over `VICTORY_*`).
pub const PRIMARY_VAR: &str = "XIAOHU_PROCESS_PRIORITY";
/// Legacy alias environment variable name.
pub const ALIAS_VAR: &str = "VICTORY_PROCESS_PRIORITY";

/// Accepted case-insensitive values (passed to [`xiaohu_core::switch::word_in`]).
const ACCEPTED_WORDS: [&str; 7] = ["0", "off", "normal", "1", "above", "high", "auto"];

/// Target Windows process priority class requested by `XIAOHU_PROCESS_PRIORITY`.
/// `REALTIME_PRIORITY_CLASS` is intentionally absent and never selectable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessPriority {
    AboveNormal,
    High,
    /// Above normal in play and in front, on a PC with processors to spare.
    Auto,
}

impl ProcessPriority {
    /// Human-readable Win32 priority class name for startup logs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AboveNormal => "ABOVE_NORMAL_PRIORITY_CLASS",
            Self::High => "HIGH_PRIORITY_CLASS",
            Self::Auto => "ABOVE_NORMAL_PRIORITY_CLASS in play and in front",
        }
    }

    /// Raw Win32 `dwPriorityClass` value for `SetPriorityClass`.
    #[cfg(windows)]
    pub const fn win32_class(self) -> u32 {
        use windows_sys::Win32::System::Threading::{
            ABOVE_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS,
        };
        match self {
            Self::AboveNormal | Self::Auto => ABOVE_NORMAL_PRIORITY_CLASS,
            Self::High => HIGH_PRIORITY_CLASS,
        }
    }
}

/// How often the class is looked at.
#[cfg(windows)]
const LOOK_EVERY: std::time::Duration = std::time::Duration::from_secs(1);
/// After this many times it is left as it is: somebody else insists.
#[cfg(windows)]
const MOST_GIVEN_BACK: u32 = 60;

/// Whether the raised class went back to normal. Any other class was chosen by
/// somebody (Task Manager, a tool of the player's) and stays.
#[cfg(windows)]
fn class_lost(asked: u32, now: u32) -> bool {
    use windows_sys::Win32::System::Threading::NORMAL_PRIORITY_CLASS;
    asked != NORMAL_PRIORITY_CLASS && now == NORMAL_PRIORITY_CLASS
}

/// Below this many logical processors `auto` changes nothing. The game keeps 9
/// to 12 of them busy, so on 6, 8 or 12 a raised game leaves next to nothing to
/// the programs of normal priority beside it.
const AUTO_LEAST_PROCESSORS: usize = 16;

fn auto_applies(processors: usize) -> bool {
    processors >= AUTO_LEAST_PROCESSORS
}

/// What `auto` does at one look.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AutoStep {
    Leave,
    Raise,
    Lower,
}

/// `held`: the class is above normal through us. Any class other than these two
/// was chosen by somebody and stays; so does an above normal that is not ours.
#[cfg(windows)]
fn auto_step(wanted: bool, held: bool, now: u32) -> AutoStep {
    use windows_sys::Win32::System::Threading::{
        ABOVE_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
    };
    if wanted && now == NORMAL_PRIORITY_CLASS {
        AutoStep::Raise
    } else if !wanted && held && now == ABOVE_NORMAL_PRIORITY_CLASS {
        AutoStep::Lower
    } else {
        AutoStep::Leave
    }
}

/// Windows' `JOBOBJECT_BASIC_LIMIT_INFORMATION`.
#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)] // most fields only give the layout
struct JobLimits {
    process_time: i64,
    job_time: i64,
    flags: u32,
    least_working_set: usize,
    most_working_set: usize,
    most_processes: u32,
    affinity: usize,
    priority_class: u32,
    scheduling_class: u32,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn QueryInformationJobObject(
        job: *mut std::ffi::c_void,
        class: i32,
        info: *mut std::ffi::c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
}

/// The class these limits hold every process of the job at, if they do.
#[cfg(windows)]
fn class_held_by(limits: &JobLimits) -> Option<u32> {
    const JOB_OBJECT_LIMIT_PRIORITY_CLASS: u32 = 0x20;
    (limits.flags & JOB_OBJECT_LIMIT_PRIORITY_CLASS != 0).then_some(limits.priority_class)
}

/// The class the job object of this process holds it at, for the log.
/// Of jobs within jobs Windows shows the innermost; an outer one can hold it too.
#[cfg(windows)]
fn job_holds() -> &'static str {
    const JOB_OBJECT_BASIC_LIMIT_INFORMATION: i32 = 2;
    let mut limits = JobLimits::default();
    // SAFETY: no handle means the job of this process; `limits` has the layout
    // Windows documents and outlives the call.
    let known = unsafe {
        QueryInformationJobObject(
            std::ptr::null_mut(),
            JOB_OBJECT_BASIC_LIMIT_INFORMATION,
            (&raw mut limits).cast(),
            size_of::<JobLimits>() as u32,
            std::ptr::null_mut(),
        )
    } != 0;
    if !known {
        return "no job, or not readable";
    }
    class_held_by(&limits).map_or("no class", priority_class_label)
}

/// Sets the class and says whether the process has it now. The answer of
/// `SetPriorityClass` is not enough: in a job object that holds the class it
/// reports success and changes nothing (measured 24 Dec 2026).
#[cfg(windows)]
fn set_and_read(class: u32) -> bool {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetPriorityClass, SetPriorityClass,
    };
    // SAFETY: a plain class on the current process, and reading it.
    unsafe {
        SetPriorityClass(GetCurrentProcess(), class) != 0
            && GetPriorityClass(GetCurrentProcess()) == class
    }
}

/// Which losses are written down: the first three, then every tenth.
#[cfg(windows)]
fn loss_is_logged(count: u32) -> bool {
    count <= 3 || count.is_multiple_of(10)
}

/// Parses `XIAOHU_PROCESS_PRIORITY` and its alias `VICTORY_PROCESS_PRIORITY`.
///
/// - A non-blank primary value (`XIAOHU_PROCESS_PRIORITY`) always wins over the alias.
/// - Unset, blank, `0`, `off`, or `normal` return `None` (leave the process untouched).
/// - `1` or `above` return `Some(ProcessPriority::AboveNormal)`.
/// - `high` returns `Some(ProcessPriority::High)`, `auto` `Some(ProcessPriority::Auto)`.
/// - Any other value (including `realtime`) logs the shared `switch::word_in`
///   warning and returns `None`.
pub fn parse_process_priority(
    primary: Option<&OsStr>,
    alias: Option<&OsStr>,
) -> Option<ProcessPriority> {
    let non_blank = |v: &&OsStr| v.to_str().is_none_or(|s| !s.trim().is_empty());
    let (name, value) = if let Some(v) = primary.filter(non_blank) {
        (PRIMARY_VAR, v)
    } else if let Some(v) = alias.filter(non_blank) {
        (ALIAS_VAR, v)
    } else {
        return None;
    };
    match xiaohu_core::switch::word_in(name, Some(value), &ACCEPTED_WORDS) {
        Some("1" | "above") => Some(ProcessPriority::AboveNormal),
        Some("high") => Some(ProcessPriority::High),
        Some("auto") => Some(ProcessPriority::Auto),
        _ => None,
    }
}

/// What holds at the start: as asked, and `auto` where nobody said anything.
fn wanted(primary: Option<&OsStr>, alias: Option<&OsStr>) -> Option<ProcessPriority> {
    let blank = |v: Option<&OsStr>| v.is_none_or(|v| v.to_str().is_some_and(|s| s.trim().is_empty()));
    if blank(primary) && blank(alias) {
        return Some(ProcessPriority::Auto);
    }
    parse_process_priority(primary, alias)
}

#[cfg(windows)]
fn priority_class_label(raw: u32) -> &'static str {
    use windows_sys::Win32::System::Threading::{
        ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS,
        IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, REALTIME_PRIORITY_CLASS,
    };
    match raw {
        0 => "unknown (GetPriorityClass failed)",
        IDLE_PRIORITY_CLASS => "IDLE_PRIORITY_CLASS",
        BELOW_NORMAL_PRIORITY_CLASS => "BELOW_NORMAL_PRIORITY_CLASS",
        NORMAL_PRIORITY_CLASS => "NORMAL_PRIORITY_CLASS",
        ABOVE_NORMAL_PRIORITY_CLASS => "ABOVE_NORMAL_PRIORITY_CLASS",
        HIGH_PRIORITY_CLASS => "HIGH_PRIORITY_CLASS",
        REALTIME_PRIORITY_CLASS => "REALTIME_PRIORITY_CLASS",
        _ => "other",
    }
}

static APPLIED: Once = Once::new();

/// Reads `XIAOHU_PROCESS_PRIORITY` (alias `VICTORY_PROCESS_PRIORITY`) once at
/// title startup and applies the requested process priority class if enabled.
///
/// When `0`, `off`, `normal`, or an unknown word, performs no OS call at all;
/// unset it is `auto`. Failures from `SetPriorityClass` or `GetPriorityClass` (including under
/// Wine/Proton) are logged and never stop startup.
pub fn apply_once() {
    APPLIED.call_once(|| {
        let primary = std::env::var_os(PRIMARY_VAR);
        let alias = std::env::var_os(ALIAS_VAR);
        let Some(requested) = wanted(primary.as_deref(), alias.as_deref()) else {
            tracing::info!("process priority: unchanged ({PRIMARY_VAR} off)");
            return;
        };
        if requested == ProcessPriority::Auto {
            // Those this process may run on: held to a few of a large processor it
            // has as little to spare as a small one.
            let processors = xiaohu_core::sim_pc::usable_processors(0);
            if !auto_applies(processors) {
                tracing::info!(
                    processors,
                    least = AUTO_LEAST_PROCESSORS,
                    "process priority: unchanged, too few processors for auto ({PRIMARY_VAR})"
                );
                return;
            }
            xiaohu_core::threads::set_process_priority_raised();
            raise_in_front();
            return;
        }
        xiaohu_core::threads::set_process_priority_raised();
        apply_priority(requested);
    });
}

#[cfg(windows)]
fn apply_priority(requested: ProcessPriority) {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetPriorityClass, SetPriorityClass,
    };
    let desired = requested.win32_class();
    // SAFETY: `GetCurrentProcess()` returns the current-process pseudo-handle;
    // `desired` is strictly `ABOVE_NORMAL_PRIORITY_CLASS` or `HIGH_PRIORITY_CLASS`.
    let (set_res, actual_raw) = unsafe {
        let process = GetCurrentProcess();
        let res = if SetPriorityClass(process, desired) != 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        };
        let actual = GetPriorityClass(process);
        (res, actual)
    };
    let actual = priority_class_label(actual_raw);
    match set_res {
        Ok(()) => {
            tracing::info!(
                requested = requested.as_str(),
                actual,
                actual_raw = format_args!("{actual_raw:#x}"),
                "process priority: applied ({PRIMARY_VAR})"
            );
            if actual_raw == desired {
                keep_class(desired);
            }
        }
        Err(error) => {
            tracing::info!(
                requested = requested.as_str(),
                actual,
                actual_raw = format_args!("{actual_raw:#x}"),
                error = %error,
                "process priority: SetPriorityClass failed; continuing startup ({PRIMARY_VAR})"
            );
        }
    }
}

/// Looks once a second whether the process still has `desired` and gives it
/// back when it went to normal.
#[cfg(windows)]
fn keep_class(desired: u32) {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetPriorityClass};
    let keeper = std::thread::Builder::new().name("xiaohu-class".into()).spawn(move || {
        let mut losses = 0u32;
        while losses < MOST_GIVEN_BACK {
            std::thread::sleep(LOOK_EVERY);
            // SAFETY: reads the class of the current process.
            let now = unsafe { GetPriorityClass(GetCurrentProcess()) };
            if !class_lost(desired, now) {
                continue;
            }
            losses += 1;
            let given_back = set_and_read(desired);
            if loss_is_logged(losses) {
                tracing::info!(
                    losses,
                    given_back,
                    wanted = priority_class_label(desired),
                    job_holds = job_holds(),
                    "process priority: the class went back to normal while the game ran ({PRIMARY_VAR})"
                );
            }
            if !given_back {
                break;
            }
        }
        tracing::info!(losses, "process priority: left at normal, something keeps taking it back ({PRIMARY_VAR})");
    });
    if let Err(error) = keeper {
        tracing::info!(%error, "process priority: no thread to keep the class ({PRIMARY_VAR})");
    }
}

/// Whether the window in front is one of ours.
#[cfg(windows)]
fn in_front() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };
    let mut pid = 0u32;
    // SAFETY: plain queries of the foreground window; `pid` outlives the call.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut pid) };
    pid == std::process::id()
}

/// `auto`: looks once a second and raises or lowers the class ([`auto_step`]).
#[cfg(windows)]
fn raise_in_front() {
    use windows_sys::Win32::System::Threading::{
        ABOVE_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetPriorityClass, NORMAL_PRIORITY_CLASS,
        SetPriorityClass,
    };
    let keeper = std::thread::Builder::new().name("xiaohu-class".into()).spawn(|| {
        let mut held = false;
        let mut said = false;
        let mut losses = 0u32;
        while losses < MOST_GIVEN_BACK {
            std::thread::sleep(LOOK_EVERY);
            let wanted = in_front() && xiaohu_gpu::pipeline::world_reached();
            // SAFETY: reads the class of the current process.
            let now = unsafe { GetPriorityClass(GetCurrentProcess()) };
            match auto_step(wanted, held, now) {
                AutoStep::Leave => {
                    // Gone while it was not wanted: nothing to give back.
                    if !wanted && now == NORMAL_PRIORITY_CLASS {
                        held = false;
                    }
                }
                AutoStep::Raise => {
                    let raised = set_and_read(ABOVE_NORMAL_PRIORITY_CLASS);
                    if held {
                        losses += 1;
                        if loss_is_logged(losses) {
                            tracing::info!(
                                losses,
                                given_back = raised,
                                job_holds = job_holds(),
                                "process priority: the class went back to normal while the game ran ({PRIMARY_VAR})"
                            );
                        }
                    } else if !said {
                        said = true;
                        tracing::info!(
                            raised,
                            job_holds = job_holds(),
                            "process priority: above normal from now on while the game is in front ({PRIMARY_VAR}=auto)"
                        );
                    }
                    if !raised {
                        return;
                    }
                    held = true;
                }
                AutoStep::Lower => {
                    // SAFETY: a plain class on the current process.
                    unsafe { SetPriorityClass(GetCurrentProcess(), NORMAL_PRIORITY_CLASS) };
                    held = false;
                }
            }
        }
        // The last look gave it back once more: do not leave it raised unwatched.
        // SAFETY: a plain class on the current process.
        unsafe { SetPriorityClass(GetCurrentProcess(), NORMAL_PRIORITY_CLASS) };
        tracing::info!(losses, "process priority: left at normal, something keeps taking it back ({PRIMARY_VAR})");
    });
    if let Err(error) = keeper {
        tracing::info!(%error, "process priority: no thread for auto ({PRIMARY_VAR})");
    }
}

#[cfg(not(windows))]
fn raise_in_front() {
    tracing::info!("process priority: auto unsupported on this platform ({PRIMARY_VAR})");
}

#[cfg(not(windows))]
fn apply_priority(requested: ProcessPriority) {
    tracing::info!(
        requested = requested.as_str(),
        "process priority: unsupported on this platform; continuing startup ({PRIMARY_VAR})"
    );
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::{ProcessPriority, parse_process_priority};

    #[test]
    fn unset_it_is_auto_and_off_stays_off() {
        use super::wanted;
        assert_eq!(wanted(None, None), Some(ProcessPriority::Auto));
        assert_eq!(wanted(Some(OsStr::new(" ")), Some(OsStr::new(""))), Some(ProcessPriority::Auto));
        for off in ["0", "off", "normal", "realtime"] {
            assert_eq!(wanted(Some(OsStr::new(off)), None), None, "{off}");
            assert_eq!(wanted(None, Some(OsStr::new(off))), None, "{off}");
        }
        assert_eq!(wanted(Some(OsStr::new("above")), None), Some(ProcessPriority::AboveNormal));
    }

    #[test]
    fn parse_process_priority_table() {
        let cases: &[(Option<&str>, Option<&str>, Option<ProcessPriority>)] = &[
            // Unset / blank -> change nothing.
            (None, None, None),
            (Some(""), None, None),
            (Some("   "), None, None),
            (None, Some(""), None),
            (None, Some(" \t\r\n "), None),
            // Explicit off / normal (primary and alias, case and padding ignored).
            (Some("0"), None, None),
            (Some(" 0 "), None, None),
            (Some("off"), None, None),
            (Some("OFF"), None, None),
            (Some("normal"), None, None),
            (Some(" Normal\r"), None, None),
            (None, Some("0"), None),
            (None, Some("off"), None),
            (None, Some("normal"), None),
            // Above normal (`1` / `above`, primary and alias).
            (Some("1"), None, Some(ProcessPriority::AboveNormal)),
            (Some(" 1 "), None, Some(ProcessPriority::AboveNormal)),
            (Some("above"), None, Some(ProcessPriority::AboveNormal)),
            (Some("ABOVE"), None, Some(ProcessPriority::AboveNormal)),
            (Some(" Above\r"), None, Some(ProcessPriority::AboveNormal)),
            (None, Some("1"), Some(ProcessPriority::AboveNormal)),
            (None, Some("above"), Some(ProcessPriority::AboveNormal)),
            (None, Some(" ABOVE "), Some(ProcessPriority::AboveNormal)),
            // High (`high`, primary and alias).
            (Some("high"), None, Some(ProcessPriority::High)),
            (Some("HIGH"), None, Some(ProcessPriority::High)),
            (Some(" High "), None, Some(ProcessPriority::High)),
            (None, Some("high"), Some(ProcessPriority::High)),
            (None, Some("HIGH"), Some(ProcessPriority::High)),
            // Precedence: XIAOHU_PROCESS_PRIORITY wins over VICTORY_PROCESS_PRIORITY;
            // blank primary falls back to alias; invalid primary still wins (no fallback).
            (Some("0"), Some("high"), None),
            (Some("off"), Some("above"), None),
            (Some("normal"), Some("1"), None),
            (
                Some("above"),
                Some("high"),
                Some(ProcessPriority::AboveNormal),
            ),
            (Some("high"), Some("above"), Some(ProcessPriority::High)),
            (Some(" Auto "), None, Some(ProcessPriority::Auto)),
            (None, Some("auto"), Some(ProcessPriority::Auto)),
            (Some("off"), Some("auto"), None),
            (Some(""), Some("above"), Some(ProcessPriority::AboveNormal)),
            (Some("   "), Some("high"), Some(ProcessPriority::High)),
            (Some("realtime"), Some("high"), None),
            (Some("bogus"), Some("above"), None),
            // Unknown words (and NEVER realtime) -> change nothing (with shared warning).
            (Some("realtime"), None, None),
            (Some("REALTIME"), None, None),
            (None, Some("realtime"), None),
            (Some("2"), None, None),
            (Some("on"), None, None),
            (Some("true"), None, None),
            (Some("above_normal"), None, None),
            (Some("below"), None, None),
            (Some("idle"), None, None),
            (Some("bogus"), None, None),
            (None, Some("bogus"), None),
        ];

        for &(primary, alias, expected) in cases {
            let actual = parse_process_priority(primary.map(OsStr::new), alias.map(OsStr::new));
            assert_eq!(
                actual, expected,
                "primary={primary:?}, alias={alias:?} -> expected {expected:?}, got {actual:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn parse_process_priority_rejects_non_utf16_without_changing_anything() {
        use std::os::windows::ffi::OsStringExt;

        let bad = std::ffi::OsString::from_wide(&[0x31, 0xD800]);
        assert_eq!(
            parse_process_priority(Some(&bad), Some(OsStr::new("high"))),
            None
        );
        assert_eq!(parse_process_priority(None, Some(&bad)), None);
    }

    #[cfg(windows)]
    #[test]
    fn win32_class_constants_match_and_never_request_realtime() {
        use windows_sys::Win32::System::Threading::{
            ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS,
            IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, REALTIME_PRIORITY_CLASS,
        };

        assert_eq!(
            ProcessPriority::AboveNormal.win32_class(),
            ABOVE_NORMAL_PRIORITY_CLASS
        );
        assert_eq!(ProcessPriority::High.win32_class(), HIGH_PRIORITY_CLASS);
        assert_ne!(
            ProcessPriority::AboveNormal.win32_class(),
            REALTIME_PRIORITY_CLASS
        );
        assert_ne!(ProcessPriority::High.win32_class(), REALTIME_PRIORITY_CLASS);

        assert_eq!(
            super::priority_class_label(0),
            "unknown (GetPriorityClass failed)"
        );
        assert_eq!(
            super::priority_class_label(IDLE_PRIORITY_CLASS),
            "IDLE_PRIORITY_CLASS"
        );
        assert_eq!(
            super::priority_class_label(BELOW_NORMAL_PRIORITY_CLASS),
            "BELOW_NORMAL_PRIORITY_CLASS"
        );
        assert_eq!(
            super::priority_class_label(NORMAL_PRIORITY_CLASS),
            "NORMAL_PRIORITY_CLASS"
        );
        assert_eq!(
            super::priority_class_label(ABOVE_NORMAL_PRIORITY_CLASS),
            "ABOVE_NORMAL_PRIORITY_CLASS"
        );
        assert_eq!(
            super::priority_class_label(HIGH_PRIORITY_CLASS),
            "HIGH_PRIORITY_CLASS"
        );
        assert_eq!(
            super::priority_class_label(REALTIME_PRIORITY_CLASS),
            "REALTIME_PRIORITY_CLASS"
        );
        assert_eq!(super::priority_class_label(0xDEAD), "other");
    }

    #[test]
    fn auto_leaves_small_processors_alone() {
        // 0: they could not be counted.
        for processors in [0, 4, 6, 8, 12, 15] {
            assert!(!super::auto_applies(processors), "{processors}");
        }
        for processors in [16, 20, 24, 32] {
            assert!(super::auto_applies(processors), "{processors}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn auto_raises_in_front_and_takes_back_only_its_own() {
        use super::{AutoStep, auto_step};
        use windows_sys::Win32::System::Threading::{
            ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS,
            IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
        };
        let (above, normal) = (ABOVE_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS);
        assert_eq!(auto_step(true, false, normal), AutoStep::Raise);
        assert_eq!(
            auto_step(true, true, normal),
            AutoStep::Raise,
            "lost in play"
        );
        assert_eq!(auto_step(true, true, above), AutoStep::Leave);
        assert_eq!(auto_step(false, true, above), AutoStep::Lower);
        assert_eq!(auto_step(false, false, above), AutoStep::Leave, "not ours");
        assert_eq!(auto_step(false, false, normal), AutoStep::Leave);
        // Chosen by somebody else, or not readable: hands off.
        for now in [
            0,
            IDLE_PRIORITY_CLASS,
            BELOW_NORMAL_PRIORITY_CLASS,
            HIGH_PRIORITY_CLASS,
        ] {
            for (wanted, held) in [(false, false), (false, true), (true, false), (true, true)] {
                assert_eq!(auto_step(wanted, held, now), AutoStep::Leave, "{now:#x}");
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn only_a_class_back_at_normal_is_given_back() {
        use windows_sys::Win32::System::Threading::{
            ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS,
            IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, REALTIME_PRIORITY_CLASS,
        };
        for asked in [ABOVE_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS] {
            assert!(super::class_lost(asked, NORMAL_PRIORITY_CLASS));
            // Kept, chosen by somebody else, or not readable: hands off.
            for now in [
                asked,
                IDLE_PRIORITY_CLASS,
                BELOW_NORMAL_PRIORITY_CLASS,
                REALTIME_PRIORITY_CLASS,
                0,
            ] {
                assert!(
                    !super::class_lost(asked, now),
                    "{asked:#x} against {now:#x}"
                );
            }
        }
        assert!(!super::class_lost(
            NORMAL_PRIORITY_CLASS,
            NORMAL_PRIORITY_CLASS
        ));
        let logged: Vec<u32> = (1..=30).filter(|&n| super::loss_is_logged(n)).collect();
        assert_eq!(logged, [1, 2, 3, 10, 20, 30]);
    }

    #[cfg(windows)]
    #[test]
    fn a_job_that_holds_the_class_is_told_from_one_that_does_not() {
        use windows_sys::Win32::System::Threading::NORMAL_PRIORITY_CLASS;
        // 64 bytes: what Windows writes on a 64-bit PC.
        assert_eq!(size_of::<super::JobLimits>(), 64);
        let limits = |flags| super::JobLimits {
            flags,
            priority_class: NORMAL_PRIORITY_CLASS,
            ..Default::default()
        };
        assert_eq!(
            super::class_held_by(&limits(0x20)),
            Some(NORMAL_PRIORITY_CLASS)
        );
        assert_eq!(
            super::class_held_by(&limits(0x2020)),
            Some(NORMAL_PRIORITY_CLASS)
        );
        // Ends its processes when closed, and nothing else: the usual job of a launcher.
        assert_eq!(super::class_held_by(&limits(0x2000)), None);
        assert_eq!(super::class_held_by(&limits(0)), None);
    }
}
