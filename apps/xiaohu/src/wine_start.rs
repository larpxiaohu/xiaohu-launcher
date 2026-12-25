//! A start under Wine or Proton without our launcher ([`crate::launch_gate`]).
//!
//! The launcher is made of PowerShell scripts and does not run there, so
//! `victory.exe play` may start the game by itself. What the launcher would
//! have chosen for the machine is then chosen here:
//!
//! - the console: Series S, or Series X on the cards the launcher takes it for;
//! - the output's size: 1920x1080, or the largest of the title's own sizes
//!   below it that the screen holds; 1280x720 with graphics built into the
//!   processor. The title's own sizes only: any other needs changes to the
//!   title's program, and a build they are not known for would not start;
//! - frame generation: 2x by the layer's own generator, which needs no
//!   vendor's library, or none with less than 20 GB of memory (the launcher's
//!   16 GB profile) and with built-in graphics. A player who chose the rate
//!   keeps the generator that goes with it.
//!
//! And the passes of ours that are made while the world loads
//! (`XIAOHU_PASSES_AHEAD`): off on AMD's and Intel's cards for what their
//! Windows compilers do under load, which are not there under Wine.
//!
//! What the player set, in the environment, on the command line, in
//! `victory-settings.txt` or in the menu, stays. `--direct` starts as it always
//! did, with none of this; `XIAOHU_WINE_START=0` asks for the launcher again.

use std::path::{Path, PathBuf};

use crate::advisor::{HardwareInfo, RAM_16GB_BELOW_MB};
use crate::launch_gate::{self, LaunchGateDecision};

/// The names each choice can have been made by, the winning one first.
const CONSOLE: [&str; 3] = ["XIAOHU_CONSOLE", "VICTORY_CONSOLE", "VICTORY_MENU_CONSOLE"];
const SIZE: [&str; 6] = [
    "XIAOHU_RESOLUTION",
    "VICTORY_RESOLUTION",
    "XIAOHU_NATIVE_OUTPUT",
    "VICTORY_NATIVE_OUTPUT",
    "XIAOHU_NATIVE_SIZE",
    "VICTORY_NATIVE_SIZE",
];
const RATE: [&str; 6] = [
    "XIAOHU_FRAME_GENERATION",
    "VICTORY_FRAME_GENERATION",
    "XIAOHU_FRAMEGEN",
    "VICTORY_FRAMEGEN",
    "VICTORY_FRAMEGEN_X",
    "VICTORY_MENU_FRAMEGEN",
];
const GENERATOR: [&str; 5] = [
    "XIAOHU_FRAME_GENERATOR",
    "VICTORY_FRAME_GENERATOR",
    "VICTORY_MENU_FG_TYPE",
    "VICTORY_FSR_FRAMEGEN",
    "XIAOHU_FG_BACKEND",
];
const PASSES_AHEAD: [&str; 2] = ["XIAOHU_PASSES_AHEAD", "VICTORY_PASSES_AHEAD"];

/// The launcher's largest size for a first start.
const LARGEST: (u32, u32) = (1920, 1080);
const SMALLEST: (u32, u32) = (1280, 720);

/// What the choices go by.
struct Machine {
    ram_mb: Option<u64>,
    vram_mb: Option<u64>,
    card: String,
    /// The graphics are part of the processor (or the handheld's chip).
    built_in: bool,
    processors: usize,
    screen: Option<(u32, u32)>,
}

impl Machine {
    /// The launcher's Series X machine (`Get-AutoProfileMode`, its mode 9): an RTX card with
    /// 15 GB or more, 20 GB of memory and more than six cores, counted here with two threads each.
    /// Not the RX 9060 and 9070 it also names: there a player asks for that choice, here it would
    /// be every first start, and no such card has run it under Linux.
    fn series_x(&self) -> bool {
        let rtx = self
            .card
            .to_ascii_uppercase()
            .split_once("RTX")
            .is_some_and(|(_, model)| model.trim_start().starts_with(|c: char| c.is_ascii_digit()));
        rtx && !self.little_memory()
            && self.ram_mb.is_some()
            && self.vram_mb.is_some_and(|mb| mb >= 15_000)
            && self.processors > 12
    }

