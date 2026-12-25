//! Microsoft's Agility SDK runtime for the host device.
//!
//! The D3D12 loader reads two data exports of the program,
//! `D3D12SDKVersion` and `D3D12SDKPath`, and loads that version's
//! `D3D12Core.dll` (and `d3d12SDKLayers.dll`, the debug layer of the same
//! version) from the path, relative to the program, in place of the
//! system's. `build.rs` exports them. The layer needs it for buffer views
//! by byte offset (`xiaohu_gpu` `byteviews`): the system's runtime of
//! Windows 11 24H2 has no `ID3D12Device15`.
//!
//! With the exports and no such folder the loader makes no device, so the
//! two files (the package `Microsoft.Direct3D.D3D12` on nuget.org, its
//! `build/native/bin/x64`; both redistributable) go into `D3D12\` beside
//! `victory.exe`. vkd3d-proton reads neither export.

use std::sync::atomic::{AtomicU32, Ordering};

/// The version of the runtime in `D3D12\` (`D3D12_SDK_VERSION` of package
/// 1.620.2), or what [`choose`] puts in its place before Direct3D 12 is
/// loaded. (An atomic: the same bytes as a `u32`, in memory that can be
/// written.)
#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKVersion: AtomicU32 = AtomicU32::new(620);

/// Windows reads [`D3D12SDKVersion`] when `d3d12.dll` is loaded; `build.rs`
/// has that load wait for its first use, so this, first thing in `main`,
/// sets the version Windows reads:
///
/// - `XIAOHU_AGILITY=0`: Windows' own runtime (System32's `D3D12Core.dll`,
///   by the version it exports), so a device removal that goes with the
///   Agility SDK's runtime can be told from one that does not. Buffer views
///   are then made by element (that runtime has no `ID3D12Device15`).
/// - no `D3D12\D3D12Core.dll` beside the program, or one that is cut short
///   or for another machine: Windows' own, in place of a loader that makes no
///   device.
/// - a `D3D12Core.dll` there of another version than 620: that version
///   (asking for 620 of a 1.618 or 1.614 file makes Windows refuse
///   Direct3D 12 altogether, 0x887E0003).
pub fn choose() {
    let (version, why, own) = if asks_for_windows_own(|name| std::env::var(name).ok()) {
        (os_runtime(xiaohu_core::agility::system_runtime()), "XIAOHU_AGILITY=0", true)
    } else {
        let core =
            std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("D3D12").join("D3D12Core.dll")));
        let bytes = core.and_then(|c| std::fs::read(c).ok());
        match bytes.as_deref().map(xiaohu_core::agility::usable_agility_version) {
            Some(Some(620)) => return,
            Some(Some(v)) => (v, "the version of D3D12\\D3D12Core.dll", false),
            none => {
                let why = match none {
                    None => "no D3D12\\D3D12Core.dll beside xiaohu.exe",
                    _ => "D3D12\\D3D12Core.dll is no Agility SDK runtime this program can load",
                };
                (os_runtime(xiaohu_core::agility::system_runtime()), why, true)
            }
        }
    };
    D3D12SDKVersion.store(version, Ordering::Relaxed);
    eprintln!("D3D12 runtime: asking Windows for SDK version {version} ({why})");
    if own && too_old_for_the_game(version) {
        eprintln!(
            "D3D12 runtime: the Direct3D 12 of this Windows is too old for the game. It needs Microsoft's newer one: \
             run Get-D3D12.cmd in the program's folder, and leave XIAOHU_AGILITY unset"
        );
    }
}

/// Whether the player asked for Windows' own runtime: `0`, `off` or `system`
/// in `XIAOHU_AGILITY`, or in `VICTORY_AGILITY` where that is unset or blank.
fn asks_for_windows_own(env: impl Fn(&str) -> Option<String>) -> bool {
    ["XIAOHU_AGILITY", "VICTORY_AGILITY"]
        .into_iter()
        .filter_map(env)
        .find(|v| !v.trim().is_empty())
        .is_some_and(|v| xiaohu_core::switch::match_word(&v, &["0", "off", "system"]).is_some())
}

/// Whether Windows' own runtime of `version` lacks the enhanced barriers the
/// game is drawn with: they came with the runtimes of 1.6xx, and Windows 10's
/// own is of the single digits. 0 is one that could not be read (Wine's too):
/// nothing is said of it.
fn too_old_for_the_game(version: u32) -> bool {
    (1..600).contains(&version)
}

