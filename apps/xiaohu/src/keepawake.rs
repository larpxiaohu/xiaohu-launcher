//! Keep Windows from turning off the display or entering idle sleep while the
//! game runs.
//!
//! Windows ignores XInput and raw HID gamepad activity when tracking display
//! and system idle timers, so controller players can hit monitor sleep (and
//! lose HDR swapchain recovery) mid-session. While a title is executing, we
//! hold `SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED |
//! ES_SYSTEM_REQUIRED)` on the launcher's main thread and clear it with
//! `SetThreadExecutionState(ES_CONTINUOUS)` when the title exits.
//!
//! Enabled by default; set `XIAOHU_KEEP_AWAKE=0` (alias `VICTORY_KEEP_AWAKE=0`,
//! or `off`/`false`/`no`) to leave Windows power/display timers completely
//! untouched.

use std::ffi::OsStr;
use std::marker::PhantomData;
use std::sync::{Once, OnceLock};

const ENV_PRIMARY: &str = "XIAOHU_KEEP_AWAKE";
const ENV_ALIAS: &str = "VICTORY_KEEP_AWAKE";

#[cfg(windows)]
const CLEAR_FLAGS: u32 = windows_sys::Win32::System::Power::ES_CONTINUOUS;
#[cfg(windows)]
const ACTIVE_FLAGS: u32 = windows_sys::Win32::System::Power::ES_CONTINUOUS
    | windows_sys::Win32::System::Power::ES_DISPLAY_REQUIRED
    | windows_sys::Win32::System::Power::ES_SYSTEM_REQUIRED;

#[cfg(not(windows))]
const CLEAR_FLAGS: u32 = 0x8000_0000;
#[cfg(not(windows))]
const ACTIVE_FLAGS: u32 = 0x8000_0000 | 0x0000_0002 | 0x0000_0001;

trait ExecutionStateApi {
    fn set(&mut self, flags: u32) -> u32;
}

struct SystemPower;

impl ExecutionStateApi for SystemPower {
    fn set(&mut self, flags: u32) -> u32 {
        #[cfg(windows)]
        {
            // SAFETY: `SetThreadExecutionState` takes only a bitmask flag value
            // and applies to the calling thread with no pointer preconditions.
            unsafe { windows_sys::Win32::System::Power::SetThreadExecutionState(flags) }
        }
        #[cfg(not(windows))]
        {
            let _ = flags;
            0
        }
    }
}

struct InnerGuard<A: ExecutionStateApi> {
    api: A,
    active: bool,
    // `SetThreadExecutionState` is per-thread, so acquiring and clearing the
    // flags must happen on the same thread.
    _not_send: PhantomData<*const ()>,
}

impl<A: ExecutionStateApi> InnerGuard<A> {
    fn acquire(enabled: bool, mut api: A) -> Self {
        if !enabled {
            return Self {
                api,
                active: false,
                _not_send: PhantomData,
            };
        }
        let prev = api.set(ACTIVE_FLAGS);
        Self {
            api,
            active: prev != 0,
            _not_send: PhantomData,
        }
    }
}

impl<A: ExecutionStateApi> Drop for InnerGuard<A> {
    fn drop(&mut self) {
        if self.active {
            let prev = self.api.set(CLEAR_FLAGS);
            if prev == 0 {
                tracing::warn!("keep-awake: failed to clear thread execution state on exit");
            } else {
                tracing::debug!("keep-awake: cleared thread execution state on exit");
            }
            self.active = false;
        }
    }
}

/// RAII guard that holds Windows awake (`ES_CONTINUOUS | ES_DISPLAY_REQUIRED |
/// ES_SYSTEM_REQUIRED`) until dropped, then clears it (`ES_CONTINUOUS`).
///
/// `!Send` by design because `SetThreadExecutionState` is per-thread.
#[must_use = "keep the guard alive for the duration of the game run"]
pub struct KeepAwakeGuard {
    _inner: InnerGuard<SystemPower>,
}

fn unquoted_once(value: &str) -> &str {
    let value = value.trim();
    value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .map_or(value, str::trim)
}

