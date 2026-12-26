//! Automatic one-shot D3D12 DRED after a run ends in GPU device removal.
//!
//! Normally `XIAOHU_D3D12_DRED` is off so gameplay pays no breadcrumb or
//! object-naming cost. When a run ends in device removal (`DXGI_ERROR_DEVICE_*`),
//! this module writes a small marker file (`device-removed.marker`) in the
//! Xiaohu data folder. On the next game start (`play` / `run --execute`), the
//! marker is consumed atomically and DRED (breadcrumbs, page-fault tracking,
//! and D3D12 object naming) is enabled once for that run so player reports
//! carry fault breadcrumbs and page-fault addresses.
//!
//! Enabled by default; set `XIAOHU_DRED_AFTER_HANG=0` (alias
//! `VICTORY_DRED_AFTER_HANG=0`) to opt out completely (no marker check, no
//! marker writes, exact pre-existing behavior). An explicit
//! `XIAOHU_D3D12_DRED=0` on a run also keeps DRED off for that run while
//! clearing the stale marker.
//!
//! Not under Wine: vkd3d-proton hands out DRED's settings and takes them, but
//! nothing is behind them, so the names and notes would cost a whole run and
//! say nothing. The marker is cleared and the log names vkd3d-proton's own
//! fault report instead. `XIAOHU_DRED_AFTER_HANG=1`, said, arms it there too.
//!
//! Separately, every device removal also updates a persistent
//! `gpu-hang-seen.marker` in the same folder (count, last reason code, UTC
//! date; never deleted by us). It belongs to the indirect batch clamp
//! (`XIAOHU_INDIRECT_BATCH_CLAMP` unset = on only on a PC that has recorded a
//! GPU hang, `crate::indirect_batch`), so it is written even when
//! `XIAOHU_DRED_AFTER_HANG=0`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

/// Marker file placed directly in Xiaohu's `data_dir` after a device removal.
pub const MARKER_FILE_NAME: &str = "device-removed.marker";

/// Persistent record that this PC has had a GPU device removal (read by the
/// indirect batch clamp's auto mode). Never deleted by us.
pub const HANG_SEEN_FILE_NAME: &str = "gpu-hang-seen.marker";

const ENV_PRIMARY: &str = "XIAOHU_DRED_AFTER_HANG";
const ENV_ALIAS: &str = "VICTORY_DRED_AFTER_HANG";
const ENV_DRED: &str = "XIAOHU_D3D12_DRED";

/// Outcome of resolving `XIAOHU_DRED_AFTER_HANG` at game startup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DredAfterHangOutcome {
    /// Disabled via `XIAOHU_DRED_AFTER_HANG=0` (or `off`/`false`/`no`).
    Disabled,
    /// Enabled, and no previous device-removal marker was present.
    NoMarker,
    /// Enabled, a previous device-removal marker was consumed, and DRED is
    /// armed once for this run.
    ArmedOnce,
    /// Enabled and marker consumed, but `XIAOHU_D3D12_DRED` was explicitly set
    /// off so DRED stays off for this run.
    ClearedExplicitOff,
    /// Enabled and marker consumed, while `XIAOHU_D3D12_DRED` was already set
    /// on explicitly.
    ClearedAlreadyOn,
    /// Enabled and a marker existed, but removing it failed; DRED stays off so
    /// a read-only marker cannot arm DRED permanently.
    MarkerRemoveFailed,
    /// Enabled by default and marker consumed, but under Wine, where DRED has
    /// nothing to say ([`where_dred_is`]): DRED stays off.
    ClearedUnderWine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DredEnvState {
    Unset,
    ExplicitOff,
    ExplicitOn,
}

enum MarkerConsume {
    NotFound,
    FoundAndRemoved,
    Error(std::io::Error),
}

struct RuntimeState {
    enabled: bool,
    auto_dred_armed: bool,
    outcome: DredAfterHangOutcome,
    data_dir: PathBuf,
    /// `gpu-hang-seen.marker` was present at startup (before this run).
    hang_seen: bool,
}

static STATE: OnceLock<RuntimeState> = OnceLock::new();
static MARKER_WRITTEN: AtomicBool = AtomicBool::new(false);
static HANG_SEEN_WRITTEN: AtomicBool = AtomicBool::new(false);

