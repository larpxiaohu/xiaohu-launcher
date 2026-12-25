//! Launch-token gate for title startup (`run --execute` and `play`).
//!
//! Starting `victory.exe` directly from a third-party launcher bypasses our
//! launcher scripts (card/RAM profiles, upscaler and frame-generation routing,
//! and shader preparation). This gate allows title execution only when our own
//! launcher scripts set `XIAOHU_LAUNCHED_BY=xiaohu-launcher` in the process
//! environment, or when an explicit direct-start override (`--direct` or
//! `XIAOHU_ALLOW_DIRECT_START=1`) is given. Non-game subcommands are never gated.
//!
//! Under Wine or Proton those scripts do not run, so the start is let through and
//! [`crate::wine_start`] chooses what they would have (`XIAOHU_WINE_START=0`:
//! refused there as everywhere).

use std::io::Write as _;

/// Environment variable set by our launcher scripts to identify an authorized launch.
pub const LAUNCH_TOKEN_ENV: &str = "XIAOHU_LAUNCHED_BY";
/// Expected value of [`LAUNCH_TOKEN_ENV`].
pub const EXPECTED_LAUNCH_TOKEN: &str = "xiaohu-launcher";
/// Environment override that skips the launch gate for tooling and advanced users.
pub const ALLOW_DIRECT_ENV: &str = "XIAOHU_ALLOW_DIRECT_START";
/// Legacy alias for [`ALLOW_DIRECT_ENV`].
pub const ALLOW_DIRECT_ALIAS_ENV: &str = "VICTORY_ALLOW_DIRECT_START";

/// Whether a start under Wine goes without the launcher (default on).
pub const WINE_START_ENV: &str = "XIAOHU_WINE_START";
/// Alias for [`WINE_START_ENV`].
pub const WINE_START_ALIAS_ENV: &str = "VICTORY_WINE_START";

/// Distinct process exit code when title startup is refused by the launch gate.
pub const EXIT_CODE: i32 = 77;

/// Title of the Windows message box shown on refusal.
pub const REFUSAL_TITLE: &str = "Xiaohu";
/// Message written to the log, stdout, and the Windows message box on refusal.
pub const REFUSAL_MESSAGE: &str = "Please start Xiaohu with Xiaohu-Launcher.cmd (or PLAY_FRAMEGEN.cmd) in its folder. Other launchers skip settings this build needs, and the game will not run correctly with them.";

/// The same under Wine, where there is no launcher to send the player to.
pub const WINE_REFUSAL_MESSAGE: &str = "Xiaohu's launcher does not run under Wine, and XIAOHU_WINE_START=0 asks for it. Take that setting out, or start victory.exe play with --direct.";

fn refusal_message(wine: bool) -> &'static str {
    if wine { WINE_REFUSAL_MESSAGE } else { REFUSAL_MESSAGE }
}

/// Outcome of the startup launch gate check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchGateDecision {
    /// Subcommand does not start the title (e.g. `translate`, `preload`, `run` without `--execute`).
    NotGameCommand,
    /// Authorized by `XIAOHU_LAUNCHED_BY=xiaohu-launcher` in the process environment.
    AllowedByLauncherToken,
    /// Explicitly bypassed via `--direct`.
    AllowedByDirectFlag,
    /// Explicitly bypassed via `XIAOHU_ALLOW_DIRECT_START=1` / `VICTORY_ALLOW_DIRECT_START=1`.
    AllowedByDirectEnv,
    /// Under Wine, where the launcher does not run: with [`crate::wine_start`]'s choices.
    AllowedOnWine,
    /// Blocked: title startup requested without launcher token or direct override.
    Refused,
}

impl LaunchGateDecision {
    pub const fn is_allowed(self) -> bool {
        !matches!(self, Self::Refused)
    }
}

pub(crate) fn is_truthy(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "on" | "true" | "yes"
    )
}

/// Pure launch-gate decision function.
pub fn decide(
    starts_title: bool,
    direct_flag: bool,
    launched_by_process_env: Option<&str>,
    allow_direct_env: Option<&str>,
    allow_direct_alias_env: Option<&str>,
) -> LaunchGateDecision {
    if !starts_title {
        return LaunchGateDecision::NotGameCommand;
    }
    if direct_flag {
        return LaunchGateDecision::AllowedByDirectFlag;
    }
    if launched_by_process_env
        .is_some_and(|v| v.trim().eq_ignore_ascii_case(EXPECTED_LAUNCH_TOKEN))
    {
        return LaunchGateDecision::AllowedByLauncherToken;
    }
    if allow_direct_env.is_some_and(is_truthy) || allow_direct_alias_env.is_some_and(is_truthy) {
        return LaunchGateDecision::AllowedByDirectEnv;
    }
    LaunchGateDecision::Refused
}

/// [`decide`]'s answer where a start without the launcher is let through (`wine_start`): only
/// what would be refused changes.
fn let_through(decision: LaunchGateDecision, wine_start: bool) -> LaunchGateDecision {
    match decision {
        LaunchGateDecision::Refused if wine_start => LaunchGateDecision::AllowedOnWine,
        other => other,
    }
}

fn wine_start() -> bool {
    xiaohu_gpu::on_wine()
        && xiaohu_core::switch::asked_either(WINE_START_ENV, WINE_START_ALIAS_ENV).unwrap_or(true)
}