fn non_empty_value(value: Option<&OsStr>) -> Option<&OsStr> {
    let raw = value?;
    match raw.to_str() {
        Some(text) if unquoted_once(text).is_empty() => None,
        _ => Some(raw),
    }
}

/// Resolves whether `XIAOHU_KEEP_AWAKE` (or its `VICTORY_` alias) is enabled.
/// Returns `(enabled, unrecognized_value)`.
fn resolve_enabled(primary: Option<&OsStr>, alias: Option<&OsStr>) -> (bool, bool) {
    let chosen = non_empty_value(primary).or_else(|| non_empty_value(alias));
    let Some(raw) = chosen else {
        return (true, false);
    };
    let Some(text) = raw.to_str() else {
        return (true, true);
    };
    match unquoted_once(text).to_ascii_lowercase().as_str() {
        "" | "1" | "on" | "true" | "yes" => (true, false),
        "0" | "off" | "false" | "no" => (false, false),
        _ => (true, true),
    }
}

/// Reads `XIAOHU_KEEP_AWAKE` / `VICTORY_KEEP_AWAKE` once at startup.
fn enabled_once() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let primary = std::env::var_os(ENV_PRIMARY);
        let alias = std::env::var_os(ENV_ALIAS);
        let (enabled, unrecognized) = resolve_enabled(primary.as_deref(), alias.as_deref());
        if unrecognized {
            tracing::warn!(
                "{ENV_PRIMARY}: unrecognized switch value, keeping default on; use 1 or 0"
            );
        }
        enabled
    })
}