/// Resolves `XIAOHU_DRED_AFTER_HANG` once at game startup, consumes any
/// `device-removed.marker` in `data_dir`, arms one-shot DRED if applicable,
/// and logs the state once.
///
/// Must be called before `host::dred_on()` / D3D12 host creation on actual
/// game launches (`play` / `run --execute`). Non-game subcommands (`config`,
/// `zip-logs`, `preload`, etc.) must not call this so they never consume a
/// pending marker.
pub fn init(data_dir: &Path) -> DredAfterHangOutcome {
    let state = STATE.get_or_init(|| {
        let primary = std::env::var_os(ENV_PRIMARY);
        let alias = std::env::var_os(ENV_ALIAS);
        let dred_env = std::env::var_os(ENV_DRED);
        let (enabled, unrecognized, outcome, remove_err) = evaluate_startup(
            data_dir,
            primary.as_deref(),
            alias.as_deref(),
            dred_env.as_deref(),
        );
        let outcome = where_dred_is(
            outcome,
            crate::host::on_wine(),
            said_on(primary.as_deref(), alias.as_deref()),
        );
        if unrecognized {
            tracing::warn!(
                "{ENV_PRIMARY}: unrecognized switch value, keeping default on; use 1 or 0"
            );
        }
        match outcome {
            DredAfterHangOutcome::Disabled => {
                tracing::info!(
                    on = false,
                    "dred-after-hang: disabled ({ENV_PRIMARY}=0); previous device-removal markers ignored"
                );
            }
            DredAfterHangOutcome::NoMarker => {
                tracing::info!(
                    on = true,
                    armed = false,
                    "dred-after-hang: active ({ENV_PRIMARY}); no previous device-removal marker"
                );
            }
            DredAfterHangOutcome::ArmedOnce => {
                tracing::info!(
                    on = true,
                    armed = true,
                    marker = MARKER_FILE_NAME,
                    "dred-after-hang: previous run ended in device removal; enabling {ENV_DRED} once for this run (opt out with {ENV_PRIMARY}=0)"
                );
            }
            DredAfterHangOutcome::ClearedExplicitOff => {
                tracing::info!(
                    on = true,
                    armed = false,
                    marker = MARKER_FILE_NAME,
                    "dred-after-hang: cleared previous device-removal marker; keeping DRED off (explicit {ENV_DRED}=0)"
                );
            }
            DredAfterHangOutcome::ClearedAlreadyOn => {
                tracing::info!(
                    on = true,
                    armed = false,
                    marker = MARKER_FILE_NAME,
                    "dred-after-hang: cleared previous device-removal marker ({ENV_DRED} already on)"
                );
            }
            DredAfterHangOutcome::ClearedUnderWine => {
                tracing::info!(
                    on = true,
                    armed = false,
                    marker = MARKER_FILE_NAME,
                    "dred-after-hang: the previous run ended in device removal; under Wine this run is not slowed for it, as vkd3d-proton has no {ENV_DRED} data. For its own report start with VKD3D_CONFIG=fault VKD3D_DEBUG=err ({ENV_PRIMARY}=1 arms {ENV_DRED} all the same)"
                );
            }
            DredAfterHangOutcome::MarkerRemoveFailed => {
                if let Some(err) = remove_err {
                    tracing::warn!(
                        on = true,
                        armed = false,
                        marker = MARKER_FILE_NAME,
                        error = %err,
                        "dred-after-hang: could not clear device-removal marker; leaving DRED off"
                    );
                }
            }
        }
        RuntimeState {
            enabled,
            auto_dred_armed: outcome == DredAfterHangOutcome::ArmedOnce,
            outcome,
            data_dir: data_dir.to_path_buf(),
            hang_seen: hang_seen_at(data_dir),
        }
    });
    state.outcome
}

/// The data folder of this run, however it was started. `None` when `init` was
/// not called. (Tests have a folder of their own each.)
#[cfg(not(test))]
pub(crate) fn data_dir() -> Option<&'static Path> {
    STATE.get().map(|s| s.data_dir.as_path())
}

/// Whether this run auto-enabled DRED because the previous run ended in device
/// removal.
pub(crate) fn auto_dred_armed() -> bool {
    STATE.get().is_some_and(|s| s.auto_dred_armed)
}

/// Whether this PC had recorded a GPU device removal before this run
/// (`gpu-hang-seen.marker` in the data folder at startup). `None` when `init`
/// was not called (data folder unknown).
pub(crate) fn hang_seen_before() -> Option<bool> {
    STATE.get().map(|s| s.hang_seen)
}