    fn little_memory(&self) -> bool {
        self.ram_mb.is_some_and(|mb| mb < RAM_16GB_BELOW_MB)
    }

    fn size(&self) -> (u32, u32) {
        if self.built_in {
            return SMALLEST;
        }
        let Some((w, h)) = self.screen else {
            return LARGEST;
        };
        xiaohu_game::settings::TITLE_SIZES
            .into_iter()
            .find(|&size| size.0 <= LARGEST.0.min(w) && size.1 <= LARGEST.1.min(h))
            .unwrap_or(SMALLEST)
    }
}

/// What this start sets. `env` and `menu` give what the player set, blank as
/// none: `menu` by a key of the menu's file, which counts unless one of the
/// names was emptied in `victory-settings.txt` (`emptied`).
fn plan(
    machine: &Machine,
    console_on_command_line: bool,
    env: impl Fn(&str) -> Option<String>,
    menu: impl Fn(&str) -> Option<String>,
    emptied: impl Fn(&[&str]) -> bool,
) -> Vec<(&'static str, String)> {
    let named = |names: &[&str]| names.iter().find_map(|name| env(name));
    let chosen = |names: &[&str], key: &str| {
        named(names).is_some()
            || (!emptied(names) && menu(key).is_some_and(|v| !v.eq_ignore_ascii_case("default")))
    };
    let mut set = Vec::new();

    if !console_on_command_line {
        // `run` asks the first name, `play` the last: both get the one answer.
        let asked = named(&CONSOLE).map(|v| v.to_ascii_lowercase());
        let console = match asked.as_deref() {
            Some("series-s") => "series-s",
            Some("series-x") => "series-x",
            _ if machine.series_x() => "series-x",
            _ => "series-s",
        };
        for name in [CONSOLE[0], CONSOLE[2]] {
            if env(name).is_none_or(|v| !v.eq_ignore_ascii_case(console)) {
                set.push((name, console.to_owned()));
            }
        }
    }
    if !chosen(&SIZE, "resolution") {
        let (w, h) = machine.size();
        set.push((SIZE[0], format!("{w}x{h}")));
    }
    if !chosen(&RATE, "frame_generation") {
        if !machine.little_memory() && !machine.built_in {
            set.push((RATE[0], "2x".to_owned()));
        }
        // Also without: for when the player turns it on in the menu.
        if !chosen(&GENERATOR, "frame_generator") {
            set.push((GENERATOR[0], "mvfg".to_owned()));
        }
    }
    if named(&PASSES_AHEAD).is_none() {
        set.push((PASSES_AHEAD[0], "1".to_owned()));
    }
    set
}

/// Whether `args` name the console (`run`'s own default cannot be told from a choice).
pub(crate) fn names_console(args: impl IntoIterator<Item = String>) -> bool {
    args.into_iter()
        .take_while(|arg| arg != "--")
        .any(|arg| arg == "--console" || arg.starts_with("--console=") || arg == "--series-s")
}

/// The menu's file as this start will find it: the title's, or the one of saves without a title ID.
fn menu_file(data_dir: &Path) -> PathBuf {
    let of = |id: &str| data_dir.join(id).join("settings.ini");
    let named = std::env::var_os("XIAOHU_SETTINGS_INI").filter(|v| !v.is_empty());
    named.map_or_else(
        || {
            [of(crate::save_import::DEFAULT_TITLE_ID), of("00000000")]
                .into_iter()
                .find(|file| file.is_file())
                .unwrap_or_default()
        },
        PathBuf::from,
    )
}