/// Evaluates the gate against the current process environment and settings report.
///
/// `XIAOHU_LAUNCHED_BY` must originate from the process environment (not from
/// `victory-settings.txt`), whereas `XIAOHU_ALLOW_DIRECT_START` / `--direct`
/// honors process env, `--set`, or settings file.
pub fn check(
    starts_title: bool,
    direct_flag: bool,
    settings_report: &xiaohu_core::config::SettingsLoadReport,
) -> LaunchGateDecision {
    let launched_by = settings_report
        .explicit_env_keys
        .contains(LAUNCH_TOKEN_ENV)
        .then(|| std::env::var(LAUNCH_TOKEN_ENV).ok())
        .flatten();
    let allow_direct = std::env::var(ALLOW_DIRECT_ENV).ok();
    let allow_direct_alias = std::env::var(ALLOW_DIRECT_ALIAS_ENV).ok();
    let decision = decide(
        starts_title,
        direct_flag,
        launched_by.as_deref(),
        allow_direct.as_deref(),
        allow_direct_alias.as_deref(),
    );
    let_through(decision, wine_start())
}

/// Logs the refusal line, writes it to stdout, shows a Windows message box, and
/// exits with [`EXIT_CODE`].
pub fn refuse_and_exit() -> ! {
    let message = refusal_message(xiaohu_gpu::on_wine());
    tracing::error!(exit_code = EXIT_CODE, "{message}");
    xiaohu_core::logging::flush();
    crate::outln!("{message}");
    let _ = std::io::stdout().flush();
    show_message_box(message);
    std::process::exit(EXIT_CODE);
}

/// Says to the player why the game does not start, and waits for the answer.
#[cfg(windows)]
pub(crate) fn show_message_box(message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MessageBoxW,
    };

    let title: Vec<u16> = REFUSAL_TITLE.encode_utf16().chain(Some(0)).collect();
    let body: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `body` and `title` are NUL-terminated UTF-16 slices live across the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONWARNING | MB_SETFOREGROUND,
        );
    }
}

#[cfg(not(windows))]
pub(crate) fn show_message_box(_message: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_game_commands_are_never_blocked() {
        assert_eq!(
            decide(false, false, None, None, None),
            LaunchGateDecision::NotGameCommand
        );
        assert!(decide(false, false, None, None, None).is_allowed());
        assert_eq!(
            decide(false, false, Some("other-launcher"), Some("0"), None),
            LaunchGateDecision::NotGameCommand
        );
    }

    #[test]
    fn game_start_refused_without_token_or_escape_hatch() {
        assert_eq!(
            decide(true, false, None, None, None),
            LaunchGateDecision::Refused
        );
        assert!(!decide(true, false, None, None, None).is_allowed());
        for bad_token in ["", "   ", "other", "custom-runner", "xiaohu"] {
            assert_eq!(
                decide(true, false, Some(bad_token), None, None),
                LaunchGateDecision::Refused,
                "token {bad_token:?} must be refused"
            );
        }
        for falsy in ["", "0", "off", "false", "no", "maybe"] {
            assert_eq!(
                decide(true, false, None, Some(falsy), None),
                LaunchGateDecision::Refused,
                "allow_direct={falsy:?} must be refused"
            );
        }
    }

    #[test]
    fn game_start_allowed_with_launcher_token() {
        for valid in ["xiaohu-launcher", "  xiaohu-launcher  ", "XIAOHU-LAUNCHER"] {
            assert_eq!(
                decide(true, false, Some(valid), None, None),
                LaunchGateDecision::AllowedByLauncherToken,
                "token {valid:?} should be accepted"
            );
        }
    }

    #[test]
    fn game_start_allowed_with_direct_flag_or_env_escape_hatch() {
        assert_eq!(
            decide(true, true, None, None, None),
            LaunchGateDecision::AllowedByDirectFlag
        );
        for truthy in ["1", " 1 ", "on", "true", "YES"] {
            assert_eq!(
                decide(true, false, None, Some(truthy), None),
                LaunchGateDecision::AllowedByDirectEnv,
                "XIAOHU_ALLOW_DIRECT_START={truthy:?} should allow direct start"
            );
            assert_eq!(
                decide(true, false, None, None, Some(truthy)),
                LaunchGateDecision::AllowedByDirectEnv,
                "VICTORY_ALLOW_DIRECT_START={truthy:?} should allow direct start"
            );
        }
    }

    #[test]
    fn under_wine_only_a_refused_start_is_let_through() {
        use LaunchGateDecision::*;
        assert!(AllowedOnWine.is_allowed());
        assert_eq!(let_through(decide(true, false, None, None, None), true), AllowedOnWine);
        assert_eq!(let_through(decide(true, false, None, None, None), false), Refused);
        // A start that was let through before stays what it was, and gets no choices of ours.
        for (direct, token, expected) in [
            (true, None, AllowedByDirectFlag),
            (false, Some(EXPECTED_LAUNCH_TOKEN), AllowedByLauncherToken),
        ] {
            assert_eq!(let_through(decide(true, direct, token, None, None), true), expected);
        }
        assert_eq!(let_through(decide(true, false, None, Some("1"), None), true), AllowedByDirectEnv);
        assert_eq!(let_through(decide(false, false, None, None, None), true), NotGameCommand);
        assert_eq!(refusal_message(false), REFUSAL_MESSAGE);
        assert!(refusal_message(true).contains("--direct"));
    }

    #[test]
    fn refusal_copy_and_exit_code_are_distinct_and_clear() {
        assert_eq!(REFUSAL_TITLE, "Xiaohu");
        assert!(REFUSAL_MESSAGE.contains("Xiaohu-Launcher.cmd"));
        assert!(REFUSAL_MESSAGE.contains("PLAY_FRAMEGEN.cmd"));
        assert_ne!(EXIT_CODE, 0);
        assert_ne!(EXIT_CODE, 1);
        assert_ne!(EXIT_CODE, 2);
        assert_ne!(EXIT_CODE, 78);
        assert_ne!(EXIT_CODE, 130);
    }
}