/// Records that the current run ended in a D3D12 device removal: updates the
/// persistent `gpu-hang-seen.marker` (always, once per process) and, unless
/// `XIAOHU_DRED_AFTER_HANG=0`, writes the one-shot marker so the next game
/// start enables DRED once. No-op when `init` was not called.
pub(crate) fn note_device_removed(reason_hr: Option<u32>) {
    crate::tuner::device_lost();
    crate::indirect_batch::at_removal();
    crate::upload_reserve::at_removal();
    let Some(state) = STATE.get() else {
        return;
    };
    if !HANG_SEEN_WRITTEN.swap(true, Ordering::Relaxed) {
        match write_hang_seen(&state.data_dir, reason_hr, unix_now()) {
            Ok(count) => tracing::info!(
                marker = HANG_SEEN_FILE_NAME,
                count,
                "GPU hang recorded on this PC (the light indirect batch clamp turns on at the next start when XIAOHU_INDIRECT_BATCH_CLAMP is unset)"
            ),
            Err(err) => tracing::warn!(
                marker = HANG_SEEN_FILE_NAME,
                error = %err,
                "could not record the GPU hang"
            ),
        }
    }
    if !state.enabled {
        return;
    }
    if MARKER_WRITTEN.swap(true, Ordering::Relaxed) {
        return;
    }
    match write_marker(&state.data_dir, reason_hr) {
        Ok(()) => {
            tracing::info!(
                marker = MARKER_FILE_NAME,
                "dred-after-hang: wrote device-removal marker so the next start enables {ENV_DRED} once"
            );
        }
        Err(err) => {
            tracing::warn!(
                marker = MARKER_FILE_NAME,
                error = %err,
                "dred-after-hang: could not write device-removal marker"
            );
        }
    }
}