/// The version to ask for to keep Windows' own runtime, which exports
/// `system` (System32's `D3D12Core.dll`): that one. Asking for more than it
/// has, as 4 is on many a Windows 10, sends Windows to the `D3D12` folder,
/// and without the right file there it makes no device at all. 0 where the
/// file is missing or unreadable: less than any.
fn os_runtime(system: Option<u32>) -> u32 {
    system.unwrap_or(0)
}

/// A pointer to a constant string, as the export is declared in C
/// (`const char*`).
#[repr(transparent)]
pub struct Path(*const u8);
// SAFETY: it points to a constant.
unsafe impl Sync for Path {}

#[unsafe(no_mangle)]
#[used]
pub static D3D12SDKPath: Path = Path(c".\\D3D12\\".as_ptr().cast());

/// For a laptop with two graphics chips: `victory.exe` wants the fast one. The
/// drivers read these two exports by name in the program's file, NVIDIA's
/// (Optimus) and AMD's (switchable graphics); on any other PC nobody does. The
/// device is made on the fast card by name either way (`xiaohu_gpu`'s
/// `ranked_hardware_adapters`): this is for what the driver decides itself, such
/// as which chip the screen is given to. They are no switch: a driver may read them
/// before the first line of ours runs.
#[unsafe(no_mangle)]
#[used]
pub static NvOptimusEnablement: u32 = 1;

#[unsafe(no_mangle)]
#[used]
pub static AmdPowerXpressRequestHighPerformance: u32 = 1;

#[cfg(test)]
mod tests {
    use super::{asks_for_windows_own, os_runtime, too_old_for_the_game};

    /// Windows 10's own runtime is older than the first Agility SDK (4):
    /// asked for 4, Windows would look for a file that is not there.
    #[test]
    fn windows_own_runtime_is_never_asked_for_more_than_it_is() {
        for version in [1, 3, 4, 616] {
            assert_eq!(os_runtime(Some(version)), version);
        }
        assert_eq!(os_runtime(None), 0);
        assert!(too_old_for_the_game(3));
        assert!(!too_old_for_the_game(616) && !too_old_for_the_game(0));
    }

    #[test]
    fn a_blank_agility_choice_leaves_it_to_the_other_name() {
        let asks = |primary: Option<&str>, alias: Option<&str>| {
            asks_for_windows_own(|name| {
                let value = if name == "XIAOHU_AGILITY" { primary } else { alias };
                value.map(str::to_owned)
            })
        };
        assert!(!asks(None, None));
        assert!(asks(Some("0"), None));
        assert!(asks(None, Some("system")));
        assert!(asks(Some(" "), Some("off")));
        assert!(!asks(Some("1"), Some("0")), "the first name wins");
    }

    /// Asking DXGI for the card can load `d3d12.dll` (a tool's `dxgi.dll`
    /// beside the program does), and the version is read then: it has to be
    /// chosen before, and after `--set`, which may name the switch. The start
    /// itself cannot run in a test, so its order in the source is looked at.
    #[test]
    fn the_runtime_is_chosen_after_the_switches_and_before_the_card_is_asked_for() {
        let (_, start) = include_str!("main.rs").split_once("fn run_cli() ").expect("the start");
        let at = |what: &str| start.find(what).unwrap_or_else(|| panic!("{what} is not there"));
        let chosen = at("agility::choose();");
        assert!(at("load_victory_settings_at_startup()") < chosen);
        assert!(at("apply_play_cli_overrides(") < chosen);
        for card in ["amd_try::apply()", "prepare_hardware_profile(", "keep_ray_tracing_off("] {
            assert!(chosen < at(card), "{card}");
        }
    }

    #[test]
    fn agility_off_words_are_case_insensitive() {
        for value in [
            "0", "off", "OFF", "Off", "oFf", " off ", "system", "SYSTEM", "System",
            "sYsTeM", " SYSTEM ",
        ] {
            assert!(
                xiaohu_core::switch::match_word(value, &["0", "off", "system"]).is_some(),
                "{value:?} should choose Windows' own runtime"
            );
        }
        // Only `0`, `off` and `system` choose it, as this reader has always
        // taken them; `false` and `no` keep the bundled Agility SDK.
        for value in ["", "1", "on", "true", "false", "FALSE", "no", "NO", "systems"] {
            assert!(
                xiaohu_core::switch::match_word(value, &["0", "off", "system"]).is_none(),
                "{value:?} should keep the bundled Agility SDK"
            );
        }
    }
}
