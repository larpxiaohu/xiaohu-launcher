//! Startup process priority class opt-in (`XIAOHU_PROCESS_PRIORITY` /
//! `VICTORY_PROCESS_PRIORITY`).
//!
//! Default OFF: when unset or set to `0`, `off`, `normal`, or an unknown word,
//! no OS priority API is called at all (byte-for-byte unchanged behaviour).

use std::ffi::OsStr;
use std::sync::Once;

/// Primary environment variable name (`XIAOHU_*` wins over `VICTORY_*`).
pub const PRIMARY_VAR: &str = "XIAOHU_PROCESS_PRIORITY";
/// Legacy alias environment variable name.
pub const ALIAS_VAR: &str = "VICTORY_PROCESS_PRIORITY";

/// Accepted case-insensitive values (passed to [`xiaohu_core::switch::word_in`]).
const ACCEPTED_WORDS: [&str; 6] = ["0", "off", "normal", "1", "above", "high"];

/// Target Windows process priority class requested by `XIAOHU_PROCESS_PRIORITY`.
/// `REALTIME_PRIORITY_CLASS` is intentionally absent and never selectable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessPriority {
    AboveNormal,
    High,
}

impl ProcessPriority {
    /// Human-readable Win32 priority class name for startup logs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AboveNormal => "ABOVE_NORMAL_PRIORITY_CLASS",
            Self::High => "HIGH_PRIORITY_CLASS",
        }
    }

    /// Raw Win32 `dwPriorityClass` value for `SetPriorityClass`.
    #[cfg(windows)]
    pub const fn win32_class(self) -> u32 {
        use windows_sys::Win32::System::Threading::{
            ABOVE_NORMAL_PRIORITY_CLASS, HIGH_PRIORITY_CLASS,
        };
        match self {
            Self::AboveNormal => ABOVE_NORMAL_PRIORITY_CLASS,
            Self::High => HIGH_PRIORITY_CLASS,
        }
    }
}

/// Parses `XIAOHU_PROCESS_PRIORITY` and its alias `VICTORY_PROCESS_PRIORITY`.
///
/// - A non-blank primary value (`XIAOHU_PROCESS_PRIORITY`) always wins over the alias.
/// - Unset, blank, `0`, `off`, or `normal` return `None` (leave the process untouched).
/// - `1` or `above` return `Some(ProcessPriority::AboveNormal)`.
/// - `high` returns `Some(ProcessPriority::High)`.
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
        _ => None,
    }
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
/// When unset, `0`, `off`, `normal`, or an unknown word, performs no OS call at
/// all. Failures from `SetPriorityClass` or `GetPriorityClass` (including under
/// Wine/Proton) are logged and never stop startup.
pub fn apply_once() {
    APPLIED.call_once(|| {
        let primary = std::env::var_os(PRIMARY_VAR);
        let alias = std::env::var_os(ALIAS_VAR);
        let Some(requested) = parse_process_priority(primary.as_deref(), alias.as_deref()) else {
            tracing::info!("process priority: unchanged ({PRIMARY_VAR} off)");
            return;
        };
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
}