/// Path to the device-removal marker inside `data_dir`.
pub fn marker_path(data_dir: &Path) -> PathBuf {
    data_dir.join(MARKER_FILE_NAME)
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

/// Resolves whether `XIAOHU_DRED_AFTER_HANG` (or its `VICTORY_` alias) is
/// enabled. Returns `(enabled, unrecognized_value)`.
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

/// Whether the player said the switch is on, beside its being on by default.
fn said_on(primary: Option<&OsStr>, alias: Option<&OsStr>) -> bool {
    let said = non_empty_value(primary).or_else(|| non_empty_value(alias)).is_some();
    said && resolve_enabled(primary, alias) == (true, false)
}

/// What [`evaluate_startup`] found, on this system: a run is not armed by
/// itself under Wine (module comment).
fn where_dred_is(outcome: DredAfterHangOutcome, wine: bool, said_on: bool) -> DredAfterHangOutcome {
    match outcome {
        DredAfterHangOutcome::ArmedOnce if wine && !said_on => DredAfterHangOutcome::ClearedUnderWine,
        other => other,
    }
}

fn classify_dred_env(value: Option<&OsStr>) -> DredEnvState {
    let Some(raw) = value else {
        return DredEnvState::Unset;
    };
    let Some(text) = raw.to_str() else {
        // Non-UTF8 is read as off by `xiaohu_core::switch::on`, and counts as
        // explicitly set so auto-DRED does not override it.
        return DredEnvState::ExplicitOff;
    };
    match unquoted_once(text).to_ascii_lowercase().as_str() {
        "" => DredEnvState::Unset,
        "0" | "off" | "false" | "no" => DredEnvState::ExplicitOff,
        _ => DredEnvState::ExplicitOn,
    }
}

fn consume_marker(data_dir: &Path) -> MarkerConsume {
    match std::fs::remove_file(marker_path(data_dir)) {
        Ok(()) => MarkerConsume::FoundAndRemoved,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => MarkerConsume::NotFound,
        Err(e) => MarkerConsume::Error(e),
    }
}

fn evaluate_startup(
    data_dir: &Path,
    after_hang_primary: Option<&OsStr>,
    after_hang_alias: Option<&OsStr>,
    dred_env: Option<&OsStr>,
) -> (bool, bool, DredAfterHangOutcome, Option<std::io::Error>) {
    let (enabled, unrecognized) = resolve_enabled(after_hang_primary, after_hang_alias);
    if !enabled {
        return (false, unrecognized, DredAfterHangOutcome::Disabled, None);
    }
    match consume_marker(data_dir) {
        MarkerConsume::NotFound => (true, unrecognized, DredAfterHangOutcome::NoMarker, None),
        MarkerConsume::Error(err) => (
            true,
            unrecognized,
            DredAfterHangOutcome::MarkerRemoveFailed,
            Some(err),
        ),
        MarkerConsume::FoundAndRemoved => match classify_dred_env(dred_env) {
            DredEnvState::Unset => (true, unrecognized, DredAfterHangOutcome::ArmedOnce, None),
            DredEnvState::ExplicitOff => (
                true,
                unrecognized,
                DredAfterHangOutcome::ClearedExplicitOff,
                None,
            ),
            DredEnvState::ExplicitOn => (
                true,
                unrecognized,
                DredAfterHangOutcome::ClearedAlreadyOn,
                None,
            ),
        },
    }
}

/// Path to the persistent GPU-hang record inside `data_dir`.
pub fn hang_seen_path(data_dir: &Path) -> PathBuf {
    data_dir.join(HANG_SEEN_FILE_NAME)
}

fn hang_seen_at(data_dir: &Path) -> bool {
    hang_seen_path(data_dir).is_file()
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `YYYY-MM-DD` (UTC) of a Unix time (days-to-civil, proleptic Gregorian).
fn utc_date(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Count of hangs in an existing record body (`count=N` line), 0 if absent.
fn hang_seen_count(body: &str) -> u64 {
    body.lines()
        .find_map(|l| l.trim().strip_prefix("count="))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
}

/// Updates the persistent GPU-hang record: count + 1, last reason code, UTC
/// date. Plain ASCII, no paths or names. Returns the new count.
fn write_hang_seen(data_dir: &Path, reason_hr: Option<u32>, unix_secs: u64) -> std::io::Result<u64> {
    std::fs::create_dir_all(data_dir)?;
    let path = hang_seen_path(data_dir);
    let count = std::fs::read_to_string(&path)
        .map(|b| hang_seen_count(&b))
        .unwrap_or(0)
        .saturating_add(1);
    let reason = reason_hr.map_or_else(|| "unknown".to_owned(), |hr| format!("{hr:#010x}"));
    let body = format!("count={count}\nreason={reason}\ndate={}\n", utc_date(unix_secs));
    std::fs::write(path, body.as_bytes())?;
    Ok(count)
}

/// Test hook for `crate::indirect_batch` auto-mode tests: writes a record.
#[cfg(test)]
pub(crate) fn write_hang_seen_for_test(data_dir: &Path) {
    write_hang_seen(data_dir, Some(0x887A_0006), 0).expect("write gpu hang record");
}

/// Writes the device-removal marker into `data_dir` (creating `data_dir` if
/// needed). Contents are plain ASCII with only the removal HRESULT code and no
/// user paths or personal data.
fn write_marker(data_dir: &Path, reason_hr: Option<u32>) -> std::io::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let body = match reason_hr {
        Some(hr) => format!("reason={hr:#010x}\n"),
        None => "reason=unknown\n".to_owned(),
    };
    std::fs::write(marker_path(data_dir), body.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(s: &str) -> Option<&OsStr> {
        Some(OsStr::new(s))
    }

    #[test]
    fn normal_run_without_marker_leaves_dred_off_and_does_not_create_data_dir() {
        let home = xiaohu_core::test_home::TestHome::new("dred_after_hang_no_marker");
        let data_dir = home.data_dir();
        assert!(!data_dir.exists());

        let (enabled, unrecognized, outcome, err) = evaluate_startup(&data_dir, None, None, None);
        assert!(enabled);
        assert!(!unrecognized);
        assert_eq!(outcome, DredAfterHangOutcome::NoMarker);
        assert!(err.is_none());
        assert!(!data_dir.exists(), "startup check must not create data_dir");
    }

    #[test]
    fn marker_enables_dred_once_then_clears_for_subsequent_run() {
        let home = xiaohu_core::test_home::TestHome::new("dred_after_hang_once");
        let data_dir = home.data_dir();
        let path = marker_path(&data_dir);
        xiaohu_core::test_home::assert_safe_write_path(&path, "device-removal marker");

        // Run 1 ended in device removal (DXGI_ERROR_DEVICE_HUNG).
        write_marker(&data_dir, Some(0x887A_0006)).expect("write marker");
        assert!(path.is_file());
        let body = std::fs::read_to_string(&path).expect("read marker");
        assert_eq!(body, "reason=0x887a0006\n");

        // Run 2 consumes the marker and arms DRED once.
        let (enabled, unrecognized, outcome, err) = evaluate_startup(&data_dir, None, None, None);
        assert!(enabled);
        assert!(!unrecognized);
        assert_eq!(outcome, DredAfterHangOutcome::ArmedOnce);
        assert!(err.is_none());
        assert!(!path.exists(), "marker must be removed when consumed");

        // Run 3 (after Run 2 finished cleanly) sees no marker -> DRED stays off.
        let (enabled, _, outcome, _) = evaluate_startup(&data_dir, None, None, None);
        assert!(enabled);
        assert_eq!(outcome, DredAfterHangOutcome::NoMarker);
    }

    #[test]
    fn repeated_device_removal_rearms_marker_for_next_run() {
        let home = xiaohu_core::test_home::TestHome::new("dred_after_hang_repeat");
        let data_dir = home.data_dir();
        let path = marker_path(&data_dir);
        xiaohu_core::test_home::assert_safe_write_path(&path, "device-removal marker");

        write_marker(&data_dir, Some(0x887A_0005)).expect("write marker 1");
        let (_, _, outcome, _) = evaluate_startup(&data_dir, None, None, None);
        assert_eq!(outcome, DredAfterHangOutcome::ArmedOnce);
        assert!(!path.exists());

        // Run 2 also ended in device removal -> writes fresh marker.
        write_marker(&data_dir, None).expect("write marker 2");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read marker 2"),
            "reason=unknown\n"
        );

        let (_, _, outcome, _) = evaluate_startup(&data_dir, None, None, None);
        assert_eq!(outcome, DredAfterHangOutcome::ArmedOnce);
        assert!(!path.exists());
    }

    #[test]
    fn opt_out_disables_feature_and_leaves_marker_untouched() {
        let home = xiaohu_core::test_home::TestHome::new("dred_after_hang_opt_out");
        let data_dir = home.data_dir();
        let path = marker_path(&data_dir);
        xiaohu_core::test_home::assert_safe_write_path(&path, "device-removal marker");
        write_marker(&data_dir, Some(0x887A_0006)).expect("write marker");

        for off_word in ["0", " 0 ", "\"0\"", "off", "OFF", "false", "No", "\"off\""] {
            let (enabled, unrecognized, outcome, _) =
                evaluate_startup(&data_dir, os(off_word), None, None);
            assert!(!enabled, "primary={off_word:?} must disable");
            assert!(!unrecognized, "primary={off_word:?} must be recognized");
            assert_eq!(outcome, DredAfterHangOutcome::Disabled);
            assert!(path.is_file(), "opt-out must not touch existing marker");

            let (enabled, unrecognized, outcome, _) =
                evaluate_startup(&data_dir, None, os(off_word), None);
            assert!(!enabled, "alias={off_word:?} must disable");
            assert!(!unrecognized, "alias={off_word:?} must be recognized");
            assert_eq!(outcome, DredAfterHangOutcome::Disabled);
            assert!(path.is_file(), "alias opt-out must not touch existing marker");
        }
    }

    #[test]
    fn hang_seen_record_counts_up_and_holds_only_count_reason_and_date() {
        let home = xiaohu_core::test_home::TestHome::new("dred_after_hang_hang_seen");
        let data_dir = home.data_dir();
        let path = hang_seen_path(&data_dir);
        xiaohu_core::test_home::assert_safe_write_path(&path, "gpu hang record");
        assert!(!hang_seen_at(&data_dir));

        // 2026-12-13 12:00:00 UTC.
        assert_eq!(write_hang_seen(&data_dir, Some(0x887A_0006), 1_797_163_200).unwrap(), 1);
        assert!(hang_seen_at(&data_dir));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "count=1\nreason=0x887a0006\ndate=2026-12-13\n"
        );
        assert_eq!(write_hang_seen(&data_dir, None, 1_797_163_200 + 86_400).unwrap(), 2);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "count=2\nreason=unknown\ndate=2026-12-14\n"
        );

        // Startup (and the one-shot DRED marker) never removes it.
        let _ = evaluate_startup(&data_dir, None, None, None);
        let _ = evaluate_startup(&data_dir, os("0"), None, None);
        assert!(hang_seen_at(&data_dir), "the hang record is never deleted by us");

        // A record with a body we do not know still counts as seen.
        std::fs::write(&path, b"garbage").unwrap();
        assert!(hang_seen_at(&data_dir));
        assert_eq!(write_hang_seen(&data_dir, None, 0).unwrap(), 1);
    }

    #[test]
    fn under_wine_a_hang_arms_nothing_unless_the_player_says_so() {
        use DredAfterHangOutcome::*;
        let home = xiaohu_core::test_home::TestHome::new("dred_after_hang_wine");
        let data_dir = home.data_dir();
        xiaohu_core::test_home::assert_safe_write_path(&marker_path(&data_dir), "device-removal marker");
        for (primary, alias, wine, expected) in [
            (None, None, false, ArmedOnce),
            (None, None, true, ClearedUnderWine),
            (os("banana"), None, true, ClearedUnderWine),
            (os("1"), None, true, ArmedOnce),
            (None, os("on"), true, ArmedOnce),
        ] {
            write_marker(&data_dir, Some(0x887A_0006)).expect("write marker");
            let (enabled, _, found, _) = evaluate_startup(&data_dir, primary, alias, None);
            assert!(enabled);
            assert_eq!(where_dred_is(found, wine, said_on(primary, alias)), expected, "{primary:?} {alias:?} {wine}");
            assert!(!marker_path(&data_dir).exists(), "the marker is consumed either way");
        }
        for other in [Disabled, NoMarker, ClearedExplicitOff, ClearedAlreadyOn, MarkerRemoveFailed] {
            assert_eq!(where_dred_is(other, true, false), other);
        }
    }

    #[test]
    fn utc_date_known_days() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(951_782_400), "2000-02-29");
        assert_eq!(utc_date(1_797_163_200), "2026-12-13");
    }

    #[test]
    fn primary_switch_overrides_alias_in_both_directions() {
        assert_eq!(resolve_enabled(os("1"), os("0")), (true, false));
        assert_eq!(resolve_enabled(os("0"), os("1")), (false, false));
        assert_eq!(resolve_enabled(os(""), os("0")), (false, false));
        assert_eq!(resolve_enabled(os("   "), os("0")), (false, false));
        assert_eq!(resolve_enabled(os("\"1\""), os("0")), (true, false));
        assert_eq!(resolve_enabled(os("banana"), None), (true, true));
    }

    #[test]
    fn explicit_dred_env_wins_over_marker_and_clears_it() {
        let home = xiaohu_core::test_home::TestHome::new("dred_after_hang_explicit_dred");
        let data_dir = home.data_dir();
        let path = marker_path(&data_dir);
        xiaohu_core::test_home::assert_safe_write_path(&path, "device-removal marker");

        // Explicit XIAOHU_D3D12_DRED=0 keeps DRED off and consumes the marker.
        for off_word in ["0", " 0 ", "\"0\"", "off", "false", "no"] {
            write_marker(&data_dir, Some(0x887A_0006)).expect("write marker");
            let (enabled, _, outcome, _) = evaluate_startup(&data_dir, None, None, os(off_word));
            assert!(enabled);
            assert_eq!(
                outcome,
                DredAfterHangOutcome::ClearedExplicitOff,
                "explicit DRED={off_word:?} must keep DRED off"
            );
            assert!(!path.exists(), "marker must be cleared");
        }

        // Explicit XIAOHU_D3D12_DRED=1 (or on) clears marker without arming auto-DRED.
        for on_word in ["1", "on", "true", "yes", "banana"] {
            write_marker(&data_dir, Some(0x887A_0006)).expect("write marker");
            let (enabled, _, outcome, _) = evaluate_startup(&data_dir, None, None, os(on_word));
            assert!(enabled);
            assert_eq!(
                outcome,
                DredAfterHangOutcome::ClearedAlreadyOn,
                "explicit DRED={on_word:?} must report ClearedAlreadyOn"
            );
            assert!(!path.exists(), "marker must be cleared");
        }

        // Blank XIAOHU_D3D12_DRED="" counts as unset -> marker arms DRED once.
        for blank in ["", "   ", "\"\""] {
            write_marker(&data_dir, Some(0x887A_0006)).expect("write marker");
            let (enabled, _, outcome, _) = evaluate_startup(&data_dir, None, None, os(blank));
            assert!(enabled);
            assert_eq!(
                outcome,
                DredAfterHangOutcome::ArmedOnce,
                "blank DRED={blank:?} must count as unset"
            );
            assert!(!path.exists(), "marker must be cleared");
        }
    }
}