/// What [`apply`] set, for [`Applied::report`] once logging runs.
pub(crate) struct Applied(Vec<(&'static str, String)>);

/// Sets [`plan`]'s choices where the start goes without the launcher because it is under Wine
/// ([`LaunchGateDecision::AllowedOnWine`]); `None` on every other start.
///
/// # Safety
/// Must be called on the main thread before any other thread exists and before anything reads
/// these switches, after the command line's and the hardware's own.
pub(crate) unsafe fn apply(
    direct: bool,
    hardware: &HardwareInfo,
    settings_report: &xiaohu_core::config::SettingsLoadReport,
) -> Option<Applied> {
    if launch_gate::check(true, direct, settings_report) != LaunchGateDecision::AllowedOnWine {
        return None;
    }
    let machine = Machine {
        ram_mb: hardware.ram_mb,
        vram_mb: hardware.vram_mb,
        card: hardware.gpu_name.clone().unwrap_or_default(),
        built_in: xiaohu_gpu::dxgi::selected_is_built_in(),
        processors: xiaohu_core::sim_pc::logical_processors(4),
        screen: xiaohu_gpu::screen_pixels(),
    };
    let file = xiaohu_core::Config::load().map_or_else(|_| PathBuf::new(), |cfg| menu_file(&cfg.data_dir));
    let filled = |v: String| Some(v.trim().to_owned()).filter(|v| !v.is_empty());
    let menu = xiaohu_hle::settings::layer_reader(&file);
    let set = plan(
        &machine,
        names_console(std::env::args_os().map(|arg| arg.to_string_lossy().into_owned())),
        |name| std::env::var(name).ok().and_then(filled),
        |key| menu(key).and_then(filled),
        xiaohu_core::config::settings_file_cleared_any,
    );
    let mut mark = std::env::var(xiaohu_hle::settings::START_FILLED).ok();
    for (name, value) in &set {
        mark = Some(xiaohu_hle::settings::start_filled_with(mark.as_deref(), name));
        // SAFETY: the caller guarantees a single-threaded start.
        unsafe { std::env::set_var(name, value) };
    }
    if let Some(mark) = mark {
        // SAFETY: as above.
        unsafe { std::env::set_var(xiaohu_hle::settings::START_FILLED, mark) };
    }
    xiaohu_core::config::record_profile_env_keys(set.iter().map(|&(name, _)| name.to_owned()));
    Some(Applied(set))
}

impl Applied {
    pub(crate) fn report(&self) {
        let set = self.0.iter().map(|(name, v)| format!("{name}={v}")).collect::<Vec<_>>().join(" ");
        tracing::info!(
            set = %set,
            "wine start: without the launcher, what it would choose for this machine is set, but for what the \
             player chose (docs/linux.md; --direct: nothing is set; XIAOHU_WINE_START=0: asks for the launcher)"
        );
        crate::outln!("wine start     {set}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pc() -> Machine {
        Machine {
            ram_mb: Some(32_000),
            vram_mb: Some(12_000),
            card: "AMD Radeon RX 7700 XT (RADV NAVI32)".to_owned(),
            built_in: false,
            processors: 16,
            screen: Some((2560, 1440)),
        }
    }

    fn deck() -> Machine {
        Machine {
            ram_mb: Some(14_800),
            vram_mb: Some(4_096),
            card: "AMD Custom GPU 0405 (RADV VANGOGH)".to_owned(),
            built_in: true,
            processors: 8,
            screen: Some((1280, 800)),
        }
    }

    type Pairs<'a> = &'a [(&'a str, &'a str)];

    fn planned(machine: &Machine, on_line: bool, env: Pairs, menu: Pairs, emptied: &str) -> String {
        let of = |from: Pairs, key: &str| from.iter().find(|p| p.0 == key).map(|p| p.1.to_owned());
        let set = plan(machine, on_line, |k| of(env, k), |k| of(menu, k), |names| names.contains(&emptied));
        set.iter().map(|(k, v)| format!("{}={v}", k.trim_start_matches("XIAOHU_"))).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn a_machine_gets_what_the_launcher_would_choose() {
        assert_eq!(
            planned(&pc(), false, &[], &[], ""),
            "CONSOLE=series-s VICTORY_MENU_CONSOLE=series-s RESOLUTION=1920x1080 FRAME_GENERATION=2x \
             FRAME_GENERATOR=mvfg PASSES_AHEAD=1"
        );
        // A handheld: no frame generation, a size of the title's its screen holds.
        assert_eq!(
            planned(&deck(), false, &[], &[], ""),
            "CONSOLE=series-s VICTORY_MENU_CONSOLE=series-s RESOLUTION=1280x720 FRAME_GENERATOR=mvfg PASSES_AHEAD=1"
        );
        let little = Machine { ram_mb: Some(15_900), ..pc() };
        assert!(!planned(&little, false, &[], &[], "").contains("FRAME_GENERATION="));
    }

    #[test]
    fn series_x_is_for_the_launchers_machines_alone() {
        let large = Machine { vram_mb: Some(16_000), card: "NVIDIA GeForce RTX 4080".to_owned(), ..pc() };
        assert!(large.series_x());
        assert!(!pc().series_x());
        for other in [
            Machine { card: "AMD Radeon RX 7900 XT".to_owned(), ..pc() },
            Machine { card: "NVIDIA GeForce RTX 4080".to_owned(), vram_mb: Some(12_282), ..pc() },
            Machine { card: "NVIDIA GeForce RTX 4080".to_owned(), vram_mb: Some(16_000), processors: 12, ..pc() },
            Machine { card: "NVIDIA GeForce RTX 4080".to_owned(), vram_mb: Some(16_000), ram_mb: Some(16_000), ..pc() },
            Machine { card: "NVIDIA GeForce RTX 4080".to_owned(), vram_mb: Some(16_000), ram_mb: None, ..pc() },
        ] {
            assert!(!other.series_x(), "{}", other.card);
        }
    }

    #[test]
    fn the_size_is_one_of_the_titles_that_the_screen_holds() {
        for (screen, size) in [
            (Some((3840, 2160)), (1920, 1080)),
            (Some((3440, 1440)), (1920, 1080)),
            (Some((1920, 1080)), (1920, 1080)),
            (Some((1680, 1050)), (1664, 936)),
            (Some((1366, 768)), (1280, 720)),
            (Some((1024, 768)), (1280, 720)),
            (None, (1920, 1080)),
        ] {
            assert_eq!(Machine { screen, ..pc() }.size(), size, "{screen:?}");
            assert!(xiaohu_game::settings::title_lists(size.0, size.1));
        }
        // In a dock a handheld is no faster.
        assert_eq!(Machine { screen: Some((3840, 2160)), ..deck() }.size(), (1280, 720));
    }

    #[test]
    fn what_the_player_chose_stays() {
        let left = "PASSES_AHEAD=1";
        let env: Pairs = &[
            ("VICTORY_MENU_CONSOLE", "series-x"),
            ("XIAOHU_RESOLUTION", "1280x800"),
            ("XIAOHU_FRAME_GENERATION", "off"),
        ];
        // The choice made for `play` holds for `run`; with a rate of the player's no generator is named.
        assert_eq!(planned(&deck(), false, env, &[], ""), format!("CONSOLE=series-x {left}"));
        // On the command line.
        assert_eq!(planned(&deck(), true, env, &[], ""), left);
        // In the menu, unless emptied since.
        let menu: Pairs = &[("resolution", "2560x1440"), ("frame_generation", "3x"), ("frame_generator", "dlss")];
        assert_eq!(planned(&pc(), true, &[], menu, ""), left);
        assert!(planned(&pc(), true, &[], menu, "VICTORY_RESOLUTION").starts_with("RESOLUTION=1920x1080 "));
        // A row at its default is no choice.
        let rows: Pairs = &[("resolution", "default"), ("frame_generation", "Default")];
        assert_eq!(planned(&pc(), true, &[], rows, ""), planned(&pc(), true, &[], &[], ""));
        // The generator alone.
        let kind = planned(&pc(), true, &[("VICTORY_MENU_FG_TYPE", "fsr")], &[], "");
        assert!(kind.contains("FRAME_GENERATION=2x") && !kind.contains("FRAME_GENERATOR"), "{kind}");
        // A word no console has is none.
        assert!(planned(&pc(), false, &[("XIAOHU_CONSOLE", "ps5")], &[], "").starts_with("CONSOLE=series-s "));
    }

    #[test]
    fn the_console_on_the_command_line_is_seen_before_the_titles_arguments() {
        let names = |line: &str| names_console(line.split(' ').map(str::to_owned));
        assert!(names("victory.exe run --execute --console series-x game.exe"));
        assert!(names("victory.exe play --console=series-x"));
        assert!(names("victory.exe play --series-s"));
        assert!(!names("victory.exe play game.exe -- --console series-x"));
    }
}