/// Engages keep-awake for the duration of the returned guard (when enabled) and
/// logs the switch state once.
///
/// Must be called on the thread that stays alive until the title exits (for
/// example `run::run`, before `spawn_main`), and dropped on that same thread.
/// When `XIAOHU_KEEP_AWAKE=0` (or `VICTORY_KEEP_AWAKE=0`), `SetThreadExecutionState`
/// is never called.
pub fn start() -> KeepAwakeGuard {
    let enabled = enabled_once();
    #[cfg(windows)]
    let guard = InnerGuard::acquire(enabled, SystemPower);
    #[cfg(not(windows))]
    let guard = InnerGuard::acquire(false, SystemPower);

    static LOGGED: Once = Once::new();
    LOGGED.call_once(|| {
        if !enabled {
            tracing::info!(
                on = false,
                "keep-awake: disabled ({ENV_PRIMARY}=0); Windows sleep and display idle timers unchanged"
            );
        } else if cfg!(not(windows)) {
            tracing::info!(
                on = false,
                "keep-awake: inactive on non-Windows host ({ENV_PRIMARY})"
            );
        } else if guard.active {
            tracing::info!(
                on = true,
                "keep-awake: active ({ENV_PRIMARY}); preventing display and system idle sleep while running ({ENV_PRIMARY}=0 to disable)"
            );
        } else {
            tracing::warn!(
                on = false,
                "keep-awake: SetThreadExecutionState failed; Windows sleep and display idle timers unchanged"
            );
        }
    });

    KeepAwakeGuard { _inner: guard }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::ffi::OsStr;
    use std::rc::Rc;

    use super::{
        ACTIVE_FLAGS, CLEAR_FLAGS, ExecutionStateApi, InnerGuard, resolve_enabled,
    };

    struct MockPower {
        calls: Rc<RefCell<Vec<u32>>>,
        next_return: u32,
    }

    impl ExecutionStateApi for MockPower {
        fn set(&mut self, flags: u32) -> u32 {
            self.calls.borrow_mut().push(flags);
            self.next_return
        }
    }

    #[test]
    fn switch_defaults_on_and_honors_primary_and_alias() {
        let resolve = |p: Option<&str>, a: Option<&str>| {
            resolve_enabled(p.map(OsStr::new), a.map(OsStr::new))
        };

        // Unset / blank -> default ON.
        assert_eq!(resolve(None, None), (true, false));
        assert_eq!(resolve(Some(""), None), (true, false));
        assert_eq!(resolve(Some("   "), Some(" \"\" ")), (true, false));

        // Explicit ON words.
        for word in ["1", "on", "ON", "true", "yes", " 1 ", "\"1\"", "\"on\""] {
            assert_eq!(resolve(Some(word), None), (true, false), "primary={word:?}");
        }

        // Explicit OFF words (primary and alias).
        for word in [
            "0",
            "off",
            "OFF",
            "false",
            "no",
            " 0 ",
            "0\r",
            "\"0\"",
            "\"off\"",
        ] {
            assert_eq!(resolve(Some(word), None), (false, false), "primary={word:?}");
            assert_eq!(resolve(None, Some(word)), (false, false), "alias={word:?}");
            assert_eq!(
                resolve(Some("  "), Some(word)),
                (false, false),
                "blank primary + alias={word:?}"
            );
        }

        // Primary takes precedence over alias in both directions.
        assert_eq!(resolve(Some("1"), Some("0")), (true, false));
        assert_eq!(resolve(Some("0"), Some("1")), (false, false));

        // Unrecognized words warn and keep default ON.
        for word in ["2", "maybe", "\"\"0\"\"", "\"0"] {
            assert_eq!(resolve(Some(word), None), (true, true), "bad={word:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn non_utf16_switch_value_keeps_default_on_with_warning() {
        use std::os::windows::ffi::OsStringExt;
        let bad = std::ffi::OsString::from_wide(&[0x30, 0xD800]);
        assert_eq!(resolve_enabled(Some(&bad), None), (true, true));
    }

    #[test]
    fn guard_acquires_continuous_display_and_system_and_clears_on_drop() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        {
            let guard = InnerGuard::acquire(
                true,
                MockPower {
                    calls: Rc::clone(&calls),
                    next_return: CLEAR_FLAGS,
                },
            );
            assert!(guard.active);
            assert_eq!(*calls.borrow(), vec![ACTIVE_FLAGS]);
        }
        assert_eq!(*calls.borrow(), vec![ACTIVE_FLAGS, CLEAR_FLAGS]);
    }

    #[test]
    fn disabled_guard_never_calls_set_thread_execution_state() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        {
            let guard = InnerGuard::acquire(
                false,
                MockPower {
                    calls: Rc::clone(&calls),
                    next_return: CLEAR_FLAGS,
                },
            );
            assert!(!guard.active);
            assert!(calls.borrow().is_empty());
        }
        assert!(calls.borrow().is_empty());
    }

    #[test]
    fn failed_acquire_does_not_clear_on_drop() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        {
            let guard = InnerGuard::acquire(
                true,
                MockPower {
                    calls: Rc::clone(&calls),
                    next_return: 0,
                },
            );
            assert!(!guard.active);
            assert_eq!(*calls.borrow(), vec![ACTIVE_FLAGS]);
        }
        assert_eq!(*calls.borrow(), vec![ACTIVE_FLAGS]);
    }

    #[cfg(windows)]
    #[test]
    fn windows_flag_constants_and_win32_round_trip() {
        use windows_sys::Win32::System::Power::{
            ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
        };

        assert_eq!(CLEAR_FLAGS, ES_CONTINUOUS);
        assert_eq!(
            ACTIVE_FLAGS,
            ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED
        );

        // Run on a dedicated thread so the test runner's thread state is never touched.
        std::thread::spawn(|| {
            // Disabled path leaves thread state untouched.
            let off_guard = InnerGuard::acquire(false, super::SystemPower);
            assert!(!off_guard.active);
            drop(off_guard);
            let before = unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
            assert_eq!(before & (ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED), 0);

            // Enabled path sets continuous display + system required and clears on drop.
            {
                let guard = InnerGuard::acquire(true, super::SystemPower);
                assert!(guard.active);
                let during = unsafe { SetThreadExecutionState(ACTIVE_FLAGS) };
                assert_eq!(
                    during & ACTIVE_FLAGS,
                    ACTIVE_FLAGS,
                    "expected ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED while active, got {during:#x}"
                );
            }
            let after = unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
            assert_eq!(
                after & (ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED),
                0,
                "expected display/system required flags cleared on drop, got {after:#x}"
            );
        })
        .join()
        .expect("keepawake Win32 thread panicked");
    }
}
