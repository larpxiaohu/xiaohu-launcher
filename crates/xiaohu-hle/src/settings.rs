//! Xiaohu settings for the title (`xiaohu_game::settings`) and Xiaohu
//! overlay/upscaler/controller extensions:
//! - Reads and writes `settings.ini` beside the saves AND syncs Xiaohu
//!   options to `victory-settings.txt` (preserving all other `VICTORY_*` keys).
//! - Accepts `VICTORY_*` environment variables alongside `XIAOHU_*`.
//! - Hosts the Xiaohu modern glass settings menu ([`menu`]) and save
//!   export/import ([`save_share`]).

mod by_screen;
mod file;
mod menu;
mod schema;
mod slider;
mod upscale_cycle;
pub mod pause;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};

use xiaohu_core::menu_defaults;
use xiaohu_game::hooks::SettingsManager;
use xiaohu_game::settings::{BLOCK_SIZE, Kind, SETTINGS, SHADOW_TEXTURE_KEYS, Setting, Target, When, size, size_of};

use crate::modules::gameinput::{bindings, feel};

pub use menu::{
    AUTOSAVE, BACK, CONFIRM, DOWN, FIRST_PERSON, LEFT, NEXT_PAGE, PREV_PAGE, RIGHT, TOGGLE, UP, input,
    input_with_keys, input_with_state, is_open, wheel,
};
pub(crate) use menu::{InputTake, Pointer, input_take, is_swallowed_vk, pointer, swallows_pad};
pub use schema::menu_schema_json;
#[cfg(test)]
pub(crate) use menu::{SWALLOW_MAX, Swallow, SwallowMask};

#[cfg(test)]
pub(crate) fn set_menu_open_for_test(open: bool) {
    menu::set_open_for_test(open);
}

#[cfg(test)]
pub(crate) fn open_real_menu_for_test() {
    menu::open_real_for_test();
}

#[cfg(test)]
static TEST_STATE_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(crate) fn test_globals() -> std::sync::MutexGuard<'static, ()> {
    TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
static I18N_TEST_LOCK: Mutex<()> = Mutex::new(());

/// An option's value: one of its choices, or `None`, the title's/layer's own default.
type Pick = Option<usize>;

/// Where an active setting's value came from at startup or after a live change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Source {
    Default,
    SettingsIni,
    VictorySettings,
    EnvOrLauncher,
    Profile,
    F1Menu,
    AltEnter,
    CardDefault,
}

impl Source {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::SettingsIni => "settings.ini",
            Self::VictorySettings => "F1 menu / settings.ini",
            Self::EnvOrLauncher => "environment / launcher",
            Self::Profile => "forced by profile",
            Self::F1Menu => "F1 menu",
            Self::AltEnter => "Alt+Enter",
            Self::CardDefault => "this card's default",
        }
    }

    fn from_env_source(s: xiaohu_core::config::EnvSource) -> Self {
        match s {
            xiaohu_core::config::EnvSource::Default => Self::Default,
            xiaohu_core::config::EnvSource::SettingsFile => Self::VictorySettings,
            xiaohu_core::config::EnvSource::EnvOrLauncher => Self::EnvOrLauncher,
            xiaohu_core::config::EnvSource::Profile => Self::Profile,
        }
    }
}

struct Opt {
    def: &'static Setting,
    wanted: Pick,
    running: Pick,
    /// Environment value captured when startup settings became final (preserved
    /// if the user later edits the row in the menu and clears `env`).
    running_env: Option<(String, f64)>,
    queued: Option<Pick>,
    title: Option<f64>,
    env: Option<(String, f64)>,
    source: Source,
}

/// A Xiaohu user-facing setting hosted cleanly alongside Xiaohu's
/// `xiaohu_game::settings::SETTINGS` (e.g. DLSS preset, 1 Hz FPS pill,
/// DualSense icons/triggers, Mouse & Keyboard mode).
pub(super) struct ExtraDef {
    pub(super) key: &'static str,
    pub(super) victory_var: &'static str,
    pub(super) xiaohu_var: Option<&'static str>,
    pub(super) label_key: &'static str,
    pub(super) label_fallback: &'static str,
    pub(super) about_key: &'static str,
    pub(super) about_fallback: &'static str,
    /// `(ini_value, victory_txt_value, display_fallback)`
    pub(super) choices: &'static [(&'static str, &'static str, &'static str)],
    pub(super) default_idx: usize,
    pub(super) live: bool,
    pub(super) is_toggle: bool,
}

impl ExtraDef {
    /// The choice where nobody has made one, on this PC. For all rows but three that is
    /// [`Self::default_idx`]: "Quicker controls" and its forecast are on by themselves on
    /// every maker's card but Intel's.
    pub(super) fn default_here(&self) -> usize {
        match self.key {
            "adaptive_frame" => usize::from(xiaohu_gpu::brain::on_by_itself()),
            "neural_forecast" => usize::from(xiaohu_gpu::brain::neural_by_itself()),
            // (by the series of the card)
            "radeon_fast" => usize::from(xiaohu_gpu::radeon_faster_by_itself()),
            _ => self.default_idx,
        }
    }
}

/// The rows for switches that were first to be had in `victory-settings.txt`
/// alone. Their defaults are one line each in `xiaohu_core::menu_defaults`.
pub(super) const SWITCH_ROWS: [&str; 23] = [
    "radeon_fast",
    "radeon_test",
    "steady_shadows",
    "indoor_light",
    "reflection_rays",
    "room_light",
    "sharp_shadows",
    "screen_textures",
    "even_frames",
    "fg_by_load",
    "fg_room",
    "adaptive_frame",
    "neural_forecast",
    "skip_hidden",
    "tune_pc",
    "steady_fps",
    "fast_detail",
    "road_ahead",
    "console_pace",
    "phone_photos",
    "camera_suite",
    "fresh_autosave",
    "saved_place",
];

pub(super) const EXTRAS: &[ExtraDef] = &[
    ExtraDef {
        key: "color_filter",
        victory_var: "XIAOHU_COLOR_FILTER",
        xiaohu_var: Some("VICTORY_COLOR_FILTER"),
        label_key: "setting.color_filter.label",
        label_fallback: "Color filter",
        about_key: "setting.color_filter.about",
        about_fallback: "Experimental: how strong the game's own warm color tint is. 100 % is the game as it is, 0 % leaves the tint out. Changes at once and costs nothing. Not yet confirmed in game. Game build 1.0.2.1 only.",
        choices: &[
            ("0", "0", "0 %"),
            ("10", "10", "10 %"),
            ("20", "20", "20 %"),
            ("30", "30", "30 %"),
            ("40", "40", "40 %"),
            ("50", "50", "50 %"),
            ("60", "60", "60 %"),
            ("70", "70", "70 %"),
            ("80", "80", "80 %"),
            ("90", "90", "90 %"),
            ("100", "", "100 %"),
        ],
        default_idx: 10,
        live: true,
        is_toggle: false,
    },
    ExtraDef {
        key: "graphics_preset",
        victory_var: "XIAOHU_PRESET_KEY",
        xiaohu_var: Some("VICTORY_PRESET_KEY"),
        label_key: "setting.graphics_preset.label",
        label_fallback: "Graphics preset",
        about_key: "setting.graphics_preset.about",
        about_fallback: "Which of the game's own presets it starts with. Series S is the one of the console, as before (or Series X's, if you start as that). Low is a lighter one: simpler light, grass, fog and distance, for about 4 % more fps (measured on an RTX 4070). Choosing Low uses its picture settings for that run; your own F1 choices stay saved for Series S. Takes effect after a restart.",
        choices: &[("series_s", "", "Series S"), ("low", "0x7c3f7b63", "low")],
        default_idx: 0,
        live: false,
        is_toggle: false,
    },
    ExtraDef {
        key: "performance_preset",
        victory_var: "XIAOHU_PERFORMANCE_PRESET",
        xiaohu_var: None,
        label_key: "look.start.graphics_preset.label",
        label_fallback: "Performance preset",
        about_key: "look.start.performance_caps.about",
        about_fallback: "On restart: sun shadows go down to medium at most and local shadows to low, so shadows have less detail; objects get simpler a little nearer to you; low water simulation reduces surface detail. Individual settings take priority.",
        choices: &[("off", "0", "Off"), ("on", "1", "On")],
        default_idx: 0,
        live: false,
        is_toggle: true,
    },
    ExtraDef {
        key: "console",
        victory_var: "XIAOHU_CONSOLE",
        xiaohu_var: Some("VICTORY_CONSOLE"),
        label_key: "setting.console.label",
        label_fallback: "Console",
        about_key: "setting.console.about",
        about_fallback: "The console model the title sees: Default follows the chosen mode; Series S is the lighter 1080p one with smaller memory pools and less drawn; Series X is the 1440p one. Takes effect after a restart.",
        choices: &[
            ("default", "", "Default (as the mode has it)"),
            ("series_s", "series-s", "Series S"),
            ("series_x", "series-x", "Series X"),
        ],
        default_idx: 0,
        live: false,
        is_toggle: false,
    },
    ExtraDef {
        key: "ram_profile",
        victory_var: "XIAOHU_RAM16_PROFILE",
        xiaohu_var: Some("VICTORY_RAM16_PROFILE"),
        label_key: "setting.ram_profile.label",
        label_fallback: "16 GB RAM profile",
        about_key: "setting.ram_profile.about",
        about_fallback: "For a PC with 16 GB of RAM: Default follows the chosen mode; On uses Series S 1080p, frame generation off and lower memory caps in Classic (as PLAY_16GB.cmd and Mode 16 do), and soft RAM trimming in Native. Takes effect after a restart. In Classic it is always on in Mode 16: choose another mode to turn it off.",
        choices: &[
            ("default", "", "Default (as the mode has it)"),
            ("off", "0", "off"),
            ("on", "1", "on"),
        ],
        default_idx: 0,
        live: false,
        is_toggle: false,
    },
    ExtraDef {
        key: "radeon_fast",
        victory_var: "XIAOHU_RADEON_FAST",
        xiaohu_var: Some("VICTORY_RADEON_FAST"),
        label_key: "setting.radeon_fast.label",
        label_fallback: "Faster on Radeon",
        about_key: "setting.radeon_fast.about",
        about_fallback: "For AMD Radeon cards: the game's calculations use what these cards do fastest, and cards before the RX 9000 upscale with FSR 3.1, which costs less than FSR 4 but looks a little less sharp. New, and on by itself with the RX 6000, 7000 and 9000. Turn it off if something looks wrong. If the card stops or a start fails with it, it stays off by itself. Takes effect after a restart. The first start then takes longer while the shaders are prepared again.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: 0,
        live: false,
        is_toggle: true,
    },
    ExtraDef {
        key: "radeon_test",
        victory_var: "XIAOHU_RADEON_TEST",
        xiaohu_var: Some("VICTORY_RADEON_TEST"),
        label_key: "setting.radeon_test.label",
        label_fallback: "Radeon test set",
        about_key: "setting.radeon_test.about",
        about_fallback: "For AMD Radeon cards, with \"Faster on Radeon\" on: also uses what could make them faster still but has not run on a Radeon yet. The picture is meant to stay the same. If the card stops with it, it is not used again with this version. Takes effect after a restart. The first start then takes longer while the shaders are prepared again.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: 0,
        live: false,
        is_toggle: true,
    },
    ExtraDef {
        key: "dlss_preset",
        victory_var: "VICTORY_DLSS_PRESET",
        xiaohu_var: Some("XIAOHU_DLSS_PRESET"),
        label_key: "setting.dlss_preset.label",
        label_fallback: "DLSS preset",
        about_key: "setting.dlss_preset.about",
        about_fallback: "DLSS Super Resolution neural model preset: AUTO (default Preset M, Transformer Gen 2), M (Trans 2), K (fast Transformer), E (fastest CNN), F (CNN), J, or L. Saved to victory-settings.txt; takes effect at next start.",
        choices: &[
            ("auto", "", "AUTO"),
            ("m", "m", "M (Trans 2)"),
            ("k", "k", "K (Fast Trans)"),
            ("e", "e", "E (CNN Fast)"),
            ("f", "f", "F (CNN)"),
            ("j", "j", "J (Trans)"),
            ("l", "l", "L (Trans 2)"),
        ],
        default_idx: 0,
        live: false,
        is_toggle: false,
    },
    ExtraDef {
        key: "ray_tracing",
        victory_var: "VICTORY_HW_RT",
        xiaohu_var: Some("XIAOHU_HW_RT"),
        label_key: "setting.ray_tracing.label",
        label_fallback: "Ray Tracing (HW DXR)",
        about_key: "setting.ray_tracing.about",
        about_fallback: "Hardware-accelerated DXR ray tracing on supported GPUs. On by default on NVIDIA RTX 50 cards, off elsewhere; saved to victory-settings.txt and settings.ini and takes effect at next start.",
        choices: &[
            ("default", "", "default"),
            ("off", "0", "off"),
            ("on", "1", "on"),
        ],
        default_idx: 0,
        live: false,
        is_toggle: false,
    },
    ExtraDef {
        key: "dlss_rr_shadows",
        victory_var: "XIAOHU_DLSS_RR_SHADOWS",
        xiaohu_var: Some("VICTORY_DLSS_RR_SHADOWS"),
        label_key: "setting.dlss_rr_shadows.label",
        label_fallback: "DLSS RR shadows",
        about_key: "setting.dlss_rr_shadows.about",
        about_fallback: "Clearer reflections and light with ray tracing, but it takes a lot of the graphics card: about 4 ms a frame on an RTX 4070 at 1440p (51 instead of 64 fps there; with DLSS on Balanced it was 58). If the game runs slowly, turn this off first. NVIDIA RTX cards with DLSS and ray tracing on (run Get-NVIDIA-DLSS.cmd). Off by default; takes effect at next start.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: 0,
        live: false,
        is_toggle: true,
    },
    ExtraDef {
        key: "steady_shadows",
        victory_var: "XIAOHU_GI_FRESH",
        xiaohu_var: Some("VICTORY_GI_FRESH"),
        label_key: "setting.steady_shadows.label",
        label_fallback: "Steadier shadows on moving things",
        about_key: "setting.steady_shadows.about",
        about_fallback: "Takes the dark grain out of the shade on and behind people and cars that move. Fine creases in the shade can look a bit softer. Changes at once. Needs ray tracing.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::GI_FRESH as usize,
        live: true,
        is_toggle: true,
    },
    ExtraDef {
        key: "indoor_light",
        victory_var: "XIAOHU_GI_HOLD",
        xiaohu_var: Some("VICTORY_GI_HOLD"),
        label_key: "setting.indoor_light.label",
        label_fallback: "Calmer indoor light",
        about_key: "setting.indoor_light.about",
        about_fallback: "Calms ray-traced light that crawls over walls or flickers on bare metal, most of all indoors. Metal only: just the shine on smooth metal, at next to no cost. Everything: every surface that stands still, also while you walk or turn. Costs about 0.2 to 0.5 ms a frame, and a small change of light can show a second or two late. Takes effect after a restart. Needs ray tracing.",
        choices: &[("off", "0", "off"), ("metal", "1", "metal only"), ("all", "2", "everything")],
        default_idx: menu_defaults::GI_HOLD as usize,
        live: false,
        is_toggle: false,
    },
    ExtraDef {
        key: "reflection_rays",
        victory_var: "XIAOHU_REFL_RAYS_HIGH",
        xiaohu_var: Some("VICTORY_REFL_RAYS_HIGH"),
        label_key: "setting.reflection_rays.label",
        label_fallback: "Ray-traced reflections",
        about_key: "setting.reflection_rays.about",
        about_fallback: "Reflections on glass, car paint, wet streets and water. Better: more rays, sharp and calm while you stand or turn slowly; up to 1 ms a frame, 2 in rain. Best: also a ray for every pixel of glass and water; up to 3 ms more; cards from 10 GB. Ray Reconstruction: clearer reflections and light with ray tracing, but it takes a lot of the graphics card - about 4 ms a frame on an RTX 4070 at 1440p (51 instead of 64 fps there; with DLSS on Balanced it was 58); if the game runs slowly, turn this off first. RTX cards from 12 GB with DLSS; run Get-NVIDIA-DLSS.cmd once. Takes effect after a restart. Needs ray tracing.",
        choices: &[
            ("normal", "0", "normal"),
            ("better", "1", "better"),
            ("best", "2", "best"),
            ("reconstructed", "3", "Ray Reconstruction"),
        ],
        default_idx: menu_defaults::REFL_RAYS_HIGH as usize,
        live: false,
        is_toggle: false,
    },
    ExtraDef {
        key: "room_light",
        victory_var: "XIAOHU_AMBIENT_ROOM_NEAR",
        xiaohu_var: Some("VICTORY_AMBIENT_ROOM_NEAR"),
        label_key: "setting.room_light.label",
        label_fallback: "Room light (experimental)",
        about_key: "setting.room_light.about",
        about_fallback: "Experimental: keeps rooms from turning milky while a window is in view and dark once it is not. Takes effect after a restart. Only for when ray tracing is off.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::AMBIENT_ROOM_NEAR as usize,
        live: false,
        is_toggle: true,
    },
    ExtraDef {
        key: "sharp_shadows",
        victory_var: "XIAOHU_SHARP_SHADOWS",
        xiaohu_var: Some("VICTORY_SHARP_SHADOWS"),
        label_key: "setting.sharp_shadows.label",
        label_fallback: "Sharper sun and lamp shadows",
        about_key: "setting.sharp_shadows.about",
        about_fallback: "The sun's shadows get finer maps and stay sharp farther out, and so do lamps at night. Takes up to about 450 MB more graphics memory (250 MB or less on cards under 11 GB) and some frame rate, most where many shadows are in view (reckoned: 1 to 3 ms a frame, not measured yet). Takes effect after a restart.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::SHARP_SHADOWS as usize,
        live: false,
        is_toggle: true,
    },
    ExtraDef {
        key: "screen_textures",
        victory_var: "XIAOHU_TEXTURES_FOR_SCREEN",
        xiaohu_var: Some("VICTORY_TEXTURES_FOR_SCREEN"),
        label_key: "setting.screen_textures.label",
        label_fallback: "Sharper textures",
        about_key: "setting.screen_textures.about",
        about_fallback: "With DLSS, FSR or XeSS the game loads textures only as fine as the smaller picture it draws needs them, and above about 100 km/h it holds finer ones back. On loads them for the size of your screen, at any speed, so roads and walls look sharper. Takes about 0.5 GB more graphics memory at 1080p and 1 GB or more at 1440p and 4K, and a little frame rate (reckoned, not measured yet). When the card runs short of memory it steps back by itself. Takes effect after a restart.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::SCREEN_TEXTURES as usize,
        live: false,
        is_toggle: true,
    },
    ExtraDef {
        key: "even_frames",
        victory_var: "XIAOHU_FG_EVEN_SHOW",
        xiaohu_var: Some("VICTORY_FG_EVEN_SHOW"),
        label_key: "setting.even_frames.label",
        label_fallback: "Even frames",
        about_key: "setting.even_frames.about",
        about_fallback: "With frame generation, the real frame often shows up too soon after the generated one, and then comes a longer gap. On spaces them evenly, so motion looks smoother. The picture reacts about 3 ms later (about 6 ms with a 30 fps cap). Works at 2x and does little with V-Sync. On by itself only with DLSS: for FSR or MVFG, choose Off and then On. Changes at once.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::FG_EVEN_SHOW as usize,
        live: true,
        is_toggle: true,
    },
    ExtraDef {
        key: "fg_by_load",
        victory_var: "XIAOHU_FG_AUTO",
        xiaohu_var: Some("VICTORY_FG_AUTO"),
        label_key: "setting.fg_by_load.label",
        label_fallback: "2x or 3x by load",
        about_key: "setting.fg_by_load.about",
        about_fallback: "Frame generation runs at 2x, and at 3x while the game's own frame rate stays low, so that the picture stays near your monitor's rate. At 3x the picture reacts a little later, and more of what you see is generated. Needs frame generation at 2x or 3x, with MVFG as the generator or a card that offers 3x by itself. Not tested much yet. Changes at once.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::FG_BY_LOAD as usize,
        live: true,
        is_toggle: true,
    },
    ExtraDef {
        key: "fg_room",
        victory_var: "XIAOHU_FG_ROOM",
        xiaohu_var: Some("VICTORY_FG_ROOM"),
        label_key: "setting.fg_room.label",
        label_fallback: "Keep room for frame generation",
        about_key: "setting.fg_room.about",
        about_fallback: "Holds video memory free for frame generation from the start, ahead of textures kept for later, so it is less likely to pause when memory fills up. Textures you look away from may reload from disk sooner, and far textures may soften earlier on a full card. Off keeps today's automatic rules. Changes at once.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::FG_ROOM as usize,
        live: true,
        is_toggle: true,
    },
    ExtraDef {
        key: "adaptive_frame",
        victory_var: "XIAOHU_BRAIN",
        xiaohu_var: Some("VICTORY_BRAIN"),
        label_key: "setting.adaptive_frame.label",
        label_fallback: "Quicker controls",
        about_key: "setting.adaptive_frame.about",
        about_fallback: "With frame generation, the game reads your controls later, closer to the picture they appear in: less delay between hand and screen, at the same frame rate. Cutscenes, menus and photo mode run as always. With 2x and a frame-rate limit that is reached, your controls are read in step with the limit. It rests without frame generation, while V-Sync sets the pace, and beside Anti-Lag 2. On by default on NVIDIA and AMD cards. Changes at once.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::ADAPTIVE_FRAME as usize,
        live: true,
        is_toggle: true,
    },
    ExtraDef {
        key: "neural_forecast",
        victory_var: "XIAOHU_BRAIN_NEURAL",
        xiaohu_var: Some("VICTORY_BRAIN_NEURAL"),
        label_key: "setting.neural_forecast.label",
        label_fallback: "Neural forecast (experimental)",
        about_key: "setting.neural_forecast.about",
        about_fallback: "Works for Quicker controls: a small neural network forecasts when the graphics card will be done with a frame. It learns while you play, saves and sends nothing, and is used only while its forecasts are better than our simple rule. With a frame-rate limit it rests. The network is young, and what it adds to Quicker controls is small so far. On by default on NVIDIA and AMD cards. Changes at once.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::NEURAL_FORECAST as usize,
        live: true,
        is_toggle: true,
    },
    ExtraDef {
        key: "skip_hidden",
        victory_var: "XIAOHU_SKIP_HIDDEN",
        xiaohu_var: Some("VICTORY_SKIP_HIDDEN"),
        label_key: "setting.skip_hidden.label",
        label_fallback: "Skip what you can't see (experimental)",
        about_key: "setting.skip_hidden.about",
        about_fallback: "Leaves out pieces of the scene that are hidden behind others, before the graphics card draws them. Cutscenes, menus and photo mode run as always. Changes at once.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::SKIP_HIDDEN as usize,
        live: true,
        is_toggle: true,
    },
    ExtraDef {
        key: "tune_pc",
        victory_var: "XIAOHU_TUNE",
        xiaohu_var: Some("VICTORY_TUNE"),
        label_key: "setting.tune_pc.label",
        label_fallback: "Tune for this PC (experimental)",
        about_key: "setting.tune_pc.about",
        about_fallback: "While you play, tries speed switches one by one and keeps only what is clearly faster on this PC. Only switches that leave the picture unchanged. Pauses in menus, cutscenes and loading; remembers by card, driver and version, and avoids any switch active during a crash. Changes at once.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::TUNE_PC as usize,
        live: true,
        is_toggle: true,
    },
    ExtraDef {
        key: "steady_fps",
        victory_var: "XIAOHU_LOAD_GOVERNOR",
        xiaohu_var: Some("VICTORY_LOAD_GOVERNOR"),
        label_key: "setting.steady_fps.label",
        label_fallback: "Steady frame rate",
        about_key: "setting.steady_fps.about",
        about_fallback: "When the graphics card falls behind, this gives up what is hardest to see, step by step: first, faces, light, water out of view and puddles are worked out less often, then objects get simpler nearer to you while you move. It all comes back when there is room. It aims for your frame-rate cap (60 at most), or for 45 fps without one. No help when the processor is the limit. The gain is not measured yet. Takes effect after a restart.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::LOAD_GOVERNOR as usize,
        live: false,
        is_toggle: true,
    },
    ExtraDef {
        key: "fast_detail",
        victory_var: "XIAOHU_FAST_DETAIL",
        xiaohu_var: Some("VICTORY_FAST_DETAIL"),
        label_key: "setting.fast_detail.label",
        label_fallback: "Less detail while driving fast",
        about_key: "setting.fast_detail.about",
        about_fallback: "From 40 km/h on, buildings and objects turn simple closer to you, most of all at 120 km/h, where 70 % of the detail distance is left. You may see them change ahead of the car. Slow down and full detail is back within about 3 seconds; on foot, while aiming and in cutscenes it is always full. Needs an upscaler. The gain is not measured on a drive yet. Changes at once.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::FAST_DETAIL as usize,
        live: true,
        is_toggle: true,
    },
    ExtraDef {
        key: "road_ahead",
        victory_var: "XIAOHU_ROAD_AHEAD",
        xiaohu_var: Some("VICTORY_ROAD_AHEAD"),
        label_key: "setting.road_ahead.label",
        label_fallback: "Load ahead while driving",
        about_key: "setting.road_ahead.about",
        about_fallback: "The game asks for buildings and objects around you and does not look at your speed. On also asks for those where you will be in about 2 seconds, from 36 km/h on, so that they can be there sooner. Needs 700 MB of free graphics memory or more, and loads more at once. If things ahead of you flicker or stand there twice, turn it off. What it gains is not measured yet. Takes effect after a restart.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::ROAD_AHEAD as usize,
        live: false,
        is_toggle: true,
    },
    ExtraDef {
        key: "console_pace",
        victory_var: "XIAOHU_CONSOLE_PACE",
        xiaohu_var: Some("VICTORY_CONSOLE_PACE"),
        label_key: "setting.console_pace.label",
        label_fallback: "Console pace for hidden work",
        about_key: "setting.console_pace.about",
        about_fallback: "The console shows 30 frames a second, and the game does some work once a frame that hardly shows. On does it 30 times a second at any frame rate: the fine shape of faces, the upkeep of stored light (with ray tracing) and water that is out of view; the puddle map rests while it would come out the same. Faces and changing light can follow a moment later. The gain is not measured yet. Takes effect after a restart.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::CONSOLE_PACE as usize,
        live: false,
        is_toggle: true,
    },
    ExtraDef {
        key: "phone_photos",
        victory_var: "XIAOHU_PHONE_PHOTOS",
        xiaohu_var: Some("VICTORY_PHONE_PHOTOS"),
        label_key: "setting.phone_photos.label",
        label_fallback: "Phone photos as files",
        about_key: "setting.phone_photos.about",
        about_fallback: "Photos you take with the phone in the game are also saved as picture files, in Pictures\\Grand Theft Auto VI\\Phone photos. The game keeps 32 for each character; delete some there when it is full, your files stay. The first time, the photos you already have are saved too. Changes at once.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::PHONE_PHOTOS as usize,
        live: true,
        is_toggle: true,
    },
    ExtraDef {
        key: "saved_place",
        victory_var: "XIAOHU_SAVED_PLACE",
        xiaohu_var: Some("VICTORY_SAVED_PLACE"),
        label_key: "setting.saved_place.label",
        label_fallback: "Stand where I saved (experimental)",
        about_key: "setting.saved_place.about",
        about_fallback: "After loading a save you stand where you saved, not at the game's spawn point near it. For your own saves and the fresh autosaves (F3) made while this is on, on foot under the open sky: in buildings, vehicles, water and missions, and whenever something does not fit, the game's own place stays. The save itself is not changed. Takes effect after a restart.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::SAVED_PLACE as usize,
        live: false,
        is_toggle: true,
    },
    ExtraDef {
        key: "camera_suite",
        victory_var: "XIAOHU_CAMERA_SUITE",
        xiaohu_var: Some("VICTORY_CAMERA_SUITE"),
        label_key: "setting.camera_suite.label",
        label_fallback: "Camera suite (experimental)",
        about_key: "setting.camera_suite.about",
        about_fallback: "Films what you play as a real scene: play it back, fly a free camera through it, set camera moves, direct actors and save it as a video. F2 opens it, F4 records. Story mode only. It needs the folder camera-suite; the launcher's Mods page also fetches the video encoder. Takes effect after a restart.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::CAMERA_SUITE as usize,
        live: false,
        is_toggle: true,
    },
    ExtraDef {
        key: "skip_intro",
        victory_var: "XIAOHU_SKIP_INTRO",
        xiaohu_var: Some("VICTORY_SKIP_INTRO"),
        label_key: "setting.skip_intro.label",
        label_fallback: "Skip intro movie",
        about_key: "setting.skip_intro.about",
        about_fallback: "Skips the opening 4K intro movie at start (saves 11-15 s). Auto plays it on the first start and skips it once a save exists; on always skips; off never skips. Takes effect at the next start.",
        choices: &[
            ("auto", "", "auto"),
            ("on", "on", "on"),
            ("off", "off", "off"),
        ],
        default_idx: 0,
        live: false,
        is_toggle: false,
    },
    ExtraDef {
        key: "load_tip",
        victory_var: "XIAOHU_LOAD_TIP",
        xiaohu_var: Some("VICTORY_LOAD_TIP"),
        label_key: "setting.load_tip.label",
        label_fallback: "Loading scene",
        about_key: "setting.load_tip.about",
        about_fallback: "Every start shows a live scene with a tip for 8 s before the world. Short ends it after about 3 s if the world is ready (nothing being read from the drive, no pipeline to be made); if it is not, the scene stays for as long as it is needed, at most its usual 8 s. Takes effect at the next start.",
        choices: &[
            ("short", "", "short"),
            ("keep", "keep", "full length"),
        ],
        default_idx: 0,
        live: false,
        is_toggle: false,
    },
    ExtraDef {
        key: "fresh_autosave",
        victory_var: "XIAOHU_FRESH_AUTOSAVE",
        xiaohu_var: Some("VICTORY_FRESH_AUTOSAVE"),
        label_key: "setting.fresh_autosave.label",
        label_fallback: "Fresh autosave before missions (experimental)",
        about_key: "setting.fresh_autosave.about",
        about_fallback: "Keeps the game's own autosave young, so that there is one from shortly before when a mission or an encounter begins. While you play freely, the game is asked for its autosave once the last save is 10 minutes old, or 4 minutes when you get out of a vehicle. F3 asks for one at any time. Never in a mission and never over a save you made yourself; the autosave from before is copied to save-backups first. Changes at once.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: menu_defaults::FRESH_AUTOSAVE as usize,
        live: true,
        is_toggle: true,
    },
    ExtraDef {
        key: "display_mode",
        victory_var: "XIAOHU_DISPLAY_MODE",
        xiaohu_var: Some("XIAOHU_DISPLAY_MODE"),
        label_key: "look.start.display_mode.label",
        label_fallback: "Window mode",
        about_key: if menu_defaults::WINDOW_FILLS_SCREEN {
            "look.display_filled.about"
        } else {
            "look.start.display_mode.about"
        },
        about_fallback: if menu_defaults::WINDOW_FILLS_SCREEN {
            "Automatic fills the screen, without a frame: the smoothest way, with black bars where the picture has another shape. Window keeps a window, which Windows draws less smoothly. Changes at once and is kept. Alt+Enter switches too."
        } else {
            "Window or borderless full screen, at once and at every start. Alt+Enter also switches it while playing."
        },
        // The same order as `window_idx`. "Window" has a word of its own in the file: the empty line older
        // versions wrote for it could not be told from no choice at all (`window_of_old`).
        choices: &[
            (
                "automatic",
                "automatic",
                if menu_defaults::WINDOW_FILLS_SCREEN { "Automatic (full picture)" } else { "auto" },
            ),
            ("windowed", "windowed", "Window"),
            ("borderless", "borderless", "Full screen"),
        ],
        default_idx: 0,
        live: true,
        is_toggle: false,
    },
    ExtraDef {
        key: "hdr",
        victory_var: "XIAOHU_HDR",
        xiaohu_var: None,
        label_key: "setting.hdr.label",
        label_fallback: "HDR",
        about_key: "setting.hdr.about",
        about_fallback: "HDR10 output for an HDR monitor. Windows HDR must be on (Windows Settings > System > Display > Use HDR); with it off the game stays SDR. Off by default; takes effect at next start.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: 0,
        live: false,
        is_toggle: true,
    },
    ExtraDef {
        key: "hdr_peak",
        victory_var: "XIAOHU_HDR_MAX_NITS",
        xiaohu_var: None,
        label_key: "setting.hdr_peak.label",
        label_fallback: "HDR peak brightness",
        about_key: "setting.hdr_peak.about",
        about_fallback: "The brightest light the game aims for with HDR on, in nits. Auto takes what the monitor reports; set it lower if highlights clip, higher if the monitor under-reports. Takes effect at next start.",
        choices: &[
            ("auto", "", "Auto (display)"),
            ("400", "400", "400 nits"),
            ("600", "600", "600 nits"),
            ("800", "800", "800 nits"),
            ("1000", "1000", "1000 nits"),
            ("1500", "1500", "1500 nits"),
            ("2000", "2000", "2000 nits"),
            ("4000", "4000", "4000 nits"),
        ],
        default_idx: 0,
        live: false,
        is_toggle: false,
    },
    ExtraDef {
        key: "hdr_paper_white",
        victory_var: "XIAOHU_HDR_PAPER_WHITE",
        xiaohu_var: None,
        label_key: "setting.hdr_paper_white.label",
        label_fallback: "HDR UI brightness",
        about_key: "setting.hdr_paper_white.about",
        about_fallback: "How bright menus, the HUD and white text are with HDR on (paper white, in nits). Raise it in a bright room, lower it in a dark one. Takes effect at next start.",
        choices: &[
            ("80", "80", "80 nits"),
            ("100", "100", "100 nits"),
            ("120", "120", "120 nits"),
            ("default", "", "150 nits (default)"),
            ("200", "200", "200 nits"),
            ("250", "250", "250 nits"),
            ("300", "300", "300 nits"),
            ("400", "400", "400 nits"),
            ("500", "500", "500 nits"),
        ],
        default_idx: 3,
        live: false,
        is_toggle: false,
    },
    ExtraDef {
        key: "fps_pill",
        victory_var: "VICTORY_FPS_LINE",
        xiaohu_var: Some("XIAOHU_FPS_LINE"),
        label_key: "setting.fps_pill.label",
        label_fallback: "Corner FPS pill (1 Hz)",
        about_key: "setting.fps_pill.about",
        about_fallback: "Sleek obsidian + amber corner FPS and Frame Generation pill refreshed once per second (0.000 ms GPU cost while closed). Takes effect immediately.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: 1,
        live: true,
        is_toggle: true,
    },
    ExtraDef {
        key: "perf_panel",
        victory_var: "VICTORY_PANEL",
        xiaohu_var: Some("XIAOHU_PERF_OVERLAY"),
        label_key: "setting.perf_panel.label",
        label_fallback: "Perf telemetry panel (F9)",
        about_key: "setting.perf_panel.about",
        about_fallback: "Full Xiaohu performance telemetry panel in the top-left corner (frametime graph, 1%/0.1% lows, GPU%, VRAM pools, pipelines). F9 toggles it too.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: 0,
        live: true,
        is_toggle: true,
    },
    ExtraDef {
        key: "mnk_mode",
        victory_var: "VICTORY_MNK",
        xiaohu_var: None,
        label_key: "setting.mnk_mode.label",
        label_fallback: "Mouse & keyboard",
        about_key: "setting.mnk_mode.about",
        about_fallback: "Mouse and keyboard input backend: off (controller only), on (default, bindings.ini + live F1 Controls), FoxHound (raw mouse curve + live controls.txt), or Mapper (FoxHound controls.txt). Saved to victory-settings.txt; takes effect at next start.",
        choices: &[
            ("off", "0", "off"),
            ("on", "1", "on"),
            ("foxhound", "foxhound", "FoxHound"),
            ("mapper", "mapper", "Mapper"),
        ],
        default_idx: 1,
        live: false,
        is_toggle: false,
    },
    ExtraDef {
        key: "mnk_preset",
        victory_var: "XIAOHU_MNK_PRESET",
        xiaohu_var: None,
        label_key: "setting.mnk_preset.label",
        label_fallback: "M&K controls preset",
        about_key: "setting.mnk_preset.about",
        about_fallback: "Keyboard and mouse layout preset: Suggested (the default; an alternative layout many players prefer), Modern PC, or Classic PC. A layout chosen or edited in Controls is kept. Takes effect at next start (or switch live in Controls).",
        // "suggested" writes an empty value: no override, so the controls
        // file decides (a saved choice or edited layout is kept; an untouched
        // one gets Suggested). An explicit `suggested` / `default` value reads
        // back as this choice. Modern PC has its own value so it sticks.
        choices: &[
            ("suggested", "", "Suggested (default)"),
            ("modern", "modern", "Modern PC"),
            ("classic", "classic", "Classic PC"),
        ],
        default_idx: 0,
        live: false,
        is_toggle: false,
    },
    ExtraDef {
        key: "ds5_icons",
        victory_var: "VICTORY_DS5_ICONS",
        xiaohu_var: None,
        label_key: "setting.ds5_icons.label",
        label_fallback: "DualSense button icons",
        about_key: "setting.ds5_icons.about",
        about_fallback: "Show PlayStation DualSense button prompts instead of Xbox icons (auto by default when a DualSense pad is detected, on to force PlayStation, or off to force Xbox). Takes effect at next start.",
        choices: &[("off", "0", "off"), ("on", "1", "on"), ("auto", "", "auto")],
        default_idx: 2,
        live: false,
        is_toggle: false,
    },
    ExtraDef {
        key: "ds5_triggers",
        victory_var: "VICTORY_DS5_TRIGGERS",
        xiaohu_var: Some("XIAOHU_DS_TRIGGERS"),
        label_key: "setting.ds5_triggers.label",
        label_fallback: "DualSense adaptive triggers",
        about_key: "setting.ds5_triggers.about",
        about_fallback: "PS5 DualSense adaptive trigger resistance over USB or Bluetooth (off, on, on classic, test fixed, demo presets, or test release). Takes effect at next start.",
        choices: &[
            ("off", "", "off"),
            ("on", "1", "on"),
            ("classic", "classic", "On (Classic)"),
            ("test", "2", "Test (Fixed)"),
            ("demo", "3", "Demo (Presets)"),
            ("release", "release", "Test (Release)"),
        ],
        default_idx: 0,
        live: false,
        is_toggle: false,
    },
    ExtraDef {
        key: "pad_left_sens",
        victory_var: "XIAOHU_PAD_LEFT_SENS",
        xiaohu_var: Some("VICTORY_PAD_LEFT_SENS"),
        label_key: "setting.pad_left_sens.label",
        label_fallback: "Left stick: sensitivity",
        about_key: "setting.pad_left_sens.about",
        about_fallback: "How much a push of this stick counts. Over 100 % the end is reached sooner; under 100 % even a full push stays short of it. Menus and the weapon wheel follow it too. Under 100 % you may not be able to run.",
        choices: &[
            ("50", "50", "50 %"),
            ("60", "60", "60 %"),
            ("70", "70", "70 %"),
            ("80", "80", "80 %"),
            ("90", "90", "90 %"),
            ("100", "", "100 %"),
            ("110", "110", "110 %"),
            ("120", "120", "120 %"),
            ("130", "130", "130 %"),
            ("150", "150", "150 %"),
            ("200", "200", "200 %"),
        ],
        default_idx: 5,
        live: true,
        is_toggle: false,
    },
    ExtraDef {
        key: "pad_left_curve",
        victory_var: "XIAOHU_PAD_LEFT_CURVE",
        xiaohu_var: Some("VICTORY_PAD_LEFT_CURVE"),
        label_key: "setting.pad_left_curve.label",
        label_fallback: "Left stick: response curve",
        about_key: "setting.pad_left_curve.about",
        about_fallback: "Linear: the stick counts as far as you push it. Quadratic: small moves count less, for finer aim, and a full push stays a full push.",
        choices: &[("linear", "", "linear"), ("quadratic", "quadratic", "quadratic")],
        default_idx: 0,
        live: true,
        is_toggle: false,
    },
    ExtraDef {
        key: "pad_left_dead",
        victory_var: "XIAOHU_PAD_LEFT_DEADZONE",
        xiaohu_var: Some("VICTORY_PAD_LEFT_DEADZONE"),
        label_key: "setting.pad_left_dead.label",
        label_fallback: "Left stick: dead zone",
        about_key: "setting.pad_left_dead.about",
        about_fallback: "How far off its middle the stick may stand and still count as at rest. Helps with a worn stick that drifts. The game has a small dead zone of its own on top.",
        choices: &[
            ("off", "", "off"),
            ("2", "2", "2 %"),
            ("5", "5", "5 %"),
            ("8", "8", "8 %"),
            ("10", "10", "10 %"),
            ("15", "15", "15 %"),
            ("20", "20", "20 %"),
            ("25", "25", "25 %"),
            ("30", "30", "30 %"),
        ],
        default_idx: 0,
        live: true,
        is_toggle: false,
    },
    ExtraDef {
        key: "pad_right_sens",
        victory_var: "XIAOHU_PAD_RIGHT_SENS",
        xiaohu_var: Some("VICTORY_PAD_RIGHT_SENS"),
        label_key: "setting.pad_right_sens.label",
        label_fallback: "Right stick: sensitivity",
        about_key: "setting.pad_right_sens.about",
        about_fallback: "How much a push of this stick counts. Over 100 % the end is reached sooner; under 100 % even a full push stays short of it. Menus and the weapon wheel follow it too.",
        choices: &[
            ("50", "50", "50 %"),
            ("60", "60", "60 %"),
            ("70", "70", "70 %"),
            ("80", "80", "80 %"),
            ("90", "90", "90 %"),
            ("100", "", "100 %"),
            ("110", "110", "110 %"),
            ("120", "120", "120 %"),
            ("130", "130", "130 %"),
            ("150", "150", "150 %"),
            ("200", "200", "200 %"),
        ],
        default_idx: 5,
        live: true,
        is_toggle: false,
    },
    ExtraDef {
        key: "pad_right_curve",
        victory_var: "XIAOHU_PAD_RIGHT_CURVE",
        xiaohu_var: Some("VICTORY_PAD_RIGHT_CURVE"),
        label_key: "setting.pad_right_curve.label",
        label_fallback: "Right stick: response curve",
        about_key: "setting.pad_right_curve.about",
        about_fallback: "Linear: the stick counts as far as you push it. Quadratic: small moves count less, for finer aim, and a full push stays a full push.",
        choices: &[("linear", "", "linear"), ("quadratic", "quadratic", "quadratic")],
        default_idx: 0,
        live: true,
        is_toggle: false,
    },
    ExtraDef {
        key: "pad_right_dead",
        victory_var: "XIAOHU_PAD_RIGHT_DEADZONE",
        xiaohu_var: Some("VICTORY_PAD_RIGHT_DEADZONE"),
        label_key: "setting.pad_right_dead.label",
        label_fallback: "Right stick: dead zone",
        about_key: "setting.pad_right_dead.about",
        about_fallback: "How far off its middle the stick may stand and still count as at rest. Helps with a worn stick that drifts. The game has a small dead zone of its own on top.",
        choices: &[
            ("off", "", "off"),
            ("2", "2", "2 %"),
            ("5", "5", "5 %"),
            ("8", "8", "8 %"),
            ("10", "10", "10 %"),
            ("15", "15", "15 %"),
            ("20", "20", "20 %"),
            ("25", "25", "25 %"),
            ("30", "30", "30 %"),
        ],
        default_idx: 0,
        live: true,
        is_toggle: false,
    },
    ExtraDef {
        key: "pad_trigger_dead",
        victory_var: "XIAOHU_PAD_TRIGGER_DEADZONE",
        xiaohu_var: Some("VICTORY_PAD_TRIGGER_DEADZONE"),
        label_key: "setting.pad_trigger_dead.label",
        label_fallback: "Triggers: dead zone",
        about_key: "setting.pad_trigger_dead.about",
        about_fallback: "How far both triggers may be pulled and still count as let go. Helps with a trigger that no longer comes all the way back.",
        choices: &[
            ("off", "", "off"),
            ("5", "5", "5 %"),
            ("10", "10", "10 %"),
            ("15", "15", "15 %"),
            ("20", "20", "20 %"),
            ("30", "30", "30 %"),
        ],
        default_idx: 0,
        live: true,
        is_toggle: false,
    },
    ExtraDef {
        key: "pad_vibration",
        victory_var: "XIAOHU_PAD_VIBRATION",
        xiaohu_var: Some("VICTORY_PAD_VIBRATION"),
        label_key: "setting.pad_vibration.label",
        label_fallback: "Vibration strength",
        about_key: "setting.pad_vibration.about",
        about_fallback: "How strongly the controller shakes, compared with what the game asks for. Off keeps it still.",
        choices: &[
            ("off", "0", "off"),
            ("25", "25", "25 %"),
            ("50", "50", "50 %"),
            ("75", "75", "75 %"),
            ("100", "", "100 %"),
            ("125", "125", "125 %"),
            ("150", "150", "150 %"),
        ],
        default_idx: 4,
        live: true,
        is_toggle: false,
    },
    ExtraDef {
        key: "xbox_triggers",
        victory_var: "XIAOHU_XBOX_TRIGGER_RUMBLE",
        xiaohu_var: Some("VICTORY_XBOX_TRIGGER_RUMBLE"),
        label_key: "setting.xbox_triggers.label",
        label_fallback: "Xbox trigger vibration",
        about_key: "setting.xbox_triggers.about",
        about_fallback: "Lets the triggers of an Xbox One or Series controller shake as well: braking, wheelspin, impacts, shots. For one Xbox controller by cable or Xbox Wireless Adapter.",
        choices: &[("off", "0", "off"), ("on", "1", "on")],
        default_idx: 0,
        live: false,
        is_toggle: true,
    },
    ExtraDef {
        key: "ps_input",
        victory_var: "XIAOHU_DUALSENSE",
        xiaohu_var: Some("VICTORY_DUALSENSE"),
        label_key: "setting.ps_input.label",
        label_fallback: "PlayStation controller input",
        about_key: "setting.ps_input.about",
        about_fallback: "How a DualSense or DualShock 4 is read. Auto: directly, unless Windows already lists an Xbox controller. Direct: always, beside Xbox controllers. As an Xbox controller: only through Steam Input or DS4Windows; trigger effects and light bar are then theirs. If every press counts twice, choose Auto.",
        choices: &[
            ("auto", "", "auto"),
            ("direct", "1", "direct"),
            ("xbox", "0", "as an Xbox controller"),
        ],
        default_idx: 0,
        live: false,
        is_toggle: false,
    },
    ExtraDef {
        key: "ds_trigger_strength",
        victory_var: "XIAOHU_DS_TRIGGER_STRENGTH",
        xiaohu_var: Some("VICTORY_DS_TRIGGER_STRENGTH"),
        label_key: "setting.ds_trigger_strength.label",
        label_fallback: "Trigger resistance",
        about_key: "setting.ds_trigger_strength.about",
        about_fallback: "How firmly the DualSense triggers push back. Needs DualSense Adaptive Triggers on.",
        choices: &[("light", "light", "light"), ("normal", "", "normal"), ("strong", "strong", "strong")],
        default_idx: 1,
        live: true,
        is_toggle: false,
    },
    ExtraDef {
        key: "ds_light",
        victory_var: "XIAOHU_DS_LIGHTBAR",
        xiaohu_var: Some("VICTORY_DS_LIGHTBAR"),
        label_key: "setting.ds_light.label",
        label_fallback: "Light bar",
        about_key: "setting.ds_light.about",
        about_fallback: "The colour of the light bar of a DualSense or DualShock 4 that is read directly. From the game: the colours the game asks for, for example police red and blue. Its own: left as the controller has it.",
        choices: &[
            ("own", "", "its own"),
            ("game", "game", "from the game"),
            ("blue", "blue", "blue"),
            ("green", "green", "green"),
            ("red", "red", "red"),
            ("amber", "amber", "amber"),
            ("magenta", "magenta", "magenta"),
            ("purple", "purple", "purple"),
            ("white", "white", "white"),
            ("off", "off", "off"),
        ],
        default_idx: 0,
        live: true,
        is_toggle: false,
    },
];

pub(super) struct ExtraOpt {
    pub(super) def: &'static ExtraDef,
    pub(super) wanted: usize,
    pub(super) running: usize,
    pub(super) env_fixed: Option<String>,
    pub(super) source: Source,
}

pub(super) fn title_case_choice(s: &str) -> String {
    match s {
        "dlss" => return "DLSS".to_owned(),
        "dlaa" => return "DLAA".to_owned(),
        "native" => return "Native / DLAA".to_owned(),
        "fsr" => return "FSR".to_owned(),
        "xess" => return "XeSS".to_owned(),
        "mvfg" => return "MVFG".to_owned(),
        "2x" => return "2X".to_owned(),
        "3x" => return "3X".to_owned(),
        "4x" => return "4X".to_owned(),
        "5x" => return "5X".to_owned(),
        "6x" => return "6X".to_owned(),
        _ => {}
    }
    let mut out = String::with_capacity(s.len());
    let mut cap_next = true;
    for ch in s.chars() {
        if cap_next && ch.is_ascii_lowercase() {
            out.push(ch.to_ascii_uppercase());
            cap_next = false;
        } else {
            out.push(ch);
            cap_next = ch == ' ' || ch == '/' || ch == '(';
        }
    }
    out
}

pub(super) fn extra_choice_label_key(disp: &str) -> Option<&'static str> {
    match disp {
        "off" => Some("menu.choice.off"),
        "on" => Some("menu.choice.on"),
        "auto" => Some("menu.choice.auto"),
        "full length" => Some("menu.choice.full_length"),
        "short" => Some("menu.choice.short"),
        "normal" => Some("menu.choice.normal"),
        "better" => Some("menu.choice.better"),
        "best" => Some("menu.choice.best"),
        "Ray Reconstruction" => Some("menu.choice.ray_reconstruction"),
        "metal only" => Some("menu.choice.metal_only"),
        "everything" => Some("menu.choice.everything"),
        "low" => Some("menu.choice.low"),
        "linear" => Some("menu.choice.linear"),
        "quadratic" => Some("menu.choice.quadratic"),
        "light" => Some("menu.choice.light"),
        "strong" => Some("menu.choice.strong"),
        "direct" => Some("menu.choice.pad_direct"),
        "as an Xbox controller" => Some("menu.choice.pad_as_xbox"),
        "its own" => Some("menu.choice.light_own"),
        "from the game" => Some("menu.choice.light_game"),
        "blue" => Some("menu.choice.blue"),
        "green" => Some("menu.choice.green"),
        "red" => Some("menu.choice.red"),
        "amber" => Some("menu.choice.amber"),
        "magenta" => Some("menu.choice.magenta"),
        "purple" => Some("menu.choice.purple"),
        "white" => Some("menu.choice.white"),
        "Automatic (full picture)" => Some("look.display.automatic"),
        "Window" => Some("look.display.windowed"),
        "Full screen" => Some("look.display.borderless"),
        _ => None,
    }
}

pub(super) fn ray_tracing_display(idx: usize, card_default_on: bool) -> String {
    match idx {
        0 => {
            if card_default_on {
                "On (default)".to_owned()
            } else {
                "Off (default)".to_owned()
            }
        }
        1 => "Off (chosen)".to_owned(),
        _ => "On (chosen)".to_owned(),
    }
}

pub(super) fn parse_ray_tracing_choice(raw: &str) -> Option<usize> {
    let t = raw.trim();
    if t.is_empty() {
        return Some(0);
    }
    match t.to_ascii_lowercase().as_str() {
        "default" | "auto" => Some(0),
        "0" | "off" | "false" | "no" => Some(1),
        "1" | "on" | "true" | "yes" => Some(2),
        _ => None,
    }
}

pub(super) fn resolve_ray_tracing_menu_idx(
    ini_val: Option<&str>,
    victory_val: Option<&str>,
    env_val: Option<&str>,
) -> usize {
    let mut idx = 0usize;
    if let Some(i) = ini_val.and_then(parse_ray_tracing_choice) {
        idx = i;
    }
    if let Some(v) = victory_val {
        if v.trim().is_empty() {
            idx = 0;
        } else if let Some(i) = parse_ray_tracing_choice(v) {
            idx = i;
        }
    }
    if let Some(v) = env_val
        && let Some(i) = parse_ray_tracing_choice(v)
    {
        idx = i;
    }
    idx
}
/// Effective on/off state of a `ray_tracing` choice index (`0=default`, `1=off`, `2=on`)
/// given whether this GPU's automatic default is on (`card_default_on`).
pub(super) fn ray_tracing_effective_on(idx: usize, card_default_on: bool) -> bool {
    match idx {
        0 => card_default_on,
        1 => false,
        _ => true,
    }
}

/// Human-readable "Now / After a restart" value text for `ray_tracing`, resolving
/// the `default` choice to `On (default)` or `Off (default)` for this GPU.
pub(super) fn ray_tracing_state_display(idx: usize, card_default_on: bool) -> String {
    let on_word = title_case_choice(xiaohu_core::i18n::text("menu.choice.on"));
    let off_word = title_case_choice(xiaohu_core::i18n::text("menu.choice.off"));
    let def_word = xiaohu_core::i18n::text("menu.value.default");
    match idx {
        0 => {
            if card_default_on {
                format!("{on_word} ({def_word})")
            } else {
                format!("{off_word} ({def_word})")
            }
        }
        1 => off_word,
        _ => on_word,
    }
}

/// Canonical protocol value for `ray_tracing` in structured log lines.
pub(super) fn ray_tracing_canonical(idx: usize, card_default_on: bool) -> &'static str {
    match idx {
        0 => {
            if card_default_on {
                "on (default)"
            } else {
                "off (default)"
            }
        }
        1 => "off",
        _ => "on",
    }
}

impl ExtraOpt {
    pub(super) fn display_idx(&self, idx: usize) -> String {
        if self.def.key == "ray_tracing" {
            return ray_tracing_display(idx, xiaohu_gpu::hwrt_policy::decision().card_default_on);
        }
        let (ini_val, _, disp) = self.def.choices[idx.min(self.def.choices.len() - 1)];
        if ini_val == "default" && matches!(self.def.key, "console" | "ram_profile") {
            let def = title_case_choice(xiaohu_core::i18n::text("menu.value.default"));
            let by_mode = xiaohu_core::i18n::text("launcher.mode.fg_default");
            return format!("{def} ({by_mode})");
        }
        let text = match extra_choice_label_key(disp) {
            Some(k @ ("look.display.automatic" | "look.display.windowed" | "look.display.borderless")) => {
                xiaohu_core::i18n::text(k).to_owned()
            }
            Some(k) => title_case_choice(xiaohu_core::i18n::text(k)),
            None => disp.to_owned(),
        };
        if self.def.key == "hdr" {
            let row = hdr_display(&text, xiaohu_gpu::hdr::windows_hdr_on());
            // Turned on in Windows while the game ran: the title was told at its start that there is none.
            let later = idx == self.running && idx == self.wanted && xiaohu_gpu::hdr::waits_for_a_start();
            return if later { xiaohu_core::i18n::format("menu.hdr.after_restart", &[&row]) } else { row };
        }
        text
    }

    pub(super) fn current_live_idx(&self) -> usize {
        match self.def.key {
            "display_mode" => window_idx(xiaohu_gpu::window_choice()),
            "fps_pill" => usize::from(xiaohu_gpu::overlay::perf::pill_enabled()),
            "perf_panel" => usize::from(xiaohu_gpu::overlay::perf::stats_open()),
            _ => self.wanted,
        }
    }

    pub(super) fn is_restart_only(&self) -> bool {
        !self.def.live
    }

    pub(super) fn pending_restart_with_rt_default(&self, card_default_on: bool) -> bool {
        if self.def.live {
            return false;
        }
        if self.def.key == "ray_tracing" {
            return ray_tracing_effective_on(self.wanted, card_default_on)
                != ray_tracing_effective_on(self.running, card_default_on);
        }
        self.wanted != self.in_effect_idx()
    }

    /// The choice that runs. HDR that was asked for and that the title found none of at its start does not:
    /// whoever turns it off then has nothing to restart for.
    fn in_effect_idx(&self) -> usize {
        self.in_effect_idx_with(xiaohu_gpu::hdr::asked_and_not_there)
    }

    fn in_effect_idx_with(&self, no_hdr: impl FnOnce() -> bool) -> usize {
        const OFF: usize = 0;
        if self.def.key == "hdr" && self.wanted != self.running && no_hdr() { OFF } else { self.running }
    }

    pub(super) fn pending_restart(&self) -> bool {
        let card_default_on = if self.def.key == "ray_tracing" {
            xiaohu_gpu::hwrt_policy::decision().card_default_on
        } else {
            false
        };
        self.pending_restart_with_rt_default(card_default_on)
    }

    pub(super) fn in_effect_display(&self) -> String {
        if self.def.key == "ray_tracing" {
            return ray_tracing_state_display(
                self.running,
                xiaohu_gpu::hwrt_policy::decision().card_default_on,
            );
        }
        self.display_idx(self.in_effect_idx())
    }

    pub(super) fn saved_display(&self) -> String {
        if self.def.key == "ray_tracing" {
            return ray_tracing_state_display(
                self.wanted,
                xiaohu_gpu::hwrt_policy::decision().card_default_on,
            );
        }
        self.display_idx(self.wanted)
    }

    pub(super) fn in_effect_canonical(&self) -> &'static str {
        if self.def.key == "ray_tracing" {
            return ray_tracing_canonical(
                self.running,
                xiaohu_gpu::hwrt_policy::decision().card_default_on,
            );
        }
        self.def.choices[self.in_effect_idx().min(self.def.choices.len() - 1)].0
    }

    pub(super) fn saved_canonical(&self) -> &'static str {
        if self.def.key == "ray_tracing" {
            return ray_tracing_canonical(
                self.wanted,
                xiaohu_gpu::hwrt_policy::decision().card_default_on,
            );
        }
        self.def.choices[self.wanted.min(self.def.choices.len() - 1)].0
    }
}

/// The `display_mode` row's choice for a window choice.
const fn window_idx(choice: xiaohu_gpu::WindowChoice) -> usize {
    match choice {
        xiaohu_gpu::WindowChoice::Automatic | xiaohu_gpu::WindowChoice::WindowOfOld => 0,
        xiaohu_gpu::WindowChoice::Window => 1,
        xiaohu_gpu::WindowChoice::FullScreen => 2,
    }
}

/// The window choice of a `display_mode` row's choice.
const fn window_choice_of(idx: usize) -> xiaohu_gpu::WindowChoice {
    match idx {
        1 => xiaohu_gpu::WindowChoice::Window,
        2 => xiaohu_gpu::WindowChoice::FullScreen,
        _ => xiaohu_gpu::WindowChoice::Automatic,
    }
}

/// Whether the settings files hold a "Window" chosen in a version that had no word for it: an empty
/// `XIAOHU_DISPLAY_MODE=` line (the menu, Alt+Enter and the launcher wrote it, each only when the player went back
/// to the window), or `display_mode = windowed` in `settings.ini` with no line beside it. Whoever never touched
/// the row has neither.
fn window_of_old(ini: Option<&str>, victory: &[(String, String)]) -> bool {
    // Of a name written twice the last line counts, as everywhere.
    let last = |name: &str| victory.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim());
    let lines = [last("XIAOHU_DISPLAY_MODE"), last("VICTORY_DISPLAY_MODE")];
    if lines.iter().any(Option::is_some) {
        lines.into_iter().flatten().all(str::is_empty)
    } else {
        ini.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "windowed" | "window"))
    }
}

fn parse_extra(def: &ExtraDef, raw: &str) -> Option<usize> {
    let t = raw.trim();
    if def.key == "ray_tracing" {
        return parse_ray_tracing_choice(t);
    }
    if def.key == "skip_intro" {
        if t.is_empty() {
            return Some(0);
        }
        return match crate::modules::bink::parse_intro_setting(t) {
            Some(crate::modules::bink::IntroSetting::Auto) => Some(0),
            Some(crate::modules::bink::IntroSetting::On) => Some(1),
            Some(crate::modules::bink::IntroSetting::Off) => Some(2),
            None => None,
        };
    }
    if def.key == "display_mode"
        && matches!(
            t.to_ascii_lowercase().as_str(),
            "borderless" | "borderless-fullscreen" | "borderless_fullscreen" | "fullscreen" | "exclusive"
        )
    {
        return Some(window_idx(xiaohu_gpu::WindowChoice::FullScreen));
    }
    if def.key == "display_mode" && matches!(t.to_ascii_lowercase().as_str(), "auto" | "default") {
        return Some(window_idx(xiaohu_gpu::WindowChoice::Automatic));
    }
    if def.key == "mnk_mode" {
        return match t.to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "no" | "pad" | "controller" | "gamepad" => Some(0),
            "" | "1" | "on" | "true" | "yes" | "mnk" | "kbm" | "auto" | "default" => Some(1),
            "foxhound" => Some(2),
            "mapper" => Some(3),
            _ => None,
        };
    }
    if def.key == "ds5_icons" {
        return match t.to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "no" | "xbox" => Some(0),
            "1" | "on" | "true" | "yes" | "playstation" | "ps" | "dualsense" => Some(1),
            "" | "auto" | "default" => Some(2),
            _ => None,
        };
    }
    if def.key == "ps_input" {
        return match t.to_ascii_lowercase().as_str() {
            "" | "auto" | "default" => Some(0),
            "1" | "both" | "direct" | "on" => Some(1),
            "0" | "off" | "xbox" => Some(2),
            _ => None,
        };
    }
    if def.key == "graphics_preset" {
        // Another preset's key, set by hand, is neither of the two.
        return match t.to_ascii_lowercase().as_str() {
            "" | "default" | "series_s" | "series s" => Some(0),
            _ => (crate::title_presets::parse_key(t) == Some(crate::title_presets::LOW)).then_some(1),
        };
    }
    if def.key == "console" {
        return match t.to_ascii_lowercase().as_str() {
            "" | "default" => Some(0),
            "series_s" | "series-s" | "series s" => Some(1),
            "series_x" | "series-x" | "series x" => Some(2),
            _ => None,
        };
    }
    if def.key == "ram_profile" {
        return match t.to_ascii_lowercase().as_str() {
            "" | "default" | "auto" => Some(0),
            "0" | "off" | "false" | "no" => Some(1),
            "1" | "on" | "true" | "yes" => Some(2),
            _ => None,
        };
    }
    if SWITCH_ROWS.contains(&def.key) {
        // A number three of them take in place of "on".
        let number = |least: f64, most: f64| t.parse::<f64>().is_ok_and(|n| (least..=most).contains(&n));
        // The words the switches take, and `2` of the one that has it: it counts
        // as on, and stays 2 until the row is changed (`xiaohu_gpu::gi_fresh`).
        return match t.to_ascii_lowercase().as_str() {
            "" | "default" => Some(def.default_here()),
            "0" | "off" | "false" | "no" => Some(0),
            "1" | "on" | "true" | "yes" => Some(1),
            "2" | "strong" if def.key == "steady_shadows" => Some(1),
            // (Four choices, and three of the indoor light; "more" is what the second was called when there were two.)
            "2" if matches!(def.key, "reflection_rays" | "indoor_light") => Some(2),
            "3" | "rr" | "ray reconstruction" if def.key == "reflection_rays" => Some(3),
            "more" if def.key == "reflection_rays" => Some(1),
            "2" if def.key == "fast_detail" => Some(1),
            "auto" | "monitor" if def.key == "fg_by_load" => Some(1),
            _ if def.key == "fg_by_load" && number(40.0, 1000.0) => Some(1),
            _ if def.key == "steady_fps" && number(20.0, 144.0) => Some(1),
            _ if def.key == "road_ahead" && number(2.0, 4.0) => Some(1),
            word => def.choices.iter().position(|c| c.0 == word),
        };
    }
    if def.key == "mnk_preset" && t.eq_ignore_ascii_case("default") {
        // `default` now means the default preset (Suggested), never Modern PC.
        return Some(0);
    }
    def.choices
        .iter()
        .position(|&(ini, vic, disp)| {
            ini.eq_ignore_ascii_case(t)
                || (!vic.is_empty() && vic.eq_ignore_ascii_case(t))
                || (vic.is_empty() && t.is_empty())
                || disp.eq_ignore_ascii_case(t)
        })
        .or_else(|| nearest_nits_choice(def, t))
        .or_else(|| nearest_percent_choice(def, t))
}

/// A number of a controller row that is not in its list (`XIAOHU_PAD_LEFT_SENS=85`
/// typed by hand) counts as the nearest listed one, the first of equals: the row
/// shows what is in effect.
fn nearest_percent_choice(def: &ExtraDef, t: &str) -> Option<usize> {
    if !feel::PERCENT_ROWS.contains(&def.key) && def.key != "color_filter" {
        return None;
    }
    let want = t.trim_end_matches('%').trim_end().parse::<f32>().ok().filter(|v| v.is_finite() && *v >= 0.0)?;
    def.choices
        .iter()
        .enumerate()
        .filter_map(|(i, c)| Some((i, (feel::percent(c.0)? as f32 - want).abs())))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

/// A brightness in nits not in the list (`XIAOHU_HDR_MAX_NITS=1200` typed
/// by hand) shown as the nearest listed one, so the row tells roughly what
/// runs; the file keeps the typed number until the row is changed. The
/// default paper white choice stands for 150.
fn nearest_nits_choice(def: &ExtraDef, t: &str) -> Option<usize> {
    if !matches!(def.key, "hdr_peak" | "hdr_paper_white") {
        return None;
    }
    let want = t.parse::<f32>().ok().filter(|v| v.is_finite())?;
    def.choices
        .iter()
        .enumerate()
        .filter_map(|(i, &(ini, vic, _))| {
            let nits = if ini == "default" { 150.0 } else { vic.parse::<f32>().ok()? };
            Some((i, (nits - want).abs()))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

/// The HDR row's text: the choice, and "unavailable" when Windows HDR is
/// off for the display (the game then presents SDR whatever is chosen).
pub(super) fn hdr_display(choice: &str, windows_hdr_on: Option<bool>) -> String {
    if windows_hdr_on == Some(false) {
        format!("{choice} (unavailable: Windows HDR is off)")
    } else {
        choice.to_owned()
    }
}

/// Whether the row's value is handed on at the start. "Even frames" that nobody has chosen is not: its default is
/// for DLSS alone (`xiaohu_gpu::dlssfg`), and handed on it would count as chosen, for every generator. Nor are the
/// five whose switches know their default themselves: a value the row does not understand is left to them. The light
/// bar's is one as well: a colour typed as `RRGGBB` is none of the row's.
fn applied_at_start(def: &ExtraDef, source: Source) -> bool {
    (def.live || def.key == "dlss_preset") && !(matches!(def.key, "even_frames" | "fg_by_load" | "fg_room" | "adaptive_frame" | "neural_forecast" | "skip_hidden" | "tune_pc" | "fast_detail" | "ds_light") && source == Source::Default)
}

fn apply_extra(def: &ExtraDef, idx: usize) {
    match def.key {
        "dlss_preset" => {
            let ini = def.choices.get(idx).map_or("auto", |c| c.0);
            let preset = match ini {
                "auto" => None, // Default: Preset M (Transformer Gen 2) in xiaohu_gpu::dlss
                "m" => Some(xiaohu_gpu::dlss::PRESET_M),
                "k" => Some(xiaohu_gpu::dlss::PRESET_K),
                "e" => Some(xiaohu_gpu::dlss::PRESET_E),
                "f" => Some(xiaohu_gpu::dlss::PRESET_F),
                "j" => Some(xiaohu_gpu::dlss::PRESET_J),
                "l" => Some(xiaohu_gpu::dlss::PRESET_L),
                _ => None,
            };
            xiaohu_gpu::dlss::ask_preset(preset);
        }
        "display_mode" => xiaohu_gpu::set_window_choice(window_choice_of(idx)),
        "fps_pill" => xiaohu_gpu::overlay::perf::set_pill_enabled(idx != 0),
        "perf_panel" => xiaohu_gpu::overlay::perf::set_stats_open(idx != 0),
        "even_frames" => xiaohu_gpu::dlssfg::ask_even_show(idx != 0),
        "steady_shadows" => xiaohu_gpu::gi_fresh::ask_on(idx != 0),
        "color_filter" => crate::color_filter::ask(feel::percent(def.choices[idx].0).unwrap_or(100)),
        "fg_by_load" => xiaohu_gpu::dlssfg::ask_auto(idx != 0),
        "fg_room" => xiaohu_gpu::cardmem::ask_fg_room(idx != 0),
        "adaptive_frame" => xiaohu_gpu::brain::ask(idx != 0),
        "neural_forecast" => xiaohu_gpu::brain::ask_neural(idx != 0),
        "skip_hidden" => xiaohu_gpu::brain::ask_skip_hidden(idx != 0),
        "tune_pc" => xiaohu_gpu::tuner::ask(idx != 0),
        "fast_detail" => crate::fast_detail::ask(idx != 0),
        "phone_photos" => crate::phone_photos::ask(idx != 0),
        "fresh_autosave" => crate::fresh_autosave::ask(idx != 0),
        "ds_light" => crate::modules::gameinput::ask_light(def.choices[idx].0),
        row => {
            feel::ask(row, def.choices[idx].0);
        }
    }
}

/// Returns the primary `victory-settings.txt` key written for a `SETTINGS` option.
pub(super) fn victory_key_for_opt(key: &str) -> String {
    match key {
        "upscaler" => "VICTORY_UPSCALER".to_owned(),
        "upscaler_mode" => "VICTORY_MENU_DLSS".to_owned(),
        "upscaler_stabilise" => "XIAOHU_DLSS_STABILISE".to_owned(),
        "reflection_calm" => "XIAOHU_REFL_CALM".to_owned(),
        "upscaler_sharpening" => "VICTORY_NIS_SHARPEN".to_owned(),
        "shadow_sharpness" => "XIAOHU_SHADOW_SHARPNESS".to_owned(),
        "resolution" => "VICTORY_RESOLUTION".to_owned(),
        "frame_generation" => "VICTORY_MENU_FRAMEGEN".to_owned(),
        "mfg_unlocker" => "XIAOHU_MFG_UNLOCKER".to_owned(),
        "frame_generator" => "VICTORY_MENU_FG_TYPE".to_owned(),
        "frame_rate" => "VICTORY_MENU_FPS".to_owned(),
        "reflex" => "VICTORY_REFLEX".to_owned(),
        "antilag2" => "VICTORY_ANTILAG2".to_owned(),
        "frame_warp" => "XIAOHU_FRAME_WARP".to_owned(),
        "dlss_nr" => "XIAOHU_DLSS_NR".to_owned(),
        "exposure" => "XIAOHU_EXPOSURE".to_owned(),
        "texture_detail" => "XIAOHU_TEXTURE_DETAIL".to_owned(),
        "aniso_16" => "XIAOHU_ANISO_16".to_owned(),
        "draw_scale" => "XIAOHU_DRAW_SCALE".to_owned(),
        "first_person" => "XIAOHU_FIRST_PERSON".to_owned(),
        "view_menu" => "XIAOHU_VIEW_MENU".to_owned(),
        "weather" => "XIAOHU_WEATHER".to_owned(),
        "language" => "XIAOHU_LANGUAGE".to_owned(),
        "nvapi_cvv" => "XIAOHU_CVV".to_owned(),
        "vsync" => "XIAOHU_VSYNC".to_owned(),
        other => format!("XIAOHU_SETTING_{}", other.to_ascii_uppercase()),
    }
}

/// Returns all `(key, value)` pairs written to `victory-settings.txt` for a
/// `SETTINGS` option and choice (`None` = default), shared between the F1
/// menu save path and `victory.exe settings-schema`.
pub(super) fn victory_writes_for_opt(key: &str, pick_text: Option<&str>) -> Vec<(String, String)> {
    match key {
        "upscaler" => match pick_text {
            // Never write VICTORY_UPSCALER=off to victory-settings.txt: unhooking
            // amd_fidelityfx_loader_xbox.dll breaks Series S (unimplemented Xbox FSR4 ->
            // black screen) and gets stuck even after switching upscaler_mode back.
            // settings.ini persists `upscaler = off` (OWN) cleanly while keeping hooks safe.
            Some("off") => vec![
                ("VICTORY_UPSCALER".to_owned(), String::new()),
                ("VICTORY_MENU_DLSS".to_owned(), "off".to_owned()),
                ("VICTORY_PC_FSR".to_owned(), String::new()),
            ],
            Some("fsr") => vec![
                ("VICTORY_UPSCALER".to_owned(), "fsr".to_owned()),
                ("VICTORY_PC_FSR".to_owned(), "1".to_owned()),
            ],
            Some("dlss") => vec![
                ("VICTORY_UPSCALER".to_owned(), "dlss".to_owned()),
                ("VICTORY_PC_FSR".to_owned(), String::new()),
            ],
            Some("xess") => vec![
                ("VICTORY_UPSCALER".to_owned(), "xess".to_owned()),
                ("VICTORY_PC_FSR".to_owned(), String::new()),
            ],
            _ => vec![
                ("VICTORY_UPSCALER".to_owned(), String::new()),
                ("VICTORY_PC_FSR".to_owned(), String::new()),
            ],
        },
        "upscaler_mode" => {
            let v = match pick_text {
                Some("native") => "dlaa",
                Some("ultra quality") => "ultraquality",
                Some("ultra performance") => "ultraperformance",
                Some(t) => t,
                None => "",
            };
            vec![("VICTORY_MENU_DLSS".to_owned(), v.to_owned())]
        }
        "upscaler_sharpening" => {
            let v = match pick_text {
                None => "",
                Some("off") => "off",
                Some("1") => "1.0",
                Some(t) => t,
            };
            vec![("VICTORY_NIS_SHARPEN".to_owned(), v.to_owned())]
        }
        "resolution" => {
            let menu_res = match pick_text {
                Some("3840x2160") => "4k",
                Some("2560x1440") => "1440",
                Some("1920x1080") => "1080",
                Some("1664x936") => "936",
                Some("1280x720") => "720",
                _ => "",
            };
            let full_res = pick_text.unwrap_or("");
            vec![
                ("VICTORY_MENU_RES".to_owned(), menu_res.to_owned()),
                ("VICTORY_RESOLUTION".to_owned(), full_res.to_owned()),
            ]
        }
        "frame_generation" => {
            let v = match pick_text {
                None => "",
                Some("off") => "0",
                Some("2x") => "2",
                Some("3x") => "3",
                Some("4x") => "4",
                Some("5x") => "5",
                Some("6x") => "6",
                Some(t) => t,
            };
            vec![("VICTORY_MENU_FRAMEGEN".to_owned(), v.to_owned())]
        }
        "mfg_unlocker" => {
            let v = match pick_text {
                Some("on") => "1",
                Some("off") => "0",
                _ => "",
            };
            vec![("XIAOHU_MFG_UNLOCKER".to_owned(), v.to_owned())]
        }
        "frame_generator" => {
            let v = pick_text.unwrap_or("auto");
            vec![("VICTORY_MENU_FG_TYPE".to_owned(), v.to_owned())]
        }
        "frame_rate" => match pick_text {
            Some("uncapped") => vec![
                ("VICTORY_MENU_FPS".to_owned(), "1000".to_owned()),
                ("VICTORY_FRAME_INTERVAL_MS".to_owned(), "0".to_owned()),
            ],
            Some(t) => vec![
                ("VICTORY_MENU_FPS".to_owned(), t.to_owned()),
                ("VICTORY_FRAME_INTERVAL_MS".to_owned(), String::new()),
            ],
            None => vec![
                ("VICTORY_MENU_FPS".to_owned(), String::new()),
                ("VICTORY_FRAME_INTERVAL_MS".to_owned(), String::new()),
            ],
        },
        "reflex" => vec![("VICTORY_REFLEX".to_owned(), pick_text.unwrap_or("").to_owned())],
        "antilag2" => {
            let v = match pick_text {
                Some("on") => "1",
                Some("off") => "0",
                _ => "",
            };
            vec![("VICTORY_ANTILAG2".to_owned(), v.to_owned())]
        }
        "frame_warp" => {
            let v = match pick_text {
                Some("on") => "1",
                Some("off") => "0",
                _ => "",
            };
            vec![
                ("XIAOHU_FRAME_WARP".to_owned(), v.to_owned()),
                ("VICTORY_FRAME_WARP".to_owned(), v.to_owned()),
            ]
        }
        "dlss_nr" => {
            let v = match pick_text {
                Some("on") => "1",
                Some("off") => "0",
                _ => "",
            };
            vec![
                ("XIAOHU_DLSS_NR".to_owned(), v.to_owned()),
                ("VICTORY_DLSS_NR".to_owned(), v.to_owned()),
            ]
        }
        "aniso_16" => {
            let v = match pick_text {
                Some("on") => "1",
                Some("off") => "0",
                _ => "",
            };
            vec![
                ("XIAOHU_ANISO_16".to_owned(), v.to_owned()),
                ("VICTORY_ANISO_16".to_owned(), v.to_owned()),
            ]
        }
        "vsync" => {
            let v = match pick_text {
                Some("on") => "1",
                Some("off") => "0",
                _ => "",
            };
            vec![("XIAOHU_VSYNC".to_owned(), v.to_owned())]
        }
        other => vec![(victory_key_for_opt(other), pick_text.unwrap_or("").to_owned())],
    }
}

/// Syncs a `SETTINGS` option to its `victory-settings.txt` key(s) in one
/// atomic save while preserving all foreign keys and comments.
pub(super) fn sync_victory_for_opt(key: &str, pick_text: Option<&str>) {
    let mut pairs = victory_writes_for_opt(key, pick_text);
    // Switching upscaler away from `off` clears a stale `VICTORY_MENU_DLSS=off`
    // without touching an explicit upscaler mode (`quality`, `balanced`, etc.).
    if key == "upscaler" && pick_text != Some("off") {
        let cur = file::victory_txt::read_all();
        if cur
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case("VICTORY_MENU_DLSS"))
            .is_some_and(|(_, v)| v.eq_ignore_ascii_case("off"))
        {
            pairs.push(("VICTORY_MENU_DLSS".to_owned(), String::new()));
        }
    }
    let refs: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let aliases: &[&str] = match key {
        "frame_generation" => &[
            "XIAOHU_FRAME_GENERATION",
            "VICTORY_FRAME_GENERATION",
            "XIAOHU_FRAMEGEN",
            "XIAOHU_FRAMEGEN_X",
        ],
        "mfg_unlocker" => &["VICTORY_MFG_UNLOCKER"],
        "frame_generator" => &["XIAOHU_FRAME_GENERATOR", "VICTORY_FRAME_GENERATOR"],
        "upscaler" => &["XIAOHU_UPSCALER"],
        "upscaler_mode" => &["XIAOHU_UPSCALER_SCALE", "VICTORY_UPSCALER_SCALE"],
        "upscaler_stabilise" => &["VICTORY_DLSS_STABILISE"],
        "reflection_calm" => &["VICTORY_REFL_CALM"],
        "upscaler_sharpening" => &["XIAOHU_SHARPENING"],
        "shadow_sharpness" => &["VICTORY_SHADOW_SHARPNESS"],
        "exposure" => &["VICTORY_EXPOSURE"],
        "texture_detail" => &["VICTORY_TEXTURE_DETAIL"],
        "resolution" => &["XIAOHU_RESOLUTION"],
        "frame_rate" => &[
            "XIAOHU_FRAME_RATE",
            "VICTORY_FRAME_RATE",
            "VICTORY_FPS_CAP",
            "XIAOHU_FRAME_INTERVAL_MS",
        ],
        "reflex" => &["XIAOHU_REFLEX"],
        "antilag2" => &["XIAOHU_ANTILAG2"],
        "vsync" => &[
            "VICTORY_VSYNC",
            "XIAOHU_TEARING",
            "VICTORY_TEARING",
            "XIAOHU_NO_TEARING",
            "VICTORY_NO_TEARING",
        ],
        "draw_scale" => &["VICTORY_DRAW_SCALE"],
        "first_person" => &["VICTORY_FIRST_PERSON"],
        "view_menu" => &["VICTORY_VIEW_MENU"],
        "weather" => &["VICTORY_WEATHER"],
        "language" => &["VICTORY_LANGUAGE"],
        "nvapi_cvv" => &["VICTORY_CVV"],
        _ => &[],
    };
    if let Err(e) = file::victory_txt::update_many_clearing_aliases(&refs, aliases) {
        tracing::debug!("settings: victory-settings.txt not updated for {key} ({e})");
    }
}

/// Syncs an `EXTRAS` choice to `victory-settings.txt`, clearing any shadowing
/// `XIAOHU_*` / `VICTORY_*` alias keys already present in the file.
pub(super) fn sync_victory_for_extra(
    def: &ExtraDef,
    victory_val: &str,
) -> std::io::Result<PathBuf> {
    let read_keys = schema::extra_read_keys(def);
    let mut aliases: Vec<&str> = read_keys
        .iter()
        .map(String::as_str)
        .filter(|k| !k.eq_ignore_ascii_case(def.victory_var))
        .collect();
    let mut pairs: Vec<(&str, &str)> = vec![(def.victory_var, victory_val)];
    if def.key == "graphics_preset" {
        // As the launcher writes it: a preset of the game also asks for its own
        // picture settings in place of the player's, and clears the old alias.
        pairs.push(("XIAOHU_PRESET_SETTINGS", if victory_val.is_empty() { "" } else { "1" }));
        aliases.push("VICTORY_PRESET_SETTINGS");
    }
    file::victory_txt::update_many_clearing_aliases(&pairs, &aliases)
}

/// Maps a `XIAOHU_*` environment variable name to its backwards-compatible
/// `VICTORY_*` alias (read alongside `XIAOHU_*`).
pub(super) fn victory_env_alias(xiaohu_var: &str) -> Option<&'static str> {
    match xiaohu_var {
        "XIAOHU_LANGUAGE" => Some("VICTORY_LANGUAGE"),
        "XIAOHU_RESOLUTION" => Some("VICTORY_RESOLUTION"),
        "XIAOHU_FRAME_RATE" => Some("VICTORY_FRAME_RATE"),
        "XIAOHU_UPSCALER" => Some("VICTORY_UPSCALER"),
        "XIAOHU_UPSCALER_SCALE" => Some("VICTORY_UPSCALER_SCALE"),
        "XIAOHU_DLSS_STABILISE" => Some("VICTORY_DLSS_STABILISE"),
        "XIAOHU_REFL_CALM" => Some("VICTORY_REFL_CALM"),
        "XIAOHU_SHARPENING" => Some("VICTORY_NIS_SHARPEN"),
        "XIAOHU_SHADOW_SHARPNESS" => Some("VICTORY_SHADOW_SHARPNESS"),
        "XIAOHU_EXPOSURE" => Some("VICTORY_EXPOSURE"),
        "XIAOHU_FRAME_GENERATION" => Some("VICTORY_FRAME_GENERATION"),
        "XIAOHU_MFG_UNLOCKER" => Some("VICTORY_MFG_UNLOCKER"),
        "XIAOHU_FRAME_GENERATOR" => Some("VICTORY_FRAME_GENERATOR"),
        "XIAOHU_REFLEX" => Some("VICTORY_REFLEX"),
        "XIAOHU_ANTILAG2" => Some("VICTORY_ANTILAG2"),
        "XIAOHU_FRAME_WARP" => Some("VICTORY_FRAME_WARP"),
        "XIAOHU_DLSS_NR" => Some("VICTORY_DLSS_NR"),
        "XIAOHU_TEXTURE_DETAIL" => Some("VICTORY_TEXTURE_DETAIL"),
        "XIAOHU_ANISO_16" => Some("VICTORY_ANISO_16"),
        "XIAOHU_DRAW_SCALE" => Some("VICTORY_DRAW_SCALE"),
        "XIAOHU_CVV" => Some("VICTORY_CVV"),
        "XIAOHU_VSYNC" => Some("VICTORY_VSYNC"),
        "XIAOHU_FIRST_PERSON" => Some("VICTORY_FIRST_PERSON"),
        "XIAOHU_VIEW_MENU" => Some("VICTORY_VIEW_MENU"),
        "XIAOHU_WEATHER" => Some("VICTORY_WEATHER"),
        _ => None,
    }
}

/// Which settings that make the title build its renderer's resources again wait for the next
/// start (`XIAOHU_RESET_NEXT_START`).
///
/// Each such change lays the title's pool of render targets out anew, half a gigabyte to
/// nearly one, while the old one may still be held. On an Arc B580 with 12 GB (8 Dec 2026,
/// logs of a player) a few of them in a row took the card past its memory, and from then on
/// the game stood at 2 fps until it was closed; a run without them never got there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResetWait {
    /// None: every change takes effect at once.
    None,
    /// The title's own settings. The upscaler and its mode, which are ours, stay live.
    Title,
    /// The upscaler and its mode too.
    All,
}

impl ResetWait {
    fn holds(self, target: Target) -> bool {
        match self {
            Self::None => false,
            Self::Title => target.in_block(),
            Self::All => true,
        }
    }
}

/// The reason shown for a setting that waits by [`ResetWait`]: the sentence the menu has for
/// it in every language (`setting.start_reason.rt_local_shadows`).
const RESET_AT_START: &str = "the title takes the value while it runs, but draws with it only once its renderer's resources are made again";

fn reset_wait_for(raw: Option<&str>, intel: bool) -> ResetWait {
    match raw.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => ResetWait::None,
        Some("1" | "on" | "true" | "yes") => ResetWait::Title,
        Some("all") => ResetWait::All,
        _ if intel => ResetWait::Title,
        _ => ResetWait::None,
    }
}

/// [`reset_wait_for`] of the environment, read once, and of the card, known once the title
/// has made its device.
fn reset_wait() -> ResetWait {
    static ASKED: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let asked = ASKED.get_or_init(|| {
        ["XIAOHU_RESET_NEXT_START", "VICTORY_RESET_NEXT_START"]
            .into_iter()
            .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
    });
    reset_wait_for(asked.as_deref(), xiaohu_gpu::is_intel())
}

/// Who makes frame generation's frames in this run, for the menu's rows of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameMaker {
    /// The layer: its generators and their pacing change while the title runs.
    Ours,
    /// NVIDIA's Streamline (`xiaohu_gpu::slfg`), with DLSS alone and at times of
    /// its own; a start with another generator chosen goes without it.
    Streamline,
    /// Streamline, and at every start as this one was made: the player named it
    /// (`XIAOHU_FG_BACKEND`), or it is there for another program's generator.
    StreamlineAlways,
}

fn frame_maker() -> FrameMaker {
    if !menu::rows_checked() || !xiaohu_gpu::slfg::live() {
        FrameMaker::Ours
    } else if xiaohu_gpu::slfg::ends_with_another_generator() {
        FrameMaker::Streamline
    } else {
        FrameMaker::StreamlineAlways
    }
}

/// Why "Frame generator" waits for the next start with [`FrameMaker::Streamline`].
const STREAMLINE_MAKES_FRAMES: &str = "NVIDIA's Streamline makes the frames in this run, with DLSS alone";

impl Opt {
    /// What the player's choice asks for; nothing while the row does nothing
    /// ([`menu::RENDER_SCALE`]), so that a value saved in an older version
    /// neither goes into the title's settings nor counts for the sharpness
    /// of the textures. It stays in the files.
    fn written(&self) -> Option<f64> {
        if self.def.key == menu::RENDER_SCALE && !xiaohu_gpu::dlss::own_sizes_active() {
            return None;
        }
        self.env
            .as_ref()
            .map(|e| e.1)
            .or_else(|| self.running.map(|i| self.def.choices[i].value))
            // (The frame rate goes by the screen where nobody chose one.)
            .or_else(|| by_screen::in_force(self))
    }

    /// What is in force with nothing chosen: the limit that goes by the screen, or the title's own value.
    fn unchosen(&self) -> Option<f64> {
        by_screen::in_force(self).or(self.title)
    }

    fn when(&self, live: bool) -> When {
        self.when_guarded(live, frame_maker(), xiaohu_gpu::framereset::wanted())
    }

    fn when_with(&self, live: bool, maker: FrameMaker) -> When {
        self.when_guarded(live, maker, xiaohu_gpu::framereset::wanted())
    }

    /// [`Self::when`], `guarded` being whether the title's frame reset is
    /// (`XIAOHU_RESET_GUARD`): off, a switch of the shadows' own texture is
    /// taken at once.
    fn when_guarded(&self, live: bool, maker: FrameMaker, guarded: bool) -> When {
        let declared = match self.def.when {
            When::Start(_) if !guarded && SHADOW_TEXTURE_KEYS.contains(&self.def.key) => When::Now,
            when => when,
        };
        match declared {
            _ if self.def.target == Target::FrameGenerator && maker == FrameMaker::Streamline => {
                When::Start(STREAMLINE_MAKES_FRAMES)
            }
            When::Now | When::Reset if !live && self.def.target.in_block() => {
                When::Start("no hook of the condition of the settings manager's update")
            }
            When::Reset if reset_wait().holds(self.def.target) => When::Start(RESET_AT_START),
            When::Reset
                if matches!(self.def.target, Target::Upscaler | Target::UpscalerScale)
                    && !xiaohu_gpu::dlss::live() =>
            {
                When::Start("neither DLSS nor FSR is there, or no hook of the title's frame reset")
            }
            w => w,
        }
    }

    /// The title's value as it takes effect: its own, but for the render
    /// scale, whose own upscaler renders at two thirds whatever it holds
    /// (`xiaohu_gpu::dlss` `own_sizes`) while it is left to the title.
    pub(crate) fn title_in_effect(&self) -> Option<f64> {
        if self.def.key == "scaling_mode" {
            return self.def.choices.iter().find(|c| c.text == "2/3").map(|c| c.value);
        }
        self.title
    }

    fn text(&self, pick: Pick) -> String {
        match pick {
            Some(i) => self.def.choices[i].text.to_owned(),
            None if let Some(ours) = self.def.target.layer_default() => format!("default ({ours})"),
            None if self.def.key == "scaling_mode" => "title (console default)".to_owned(),
            None if let Some(n) = by_screen::number(self) => format!("default ({n} on this screen)"),
            None => match self.title_in_effect() {
                Some(v) => format!("title ({})", self.number(v)),
                None => "title".to_owned(),
            },
        }
    }

    /// Display text for the Xiaohu glass overlay menu (localised).
    fn display_text(&self, pick: Pick) -> String {
        match pick {
            Some(i) => display_choice(self.def.target, self.def.choices[i].text),
            None if let Some(ours) = self.def.target.layer_default() => {
                let default_word = title_case_choice(xiaohu_core::i18n::text("menu.value.default"));
                let ours_label = match self.def.target {
                    Target::Upscaler => "DLSS / XeSS / FSR".to_owned(),
                    Target::FrameGenerator => "DLSS / FSR".to_owned(),
                    _ => display_choice(self.def.target, ours),
                };
                format!("{default_word} ({ours_label})")
            }
            None if self.def.key == "scaling_mode" => {
                let title_word = title_case_choice(xiaohu_core::i18n::text("menu.value.title"));
                format!("{title_word} ({})", xiaohu_core::i18n::text("menu.value.console_default"))
            }
            None if let Some(n) = by_screen::number(self) => {
                let default_word = title_case_choice(xiaohu_core::i18n::text("menu.value.default"));
                format!("{default_word} ({})", xiaohu_core::i18n::format("menu.value.by_screen", &[&n]))
            }
            None => {
                let title_word = title_case_choice(xiaohu_core::i18n::text("menu.value.title"));
                match self.title_in_effect() {
                    Some(v) => {
                        let shown = display_choice(self.def.target, &self.number(v));
                        format!("{title_word} ({shown})")
                    }
                    None => title_word,
                }
            }
        }
    }

    /// True when this option is a pure off/on boolean toggle switch.
    fn is_toggle(&self) -> bool {
        self.def.choices.len() == 2
            && self.def.choices[0].text == "off"
            && self.def.choices[1].text == "on"
    }

    /// Effective boolean state for a toggle switch option.
    fn toggle_on(&self) -> bool {
        self.toggle_state(self.wanted)
    }

    fn toggle_state(&self, pick: Pick) -> bool {
        match pick {
            Some(i) => self.def.choices[i].value != 0.0,
            None => self
                .title
                .map(|v| v != 0.0)
                .unwrap_or_else(|| self.def.target.layer_default() == Some("on")),
        }
    }

    pub(super) fn is_restart_only(&self, live: bool) -> bool {
        matches!(self.when(live), When::Start(_))
    }

    fn effective_value(&self, pick: Pick, env_override: Option<&(String, f64)>) -> Option<f64> {
        if let Some((_, v)) = env_override {
            return Some(*v);
        }
        if let Some(i) = pick {
            return Some(self.def.choices[i].value);
        }
        if let Some(v) = self.unchosen() {
            return Some(v);
        }
        self.def
            .target
            .layer_default()
            .and_then(|d| parse(self.def, d).flatten())
            .map(|i| self.def.choices[i].value)
            // It waits for a start only where Streamline runs DLSS ([`FrameMaker`]): that is what its default is there.
            .or_else(|| (self.def.target == Target::FrameGenerator).then_some(1.0))
    }

    pub(super) fn pending_restart(&self, live: bool) -> bool {
        self.pending_at(self.when(live))
    }

    fn pending_at(&self, when: When) -> bool {
        if !matches!(when, When::Start(_)) || self.env.is_some() {
            return false;
        }
        if self.running_env.is_none() && self.wanted == self.running {
            return false;
        }
        match (
            self.effective_value(self.running, self.running_env.as_ref()),
            self.effective_value(self.wanted, None),
        ) {
            (Some(in_effect), Some(saved)) => (in_effect - saved).abs() >= 1e-4,
            _ => true,
        }
    }

    pub(super) fn in_effect_display(&self) -> String {
        if let Some((raw, _)) = &self.running_env {
            return title_case_choice(raw);
        }
        if self.is_toggle() {
            let key = if self.toggle_state(self.running) {
                "menu.choice.on"
            } else {
                "menu.choice.off"
            };
            return title_case_choice(xiaohu_core::i18n::text(key));
        }
        self.display_text(self.running)
    }

    pub(super) fn saved_display(&self) -> String {
        if let Some((raw, _)) = &self.env {
            return title_case_choice(raw);
        }
        if self.is_toggle() {
            let key = if self.toggle_on() {
                "menu.choice.on"
            } else {
                "menu.choice.off"
            };
            return title_case_choice(xiaohu_core::i18n::text(key));
        }
        self.display_text(self.wanted)
    }

    pub(super) fn in_effect_canonical(&self) -> String {
        if let Some((raw, _)) = &self.running_env {
            return raw.clone();
        }
        match self.running {
            Some(i) => self.def.choices[i].text.to_owned(),
            None => self
                .unchosen()
                .map(|v| self.number(v))
                .or_else(|| self.def.target.layer_default().map(str::to_owned))
                .unwrap_or_else(|| "default".to_owned()),
        }
    }

    pub(super) fn saved_canonical(&self) -> String {
        if let Some((raw, _)) = &self.env {
            return raw.clone();
        }
        match self.wanted {
            Some(i) => self.def.choices[i].text.to_owned(),
            None => self
                .unchosen()
                .map(|v| self.number(v))
                .or_else(|| self.def.target.layer_default().map(str::to_owned))
                .unwrap_or_else(|| "default".to_owned()),
        }
    }

    fn number(&self, v: f64) -> String {
        value_text(self.def, v)
    }
}

/// The text of value `v` of an option: its choice's word, else the number.
pub(crate) fn value_text(def: &Setting, v: f64) -> String {
    if let Some(c) = def.choices.iter().find(|c| (c.value - v).abs() < 1e-4) {
        return c.text.to_owned();
    }
    if let Some(text) = def.title_only_choice(v) {
        return text.to_owned();
    }
    if let Target::OutputSize { .. } = def.target {
        let (w, h) = size_of(v);
        return format!("{w}x{h}");
    }
    let t = format!("{v:.3}");
    t.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// Quiet window before handing over `When::Reset` block changes while the
/// settings menu is open, so rapid stepping through options coalesces into one
/// frame reset.
const RESET_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(750);

/// How long the upscaler's two rows wait after the last step in the open menu before the renderer is made anew
/// (`XIAOHU_UPSCALER_REST_MS`). Longer than [`RESET_DEBOUNCE`]: a player reads what each choice says, and the steps
/// in the logs lie 0.5 to 2.3 s apart.
const UPSCALER_REST: std::time::Duration = std::time::Duration::from_millis(1500);

fn upscaler_rest_for(raw: Option<&str>) -> std::time::Duration {
    raw.and_then(|t| t.trim().parse::<u64>().ok())
        .map_or(UPSCALER_REST, |ms| std::time::Duration::from_millis(ms.min(10_000)))
}

fn upscaler_rest() -> std::time::Duration {
    static REST: std::sync::OnceLock<std::time::Duration> = std::sync::OnceLock::new();
    *REST.get_or_init(|| {
        let raw = ["XIAOHU_UPSCALER_REST_MS", "VICTORY_UPSCALER_REST_MS"]
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()));
        upscaler_rest_for(raw.as_deref())
    })
}

fn reset_hold_due(hold_until: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    hold_until.is_none_or(|until| now >= until)
}

struct State {
    path: PathBuf,
    file: file::File,
    opts: Vec<Opt>,
    extras: Vec<ExtraOpt>,
    unknown_keys: Vec<String>,
    menu: menu::Menu,
    manager: Option<&'static SettingsManager>,
    live: bool,
    applied: bool,
}

/// One setting's effective value and source, for the startup `in effect:` log block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingEntry {
    pub key: &'static str,
    pub value: String,
    pub source: &'static str,
    pub is_default: bool,
}

/// Read-only snapshot of finalized settings and unknown `settings.ini` keys.
#[derive(Clone, Debug, Default)]
pub struct SettingsSnapshot {
    pub entries: Vec<SettingEntry>,
    pub unknown_keys: Vec<String>,
}

impl SettingsSnapshot {
    pub fn get(&self, key: &str) -> Option<&SettingEntry> {
        self.entries.iter().find(|e| e.key == key)
    }
}

/// Returns a snapshot of every loaded setting's value & source plus any unknown
/// keys ignored in `settings.ini`.
pub fn snapshot() -> SettingsSnapshot {
    let guard = state();
    let Some(s) = guard.as_ref() else {
        return SettingsSnapshot::default();
    };
    let mut entries = Vec::with_capacity(s.opts.len() + s.extras.len());
    for o in &s.opts {
        if let (None, None, Some(v)) = (&o.env, o.running, by_screen::in_force(o)) {
            let source = "default for this screen";
            entries.push(SettingEntry { key: o.def.key, value: o.number(v), source, is_default: true });
            continue;
        }
        let (value, is_default) = match (&o.env, o.running) {
            (Some((raw, v)), _) => (o.number(*v), raw.is_empty()),
            (None, Some(i)) => (o.def.choices[i].text.to_owned(), false),
            (None, None) => {
                let def_val = o
                    .def
                    .target
                    .layer_default()
                    .map(str::to_owned)
                    .or_else(|| o.title.map(|v| o.number(v)))
                    .unwrap_or_else(|| "default".to_owned());
                (def_val, true)
            }
        };
        entries.push(SettingEntry {
            key: o.def.key,
            value,
            source: o.source.label(),
            is_default,
        });
    }
    for ex in &s.extras {
        let ini_val = ex
            .def
            .choices
            .get(ex.running)
            .map_or("default", |c| c.0)
            .to_owned();
        entries.push(SettingEntry {
            key: ex.def.key,
            value: ini_val,
            source: ex.source.label(),
            is_default: ex.source == Source::Default,
        });
    }
    SettingsSnapshot {
        entries,
        unknown_keys: s.unknown_keys.clone(),
    }
}

fn sanitize_unknown_key(key: &str) -> Option<String> {
    let k = key.trim();
    if k.is_empty() || k.len() > 64 || k.contains('\\') || k.contains('/') || k.contains(':') {
        return None;
    }
    if k.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) {
        Some(k.to_owned())
    } else {
        None
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static QUEUED: AtomicBool = AtomicBool::new(false);
/// Startup weather mode (`XIAOHU_WEATHER` / `weather` setting):
/// `0` = `Game`, `1` = `Story`, `2` = `Varied`.
static WEATHER_MODE: AtomicU8 = AtomicU8::new(0);

/// Returns the startup weather mode requested by `XIAOHU_WEATHER` or settings.
pub fn weather_mode() -> xiaohu_game::weather::WeatherMode {
    match WEATHER_MODE.load(Ordering::Acquire) {
        1 => xiaohu_game::weather::WeatherMode::Story,
        2 => xiaohu_game::weather::WeatherMode::Varied,
        _ => xiaohu_game::weather::WeatherMode::Game,
    }
}
/// The title's settings manager update's condition was hooked: a change
/// made while the title runs takes effect at once, and [`asking`] runs
/// every frame (the LOD scale's hold rides on it).
static LIVE: AtomicBool = AtomicBool::new(false);
/// The world LOD scale the `object_detail_distance` (`lod_scale`) option asked
/// for, as f32 bits (`0` = nothing asked): the title's LOD start-up stores 1.0
/// over it and a subsystem init 0.0, and its per-frame consumer divides by it,
/// so [`lod_scale_once`] puts the asked value back.
static LOD_WANT: AtomicU32 = AtomicU32::new(0);
/// Where the title keeps that scale in the image (the table's global; `0`
/// until `apps/xiaohu` `hooks.rs` `lod_scale` installed it).
static LOD_SCALE_AT: AtomicUsize = AtomicUsize::new(0);
/// Corrections said so far, to the log's sixteen lines a run.
static LOD_SAID: AtomicU8 = AtomicU8::new(0);
/// The title's value to put back once the load governor gives all detail back
/// ([`lod_governed`]), as the bits of a f32; 0: none.
static LOD_OWN: AtomicU32 = AtomicU32::new(0);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn output_size_alias(text: &str) -> &str {
    let t = text.trim();
    if t.eq_ignore_ascii_case("4k") || t.eq_ignore_ascii_case("2160p") {
        "3840x2160"
    } else if t.eq_ignore_ascii_case("1440p") {
        "2560x1440"
    } else if t.eq_ignore_ascii_case("1080p") {
        "1920x1080"
    } else if t.eq_ignore_ascii_case("936p") {
        "1664x936"
    } else if t.eq_ignore_ascii_case("720p") {
        "1280x720"
    } else {
        t
    }
}

/// One of the title's sizes as a number, from its text (`2560x1440`) or
/// shorthand (`1440p`); `None` if it is neither.
fn output_size_value(s: &Setting, text: &str) -> Option<f64> {
    let key = output_size_alias(text);
    s.choices
        .iter()
        .find(|c| c.text.eq_ignore_ascii_case(key))
        .map(|c| c.value)
}

fn upscaler_scale_alias(text: &str) -> &str {
    let t = text.trim();
    if t.eq_ignore_ascii_case("dlaa") {
        "native"
    } else if t.eq_ignore_ascii_case("ultraquality")
        || t.eq_ignore_ascii_case("ultra_quality")
        || t.eq_ignore_ascii_case("ultra-quality")
    {
        "ultra quality"
    } else if t.eq_ignore_ascii_case("ultraperformance")
        || t.eq_ignore_ascii_case("ultra_performance")
        || t.eq_ignore_ascii_case("ultra-performance")
    {
        "ultra performance"
    } else {
        t
    }
}

/// The choice of `s` whose text is `value` (any case) or whose number it
/// is; `Some(None)` for `default`, `None` if it is neither. A value the option
/// no longer offers gives the choice that stands for it.
fn parse(s: &Setting, value: &str) -> Option<Pick> {
    if value.eq_ignore_ascii_case("default") {
        return Some(None);
    }
    let value = xiaohu_game::settings::retired_value(s.key, value).unwrap_or(value);
    let lookup = if matches!(s.target, Target::OutputSize { .. }) {
        output_size_alias(value)
    } else if s.target == Target::UpscalerScale {
        upscaler_scale_alias(value)
    } else {
        value
    };
    if let Some(i) = s
        .choices
        .iter()
        .position(|c| c.text.eq_ignore_ascii_case(lookup))
    {
        return Some(Some(i));
    }
    let n = match value.strip_suffix('%') {
        Some(percent) if s.target == Target::UpscalerScale => percent.trim().parse::<f64>().ok()? / 100.0,
        _ => value.parse::<f64>().ok()?,
    };
    let exact = s
        .choices
        .iter()
        .position(|c| (c.value - n).abs() < 1e-4);
    // (Of a render scale between two percents the nearest one: 0.667 is Quality.)
    let nearest = || {
        if s.target != Target::UpscalerScale {
            return None;
        }
        let (bar, percent) = (s.slider()?, xiaohu_game::settings::percent_of(n)?);
        s.choices.iter().position(|c| bar.number(c.text) == Some(percent))
    };
    exact.or_else(nearest).map(Some)
}

fn env_source_for_setting(s: &Setting) -> Source {
    let Some(var) = s.env else {
        return Source::Default;
    };
    let src = if matches!(s.target, Target::OutputSize { .. }) {
        let mut keys = vec![
            "XIAOHU_NATIVE_OUTPUT",
            "VICTORY_NATIVE_OUTPUT",
            "XIAOHU_NATIVE_SIZE",
            "VICTORY_NATIVE_SIZE",
            var,
        ];
        if let Some(alias) = victory_env_alias(var) {
            keys.push(alias);
        }
        xiaohu_core::config::env_source_any(&keys)
    } else if let Some(alias) = victory_env_alias(var) {
        xiaohu_core::config::env_source_any(&[var, alias])
    } else {
        xiaohu_core::config::env_source(var)
    };
    Source::from_env_source(src)
}

/// The environment's value for `s`, checking both `XIAOHU_*` and `VICTORY_*`.
fn env(s: &Setting, rejected: &mut Vec<String>) -> Option<(String, f64)> {
    let var = s.env?;
    env_with(s, var, &|name| std::env::var(name).ok(), rejected)
}

/// [`env`] with the variable's text taken by `lookup` (a closure, so a test
/// can inject it and no process-global variable is set).
fn env_with(
    s: &Setting,
    var: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
    rejected: &mut Vec<String>,
) -> Option<(String, f64)> {
    let (used_var, text) = if matches!(s.target, Target::OutputSize { .. }) {
        // The first variable that is set and whose trimmed text is a value
        // this option takes; empty/blank values are treated as unset, and
        // an invalid value is reported under its own variable name before
        // falling through so a valid `XIAOHU_RESOLUTION` still counts.
        for name in [
            Some("XIAOHU_NATIVE_OUTPUT"),
            Some("VICTORY_NATIVE_OUTPUT"),
            Some("XIAOHU_NATIVE_SIZE"),
            Some("VICTORY_NATIVE_SIZE"),
            Some(var),
            victory_env_alias(var),
        ]
        .into_iter()
        .flatten()
        {
            let Some(raw) = lookup(name) else {
                continue;
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(value) = output_size_value(s, trimmed) {
                return Some((trimmed.to_owned(), value));
            }
            rejected.push(format!(
                "{name}={trimmed:?} (accepted: {})",
                env_values(s)
            ));
        }
        return None;
    } else if s.target == Target::Vsync {
        [
            Some(var),
            victory_env_alias(var),
            Some("XIAOHU_TEARING"),
            Some("VICTORY_TEARING"),
            Some("XIAOHU_NO_TEARING"),
            Some("VICTORY_NO_TEARING"),
        ]
        .into_iter()
        .flatten()
        .find_map(|name| {
            let val = lookup(name).filter(|t| !t.trim().is_empty())?;
            if matches!(name, "XIAOHU_NO_TEARING" | "VICTORY_NO_TEARING")
                && xiaohu_gpu::dxgi::parse_bool_flag(&val) != Some(true)
            {
                return None;
            }
            Some((name, val))
        })?
    } else {
        match lookup(var) {
            Some(t) if !t.trim().is_empty() => (var, t),
            _ => {
                let alias = victory_env_alias(var)?;
                let t = lookup(alias)?;
                if t.trim().is_empty() {
                    return None;
                }
                (alias, t)
            }
        }
    };
    let value = match s.target {
        // One of the option's own values, by its text (as `settings.ini`
        // takes it), or a part of the output's size.
        Target::UpscalerScale => {
            let t = text.trim();
            let lookup = upscaler_scale_alias(t);
            s.choices
                .iter()
                .find(|c| c.text.eq_ignore_ascii_case(lookup))
                .map(|c| c.value)
                .or_else(|| t.parse::<f64>().ok().filter(|v| (0.33..=1.0).contains(v)))
        }
        Target::Field { .. } => {
            let t = text.trim();
            if s.key == "frame_rate"
                && (t.eq_ignore_ascii_case("uncapped")
                    || t.eq_ignore_ascii_case("off")
                    || t == "0")
            {
                Some(1000.0)
            } else if s.key == "frame_rate" {
                match t.parse::<u32>().ok() {
                    Some(r) if (10..=1000).contains(&r) => Some(f64::from(r)),
                    Some(r) if (1..10).contains(&r) => {
                        tracing::warn!(
                            "settings: {used_var}={r} refused: absurdly low FPS cap (<10 fps), not used"
                        );
                        return None;
                    }
                    _ => None,
                }
            } else {
                t.parse::<u32>()
                    .ok()
                    .filter(|r| (1..=1000).contains(r))
                    .map(f64::from)
            }
        }
        // One of the option's own values, by its text, or its number; off
        // (`off` or `0`) also leaves the title's upscaler unhooked
        // (`xiaohu_gpu::dlss::wanted`).
        Target::Upscaler | Target::FrameGenerator => match text.trim() {
            "0" if s.target == Target::Upscaler => Some(0.0),
            "1" => Some(1.0),
            "2" => Some(2.0),
            "3" => Some(3.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        Target::Sharpening => match text.trim() {
            t if t.eq_ignore_ascii_case("off") => Some(0.0),
            t => t.parse::<f64>().ok().filter(|v| (0.0..=1.0).contains(v)),
        },
        // A percentage from 0 to 100 (optional trailing '%'), or off.
        Target::ShadowSharpness => match text.trim() {
            t if t.eq_ignore_ascii_case("off") => Some(0.0),
            t => t
                .strip_suffix('%')
                .unwrap_or(t)
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && (0.0..=100.0).contains(v)),
        },
        Target::Exposure => match text.trim() {
            t if t.eq_ignore_ascii_case("off") => Some(0.0),
            t => t.parse::<f64>().ok().filter(|v| (-2.0..=2.0).contains(v)),
        },
        Target::Reflex | Target::ReflCalm if text.trim() == "1" => Some(1.0),
        Target::ReflCalm if text.trim() == "0" => Some(0.0),
        Target::Reflex | Target::Stabilise | Target::ReflCalm | Target::Fov(_) => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(text.trim())).map(|c| c.value),
        Target::DrawScale => {
            let t = text.trim();
            s.choices
                .iter()
                .find(|c| c.text.eq_ignore_ascii_case(t))
                .map(|c| c.value)
                .or_else(|| t.parse::<f64>().ok().filter(|v| (0.20..=1.50).contains(v)))
        }
        Target::FrameGeneration => match text.trim() {
            "0" => Some(0.0),
            "1" | "2" => Some(1.0),
            "3" => Some(2.0),
            "4" => Some(3.0),
            "5" => Some(4.0),
            "6" => Some(5.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // One of the title's sizes, by its text (`2560x1440`) or shorthand (`1440p`).
        Target::OutputSize { .. } => output_size_value(s, text.trim()),
        Target::TextureDetail | Target::FirstPerson | Target::Vignette | Target::ScreenGradient | Target::FilmGrain | Target::LensFlares => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            "2" if s.target == Target::TextureDetail => Some(2.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        Target::ViewMenu => crate::firstperson::view_menu_value(&text),
        Target::Weather => xiaohu_game::weather::WeatherMode::parse(&text).map(|m| match m {
            xiaohu_game::weather::WeatherMode::Game => 0.0,
            xiaohu_game::weather::WeatherMode::Story => 1.0,
            xiaohu_game::weather::WeatherMode::Varied => 2.0,
        }),
        Target::NvapiCvv | Target::Aniso16 | Target::AntiLag2 | Target::FrameWarp | Target::DlssNr | Target::MfgUnlocker => {
            match text.trim().to_ascii_lowercase().as_str() {
                "0" | "off" | "false" | "no" => Some(0.0),
                "1" | "on" | "true" | "yes" => Some(1.0),
                _ => None,
            }
        }
        Target::Vsync => {
            let parsed = xiaohu_gpu::dxgi::parse_bool_flag(&text);
            match used_var {
                "XIAOHU_TEARING" | "VICTORY_TEARING" => parsed.map(|t| if t { 0.0 } else { 1.0 }),
                "XIAOHU_NO_TEARING" | "VICTORY_NO_TEARING" => {
                    (parsed == Some(true)).then_some(1.0)
                }
                _ => parsed.map(|on| if on { 1.0 } else { 0.0 }),
            }
        }
        Target::Language => {
            let trimmed = text.trim();
            if trimmed.eq_ignore_ascii_case("auto") || trimmed.eq_ignore_ascii_case("system") {
                Some(-1.0)
            } else {
                xiaohu_core::i18n::language_tag(trimmed)
                    .and_then(|tag| s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(tag)))
                    .map(|c| c.value)
            }
        }
    };
    match value {
        Some(v) => Some((text.trim().to_owned(), v)),
        // Blank (cmd keeps the space of `set XIAOHU_UPSCALER= && ...`): unset,
        // as the start options' variables take it (`extra::env_chooses`).
        None if text.trim().is_empty() => None,
        None => {
            rejected.push(format!(
                "{used_var}={:?} (accepted: {})",
                text.trim(),
                env_values(s)
            ));
            None
        }
    }
}

/// What [`env`] takes for `s`, for its warning: `settings.ini`'s warning
/// lists the file's values, and a variable takes some the file does not
/// (numbers, ranges, shorthands).
fn env_values(s: &Setting) -> String {
    let names = || {
        let number = |c: &xiaohu_game::settings::Choice| c.text.parse::<f64>().is_ok();
        s.choices
            .iter()
            .filter(|c| s.target != Target::UpscalerScale || !number(c))
            .map(|c| c.text)
            .collect::<Vec<_>>()
            .join(", ")
    };
    match s.target {
        Target::UpscalerScale => format!("{}, or a number from 0.33 to 1", names()),
        Target::Field { .. } if s.key == "frame_rate" => {
            "uncapped, off, 0, or a whole number from 10 to 1000".to_owned()
        }
        Target::Field { .. } => "a whole number from 1 to 1000".to_owned(),
        Target::Upscaler => format!("{}, or 0 to 3", names()),
        Target::FrameGenerator => format!("{}, or 1 to 3", names()),
        Target::Sharpening => "off, or a number from 0 to 1".to_owned(),
        Target::ShadowSharpness => "off, or a percentage from 0 to 100".to_owned(),
        Target::Exposure => "off, or a number from -2 to 2".to_owned(),
        Target::Reflex | Target::ReflCalm => format!("{}, or 1 for on", names()),
        Target::Stabilise | Target::Weather | Target::ViewMenu | Target::Fov(_) => names(),
        Target::DrawScale => format!("{}, or a number from 0.2 to 1.5", names()),
        Target::FrameGeneration => format!("{}, or 0 to 6", names()),
        Target::OutputSize { .. } => {
            format!("{}, 4k, 2160p, 1440p, 1080p, 936p, 720p", names())
        }
        Target::TextureDetail => format!("{}, or 0 to 2", names()),
        Target::FirstPerson | Target::Vignette | Target::ScreenGradient | Target::FilmGrain | Target::LensFlares => format!("{}, or 0 or 1", names()),
        Target::NvapiCvv | Target::Aniso16 | Target::AntiLag2 | Target::FrameWarp | Target::DlssNr | Target::MfgUnlocker | Target::Vsync => {
            "on, off, 1, 0, true, false, yes, no".to_owned()
        }
        Target::Language => format!("auto, system, {}", names()),
    }
}

/// `live`: chosen in the menu, not read at the start.
pub(super) fn apply_frame_rate_pacing(value: Option<f64>, live: bool) {
    xiaohu_gpu::frame::set_menu_frame_rate(value, live);
}

/// Whether `scale` requests native/DLAA render resolution on the Series S
/// profile, where the title has no room for native size (+0x2219650) and
/// Xiaohu clamps it to quality (2/3).
pub(super) fn is_series_s_native_clamped(scale: f64, series_s: bool) -> bool {
    series_s && scale > 0.99
}

/// The render scale asked for, as the console profile can take it: under the
/// Series S profile the title has no room for native size (1.0, e.g. 1080p
/// DLAA) and stops at boot (+0x2219650), so native is clamped to quality
/// (2/3) and logged with a note that Series X mode allows native.
fn series_s_scale(scale: f64, series_s: bool) -> f64 {
    let held = series_s_part(scale, series_s);
    if is_series_s_native_clamped(scale, series_s) {
        tracing::warn!(
            "upscaler: native/DLAA render size has no room under the Series S profile (+0x2219650); running as quality (2/3) instead — switch to Series X mode for native"
        );
    } else if held < scale {
        tracing::warn!(
            "upscaler: a render scale of {scale} has no room under the Series S profile (+0x2219650); running at {held} instead - Series X mode takes it"
        );
    }
    held
}

/// The part of the width that is drawn where `scale` is asked for. Series S has
/// room for no more than Ultra Quality: what the slider was given as Series X
/// (0.95) would stop the next start as Series S just as native does.
pub(super) fn series_s_part(scale: f64, series_s: bool) -> f64 {
    const ULTRA_QUALITY: f64 = 0.77;
    if is_series_s_native_clamped(scale, series_s) {
        2.0 / 3.0
    } else if series_s && scale > ULTRA_QUALITY + 0.002 {
        ULTRA_QUALITY
    } else {
        scale
    }
}

/// The single warning emitted for rejected environment overrides; none if there are no rejections.
fn invalid_environment_warning(rejected: &[String]) -> Option<String> {
    if rejected.is_empty() {
        return None;
    }
    Some(format!(
        "settings: ignored {} invalid environment overrides: {}. See the startup settings summary for the values used.",
        rejected.len(),
        rejected.join("; ")
    ))
}
/// Gives the layer the value of one of its own options that takes effect
/// while the title runs (`None`: its default); nothing for the others.
fn ours(target: Target, value: Option<f64>) {
    use xiaohu_gpu::reflex::{self, Mode};
    match target {
        Target::Reflex => match value {
            Some(0.0) => reflex::set_explicit(Mode::Off),
            Some(1.0) => reflex::set_explicit(Mode::On),
            Some(2.0) => reflex::set_explicit(Mode::Boost),
            _ => reflex::set(Mode::On),
        },
        Target::AntiLag2 => xiaohu_gpu::antilag2::ask(value.is_some_and(|v| v >= 0.5)),
        Target::FrameWarp => xiaohu_gpu::framewarp::ask(value.is_some_and(|v| v >= 0.5)),
        Target::DlssNr => xiaohu_gpu::dlss_nr::ask(value.is_some_and(|v| v >= 0.5)),
        Target::FrameGeneration => {
            xiaohu_gpu::dlssfg::ask(value.unwrap_or(0.0) as u32);
        }
        Target::MfgUnlocker => xiaohu_gpu::mfg::ask(value.map(|v| v >= 0.5)),
        Target::Upscaler => xiaohu_gpu::dlss::ask_upscaler(value.map(|v| v as u32)),
        Target::UpscalerScale => xiaohu_gpu::dlss::ask_scale(series_s_scale(
            value.unwrap_or(0.5),
            crate::console::current() == crate::console::Console::SeriesS,
        )),
        Target::Sharpening => xiaohu_gpu::sharpen::ask(value.unwrap_or(xiaohu_gpu::sharpen::DEFAULT)),
        Target::ShadowSharpness => crate::sunreach::ask_percent(value),
        Target::Stabilise => xiaohu_gpu::stabilise::ask(xiaohu_gpu::stabilise::Mode::of_value(value)),
        Target::ReflCalm => xiaohu_gpu::refl_calm::ask_value(value),
        Target::Exposure => xiaohu_gpu::planes::ask_exposure(value.unwrap_or(0.0)),
        Target::FrameGenerator => xiaohu_gpu::dlssfg::ask_generator(value.map(|v| v as u32)),
        Target::TextureDetail => xiaohu_gpu::cardmem::ask_texture_drop(value.unwrap_or(0.0) as u32),
        Target::Aniso16 => xiaohu_gpu::sampler::ask_aniso_16(value.is_some_and(|v| v >= 0.5)),
        Target::NvapiCvv => xiaohu_gpu::nvapi::ask(value.is_some_and(|v| v >= 0.5)),
        Target::Vsync => xiaohu_gpu::dxgi::ask_vsync(value.map(|v| v >= 0.5)),
        Target::FirstPerson => crate::firstperson::set(value == Some(1.0)),
        Target::ViewMenu => crate::firstperson::ask_view_menu(value),
        Target::Weather => {
            let mode = match value {
                Some(v) if (v - 1.0).abs() < 0.25 => 1,
                Some(v) if (v - 2.0).abs() < 0.25 => 2,
                _ => 0,
            };
            WEATHER_MODE.store(mode, Ordering::Release);
        }
        Target::Vignette => crate::screenfx::set(crate::screenfx::Effect::Vignette, value == Some(0.0)),
        Target::ScreenGradient => crate::screenfx::set(crate::screenfx::Effect::ScreenGradient, value == Some(0.0)),
        Target::FilmGrain => crate::screenfx::set(crate::screenfx::Effect::FilmGrain, value == Some(0.0)),
        Target::LensFlares => crate::screenfx::set(crate::screenfx::Effect::LensFlares, value == Some(0.0)),
        Target::Fov(view) => crate::fov::set(view, value.map(|v| v as f32)),
        Target::Language => {
            const LANG_TAGS: [&str; 12] =
                ["en", "de", "fr", "pl", "tr", "zh-CN", "zh-TW", "es", "pt-BR", "ru", "it", "cs"];
            let tag = match value {
                Some(v) if v >= 0.0 => LANG_TAGS.get(v as usize).copied(),
                _ => None,
            };
            xiaohu_core::i18n::set_language(tag);
        }
        Target::Field { .. } | Target::OutputSize { .. } | Target::DrawScale => {}
    }
}

pub(super) fn choice_label_key(text: &str) -> Option<&'static str> {
    match text {
        "off" => Some("menu.choice.off"),
        "on" => Some("menu.choice.on"),
        "low" => Some("menu.choice.low"),
        "medium" => Some("menu.choice.medium"),
        "high" => Some("menu.choice.high"),
        "ultra" => Some("menu.choice.ultra"),
        "custom" => Some("menu.choice.custom"),
        "special" => Some("menu.choice.special"),
        "native" => Some("menu.choice.native"),
        "ultra quality" => Some("menu.choice.ultra_quality"),
        "quality" => Some("menu.choice.quality"),
        "balanced" => Some("menu.choice.balanced"),
        "performance" => Some("menu.choice.performance"),
        "ultra performance" => Some("menu.choice.ultra_performance"),
        "boost" => Some("menu.choice.boost"),
        "full" => Some("menu.choice.full"),
        "game" => Some("menu.choice.game"),
        "story" => Some("menu.choice.story"),
        "varied" => Some("menu.choice.varied"),
        "order" => Some("menu.choice.order"),
        "1 level down" => Some("menu.choice.1_level_down"),
        "2 levels down" => Some("menu.choice.2_levels_down"),
        "auto" => Some("menu.choice.auto"),
        "uncapped" => Some("menu.choice.uncapped"),
        _ => None,
    }
}

pub(super) fn display_choice(target: Target, text: &str) -> String {
    if target == Target::Language {
        return xiaohu_core::i18n::language_name(text).unwrap_or(text).to_owned();
    }
    if target == Target::UpscalerScale
        && let Some(n) = text.parse().ok().and_then(xiaohu_game::settings::percent_of)
    {
        return percent_words(&title_case_choice(xiaohu_core::i18n::text("menu.choice.custom")), n);
    }
    let raw = choice_label_key(text).map_or(text, xiaohu_core::i18n::text);
    title_case_choice(raw)
}

/// A render scale's name and its percent, as the language puts them.
fn percent_words(name: &str, n: u32) -> String {
    xiaohu_core::i18n::format("menu.scale.value", &[&name, &n])
}

fn ours_status(target: Target) -> String {
    match target {
        Target::Reflex => xiaohu_gpu::reflex::status(),
        Target::AntiLag2 => xiaohu_gpu::antilag2::status(),
        Target::FrameWarp => xiaohu_gpu::framewarp::status(),
        Target::DlssNr => xiaohu_gpu::dlss_nr::status(),
        Target::FrameGeneration => xiaohu_gpu::dlssfg::status(),
        Target::MfgUnlocker => xiaohu_gpu::mfg::status(),
        Target::Upscaler | Target::UpscalerScale => xiaohu_gpu::dlss::status(),
        Target::Sharpening => xiaohu_gpu::sharpen::status(),
        Target::ShadowSharpness => crate::sunreach::status(),
        Target::Stabilise => xiaohu_gpu::stabilise::status(),
        Target::ReflCalm => xiaohu_gpu::refl_calm::status(),
        Target::Exposure => xiaohu_gpu::planes::exposure_status(),
        Target::FrameGenerator => xiaohu_gpu::dlssfg::status(),
        Target::TextureDetail => xiaohu_gpu::cardmem::texture_drop_status(),
        Target::Aniso16 => xiaohu_gpu::sampler::aniso_16_status(),
        Target::NvapiCvv => xiaohu_gpu::nvapi::status(),
        Target::Vsync
        | Target::Vignette | Target::ScreenGradient | Target::FilmGrain | Target::LensFlares
        | Target::Language
        | Target::FirstPerson
        | Target::ViewMenu
        | Target::Weather
        | Target::Fov(_)
        | Target::Field { .. }
        | Target::OutputSize { .. }
        | Target::DrawScale => String::new(),
    }
}

/// A settings file's text, decoded as `controls.ini` is
/// (`mouse::decode_controls`): UTF-16 by its byte order mark, else UTF-8
/// with any byte that is not (a code page's accented letter in a comment)
/// replaced, and without a leading byte order mark. Read as strict UTF-8,
/// such a file was refused whole: none of its values was used, and the
/// menu's next change wrote it anew from what it had, nothing.
///
/// Read at a start only, and waited for there: with the file held by a virus
/// scanner at that moment every choice in it was lost for the session, the
/// pipeline cache's folder with them, and no change in the menu could be saved.
fn read_text(path: &Path) -> std::io::Result<String> {
    use xiaohu_core::host_files::{START_WAITS_MS, read_held};
    let text = crate::modules::gameinput::mouse::decode_controls(&read_held(path, START_WAITS_MS)?);
    Ok(match text.strip_prefix('\u{FEFF}') {
        Some(rest) => rest.to_owned(),
        None => text,
    })
}

/// The settings file's keys that are the layer's own and no option of the
/// menu: `xiaohu run` reads them before the title starts ([`layer_value`]).
pub const LAYER_KEYS: &[&str] = &["pipeline_cache_dir", "keep_graphics_pipelines", "preload_threads"];

/// The value of one of the layer's own keys ([`LAYER_KEYS`]) in the
/// settings file at `settings`, as written (its last line); none without
/// the file or the key.
pub fn layer_value(settings: &Path, key: &str) -> Option<String> {
    let text = read_text(settings).ok()?;
    // A value with a replaced byte (a folder named in a code page) names
    // no folder that is there: as if the key were not written.
    let value = layer_value_in(&text, key)?;
    if value.contains('\u{FFFD}') {
        tracing::warn!(
            "settings: {} `{key}` has a byte that is not text in UTF-8 or UTF-16, so it is not used",
            settings.display()
        );
        return None;
    }
    Some(value)
}

/// Reads `settings.ini` once on the first lookup in a startup pass and keeps
/// that parsed snapshot local to this reader. When every choice is supplied by
/// the environment, the file is not opened; live F1 / F10 menu writes remain
/// unaffected because nothing is cached past this startup pass.
pub fn layer_reader(settings: &Path) -> impl Fn(&str) -> Option<String> {
    let values = std::cell::LazyCell::new(move || {
        let mut map = std::collections::HashMap::new();
        if let Ok(text) = read_text(settings) {
            let parsed = file::File::parse(&text);
            for e in parsed.entries() {
                map.insert(e.key.to_owned(), e.value.to_owned());
            }
        }
        map
    });
    move |key| {
        let value = values.get(key)?;
        if value.contains('\u{FFFD}') {
            tracing::warn!(
                "settings: {} `{key}` has a byte that is not text in UTF-8 or UTF-16, so it is not used",
                settings.display()
            );
            return None;
        }
        Some(value.clone())
    }
}

fn layer_value_in(text: &str, key: &str) -> Option<String> {
    let file = file::File::parse(text);
    let mut value = None;
    for e in file.entries() {
        if e.key == key {
            value = Some(e.value.to_owned());
        }
    }
    value
}

#[cfg(test)]
mod layer_tests {
    use super::{LAYER_KEYS, SETTINGS, file, layer_value, layer_value_in};

    #[test]
    fn a_layer_key_is_read_as_written_whatever_its_section() {
        let text = "[picture]\nresolution = default\n\n[layer]\npipeline_cache_dir = D:\\xiaohu cache\\pipelines ; mine\n";
        assert_eq!(layer_value_in(text, "pipeline_cache_dir").as_deref(), Some(r"D:\xiaohu cache\pipelines"));
    }

    #[test]
    fn the_last_line_of_a_layer_key_counts_and_a_missing_key_is_none() {
        let text = "pipeline_cache_dir = D:\\a\npipeline_cache_dir = default\n";
        assert_eq!(layer_value_in(text, "pipeline_cache_dir").as_deref(), Some("default"));
        assert_eq!(layer_value_in("[picture]\n", "pipeline_cache_dir"), None);
    }

    /// A settings file saved as UTF-16 (PowerShell 5's `>` and `Out-File`,
    /// Notepad's "Unicode") or with one code-page byte (an accented comment
    /// saved as ANSI) is read, as `controls.ini` is; a value with a byte
    /// that is not UTF-8 is taken as not written.
    #[test]
    fn a_settings_file_that_is_not_utf8_is_read() {
        let dir = std::env::temp_dir().join(format!("xiaohu-settings-text-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let settings = dir.join("settings.ini");
        let utf16 = |text: &str| {
            let mut bytes = vec![0xFF, 0xFE];
            bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
            bytes
        };

        let text = "keep_graphics_pipelines = 0\r\npipeline_cache_dir = D:\\cache\r\n";
        std::fs::write(&settings, utf16(text)).unwrap();
        let from_utf16 = (
            layer_value(&settings, "keep_graphics_pipelines"),
            layer_value(&settings, "pipeline_cache_dir"),
        );

        std::fs::write(&settings, b"; r\xE9glages\npipeline_cache_dir = D:\\cache\n").unwrap();
        let beside_a_code_page_comment = layer_value(&settings, "pipeline_cache_dir");

        std::fs::write(&settings, b"pipeline_cache_dir = D:\\cach\xE9\n").unwrap();
        let a_code_page_path = layer_value(&settings, "pipeline_cache_dir");

        std::fs::write(&settings, "\u{FEFF}keep_graphics_pipelines = 0\r\n").unwrap();
        let from_utf8_bom = layer_value(&settings, "keep_graphics_pipelines");

        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(from_utf16, (Some("0".to_owned()), Some(r"D:\cache".to_owned())));
        assert_eq!(beside_a_code_page_comment.as_deref(), Some(r"D:\cache"));
        assert_eq!(a_code_page_path, None);
        assert_eq!(from_utf8_bom.as_deref(), Some("0"));
    }

    #[test]
    fn layer_keys_are_no_menu_options_and_the_default_file_has_each() {
        let text = file::default_text();
        for key in LAYER_KEYS {
            assert!(SETTINGS.iter().all(|s| s.key != *key), "{key} is also an option");
            assert_eq!(layer_value_in(&text, key).as_deref(), Some("default"), "{key}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_settings_file_held_at_the_start_is_waited_for() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = std::env::temp_dir().join(format!("xiaohu-settings-held-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let settings = dir.join("settings.ini");
        std::fs::write(&settings, "pipeline_cache_dir = D:/cache\n").unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&settings).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            drop(held);
        });
        let value = super::layer_reader(&settings)("pipeline_cache_dir");
        release.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(value.as_deref(), Some("D:/cache"));
    }

    #[test]
    fn startup_reads_layer_settings_on_first_use_and_keeps_one_snapshot() {
        let dir = std::env::temp_dir().join(format!("xiaohu-layer-reader-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let settings = dir.join("settings.ini");
        std::fs::write(&settings, "keep_graphics_pipelines = 0\n").unwrap();
        let value = super::layer_reader(&settings);
        std::fs::write(&settings, "keep_graphics_pipelines = 1\npreload_threads = 4\n").unwrap();
        let keep = value("keep_graphics_pipelines");
        std::fs::write(&settings, "preload_threads = 8\n").unwrap();
        let threads = value("preload_threads");
        let next = super::layer_reader(&settings)("preload_threads");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(keep.as_deref(), Some("1"));
        assert_eq!(threads.as_deref(), Some("4"));
        assert_eq!(next.as_deref(), Some("8"));
    }
}
#[cfg(test)]
fn save(path: &Path, text: &str) -> std::io::Result<()> {
    save_as(path, text, true)
}

#[cfg(windows)]
fn publish_new_file(tmp: &Path, path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileW;

    let from = tmp.canonicalize()?;
    let to = from.with_file_name(path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?);
    let wide = |p: &Path| p.as_os_str().encode_wide().chain(std::iter::once(0)).collect::<Vec<_>>();
    let (from, to) = (wide(&from), wide(&to));
    // SAFETY: both buffers are NUL-terminated and live across the call.
    // MoveFileW without MOVEFILE_REPLACE_EXISTING refuses to overwrite an existing file.
    if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn publish_new_file(tmp: &Path, path: &Path) -> std::io::Result<()> {
    std::fs::hard_link(tmp, path)
}

fn save_as(path: &Path, text: &str, can_replace: bool) -> std::io::Result<()> {
    #[cfg(test)]
    xiaohu_core::test_home::assert_safe_write_path(path, "settings.ini");
    save_ini_with(path, text, |temp, destination| {
        if can_replace {
            std::fs::rename(temp, destination)
        } else {
            publish_new_file(temp, destination)
        }
    })
}

fn save_file(path: &Path, file: &mut file::File) -> std::io::Result<()> {
    save_as(path, &file.text(), file.can_replace())?;
    file.mark_saved();
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// The files this thread wrote through [`save_ini_with`].
    static INI_SAVES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Publishes a complete INI file using the caller's replacement or first-save policy.
pub(crate) fn save_ini_with(
    path: &Path,
    text: &str,
    mut publish: impl FnMut(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use std::io::{ErrorKind, Write};

    #[cfg(test)]
    INI_SAVES.with(|n| n.set(n.get() + 1));
    let mut attempt = 0u64;
    let (temp, mut file) = loop {
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".{}.{attempt}.new", std::process::id()));
        let temp = PathBuf::from(name);
        match std::fs::File::create_new(&temp) {
            Ok(file) => break (temp, file),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => attempt += 1,
            Err(error) => return Err(error),
        }
    };
    let written = file.write_all(text.as_bytes()).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| {
        // Bound time spent retrying on the input path (~62 ms max). Windows
        // scanners can briefly deny access, sharing or locking during a rename.
        const RETRY_MS: [u64; 5] = [2, 4, 8, 16, 32];
        let mut delays = RETRY_MS.into_iter();
        loop {
            let Err(error) = publish(&temp, path) else { return Ok(()) };
            if !cfg!(windows) || !matches!(error.raw_os_error(), Some(5 | 32 | 33)) {
                return Err(error);
            }
            let Some(delay) = delays.next() else { return Err(error) };
            std::thread::sleep(std::time::Duration::from_millis(delay));
        }
    });
    if result.is_err() || !cfg!(windows) {
        let _ = std::fs::remove_file(temp);
    }
    result
}

/// Returns the explicitly requested output resolution `(width, height)` from
/// `XIAOHU_RESOLUTION` / `VICTORY_RESOLUTION` or `settings.ini`, or `None` when
/// left at default.
pub fn requested_resolution() -> Option<(u32, u32)> {
    let guard = state();
    let s = guard.as_ref()?;
    for o in &s.opts {
        if matches!(o.def.target, Target::OutputSize { .. }) {
            let val = o
                .env
                .as_ref()
                .map(|(_, v)| *v)
                .or_else(|| o.running.map(|i| o.def.choices[i].value));
            if let Some(v) = val {
                return Some(size_of(v));
            }
        }
    }
    None
}

/// What the screen gradient takes from the vignette, which removed both before the
/// gradient had a row of its own: `None` where the player chose for the gradient, in
/// `file` or by `XIAOHU_SETTING_SCREEN_GRADIENT` (victory-settings.txt, environment).
fn legacy_screen_gradient_pick(file: &file::File, opts: &[Opt]) -> Option<Pick> {
    if opts.iter().any(|o| {
        o.def.key == "screen_gradient"
            && o.wanted.is_some()
            && matches!(o.source, Source::VictorySettings | Source::EnvOrLauncher | Source::Profile)
    }) {
        return None;
    }
    if file
        .entries()
        .filter(|e| e.key == "screen_gradient")
        .last()
        .is_some_and(|e| !e.value.eq_ignore_ascii_case("default"))
    {
        return None;
    }
    opts.iter()
        .find(|o| o.def.key == "vignette")
        .map(|o| o.wanted)
}

/// The names of the variables this start gave itself, between spaces: by `play-foxhound.ps1` for a first start (the
/// shaders it builds) and by `xiaohu run` (its log file). "Save & Restart" in the menu hands this process's
/// environment to the next start, where they would look as if the player had set them: it takes them out by this
/// mark, and the mark with them. Not a switch for anybody to set.
pub const START_FILLED: &str = "XIAOHU_START_FILLED";

/// The value of [`START_FILLED`] with `name` in it as well.
pub fn start_filled_with(mark: Option<&str>, name: &str) -> String {
    let mut names: Vec<&str> = mark.unwrap_or_default().split_whitespace().collect();
    if !names.contains(&name) {
        names.push(name);
    }
    names.join(" ")
}

/// `victory-settings.txt` as this run found it ([`load`]), for the restart from
/// the menu (`menu::restart_env_keys_to_clear`).
static STARTUP_VICTORY: std::sync::OnceLock<Vec<(String, String)>> = std::sync::OnceLock::new();

fn startup_victory() -> &'static [(String, String)] {
    STARTUP_VICTORY.get().map_or(&[], Vec::as_slice)
}

fn resolve_extra_from_victory_and_env(
    def: &ExtraDef,
    victory_map: &[(String, String)],
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> Option<(usize, Source)> {
    let read_keys = schema::extra_read_keys(def);
    let mut picked: Option<(usize, Source)> = None;
    let mut saved_victory_idx: Option<usize> = None;
    let mut any_victory_key_empty = false;
    for rk in &read_keys {
        if let Some((_, val)) = victory_map
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(rk))
        {
            if val.trim().is_empty() {
                any_victory_key_empty = true;
            } else if let Some(idx) = parse_extra(def, val) {
                picked = Some((idx, Source::VictorySettings));
                saved_victory_idx = Some(idx);
                break;
            }
        }
    }
    if picked.is_none() && any_victory_key_empty {
        picked = Some((def.default_here(), Source::Default));
    }
    let env_pair = read_keys
        .iter()
        .filter(|k| k.starts_with("XIAOHU_"))
        .chain(read_keys.iter().filter(|k| !k.starts_with("XIAOHU_")))
        // play-foxhound.ps1 always puts VICTORY_MENU_CONSOLE in the process env for the
        // mode; leave the row at Default (as the mode has it) unless saved in the file
        // or set via XIAOHU_CONSOLE / VICTORY_CONSOLE.
        .filter(|k| !(def.key == "console" && k.eq_ignore_ascii_case("VICTORY_MENU_CONSOLE")))
        .find_map(|k| {
            let val = env_lookup(k)?;
            if val.trim().is_empty() {
                return None;
            }
            let idx = parse_extra(def, &val)?;
            Some((k.as_str(), idx))
        });
    if let Some((var_name, idx)) = env_pair {
        let source = if saved_victory_idx == Some(idx) {
            Source::VictorySettings
        } else {
            Source::from_env_source(xiaohu_core::config::env_source(var_name))
        };
        picked = Some((idx, source));
    }
    picked
}

fn unknown_key_warning(path: &Path, line: usize, key: &str) -> String {
    let upper = key.to_ascii_uppercase();
    if upper.starts_with("XIAOHU_") || upper.starts_with("VICTORY_") {
        format!(
            "settings: {} line {}: unknown key `{key}`, ignored (environment switches go in victory-settings.txt, not settings.ini)",
            path.display(),
            line,
        )
    } else {
        format!(
            "settings: {} line {}: unknown key `{key}`, ignored",
            path.display(),
            line,
        )
    }
}

/// The line that says that `value`, found at `place`, is read as another choice
/// of `key` (`xiaohu_game::settings::RETIRED_VALUES`); none for any other value.
fn retired_line(place: &str, key: &str, value: &str) -> Option<String> {
    let new = xiaohu_game::settings::retired_value(key, value.trim())?;
    Some(format!("settings: {place}: {key} no longer has `{value}` (its picture was broken), read as `{new}`"))
}

/// [`retired_line`] of the option `key` in `victory-settings.txt` and of its
/// variable `name`. The start copies that file's lines into the environment:
/// such a value is the file's, and told once.
fn saved_retired_lines(
    key: &str,
    name: &str,
    file: Option<&str>,
    env: Option<(&str, xiaohu_core::config::EnvSource)>,
) -> Vec<String> {
    let env = env
        .filter(|(_, from)| file.is_none() || *from != xiaohu_core::config::EnvSource::SettingsFile)
        .map(|(value, _)| value);
    [("victory-settings.txt", file), (name, env)]
        .into_iter()
        .filter_map(|(place, value)| retired_line(place, key, value?))
        .collect()
}

pub fn load(path: PathBuf) {
    let (text, can_replace) = match read_text(&path) {
        Ok(text) => (text, true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let text = file::default_text();
            match save_as(&path, &text, false) {
                Ok(()) => {
                    println!(
                        "settings       {} written with its defaults",
                        path.display()
                    );
                    (text, true)
                }
                Err(e) => {
                    tracing::warn!(
                        "settings: {} not written ({e}), the defaults are used",
                        path.display()
                    );
                    (text, false)
                }
            }
        }
        Err(e) => {
            tracing::warn!(
                "settings: {} not read ({e}), the defaults are used (existing file will not be overwritten)",
                path.display()
            );
            (String::new(), false)
        }
    };
    // Read lossily: a menu change saves the file as UTF-8, and such a byte
    // stays U+FFFD from then on, so say where it is while it can be fixed.
    for (i, line) in text.lines().enumerate() {
        if line.contains('\u{FFFD}') {
            tracing::warn!(
                "settings: {} line {}: a byte that is not text in UTF-8 or UTF-16, read as U+FFFD (a change in the menu saves it that way)",
                path.display(),
                i + 1
            );
        }
    }
    for (line, key, value) in file::retired_values(&text) {
        if let Some(told) = retired_line(&format!("{} line {line}", path.display()), key, value) {
            tracing::info!("{told}");
        }
    }
    let file = if can_replace {
        file::File::parse(&text)
    } else {
        file::File::unloaded()
    };
    let mut rejected = Vec::new();
    let mut opts: Vec<Opt> = SETTINGS
        .iter()
        .map(|def| {
            let env_val = env(def, &mut rejected);
            let source = if env_val.is_some() {
                env_source_for_setting(def)
            } else {
                Source::Default
            };
            Opt {
                def,
                wanted: None,
                running: None,
                running_env: None,
                queued: None,
                title: None,
                env: env_val,
                source,
            }
        })
        .collect();
    if let Some(warning) = invalid_environment_warning(&rejected) {
        tracing::warn!("{}", warning);
    }

    // Seed Xiaohu extension controls from defaults, then settings.ini [xiaohu],
    // then victory-settings.txt, then env (`XIAOHU_*` / `VICTORY_*`).
    // Never lock options in the F1 menu — env only seeds the starting value.
    let victory_map = file::victory_txt::read_own();
    let _ = STARTUP_VICTORY.set(victory_map.clone());
    let mut extras: Vec<ExtraOpt> = EXTRAS
        .iter()
        .map(|def| ExtraOpt {
            def,
            wanted: def.default_here(),
            running: def.default_here(),
            env_fixed: None,
            source: Source::Default,
        })
        .collect();
    let mut unknown_keys: Vec<String> = Vec::new();
    let mut controller_entries: Vec<(&str, &str)> = Vec::new();
    for line in file.strays() {
        tracing::warn!(
            "settings: {} line {line}: not a `key = value` line, ignored",
            path.display()
        );
    }
    for e in file.entries() {
        // Read by `xiaohu run` before the title starts.
        if LAYER_KEYS.contains(&e.key) {
            continue;
        }
        if let Some(o) = opts.iter_mut().find(|o| o.def.key == e.key) {
            match parse(o.def, e.value) {
                Some(pick) => {
                    o.wanted = pick;
                    if o.env.is_none() && pick.is_some() {
                        o.source = Source::SettingsIni;
                    }
                }
                None => tracing::warn!(
                    "settings: {} line {}: `{}` is not a value of {} ({}), ignored",
                    path.display(),
                    e.line,
                    e.value,
                    e.key,
                    file::values(o.def)
                ),
            }
            continue;
        }
        if let Some(ex) = extras.iter_mut().find(|ex| ex.def.key == e.key) {
            if ex.env_fixed.is_none()
                && let Some(idx) = parse_extra(ex.def, e.value)
            {
                ex.wanted = idx;
                ex.running = idx;
                ex.source = Source::SettingsIni;
            }
            continue;
        }
        if e.key == "performance_preset_backup" || e.key.starts_with("performance_preset_backup_") {
            continue;
        }
        if crate::modules::gameinput::bindings::is_controller_key(e.key) {
            controller_entries.push((e.key, e.value));
            continue;
        }
        if let Some(clean) = sanitize_unknown_key(e.key)
            && !unknown_keys.iter().any(|k| k.eq_ignore_ascii_case(&clean))
        {
            unknown_keys.push(clean);
        }
        tracing::warn!("{}", unknown_key_warning(&path, e.line, e.key));
    }
    for warn in crate::modules::gameinput::bindings::load_from_entries(controller_entries) {
        tracing::warn!("settings: {} [controller] {warn}", path.display());
    }
    load_button_lines(&victory_map);

    let mut old_window = false;
    for ex in &mut extras {
        if ex.def.key == "ray_tracing" {
            // As the start takes it (run.rs): "on" is nothing on a card where the rays stay off.
            let ini_val = xiaohu_gpu::gtx::ini_choice(
                file.entries().filter(|e| e.key == "ray_tracing").map(|e| e.value.to_owned()).last(),
            );
            let ini_val = ini_val.as_deref();
            let vic_val = victory_map
                .iter()
                .rev()
                .find(|(k, _)| k.eq_ignore_ascii_case(ex.def.victory_var))
                .map(|(_, v)| v.as_str());
            let env_val = ex
                .def
                .xiaohu_var
                .and_then(|v| std::env::var(v).ok().filter(|s| !s.trim().is_empty()))
                .or_else(|| {
                    std::env::var(ex.def.victory_var)
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                });
            let idx = resolve_ray_tracing_menu_idx(ini_val, vic_val, env_val.as_deref());
            ex.wanted = idx;
            ex.running = idx;
            ex.source = if env_val.is_some() {
                let env_name = ex
                    .def
                    .xiaohu_var
                    .filter(|v| std::env::var(v).ok().is_some_and(|s| !s.trim().is_empty()))
                    .unwrap_or(ex.def.victory_var);
                Source::from_env_source(xiaohu_core::config::env_source(env_name))
            } else if vic_val.is_some_and(|s| !s.trim().is_empty()) {
                Source::VictorySettings
            } else if ini_val.is_some_and(|s| !s.trim().is_empty()) {
                Source::SettingsIni
            } else if xiaohu_gpu::hwrt_policy::decision().is_default_on() {
                Source::CardDefault
            } else {
                Source::Default
            };
            continue;
        }
        if let Some((idx, source)) =
            resolve_extra_from_victory_and_env(ex.def, &victory_map, &|k| std::env::var(k).ok())
        {
            ex.wanted = idx;
            ex.running = idx;
            ex.source = source;
        }
        // Not where the environment names a mode: that goes over the files.
        if ex.def.key == "display_mode"
            && matches!(ex.source, Source::Default | Source::SettingsIni)
            && window_of_old(file.get("display_mode"), &victory_map)
        {
            ex.wanted = window_idx(xiaohu_gpu::WindowChoice::Automatic);
            ex.running = ex.wanted;
            // No choice of the row's: what Alt+Enter ends in is written, "Automatic" too.
            ex.source = Source::Default;
            old_window = true;
        }
    }

    if !file::victory_txt::an_older_one_counts() {
        carry_choices(&mut extras, &victory_map);
    }

    let victory_last = |name: &str| -> Option<&str> {
        victory_map
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };

    for o in &mut opts {
        // Apply `victory-settings.txt` values for all options so edits made in
        // either the launcher or the F1 menu stay in sync at every start.
        let vkey = victory_key_for_opt(o.def.key);
        if o.def.env.is_none() {
            let in_env = std::env::var(&vkey).ok();
            let in_env = in_env.as_deref().map(|val| (val, xiaohu_core::config::env_source(&vkey)));
            for told in saved_retired_lines(o.def.key, &vkey, victory_last(&vkey), in_env) {
                tracing::info!("{told}");
            }
            if let Some(val) = victory_last(&vkey) {
                if val.trim().is_empty() {
                    o.wanted = None;
                    o.source = Source::Default;
                } else if let Some(pick) = parse(o.def, val) {
                    o.wanted = pick;
                    o.source = if pick.is_some() { Source::VictorySettings } else { Source::Default };
                }
            }
            if let Ok(val) = std::env::var(&vkey)
                && !val.trim().is_empty()
                && let Some(pick) = parse(o.def, &val)
            {
                o.wanted = pick;
                o.source = Source::from_env_source(xiaohu_core::config::env_source(&vkey));
            }
        } else if o.env.is_none() {
            // Respect explicit empty reset (`KEY=`) in victory-settings.txt over stale settings.ini.
            let explicitly_cleared = match o.def.key {
                "upscaler" => {
                    victory_last("VICTORY_UPSCALER").is_some_and(|v| v.trim().is_empty())
                        && !victory_last("VICTORY_PC_FSR").is_some_and(|v| v.trim() == "1")
                        && !victory_last("VICTORY_MENU_DLSS")
                            .is_some_and(|v| v.trim().eq_ignore_ascii_case("off"))
                }
                "resolution" => {
                    victory_last("VICTORY_RESOLUTION").is_some_and(|v| v.trim().is_empty())
                        && victory_last("VICTORY_MENU_RES")
                            .is_none_or(|v| v.trim().is_empty())
                }
                "frame_generator" => victory_last("VICTORY_MENU_FG_TYPE")
                    .is_some_and(|v| v.trim().is_empty() || v.trim().eq_ignore_ascii_case("auto")),
                _ => victory_last(&vkey).is_some_and(|v| v.trim().is_empty()),
            };
            if explicitly_cleared {
                o.wanted = None;
                o.source = Source::Default;
            }
        }

        // Seed initial F1 menu choice from launcher/env overrides so the menu displays
        // the real active value AND remains freely editable live (never locked by env).
        if let Some((ref raw, v)) = o.env
            && let Some(idx) = o.def.choices.iter().position(|c| {
                (c.value - v).abs() < 1e-3 || c.text.eq_ignore_ascii_case(raw)
            })
        {
            o.wanted = Some(idx);
            o.env = None;
        }
        o.running = o.wanted;
        o.running_env = o.env.clone();
        if o.def.key == "frame_rate" && o.written().is_some() {
            apply_frame_rate_pacing(o.written(), false);
        }
        if o.def.target != Target::Language || o.written().is_some() {
            ours(o.def.target, o.written());
        }
    }
    if let Some(pick) = legacy_screen_gradient_pick(&file, &opts)
        && let Some(o) = opts.iter_mut().find(|o| o.def.key == "screen_gradient")
        && o.wanted != pick
    {
        o.wanted = pick;
        o.running = pick;
        ours(o.def.target, o.written());
    }
    for ex in &extras {
        if ex.def.key == "display_mode" && old_window {
            tracing::info!(
                "settings: Window mode: a window chosen in an older version; it stays one on a screen of the picture's \
                 own size"
            );
            xiaohu_gpu::set_window_choice(xiaohu_gpu::WindowChoice::WindowOfOld);
            continue;
        }
        if applied_at_start(ex.def, ex.source) {
            apply_extra(ex.def, ex.wanted);
        }
    }

    let set: Vec<String> = opts
        .iter()
        .filter(|o| o.wanted.is_some())
        .map(|o| format!("{}={}", o.def.key, o.text(o.wanted)))
        .collect();
    let fixed: Vec<String> = opts
        .iter()
        .filter_map(|o| {
            o.env
                .as_ref()
                .map(|(t, _)| format!("{}={t} ({})", o.def.key, o.def.env.unwrap_or_default()))
        })
        .collect();
    println!(
        "settings       {}: {}{}",
        path.display(),
        if set.is_empty() {
            "every option at default (the title's own values)".to_owned()
        } else {
            format!(
                "{} of {} options set: {}",
                set.len(),
                opts.len(),
                set.join(", ")
            )
        },
        if fixed.is_empty() {
            String::new()
        } else {
            format!("; fixed by the environment: {}", fixed.join(", "))
        }
    );
    for o in opts.iter().filter(|o| matches!(o.def.target, Target::OutputSize { .. })) {
        // What a message may tell a player to pick (`xiaohu_gpu`'s frame
        // generation size warning).
        let offered: Vec<(u32, u32)> = o.def.choices.iter().map(|c| size_of(c.value)).collect();
        xiaohu_gpu::set_output_sizes(&offered);
        if let Some(value) = o.written() {
            let (width, height) = size_of(value);
            xiaohu_gpu::set_present_size(width, height);
        }
        let given = match (&o.env, o.running) {
            (Some((_, v)), _) => format!("{} from {}", o.number(*v), o.def.env.unwrap_or_default()),
            (None, Some(i)) => format!("{} from {}", o.def.choices[i].text, path.display()),
            (None, None) => "the title's own, its saved setting".to_owned(),
        };
        println!("resolution     the title's output size this run: {given}");
    }
    *state() = Some(State {
        path,
        file,
        opts,
        extras,
        unknown_keys,
        menu: menu::Menu::default(),
        manager: None,
        live: false,
        applied: false,
    });
    xiaohu_gpu::on_alt_enter(alt_enter_switched);
    xiaohu_gpu::on_screen_filled(screen_filled);
    #[cfg(windows)]
    {
        xiaohu_gpu::on_presenter_message(Some(
            crate::modules::gameinput::mouse::handle_presenter_message,
        ));
    }
    upscale_cycle::init();
}

/// Applies a live `upscaler_mode` (`Target::UpscalerScale`, `When::Reset`) scale
/// change through the exact same `Opt::when` + `ours` code path as the F10 menu's
/// `change_opt`, without modifying `settings.ini` or persisted menu env vars.
fn apply_live_upscaler_scale(scale: f64) -> Option<f64> {
    let mut guard = state();
    let s = guard.as_mut()?;
    let live = s.live;
    let opt = s.opts.iter_mut().find(|o| o.def.key == "upscaler_mode")?;
    let def = opt.def;
    match opt.when(live) {
        When::Now | When::Reset if !def.target.in_block() => {
            let applied = series_s_part(scale, crate::console::current() == crate::console::Console::SeriesS);
            if let Some(idx) = def
                .choices
                .iter()
                .position(|c| (c.value - applied).abs() < 0.002)
            {
                opt.running = Some(idx);
            }
            ours(def.target, Some(scale));
            Some(applied)
        }
        _ => None,
    }
}

/// Alt+Enter switched the window, on the window's thread (`xiaohu_gpu::on_alt_enter`).
fn alt_enter_switched(_borderless: bool) {
    let to = window_idx(xiaohu_gpu::window_choice());
    if let Some(s) = state().as_mut() {
        alt_enter_switched_state(s, to, true);
    }
}

/// "Automatic" filled a screen that stayed a framed window before (`xiaohu_gpu::on_screen_filled`, on the
/// presenting thread: the files are left to one of its own). Said once: the choice is then in the files.
fn screen_filled() {
    let made = std::thread::Builder::new().name("xiaohu-window-mode".to_owned()).spawn(|| {
        let first = state().as_mut().is_some_and(|s| keep_automatic(s, true));
        if first {
            tracing::info!("settings: Window mode: the screen is filled from now on, said on the screen once");
            xiaohu_gpu::overlay::show_notice(
                xiaohu_core::i18n::text("screen.notice_filled"),
                std::time::Duration::from_secs(15),
            );
        }
    });
    if let Err(e) = made {
        tracing::warn!(error = %e, "settings: no thread to say that the screen is filled now");
    }
}

/// Writes "Automatic" down for a player who has never chosen a window mode; false if there is a choice.
fn keep_automatic(s: &mut State, sync_victory: bool) -> bool {
    let automatic = window_idx(xiaohu_gpu::WindowChoice::Automatic);
    let Some(ex) = s.extras.iter_mut().find(|ex| ex.def.key == "display_mode") else {
        return false;
    };
    if ex.source != Source::Default || ex.wanted != automatic {
        return false;
    }
    ex.source = Source::VictorySettings;
    let def = ex.def;
    let (ini_val, victory_val, _) = def.choices[automatic];
    s.file.set_in_section(def.key, ini_val, "xiaohu");
    let _ = save_file(&s.path, &mut s.file);
    if sync_victory && !file::victory_txt::an_older_one_counts() {
        let _ = sync_victory_for_extra(def, victory_val);
    }
    true
}

fn display_mode_fixed_by_env() -> bool {
    std::env::var("XIAOHU_DISPLAY_MODE")
        .or_else(|_| std::env::var("VICTORY_DISPLAY_MODE"))
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
}

/// Keeps the mode Alt+Enter switched to in `settings.ini` (and
/// `victory-settings.txt` when `sync_victory` is set) so the F1 menu's row
/// shows what is on the screen and the next start opens in it. Nothing is kept
/// while `XIAOHU_DISPLAY_MODE` is set from outside; the launcher also exports the
/// player's own saved line under that name, and that one is kept up to date.
/// `to` is the row's choice ([`window_idx`]); each is written with its own word, the window's too.
fn alt_enter_switched_state(s: &mut State, to: usize, sync_victory: bool) {
    let Some(ex) = s.extras.iter_mut().find(|ex| ex.def.key == "display_mode") else {
        return;
    };
    if ex.env_fixed.is_some() {
        return;
    }
    let player_owned = matches!(
        ex.source,
        Source::VictorySettings | Source::F1Menu | Source::AltEnter
    );
    if !player_owned && display_mode_fixed_by_env() {
        return;
    }
    let def = ex.def;
    // Nobody has chosen yet (or in an older version, `window_of_old`): "Automatic" is a choice then as well.
    if ex.source != Source::Default && ex.wanted == to && ex.running == to {
        return;
    }
    let was_val = def.choices.get(ex.running).map_or("windowed", |c| c.0);
    ex.wanted = to;
    ex.running = to;
    ex.source = Source::AltEnter;
    let (ini_val, victory_val, label) = def.choices[to];
    s.file.set_in_section(def.key, ini_val, "xiaohu");
    let _ = save_file(&s.path, &mut s.file);
    if sync_victory {
        let _ = sync_victory_for_extra(def, victory_val);
    }
    tracing::info!(
        "in effect: changed: key={}; was={}; now={}; source=Alt+Enter; when=now",
        def.key,
        was_val,
        ini_val
    );
    println!(
        "settings       Alt+Enter: display_mode -> {label} (kept for the next start)"
    );
    menu::refresh(s);
}

/// The rows whose choice in `settings.ini` is in effect without a line of their own: `xiaohu run` reads them there
/// before the title starts, the DLSS preset and the Performance preset are handed on from the row, and the launcher
/// names the keyboard's mode at every start.
const READ_FROM_THE_INI: [&str; 6] =
    ["dlss_preset", "ray_tracing", "performance_preset", "skip_intro", "load_tip", "mnk_mode"];

/// The restart rows whose choice only `settings.ini` has, with the line each needs in `victory-settings.txt`. Their
/// switches read the environment alone, which the launcher and [`xiaohu_core::config`] fill from that file. So in a
/// new folder, or without the file, the choice is not in effect: the row runs with its default and has the choice
/// waiting for a restart. `named` says whether a variable has a line or a value anywhere; an empty line is the
/// player's "default" and stays one.
fn choices_without_effect(
    extras: &mut [ExtraOpt],
    named: impl Fn(&str) -> bool,
) -> Vec<(&'static str, &'static str)> {
    let mut lines = Vec::new();
    for ex in extras {
        if ex.def.live
            || ex.source != Source::SettingsIni
            || ex.wanted == ex.def.default_idx
            || READ_FROM_THE_INI.contains(&ex.def.key)
            || schema::extra_read_keys(ex.def).iter().any(|key| named(key))
        {
            continue;
        }
        ex.running = ex.def.default_idx;
        ex.source = Source::Default;
        lines.push((ex.def.victory_var, ex.def.choices[ex.wanted].1));
    }
    lines
}

/// Whether a variable has a line in `victory-settings.txt` or a value in the environment. The launcher sets `VICTORY_MENU_CONSOLE` for the mode at
/// every start: there it is nobody's choice, only in the file.
fn is_named(name: &str, lines: &[(String, String)], in_environment: impl Fn(&str) -> bool) -> bool {
    lines.iter().any(|(k, _)| k.eq_ignore_ascii_case(name)) || !name.eq_ignore_ascii_case("VICTORY_MENU_CONSOLE") && in_environment(name)
}

/// Says the choices [`choices_without_effect`] found and writes their lines, for the next start.
fn carry_choices(extras: &mut [ExtraOpt], lines: &[(String, String)]) {
    if !xiaohu_core::switch::asked_either("XIAOHU_CARRY_CHOICES", "VICTORY_CARRY_CHOICES").unwrap_or(true) {
        return;
    }
    let found = choices_without_effect(extras, |name| {
        is_named(name, lines, |name| std::env::var_os(name).is_some_and(|v| !v.to_string_lossy().trim().is_empty()))
    });
    if found.is_empty() {
        return;
    }
    let names: Vec<String> = found.iter().map(|(var, value)| format!("{var}={value}")).collect();
    let names = names.join(", ");
    match file::victory_txt::update_many(&found) {
        Ok(_) => tracing::info!(
            "settings: chosen earlier in settings.ini, but not in effect in this run: {names}; written to \
             victory-settings.txt for the next start (XIAOHU_CARRY_CHOICES)"
        ),
        Err(e) => tracing::warn!(
            "settings: chosen earlier in settings.ini, but not in effect: {names}; victory-settings.txt not written ({e})"
        ),
    }
}

/// Lays the buttons' variables (the environment's, else the lines of
/// `victory-settings.txt`) over the bindings of `settings.ini`. A binding only
/// `settings.ini` has gets its line, so that the launcher shows it too.
fn load_button_lines(lines: &[(String, String)]) {
    let line = |name: &str| lines.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone());
    let env = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    for warn in bindings::lay_over(|name| env(name).or_else(|| line(name))) {
        tracing::warn!("settings: controller: {warn}");
    }
    let missing: Vec<(&str, String)> = bindings::BUTTONS
        .iter()
        .enumerate()
        .filter(|(_, def)| {
            [def.var.to_owned(), bindings::alias_var(def.var)].iter().all(|name| line(name).is_none() && env(name).is_none())
        })
        .map(|(idx, def)| (def.var, bindings::action_for_button(idx)))
        .filter(|(_, action)| *action != bindings::TargetAction::Default)
        .map(|(var, action)| (var, action.to_ini_value()))
        .collect();
    if missing.is_empty() || file::victory_txt::an_older_one_counts() {
        return;
    }
    let missing: Vec<(&str, &str)> = missing.iter().map(|(var, value)| (*var, value.as_str())).collect();
    if let Err(e) = file::victory_txt::update_many(&missing) {
        tracing::debug!("settings: victory-settings.txt has no lines for the controller's buttons ({e})");
    }
}

/// Writes a button's action to its line of `victory-settings.txt`; back to its
/// own, the line is emptied if there is one. The `Create +` combinations have none.
fn sync_button_line(key: &str, value: Option<&str>) {
    let Some(def) = bindings::BUTTONS.iter().find(|def| def.row == key) else {
        return;
    };
    let alias = bindings::alias_var(def.var);
    let saved = match value {
        Some(value) => {
            file::victory_txt::update_many_clearing_aliases(&[(def.var, value)], &[alias.as_str()]).map(|_| ())
        }
        None => empty_lines(&[def.var, alias.as_str()]),
    };
    if let Err(e) = saved {
        tracing::warn!("settings: {} not saved to victory-settings.txt ({e})", def.var);
    }
}

/// Empties the lines of the settings file with one of these names; a file that
/// has none with a value is left alone.
fn empty_lines(names: &[&str]) -> std::io::Result<()> {
    let lines = file::victory_txt::read_all();
    let empty: Vec<(&str, &str)> = names
        .iter()
        .filter(|name| lines.iter().any(|(k, v)| k.eq_ignore_ascii_case(name) && !v.trim().is_empty()))
        .map(|name| (*name, ""))
        .collect();
    if empty.is_empty() {
        return Ok(());
    }
    file::victory_txt::update_many(&empty).map(|_| ())
}

/// Persists one `[controller]` binding key in `settings.ini` (`None` removes it back to default),
/// and a button's line in `victory-settings.txt`, which goes over it at the next start.
fn save_controller_binding(s: &mut State, key: &str, value: Option<&str>) {
    sync_button_line(key, value);
    match value {
        Some(v) => s.file.set_in_section(key, v, "controller"),
        None => s.file.remove(key),
    }
    if !s.path.as_os_str().is_empty()
        && let Err(e) = save_file(&s.path, &mut s.file)
    {
        tracing::warn!("settings: {} not saved ({e})", s.path.display());
    }
}

/// Removes every `[controller]` binding entry from `settings.ini` and saves; the buttons' lines in
/// `victory-settings.txt` are emptied.
fn clear_controller_bindings(s: &mut State) {
    let names: Vec<String> =
        bindings::BUTTONS.iter().flat_map(|def| [def.var.to_owned(), bindings::alias_var(def.var)]).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    if let Err(e) = empty_lines(&names) {
        tracing::warn!("settings: the buttons' lines in victory-settings.txt not cleared ({e})");
    }
    s.file
        .remove_where(crate::modules::gameinput::bindings::is_controller_key);
    if !s.path.as_os_str().is_empty()
        && let Err(e) = save_file(&s.path, &mut s.file)
    {
        tracing::warn!("settings: {} not saved ({e})", s.path.display());
    }
}

pub fn hooked(manager: &'static SettingsManager, live: bool) {
    LIVE.store(live, Ordering::Relaxed);
    if let Some(s) = state().as_mut() {
        s.manager = Some(manager);
        s.live = live;
        by_screen::begin(s);
    }
    #[cfg(feature = "diagnostics")]
    if live {
        let _ = count::TABLE.set(manager);
        xiaohu_gpu::on_report(count::report);
    }
}

/// Whether the title's update's condition is hooked: a change made while
/// the title runs takes effect at once, and [`asking`] (with the LOD
/// scale's hold in it) runs every frame.
pub fn live() -> bool {
    LIVE.load(Ordering::Relaxed)
}

/// Where the title keeps its world LOD scale, in the image
/// (`xiaohu_game::hooks::LodScale`).
pub fn lod_scale_at(at: usize) {
    LOD_SCALE_AT.store(at, Ordering::Relaxed);
}

/// The value the `object_detail_distance` (`lod_scale`) option asks this run
/// for, `None` for the title's own: as much of it as the hold needs (`0` =
/// nothing asked).
fn lod_want(want: Option<f64>) {
    LOD_WANT.store(want.map_or(0, |v| (v as f32).to_bits()), Ordering::Relaxed);
}

const LOD_KEY: &str = "object_detail_distance";

fn is_draw_scale_controlled(key: &str) -> bool {
    key == LOD_KEY || key == "lod_scale" || key == "grass_lod" || key == "small_cull_threshold"
}

fn draw_scale_value(opts: &[Opt]) -> Option<f64> {
    opts.iter().find(|o| o.def.target == Target::DrawScale).and_then(Opt::written)
}

/// Applies the title's draw-distance relationship without changing its 100% baseline.
fn scaled_draw_value(key: &str, base: f64, scale: f64) -> f64 {
    if !base.is_finite() || !scale.is_finite() || scale <= 0.0 || scale == 1.0 {
        return base;
    }

    match key {
        LOD_KEY | "lod_scale" if base > 0.0 => (base * scale).clamp(0.15, 4.0),
        "grass_lod" if base > 0.0 => (base * scale).clamp(0.10, 4.0),
        "small_cull_threshold" if scale < 1.0 => {
            if base > 0.0 {
                (base / scale).min(4.0)
            } else {
                ((1.0 - scale) * 2.5).clamp(0.0, 4.0)
            }
        }
        _ => base,
    }
}

/// The world LOD value to hold: a raw override wins, otherwise a non-unit draw
/// scale is applied to the title's captured object-detail distance. Without
/// either it is the title's own value where that is not 1: the graphics preset
/// "Low" has 0.75, and the title's LOD start-up stores 1 over it. Both consoles
/// have 1, which needs no hold (`None`).
fn lod_want_value(opts: &[Opt]) -> Option<f64> {
    lod_want_value_with(opts, crate::title_presets::wins)
}

fn lod_want_value_with(opts: &[Opt], preset_wins: impl Fn(Target) -> bool) -> Option<f64> {
    let lod = opts.iter().find(|o| matches!(o.def.key, LOD_KEY | "lod_scale"))?;
    if preset_wins(lod.def.target) {
        return lod.title.filter(|v| v.is_finite() && *v > 0.0 && *v != 1.0);
    }
    if let Some(value) = lod.written() {
        return Some(value);
    }
    match draw_scale_value(opts).filter(|&s| s != 1.0) {
        Some(scale) => lod.title.map(|base| scaled_draw_value(LOD_KEY, base, scale)),
        None => lod.title.filter(|v| v.is_finite() && *v > 0.0 && *v != 1.0),
    }
}

/// The world LOD value to hold now: [`lod_want_value`], or the Performance
/// preset's distance (the title's own if that is less) where the player has
/// chosen neither an object detail distance nor a draw scale.
fn lod_want_now(s: &State) -> Option<f64> {
    lod_want_now_with(s, crate::title_presets::wins)
}

fn lod_want_now_with(s: &State, preset_wins: impl Fn(Target) -> bool) -> Option<f64> {
    if performance_preset_runs(s)
        && draw_scale_value(&s.opts).is_none_or(|v| v == 1.0)
        && let Some(lod) = s.opts.iter().find(|o| o.def.key == LOD_KEY)
        && lod.written().is_none()
        && !preset_wins(lod.def.target)
        && let Some(title) = lod.title.filter(|v| v.is_finite() && *v > 0.0)
    {
        return Some(title.min(PERFORMANCE_DETAIL_DISTANCE));
    }
    lod_want_value_with(&s.opts, preset_wins)
}

/// Applies draw scale to the title's captured values, leaving explicit raw
/// settings overrides and preset-owned picture fields untouched.
///
/// # Safety
/// `block` must be a writable settings block of [`BLOCK_SIZE`] bytes.
unsafe fn apply_draw_scale(block: *mut u8, opts: &[Opt], scale: Option<f64>) {
    // SAFETY: same contract as `apply_draw_scale`.
    unsafe { apply_draw_scale_with(block, opts, scale, crate::title_presets::wins) };
}

unsafe fn apply_draw_scale_with(
    block: *mut u8,
    opts: &[Opt],
    scale: Option<f64>,
    preset_wins: impl Fn(Target) -> bool,
) {
    for o in opts {
        if !is_draw_scale_controlled(o.def.key) || o.written().is_some() || preset_wins(o.def.target) {
            continue;
        }
        let Some(base) = o.title else { continue };
        let value = scale.map_or(base, |s| scaled_draw_value(o.def.key, base, s));
        // SAFETY: every controlled key is a field in the settings table, within BLOCK_SIZE.
        unsafe { put(block, o.def.target, value) };
    }
}

/// One look at the title's world LOD scale and its correction: the value
/// found before the write, when it wrote. Nothing is touched while nothing
/// is asked for, and an equal value is not written again.
fn lod_hold(want: u32, at: usize) -> Option<u32> {
    if want == 0 || at == 0 {
        return None;
    }
    // SAFETY: the global the table names, in the image at `at` (the caller
    // stored the table's RVA plus the base, before the title ran): a f32,
    // read and written here as the u32 the title's own store makes it.
    let was = unsafe { (at as *const u32).read_volatile() };
    if was == want {
        return None;
    }
    // SAFETY: as above; the same width and alignment the title stores it
    // with.
    unsafe { (at as *mut u32).write_volatile(want) };
    Some(was)
}

/// The world LOD value to hold while the load governor
/// (`xiaohu_gpu::load_governor`) leaves only `part` of it, and the value to
/// put back behind that (0: nothing to put back). `asked` is what the option
/// wants (0: nothing), `own` what was kept so far, `now` what the title has:
/// all but `part` the bits of a f32.
///
/// The title's own value is 1 on both consoles; with an option asked for, that
/// is what stands behind it should the option be taken back meanwhile.
fn lod_governed(asked: u32, part: f32, own: u32, now: u32) -> (u32, u32) {
    if part >= 1.0 {
        return (if asked != 0 { asked } else { own }, 0);
    }
    if asked != 0 {
        return ((f32::from_bits(asked) * part).to_bits(), 1.0f32.to_bits());
    }
    let own = if own != 0 { own } else { now };
    let value = f32::from_bits(own);
    // The title has not started it, or has let it go.
    if !value.is_finite() || value <= 0.0 {
        return (0, 0);
    }
    ((value * part).to_bits(), own)
}

/// Whether a correction may be said: sixteen lines a run, then silence.
fn lod_say(said: &AtomicU8) -> bool {
    let n = said.load(Ordering::Relaxed);
    if n >= 16 {
        return false;
    }
    said.store(n + 1, Ordering::Relaxed);
    true
}

/// One hold of the title's world LOD scale: what the `object_detail_distance`
/// (`lod_scale`) option asked for is put back whenever the title has replaced
/// it (its LOD start-up stores 1.0 at +0x1df504d, a subsystem init 0.0 at
/// +0x5c7c855, and the per-frame consumer divides by it, so 0.0 is worse than
/// 1.0).
///
/// Called at the entry of the settings manager update's condition, which
/// the title asks every frame in the world, so the correction lands before
/// the next frame; from a thread's loop when that condition is not watched
/// (no hook of it in this build).
pub fn lod_scale_once() {
    let mut want = LOD_WANT.load(Ordering::Relaxed);
    if crate::fast_detail::on() {
        // Turned on while the load governor held a part of the title's own value: that one goes back
        // first, or the part would be taken for the usual.
        let own = LOD_OWN.swap(0, Ordering::Relaxed);
        if own != 0 {
            lod_hold(own, LOD_SCALE_AT.load(Ordering::Relaxed));
        }
        // The same value, by the speed of the moment and the load governor's
        // part: only one may write it.
        crate::fast_detail::frame((want != 0).then(|| f32::from_bits(want)));
        return;
    }
    let at = LOD_SCALE_AT.load(Ordering::Relaxed);
    let part = xiaohu_gpu::load_governor::detail();
    let own = LOD_OWN.load(Ordering::Relaxed);
    if at != 0 && (part < 1.0 || own != 0) {
        // SAFETY: the global the table names ([`lod_hold`]): a f32.
        let now = unsafe { (at as *const u32).read_volatile() };
        let (governed, kept) = lod_governed(want, part, own, now);
        want = governed;
        LOD_OWN.store(kept, Ordering::Relaxed);
    }
    let Some(was) = lod_hold(want, at) else {
        return;
    };
    // What the load governor writes is in its own log line.
    if part >= 1.0 && own == 0 && lod_say(&LOD_SAID) {
        tracing::info!(
            "settings: object detail distance put back to {} (the title's LOD start-up stored {})",
            f32::from_bits(want),
            f32::from_bits(was)
        );
    }
}

/// Puts the usual world LOD scale back now, if a part of it stands there: what
/// lowers it is worked out in the title's frame ([`lod_scale_once`]), and a
/// pause or Photo Mode may stop that while the picture goes on. For the render
/// thread, in each of its frames that is the title's own way.
pub(crate) fn detail_home() {
    crate::fast_detail::give_back();
    lod_home(
        &LOD_OWN,
        LOD_WANT.load(Ordering::Relaxed),
        LOD_SCALE_AT.load(Ordering::Relaxed),
    );
}

/// The load governor's part of it ([`lod_governed`]): the option's value goes
/// back, else the title's own that was `kept`.
fn lod_home(kept: &AtomicU32, want: u32, at: usize) {
    let own = kept.swap(0, Ordering::Relaxed);
    if own != 0 {
        lod_hold(if want != 0 { want } else { own }, at);
    }
}

#[cfg(feature = "diagnostics")]
mod count {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use xiaohu_game::hooks::SettingsManager;

    pub(super) static TABLE: OnceLock<&'static SettingsManager> = OnceLock::new();
    static CALLS: AtomicU64 = AtomicU64::new(0);
    static ASKED: AtomicU64 = AtomicU64::new(0);
    static PENDING: AtomicU64 = AtomicU64::new(0);
    static RESTART: AtomicU64 = AtomicU64::new(0);
    static WAITING: AtomicU64 = AtomicU64::new(0);
    static HELD: AtomicU64 = AtomicU64::new(0);
    static GIVEN: AtomicU64 = AtomicU64::new(0);
    static UNCHANGED: AtomicU64 = AtomicU64::new(0);

    pub(super) unsafe fn entered(manager: usize) {
        CALLS.fetch_add(1, Relaxed);
        let Some(m) = TABLE.get() else { return };
        // SAFETY: the manager's flag bytes (the caller; offsets of the table).
        let (pending, restart) = unsafe {
            (
                ((manager + m.pending_flag_at) as *const u8).read() != 0,
                ((manager + m.restart_flag_at) as *const u8).read() != 0,
            )
        };
        PENDING.fetch_add(u64::from(pending), Relaxed);
        RESTART.fetch_add(u64::from(restart), Relaxed);
    }

    pub(super) fn asked() {
        ASKED.fetch_add(1, Relaxed);
    }

    pub(super) fn waiting() {
        WAITING.fetch_add(1, Relaxed);
    }

    pub(super) fn held() {
        HELD.fetch_add(1, Relaxed);
    }

    pub(super) fn given(changed: bool) {
        GIVEN.fetch_add(1, Relaxed);
        UNCHANGED.fetch_add(u64::from(!changed), Relaxed);
    }

    pub(super) fn report() {
        let take = |c: &AtomicU64| c.swap(0, Relaxed);
        let (calls, asked) = (take(&CALLS), take(&ASKED));
        let (pending, restart) = (take(&PENDING), take(&RESTART));
        let (waiting, held) = (take(&WAITING), take(&HELD));
        let (given, unchanged) = (take(&GIVEN), take(&UNCHANGED));
        let queued = super::QUEUED.load(Relaxed);
        if calls == 0 && given == 0 && !queued {
            return;
        }
        tracing::debug!(
            "settings manager's update since the last report: {calls} calls, at entry the pending flag set in \
             {pending} and the restart flag in {restart}; its condition asked {asked} times, {waiting} with a \
             change of ours waiting, {held} of them held by a flag; {given} sets given ({unchanged} taken as no \
             change); a change of ours waiting now: {}",
            if queued { "yes" } else { "no" }
        );
    }
}

unsafe fn read(block: *const u8, at: usize, kind: Kind) -> f64 {
    // SAFETY: inside the block, by the caller and the table.
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => f64::from(p.read()),
            Kind::U32 => f64::from(p.cast::<u32>().read_unaligned()),
            Kind::I32 => f64::from(p.cast::<i32>().read_unaligned()),
            Kind::F32 => f64::from(p.cast::<f32>().read_unaligned()),
        }
    }
}

unsafe fn write(block: *mut u8, at: usize, kind: Kind, v: f64) {
    // SAFETY: inside the block, by the caller and the table.
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => p.write(u8::from(v != 0.0)),
            Kind::U32 => p.cast::<u32>().write_unaligned(v as u32),
            Kind::I32 => p.cast::<i32>().write_unaligned(v as i32),
            Kind::F32 => p.cast::<f32>().write_unaligned(v as f32),
        }
    }
}

/// The value of `target` in a settings block; `None` for an option of the
/// layer's own, which has no field there.
///
/// # Safety
/// `block` must be [`BLOCK_SIZE`] readable bytes.
pub(crate) unsafe fn get(block: *const u8, target: Target) -> Option<f64> {
    // SAFETY: the caller's block; the offsets lie inside it (the table).
    unsafe {
        match target {
            Target::Field { at, kind } => Some(read(block, at, kind)),
            Target::OutputSize { width_at, height_at } => Some(size(
                read(block, width_at, Kind::U32) as u32,
                read(block, height_at, Kind::U32) as u32,
            )),
            Target::UpscalerScale
            | Target::Reflex
            | Target::AntiLag2
            | Target::FrameWarp
            | Target::DlssNr
            | Target::Upscaler
            | Target::Sharpening
            | Target::ShadowSharpness
            | Target::Stabilise
            | Target::ReflCalm
            | Target::Exposure
            | Target::FrameGeneration
            | Target::MfgUnlocker
            | Target::FrameGenerator
            | Target::TextureDetail
            | Target::Aniso16
            | Target::NvapiCvv
            | Target::Vsync
            | Target::FirstPerson
            | Target::ViewMenu
            | Target::Weather
            | Target::Vignette | Target::ScreenGradient | Target::FilmGrain | Target::LensFlares
            | Target::Fov(_)
            | Target::Language
            | Target::DrawScale => None,
        }
    }
}

unsafe fn put(block: *mut u8, target: Target, v: f64) {
    // SAFETY: the caller's block; the offsets lie inside it (the table).
    unsafe {
        match target {
            Target::Field { at, kind } => write(block, at, kind, v),
            Target::OutputSize { width_at, height_at } => {
                let (w, h) = size_of(v);
                write(block, width_at, Kind::U32, f64::from(w));
                write(block, height_at, Kind::U32, f64::from(h));
                if (w, h) != (3840, 2160) {
                    put_interface_plane(block, legacy_ui_size(None));
                }
            }
            Target::UpscalerScale
            | Target::Reflex
            | Target::AntiLag2
            | Target::FrameWarp
            | Target::DlssNr
            | Target::Upscaler
            | Target::Sharpening
            | Target::ShadowSharpness
            | Target::Stabilise
            | Target::ReflCalm
            | Target::Exposure
            | Target::FrameGeneration
            | Target::MfgUnlocker
            | Target::FrameGenerator
            | Target::TextureDetail
            | Target::Aniso16
            | Target::NvapiCvv
            | Target::Vsync
            | Target::FirstPerson
            | Target::ViewMenu
            | Target::Weather
            | Target::Vignette | Target::ScreenGradient | Target::FilmGrain | Target::LensFlares
            | Target::Fov(_)
            | Target::Language
            | Target::DrawScale => {}
        }
    }
}

/// The Performance preset's object detail distance, the same as the title's
/// own graphics preset "Low" has.
const PERFORMANCE_DETAIL_DISTANCE: f64 = 0.75;

fn performance_preset_runs(s: &State) -> bool {
    s.extras.iter().any(|ex| ex.def.key == "performance_preset" && ex.running == 1)
}

/// The Performance preset's limit for a setting nobody chose, where the title
/// has more. The sun's shadows stop at medium: the title's maps are 1536, 1280,
/// 2048 and 4096 wide for low, medium, high and ultra, so low is dearer than
/// medium (which Series S has already).
fn performance_cap(key: &str, title_value: f64) -> Option<f64> {
    let limit = match key {
        "directional_shadow_quality" => 1.0,
        "local_shadow_quality" | "water_simulation_quality" => 0.0,
        LOD_KEY => PERFORMANCE_DETAIL_DISTANCE,
        _ => return None,
    };
    (title_value > limit).then_some(limit)
}

/// What `XIAOHU_REFL_RAYS_HIGH` (or `VICTORY_REFL_RAYS_HIGH`) asks of the
/// ray-traced reflections; the default where it is unset or empty, and the
/// value itself where it is none of the words.
pub fn reflections_asked() -> Result<xiaohu_game::reflections::Level, String> {
    let set = |name| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    let default = xiaohu_game::reflections::Level::of_number(menu_defaults::REFL_RAYS_HIGH);
    match set("XIAOHU_REFL_RAYS_HIGH").or_else(|| set("VICTORY_REFL_RAYS_HIGH")) {
        None => Ok(default),
        Some(value) if value.trim().eq_ignore_ascii_case("default") => Ok(default),
        Some(value) => xiaohu_game::reflections::Level::parse(&value).ok_or(value),
    }
}

static INTERFACE_PLANE_AT_4K: AtomicBool = AtomicBool::new(false);

/// Gives the interface a plane of its own at Series X's stock output too, so
/// that frame generation gets the scene alone. Call only once the title's
/// UI memory pool holds the plane: the title stops at start otherwise.
pub fn interface_plane_at_4k() {
    INTERFACE_PLANE_AT_4K.store(true, Ordering::Relaxed);
}

/// # Safety
/// As [`write`].
unsafe fn put_interface_plane(block: *mut u8, size: (u32, u32)) {
    // SAFETY: the caller's block; the offsets lie inside it.
    unsafe {
        write(block, 0x638, Kind::Bool, 1.0);
        write(block, 0x63C, Kind::U32, f64::from(size.0));
        write(block, 0x640, Kind::U32, f64::from(size.1));
    }
}
/// The render scale's choice of value `value` as a fraction (its text,
/// `2/3`), if one is set.
fn render_scale(def: &Setting, value: Option<f64>) -> Option<(u32, u32)> {
    let v = value?;
    let text = def.choices.iter().find(|c| (c.value - v).abs() < 1e-4)?.text;
    let (n, d) = text.split_once('/')?;
    Some((n.trim().parse().ok()?, d.trim().parse().ok()?))
}

/// Opt-in guard that keeps the title generating sub-pixel projection jitter
/// when `taa=0` is configured alongside an external temporal upscaler
/// (`XIAOHU_PRESERVE_UPSCALER_JITTER`, alias `VICTORY_PRESERVE_UPSCALER_JITTER`,
/// default OFF).
static PRESERVE_UPSCALER_JITTER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
static JITTER_PRESERVED_LOGGED: AtomicBool = AtomicBool::new(false);

fn preserve_upscaler_jitter_enabled() -> bool {
    *PRESERVE_UPSCALER_JITTER.get_or_init(|| {
        let on = xiaohu_core::switch::on_either(
            "XIAOHU_PRESERVE_UPSCALER_JITTER",
            "VICTORY_PRESERVE_UPSCALER_JITTER",
        );
        if on {
            tracing::info!(
                "settings: preserving temporal upscaler jitter on taa=0 enabled (XIAOHU_PRESERVE_UPSCALER_JITTER=1)"
            );
        }
        on
    })
}

fn effective_title_value(key: &str, v: f64, preserve_jitter: bool, external_upscaler: bool) -> f64 {
    if key == "frame_rate" && v >= 1000.0 {
        59.0
    } else if key == "taa" && v == 0.0 && preserve_jitter && external_upscaler {
        1.0
    } else {
        v
    }
}

/// # Safety
/// `block` must be the title's settings block, [`BLOCK_SIZE`] bytes,
/// writable, and not read by another thread meanwhile.
pub unsafe fn applying(block: *mut u8) {
    // SAFETY: same contract as `applying`.
    unsafe { applying_with(block, crate::title_presets::wins) };
}

unsafe fn applying_with(block: *mut u8, preset_wins: impl Fn(Target) -> bool) {
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let performance = performance_preset_runs(s);
    if performance && !s.applied {
        tracing::info!("Performance preset enabled: sun shadows up to medium, low local shadows, object detail distance up to 0.75, low water simulation; explicit settings take priority");
    }
    let first = !s.applied;
    if first && crate::title_presets::took() && crate::title_presets::settings_win() {
        tracing::info!(
            "settings: XIAOHU_PRESET_SETTINGS: the preset's picture settings stand in place of the player's own this run"
        );
    }
    let draw_scale = draw_scale_value(&s.opts).filter(|&v| v != 1.0);
    s.applied = true;
    let mut ours = Vec::new();
    let mut own = Vec::new();
    for o in &mut s.opts {
        if o.def.key == "scaling_mode" {
            // The title's own upscaler renders at two thirds whatever its
            // render scale says; one set here is made to count there.
            xiaohu_gpu::dlss::ask_own_scale(render_scale(o.def, o.written()));
        }
        // SAFETY: the caller's block.
        let Some(was) = (unsafe { get(block, o.def.target) }) else {
            continue;
        };
        if first {
            own.push((o.def.key, o.number(was)));
        }
        // The preset the boot took owns this setting this run: the player's own
        // choice stays in the files and counts again once the switch is off.
        let preset_wins_field = preset_wins(o.def.target);
        let cap = if performance && !preset_wins_field { performance_cap(o.def.key, was) } else { None };
        let written = if preset_wins_field { None } else { o.written() };
        match written.or(cap) {
            // (Another screen's limit is on its way: the block still holds the last one's.)
            None if o.def.key == by_screen::ROW && o.queued.is_some() && o.title.is_some() => {}
            None => {
                // A later apply finds the draw scale's or the preset's value
                // here, not the title's.
                if first
                    || o.title.is_none()
                    || (!preset_wins_field
                        && !((draw_scale.is_some() || performance) && is_draw_scale_controlled(o.def.key)))
                {
                    o.title = Some(was);
                }
            }
            Some(v) => {
                if first {
                    o.title = Some(was);
                }
                // "uncapped" (1000.0) writes 59 to the title so its game clock
                // steps cleanly while host frame pacing runs uncapped (0 ms).
                let preserve_jitter = preserve_upscaler_jitter_enabled();
                let external_upscaler = preserve_jitter && xiaohu_gpu::dlss::external_requested();
                let title_v = effective_title_value(o.def.key, v, preserve_jitter, external_upscaler);
                if o.def.key == "taa" && v == 0.0 && title_v != v
                    && !JITTER_PRESERVED_LOGGED.swap(true, Ordering::Relaxed)
                {
                    tracing::info!(
                        "settings: preserved temporal upscaler jitter (writing taa=1 to title block while external upscaler is active)"
                    );
                }
                // SAFETY: as above, and writable (the caller).
                unsafe { put(block, o.def.target, title_v) };
                if first {
                    ours.push(format!(
                        "{} {} (the title's {})",
                        o.def.key,
                        o.number(v),
                        o.number(was)
                    ));
                }
                if o.def.env == Some("XIAOHU_FRAME_RATE") && o.env.is_some() && was != v {
                    println!(
                        "frame rate     the title's settings held a cap of {was} frames a second: made {v}"
                    );
                }
            }
        }
    }
    if INTERFACE_PLANE_AT_4K.load(Ordering::Relaxed) {
        // SAFETY: the caller's block is writable and BLOCK_SIZE bytes.
        unsafe { put_interface_plane(block, (3840, 2160)) };
        if first {
            ours.push("interface plane 3840x2160".to_owned());
        }
    }
    if let Some(scale) = draw_scale {
        // SAFETY: the caller's block is writable and BLOCK_SIZE bytes.
        unsafe { apply_draw_scale_with(block, &s.opts, Some(scale), &preset_wins) };
        if first {
            ours.push(format!("draw_scale {}%", (scale * 100.0).round() as u32));
        }
    }
    lod_want(lod_want_now_with(s, &preset_wins));
    if first {
        let mut title_fps = String::new();
        let mut title_sync = String::new();
        let mut title_out = String::new();
        for o in &s.opts {
            if let Some(v) = o.title {
                match o.def.key {
                    "frame_rate" => title_fps = o.number(v),
                    "sync_interval" => title_sync = o.number(v),
                    "resolution" => title_out = o.number(v),
                    _ => {}
                }
            }
        }
        if !title_fps.is_empty() || !title_sync.is_empty() || !title_out.is_empty() {
            tracing::info!(
                "in effect: title_defaults: fps_cap={}; sync_interval={}; output={}",
                if title_fps.is_empty() { "unknown" } else { &title_fps },
                if title_sync.is_empty() { "unknown" } else { &title_sync },
                if title_out.is_empty() { "unknown" } else { &title_out }
            );
        }
        println!(
            "settings       the title's first settings apply: {}",
            if ours.is_empty() {
                "nothing of ours in it".to_owned()
            } else {
                format!("ours put in: {}", ours.join(", "))
            }
        );
        println!("{}", title_values_line(&own));
    }
}

/// The line of the title's own value of every option at its first apply,
/// `key=value` in the options' order, for a launcher to show as "the
/// game's value". The separator is `", "`; a choice word may hold spaces
/// ("ultra performance") but none holds the separator, so a reader splits
/// on it.
fn title_values_line(pairs: &[(&str, String)]) -> String {
    let list: Vec<String> = pairs.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!("settings       the title's own values: {}", list.join(", "))
}

/// # Safety
/// `manager` must be the title's settings manager.
#[cfg(feature = "diagnostics")]
pub unsafe fn updating(manager: usize) {
    // SAFETY: the caller's.
    unsafe { count::entered(manager) };
}

/// Whether `def` may only change at a start, whatever hooks are there.
fn waits_for_start(def: &Setting) -> bool {
    matches!(def.when, When::Start(_))
        && (xiaohu_gpu::framereset::wanted() || !SHADOW_TEXTURE_KEYS.contains(&def.key))
}

/// The frame's ask is also where the world LOD scale is held
/// ([`lod_scale_once`]): before any return, so a frame that hands nothing
/// over still corrects the scale the title's LOD start-up or its
/// subsystem init has replaced.
///
/// # Safety
/// `manager` must be the title's settings manager, at the entry of its
/// update's condition.
pub unsafe fn asking(manager: usize) {
    crate::moment_feed::frame();
    lod_scale_once();
    // SAFETY: the caller's: the title's settings manager, started.
    unsafe { crate::title_presets::once(manager) };
    #[cfg(feature = "diagnostics")]
    count::asked();
    if by_screen::due()
        && let Some(s) = state().as_mut()
    {
        by_screen::follow(s);
    }
    if !QUEUED.load(Ordering::Acquire) {
        return;
    }
    #[cfg(feature = "diagnostics")]
    count::waiting();
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    if !reset_hold_due(s.menu.reset_hold_until, std::time::Instant::now()) {
        return;
    }
    let Some(m) = s.manager else { return };
    // SAFETY: the manager's flag bytes (the caller; offsets of the table).
    let busy = unsafe {
        ((manager + m.pending_flag_at) as *const u8).read() != 0
            || ((manager + m.restart_flag_at) as *const u8).read() != 0
    };
    if busy {
        #[cfg(feature = "diagnostics")]
        count::held();
        return;
    }
    let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
    let block = copy.as_mut_ptr().cast::<u8>();
    // SAFETY: the manager's current block, BLOCK_SIZE bytes; written only on this thread.
    unsafe {
        std::ptr::copy_nonoverlapping((manager + m.current_at) as *const u8, block, BLOCK_SIZE)
    };
    // A live setting can be handed over before the title's first apply hook
    // has captured its baseline. Preserve the current block's title values
    // before changing the copy, so draw scale and a raw override reset both
    // have the right values to restore even when the manager reports no
    // further apply for this hand-over.
    if !s.applied {
        for o in &mut s.opts {
            if is_draw_scale_controlled(o.def.key) && o.title.is_none() {
                // SAFETY: block is the writable copy of the manager's current block.
                o.title = unsafe { get(block, o.def.target) };
            }
        }
    }
    let mut given = Vec::new();
    let mut recalc_draw_scale = false;
    let reset_ready = xiaohu_gpu::framereset::ready();
    let mut waiting = false;
    for o in &mut s.opts {
        if !reset_ready && o.queued.is_some() && o.def.when == When::Reset {
            waiting = true;
            continue;
        }
        let Some(pick) = o.queued.take() else {
            continue;
        };
        // Nothing queues such an option today. The title can stop when one
        // changes under it ("Ray-traced local shadows"), so whatever asks
        // for it, it waits for the next start.
        if waits_for_start(o.def) {
            tracing::warn!("settings: {} is not changed while the title runs: it waits for the next start", o.def.key);
            continue;
        }
        o.running = pick;
        // Whatever the environment had at the start is in force no more.
        o.running_env = None;
        if o.def.key == "scaling_mode" {
            // Also where the title takes no change (1/1 and the console
            // default leave its block alike) and so runs no apply
            // ([`applying`]): the scale is asked for here, and the frame
            // reset follows (`xiaohu_gpu::dlss` `render_frame_begins`).
            xiaohu_gpu::dlss::ask_own_scale(render_scale(o.def, o.written()));
        }
        if o.def.target == Target::DrawScale {
            recalc_draw_scale = true;
            given.push(format!(
                "draw_scale={}",
                pick.map_or("default", |i| o.def.choices[i].text)
            ));
        } else if crate::title_presets::wins(o.def.target) {
            // The preset owns this picture field this run; the choice stays
            // saved in the files and counts again once the switch is off.
        } else if o.def.target.in_block()
            && let Some(v) = pick.map(|i| o.def.choices[i].value).or_else(|| o.unchosen())
        {
            let preserve_jitter = preserve_upscaler_jitter_enabled();
            let external_upscaler = preserve_jitter && xiaohu_gpu::dlss::external_requested();
            let title_v = effective_title_value(o.def.key, v, preserve_jitter, external_upscaler);
            if o.def.key == "taa" && v == 0.0 && title_v != v
                && !JITTER_PRESERVED_LOGGED.swap(true, Ordering::Relaxed)
            {
                tracing::info!(
                    "settings: preserved temporal upscaler jitter (writing taa=1 to title block while external upscaler is active)"
                );
            }
            // SAFETY: our copy, BLOCK_SIZE bytes.
            unsafe { put(block, o.def.target, title_v) };
            given.push(format!("{}={}", o.def.key, o.number(v)));
            if is_draw_scale_controlled(o.def.key) && pick.is_none() {
                recalc_draw_scale = true;
            }
        }
    }
    if recalc_draw_scale {
        let scale = draw_scale_value(&s.opts);
        // SAFETY: our copy, BLOCK_SIZE bytes.
        unsafe { apply_draw_scale(block, &s.opts, scale) };
    }
    lod_want(lod_want_now(s));
    s.menu.reset_hold_until = None;
    QUEUED.store(waiting, Ordering::Release);
    drop(guard);
    if given.is_empty() {
        return;
    }
    // SAFETY: the manager's vtable and its set slot (the table); the
    // restart-pending flag is a byte of the manager, which lives as long as
    // the title.
    let changed = unsafe {
        let vtable = *(manager as *const usize);
        let set: extern "system" fn(usize, usize) -> u8 =
            std::mem::transmute(*((vtable + m.set_slot) as *const usize));
        xiaohu_gpu::framereset::handing_over(manager + m.restart_flag_at, || set(manager, block as usize))
    };
    #[cfg(feature = "diagnostics")]
    count::given(changed & 1 != 0);
    println!(
        "settings       given at once to the title's settings manager ({}): {}{}",
        thread(),
        given.join(", "),
        if changed & 1 != 0 {
            ""
        } else {
            "; it took no change"
        }
    );
    drop(copy);
}

/// Resolves the legacy UI surface size (`+0x63C/+0x640`) for sub-4K outputs.
/// Standard sub-4K Series X/S outputs (`2560x1440`, `1920x1080`, `1664x936`,
/// `1280x720`) use `(3840, 2160)` to match the patched UI memory pool.
fn legacy_ui_size(active_virtual: Option<(u32, u32)>) -> (u32, u32) {
    active_virtual.unwrap_or((3840, 2160))
}

/// The calling thread, for the log.
fn thread() -> String {
    // SAFETY: a plain query.
    let id = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    format!("thread {id}")
}

/// Clean-room save export/import helper for the Xiaohu F1 settings menu and
/// startup / CLI save importer. Exports `<data>\<title>\{saves,storage}`
/// (excluding `SettingsProfileSettings*`) into a `.zip`, stages imports safely
/// (saves only) into `import-pending`, and atomically swaps pending imports into place
/// before the title starts while preserving existing `SettingsProfileSettings*`.
pub mod save_share {
    use std::collections::{BTreeMap, BTreeSet};
    use std::io;
    use std::path::{Component, Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    const PARTS: [&str; 2] = ["saves", "storage"];
    const NEEDED: &str = "saves";
    const PENDING: &str = "import-pending";
    /// How the folder of an import that waited in [`PENDING`] and is not to be applied any more begins.
    const NOT_APPLIED: &str = "import-not-applied-";
    const BACKUPS: &str = "save-backups";
    /// The folder of players whose manifest named no title ID to an earlier version.
    const ZERO_TITLE_ID: &str = "00000000";
    /// How the work folder of an import being applied begins.
    const APPLY_WORK: &str = ".import-apply-";
    const SETTINGS_PREFIX: &str = "SettingsProfileSettings";
    const MAX_UNPACK_BYTES: u64 = 1 << 30;
    /// In an error of [`apply_staged_dir`] that could not be undone, before the folder the old saves are in.
    pub const RECOVERY_AT: &str = "recovery files are at";
    /// In the data folder: held by a running game, and by an import made beside it.
    const IN_USE: &str = ".saves-in-use";
    /// Default Xbox title ID used when no manifest title ID is set.
    pub const DEFAULT_TITLE_ID: &str = "7952987A";

    /// Outcome of applying a staged save import.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct AppliedImport {
        /// Backup `.zip` created from the previous saves before swapping, if any existed.
        pub backup: Option<PathBuf>,
        /// Replaced directory parts (always starts with `"saves"`, optionally `"storage"`).
        pub parts: Vec<String>,
        /// The player's own containers the import does not have, kept beside it.
        pub kept: Vec<String>,
        /// The player's own containers the import has as well: now the import's.
        pub replaced: Vec<String>,
        /// The player's own containers a whole set took the place of: only in the backup now.
        pub left_out: Vec<String>,
        /// Containers of the import the game could not have read, not taken over.
        pub damaged: Vec<String>,
    }

    impl AppliedImport {
        /// What became of the player's own saves, for the log and the importer's
        /// answer; empty when there is nothing to say.
        pub fn own_saves(&self) -> String {
            [
                ("your own saves kept beside it", &self.kept),
                ("your saves replaced by it", &self.replaced),
                ("your saves not in it, now only in the backup", &self.left_out),
                ("damaged in the import and left out", &self.damaged),
            ]
            .into_iter()
            .filter(|(_, of)| !of.is_empty())
            .map(|(what, of)| format!("{what}: {}", save_names(of)))
            .collect::<Vec<_>>()
            .join("; ")
        }
    }

    /// The containers' names for the player: a folder's without the hash behind it.
    fn save_names(of: &[String]) -> String {
        of.iter()
            .map(|n| n.split_once('~').map_or(n.as_str(), |(name, _)| name))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The saves of a data folder are in use as long as this lives. The end of the
    /// process lets them go too, however it comes.
    #[derive(Debug)]
    pub struct SavesInUse(#[allow(dead_code)] std::fs::File);

    /// Opened for reading alone, so that a backup of the folder can read it as well.
    fn in_use_file(data_dir: &Path) -> io::Result<std::fs::File> {
        let path = data_dir.join(IN_USE);
        match std::fs::File::open(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                std::fs::create_dir_all(data_dir)?;
                std::fs::OpenOptions::new().append(true).create(true).open(&path)?;
                std::fs::File::open(&path)
            }
            opened => opened,
        }
    }

    /// For a start of the title, held while it runs. Waits up to `wait` for an
    /// import to end; the error is a text for the player. `None` on a drive that
    /// knows no locks: that is no reason not to play.
    pub fn play_with_saves(
        data_dir: &Path,
        wait: std::time::Duration,
    ) -> Result<Option<SavesInUse>, String> {
        let until = std::time::Instant::now() + wait;
        let no_locks = |e: io::Error| {
            tracing::warn!(error = %e, "saves: an import made while the game runs will not notice it");
            Ok(None)
        };
        let file = match in_use_file(data_dir) {
            Ok(file) => file,
            Err(e) => return no_locks(e),
        };
        loop {
            match file.try_lock_shared() {
                Ok(()) => return Ok(Some(SavesInUse(file))),
                Err(std::fs::TryLockError::Error(e)) => return no_locks(e),
                Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < until => {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err("An import of saves is still under way. Wait for its end and start again".to_owned());
                }
            }
        }
    }

    /// For an import made beside the title, held until it is through. `Ok(None)`
    /// while a game runs on this data folder: it may write a save at any moment,
    /// between the backup and the swap too, and that save would be lost.
    pub fn import_beside_no_game(data_dir: &Path) -> io::Result<Option<SavesInUse>> {
        let file = in_use_file(data_dir)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(SavesInUse(file))),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }

    /// Canonical 16-hex XUID directory name for Xiaohu's local offline user (`xuser::XUID`).
    pub fn default_user() -> String {
        format!("{:016X}", crate::modules::xuser::XUID)
    }

    /// Canonical Xbox service configuration ID directory name for an 8-hex title ID.
    pub fn scid_for_title(title_id: &str) -> String {
        format!(
            "00000000-0000-0000-0000-0000{}",
            title_id.trim().to_ascii_lowercase()
        )
    }

    fn current_title_id() -> String {
        let id = crate::runtime::title().id;
        if id != 0 {
            format!("{id:08X}")
        } else {
            DEFAULT_TITLE_ID.to_owned()
        }
    }

    /// Folder names are matched without regard to case by the save reader.
    pub fn is_settings(name: &str) -> bool {
        name.get(..SETTINGS_PREFIX.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(SETTINGS_PREFIX))
    }

    fn is_hex(text: &str, len: usize) -> bool {
        text.len() == len && text.bytes().all(|b| b.is_ascii_hexdigit())
    }

    fn is_scid(name: &str) -> bool {
        let mut segs = name.split('-');
        matches!(
            (
                segs.next(),
                segs.next(),
                segs.next(),
                segs.next(),
                segs.next(),
                segs.next()
            ),
            (Some(a), Some(b), Some(c), Some(d), Some(e), None)
                if is_hex(a, 8)
                    && is_hex(b, 4)
                    && is_hex(c, 4)
                    && is_hex(d, 4)
                    && is_hex(e, 12)
        )
    }

    fn is_other_scid(name: &str, title_id: &str) -> bool {
        is_scid(name) && !name.eq_ignore_ascii_case(&scid_for_title(title_id)) && !is_zero_scid(name)
    }

    /// The configuration of ID 0, under which earlier versions saved for players
    /// whose manifest names no ID: ours, and older than one with the title's.
    pub fn is_zero_scid(name: &str) -> bool {
        name.eq_ignore_ascii_case(&scid_for_title("00000000"))
    }

    fn is_container_dir(name: &str) -> bool {
        name.split_once('~')
            .is_some_and(|(kind, id)| !kind.is_empty() && is_hex(id, 16))
    }

    fn is_bad_segment(p: &str) -> bool {
        p == ".."
            || p.chars().any(|c| c.is_control() || "<>:\"|?*".contains(c))
            || p.ends_with([' ', '.'])
    }

    pub(super) fn save_env_path(
        primary: Option<&std::ffi::OsStr>,
        alias: Option<&std::ffi::OsStr>,
    ) -> Option<PathBuf> {
        primary
            .filter(|v| !v.is_empty())
            .or_else(|| alias.filter(|v| !v.is_empty()))
            .map(PathBuf::from)
    }

    fn data_dir() -> Option<PathBuf> {
        #[cfg(test)]
        {
            Some(xiaohu_core::test_home::require("save_share data_dir").join("data"))
        }
        #[cfg(not(test))]
        {
            if let Some(p) = save_env_path(
                std::env::var_os("XIAOHU_SAVE_DATA").as_deref(),
                std::env::var_os("VICTORY_SAVE_DATA").as_deref(),
            ) {
                return Some(p);
            }
            let saves = crate::runtime::title().saves();
            saves.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf)
        }
    }

    fn share_dir() -> Option<PathBuf> {
        #[cfg(test)]
        {
            Some(xiaohu_core::test_home::require("save_share share_dir").join("Saves"))
        }
        #[cfg(not(test))]
        {
            if let Some(p) = save_env_path(
                std::env::var_os("XIAOHU_SAVE_SHARE").as_deref(),
                std::env::var_os("VICTORY_SAVE_SHARE").as_deref(),
            ) {
                return Some(p);
            }
            if let Some(base) = crate::runtime::main_image()
                && let Some(exe) = crate::runtime::image_path(base)
                && let Some(dir) = exe.parent()
            {
                return Some(dir.join("Saves"));
            }
            data_dir().map(|d| d.join("Saves"))
        }
    }

    /// UTC timestamp safe for Windows file names (`YYYY-MM-DD HH-MM-SS`).
    pub fn stamp() -> String {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let days = (secs / 86_400) as i64;
        let rem = secs % 86_400;
        let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
        // Howard Hinnant civil-from-days algorithm.
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097) as u64;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe as i64 + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let mo = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = if mo <= 2 { y + 1 } else { y };
        format!("{y:04}-{mo:02}-{d:02} {h:02}-{m:02}-{s:02}")
    }

    fn collect_files(root: &Path, rel: &Path, out: &mut Vec<(String, Vec<u8>)>) -> io::Result<()> {
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else { continue };
            if is_settings(name_str) {
                continue;
            }
            let path = entry.path();
            let next = rel.join(name_str);
            let ft = entry.file_type()?;
            if ft.is_dir() {
                collect_files(&path, &next, out)?;
            } else if ft.is_file() {
                let key = next.to_string_lossy().replace('\\', "/");
                out.push((key, std::fs::read(&path)?));
            }
        }
        Ok(())
    }

    fn write_zip(dest: &Path, entries: &[(String, Vec<u8>)]) -> io::Result<()> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in entries {
            let crc = zlib_rs::crc32::crc32(0, data);
            let mut comp_buf = vec![0u8; zlib_rs::compress_bound(data.len())];
            let cfg = zlib_rs::DeflateConfig {
                window_bits: -15,
                ..zlib_rs::DeflateConfig::new(6)
            };
            let (packed, rc) = zlib_rs::compress_slice(&mut comp_buf, data, cfg);
            let (method, body): (u16, &[u8]) =
                if rc == zlib_rs::ReturnCode::Ok && packed.len() < data.len() {
                    (8, packed)
                } else {
                    (0, data.as_slice())
                };
            let offset = out.len() as u32;
            let name_bytes = name.as_bytes();
            let comp_len = body.len() as u32;
            let orig_len = data.len() as u32;

            // Local file header.
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0x0800u16.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&comp_len.to_le_bytes());
            out.extend_from_slice(&orig_len.to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(body);

            // Central directory entry.
            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0x0800u16.to_le_bytes());
            central.extend_from_slice(&method.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&comp_len.to_le_bytes());
            central.extend_from_slice(&orig_len.to_le_bytes());
            central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }
        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        out.extend_from_slice(&central);
        // End of central directory.
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());

        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        use std::io::Write as _;
        let mut attempt = 0u64;
        let (tmp, mut file) = loop {
            let mut tmp_os = dest.as_os_str().to_os_string();
            tmp_os.push(format!(".{}.{attempt}.new", std::process::id()));
            let candidate = PathBuf::from(tmp_os);
            match std::fs::File::create_new(&candidate) {
                Ok(f) => break (candidate, f),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => attempt += 1,
                Err(e) => return Err(e),
            }
        };
        let written = file.write_all(&out).and_then(|()| file.sync_all());
        drop(file);
        let result = written.and_then(|()| {
            const RETRY_MS: [u64; 5] = [2, 4, 8, 16, 32];
            let mut delays = RETRY_MS.into_iter();
            loop {
                match std::fs::rename(&tmp, dest) {
                    Ok(()) => return Ok(()),
                    Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                        let Some(ms) = delays.next() else { return Err(e) };
                        std::thread::sleep(std::time::Duration::from_millis(ms));
                    }
                    Err(e) => return Err(e),
                }
            }
        });
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    /// Writes `(relative_path, bytes)` entries into a deflate-compressed `.zip` file atomically.
    pub fn write_zip_file(dest: &Path, entries: &[(String, Vec<u8>)]) -> io::Result<()> {
        write_zip(dest, entries)
    }

    fn inflate_raw(packed: &[u8], expected_len: usize) -> Option<Vec<u8>> {
        let mut state = zlib_rs::Inflate::new(false, 15);
        let mut out = vec![0u8; expected_len.max(1)];
        let mut in_pos = 0usize;
        let mut out_pos = 0usize;
        loop {
            if out_pos == expected_len {
                let mut extra = [0u8; 1];
                let status = state
                    .decompress(&packed[in_pos..], &mut extra, zlib_rs::InflateFlush::NoFlush)
                    .ok()?;
                if status == zlib_rs::Status::StreamEnd && state.total_out() as usize == expected_len {
                    out.truncate(expected_len);
                    return Some(out);
                }
                return None;
            }
            let status = state
                .decompress(&packed[in_pos..], &mut out[out_pos..], zlib_rs::InflateFlush::NoFlush)
                .ok()?;
            in_pos = state.total_in() as usize;
            out_pos = state.total_out() as usize;
            match status {
                zlib_rs::Status::StreamEnd => {
                    return (out_pos == expected_len).then(|| {
                        out.truncate(expected_len);
                        out
                    });
                }
                zlib_rs::Status::Ok => continue,
                _ => return None,
            }
        }
    }

    fn read_zip(bytes: &[u8]) -> io::Result<Vec<(String, Vec<u8>)>> {
        let bad = |msg: &str| io::Error::new(io::ErrorKind::InvalidData, msg);
        let eocd = bytes
            .windows(4)
            .rposition(|w| w == 0x0605_4b50u32.to_le_bytes())
            .ok_or_else(|| bad("not a valid zip archive"))?;
        if eocd + 22 > bytes.len() {
            return Err(bad("truncated zip end record"));
        }
        let u16_at = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        let u32_at = |at: usize| {
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let count = usize::from(u16_at(eocd + 10));
        let mut pos = u32_at(eocd + 16) as usize;
        let mut entries = Vec::with_capacity(count);
        let mut total_bytes = 0u64;

        for _ in 0..count {
            if pos + 46 > bytes.len() || u32_at(pos) != 0x0201_4b50 {
                return Err(bad("corrupt zip central directory"));
            }
            let flags = u16_at(pos + 8);
            let method = u16_at(pos + 10);
            let crc = u32_at(pos + 16);
            let comp_len = u32_at(pos + 20) as usize;
            let orig_len = u32_at(pos + 24) as usize;
            let name_len = usize::from(u16_at(pos + 28));
            let extra_len = usize::from(u16_at(pos + 30));
            let comment_len = usize::from(u16_at(pos + 32));
            let local_off = u32_at(pos + 42) as usize;
            if pos + 46 + name_len + extra_len + comment_len > bytes.len() {
                return Err(bad("truncated zip entry"));
            }
            let name = String::from_utf8_lossy(&bytes[pos + 46..pos + 46 + name_len]).into_owned();
            pos += 46 + name_len + extra_len + comment_len;

            if flags & 1 != 0 {
                return Err(bad("encrypted zip archives are not supported"));
            }
            if comp_len == 0xffff_ffff || orig_len == 0xffff_ffff {
                return Err(bad("zip64 archives are not supported"));
            }
            if name.ends_with(['/', '\\']) {
                entries.push((name, Vec::new()));
                continue;
            }
            total_bytes = total_bytes.saturating_add(orig_len as u64);
            if total_bytes > MAX_UNPACK_BYTES {
                return Err(bad("save zip exceeds size limit"));
            }
            if local_off + 30 > bytes.len() || u32_at(local_off) != 0x0403_4b50 {
                return Err(bad("corrupt local header"));
            }
            let l_name = usize::from(u16_at(local_off + 26));
            let l_extra = usize::from(u16_at(local_off + 28));
            let data_start = local_off + 30 + l_name + l_extra;
            if data_start + comp_len > bytes.len() {
                return Err(bad("truncated entry data"));
            }
            let body = &bytes[data_start..data_start + comp_len];
            let data = match method {
                0 if comp_len == orig_len => body.to_vec(),
                8 => inflate_raw(body, orig_len).ok_or_else(|| bad("deflate decode failed"))?,
                _ => return Err(bad("unsupported zip compression method")),
            };
            if zlib_rs::crc32::crc32(0, &data) != crc {
                return Err(bad("crc mismatch in save zip"));
            }
            entries.push((name, data));
        }
        Ok(entries)
    }

    /// Reads and validates every entry from an in-memory `.zip` archive. A folder's
    /// ends with `/` and has no data.
    pub fn read_zip_bytes(bytes: &[u8]) -> io::Result<Vec<(String, Vec<u8>)>> {
        read_zip(bytes)
    }

    /// The place of an entry below a `saves` folder, or of one in an archive that
    /// names none: what follows our configuration's folder, or else begins with a
    /// container, goes below our user and configuration, whoever's it was and
    /// however many folders are around it. `None` for anything else: the title
    /// would never look there.
    fn inside_saves(parts: &[&str], title_id: &str) -> Option<PathBuf> {
        let scid = scid_for_title(title_id);
        let rest = match parts.iter().position(|p| p.eq_ignore_ascii_case(&scid)) {
            Some(at) => &parts[at + 1..],
            None => {
                let at = parts.iter().position(|p| is_container_dir(p))?;
                // The container itself is a folder.
                (at + 1 < parts.len()).then_some(&parts[at..])?
            }
        };
        if rest.is_empty() {
            return None;
        }
        let mut out = PathBuf::from(NEEDED);
        out.push(default_user());
        out.push(&scid);
        out.extend(rest);
        Some(out)
    }

    fn segments(raw_name: &str) -> Vec<&str> {
        raw_name
            .split(['/', '\\'])
            .filter(|s| !s.is_empty() && *s != ".")
            .collect()
    }

    /// Normalizes a zip or folder save entry path into `<saves|storage>/...` for `title_id`.
    ///
    /// Supports archives rooted at `saves/` or `storage/` (with any wrapper folders, one of
    /// them perhaps called `Saves` as well: the last one counts), as well as archives starting
    /// inside `saves/` at `<XUID>`, `<SCID>`, or `<Container>~<16hex>`. Remaps foreign 16-hex
    /// XUID folders to Xiaohu's local XUID, strips `SettingsProfileSettings*`, and rejects path
    /// traversal or wrong-title SCIDs.
    pub fn normalize_save_entry_for_title(raw_name: &str, title_id: &str) -> Option<PathBuf> {
        let parts = segments(raw_name);
        if parts.is_empty()
            || parts
                .iter()
                .any(|&p| is_bad_segment(p) || is_settings(p) || is_other_scid(p, title_id))
        {
            return None;
        }

        let last_saves = parts.iter().rposition(|p| p.eq_ignore_ascii_case(NEEDED));
        let storage = parts.iter().position(|p| p.eq_ignore_ascii_case("storage"));
        let out = match (last_saves, storage) {
            (Some(at), _) => inside_saves(&parts[at + 1..], title_id)?,
            (None, Some(at)) => {
                let rest = &parts[at + 1..];
                if rest.is_empty() {
                    return None;
                }
                let mut out = PathBuf::from("storage");
                out.extend(rest);
                out
            }
            (None, None) => inside_saves(&parts, title_id)?,
        };

        (!out.as_os_str().is_empty()
            && out.components().all(|c| matches!(c, Component::Normal(_))))
        .then_some(out)
    }

    /// Why an archive or a folder has nothing we can import.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum NothingToImport {
        /// No whole save of this title's.
        NoSave,
        /// Only saves of another title (its service configuration ID).
        OtherTitle(String),
        /// Saves of several players, none of them ours.
        ManyPlayers,
        /// The same save in several folders, as in an archive of old backups.
        ManySets,
    }

    impl NothingToImport {
        fn message(&self) -> &'static str {
            match self {
                Self::NoSave => "there is no save of this game in it",
                Self::OtherTitle(_) => "the saves in it belong to another game",
                Self::ManyPlayers => "it holds the saves of several players; import one of them",
                Self::ManySets => {
                    "it holds the same save in several folders (old backups?); import one of them"
                }
            }
        }
    }

    /// A folder with older copies of the saves, by our own names for them.
    fn is_older_copy(p: &str) -> bool {
        let p = p.to_ascii_lowercase();
        p == BACKUPS
            || p == PENDING
            || [".tmp-", ".import-apply-", ".save-import-", NOT_APPLIED].iter().any(|own| p.starts_with(own))
    }

    /// `<container>/v<N>/manifest`: the file that makes a container a save.
    fn is_manifest(below: &[String]) -> bool {
        let [container, version, file] = below else { return false };
        let number = version.strip_prefix('v').unwrap_or_default();
        is_container_dir(container)
            && file == "manifest"
            && !number.is_empty()
            && number.bytes().all(|b| b.is_ascii_digit())
    }

    /// What an archive or a folder has to import, by its place below the title's folder.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ToImport {
        /// The files of the saves.
        pub files: Vec<(PathBuf, Vec<u8>)>,
        /// The folders of containers that are named in it and have no save. They
        /// have to be staged, empty: [`apply_staged_dir`] tells by them that the set
        /// is not all there was, keeps the player's own save of that name and says so.
        pub damaged: Vec<PathBuf>,
    }

    /// The entries of an archive or a folder to import as saves; `storage/` and
    /// the player's own settings are never among them. An entry whose name ends
    /// with `/` is a folder.
    ///
    /// Archives come packed by hand from any level, also of the whole data folder
    /// with its older backups. So an entry counts only in a folder with a whole
    /// save (`<container>/v<N>/manifest`), a container without one is only named,
    /// older copies count only when there is nothing else, and two copies of one
    /// save are refused instead of being mixed.
    pub fn saves_to_import(
        raw: Vec<(String, Vec<u8>)>,
        title_id: &str,
    ) -> Result<ToImport, NothingToImport> {
        struct Found {
            /// The folder the containers lie in, as the archive has it.
            set: String,
            player: Option<String>,
            older_copy: bool,
            /// The path from the container on.
            below: Vec<String>,
            rel: PathBuf,
            data: Vec<u8>,
            is_folder: bool,
        }
        let mut other_title: Option<String> = None;
        let mut found: Vec<Found> = Vec::new();
        for (mut name, data) in raw {
            let is_folder = name.ends_with(['/', '\\']);
            if is_folder {
                // Its place is that of a file in it.
                name.push('-');
            }
            let parts = segments(&name);
            if other_title.is_none() {
                other_title = parts
                    .iter()
                    .find(|p| is_other_scid(p, title_id))
                    .map(|p| (*p).to_owned());
            }
            let Some(rel) = normalize_save_entry_for_title(&name, title_id)
                .filter(|rel| rel.starts_with(NEEDED))
            else {
                continue;
            };
            // `saves/<user>/<configuration>` are ours; the rest is the end of the entry's own path.
            let below: Vec<String> = rel
                .components()
                .skip(3)
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            let folder = &parts[..parts.len().saturating_sub(below.len())];
            found.push(Found {
                set: folder.join("/").to_ascii_lowercase(),
                player: folder
                    .iter()
                    .rev()
                    .find(|p| is_hex(p, 16))
                    .map(|p| p.to_ascii_uppercase()),
                older_copy: folder.iter().any(|p| is_older_copy(p) || is_zero_scid(p)),
                below,
                rel,
                data,
                is_folder,
            });
        }

        let container = |f: &Found| f.below.first().map(|c| c.to_ascii_lowercase());
        let whole: BTreeSet<(String, Option<String>)> = found
            .iter()
            .filter(|f| is_manifest(&f.below) && !f.data.is_empty())
            .map(|f| (f.set.clone(), container(f)))
            .collect();
        if whole.is_empty() {
            return Err(other_title.map_or(NothingToImport::NoSave, NothingToImport::OtherTitle));
        }
        let in_container = |f: &Found| f.below.first().is_some_and(|c| is_container_dir(c));
        found.retain(|f| in_container(f) || whole.iter().any(|(set, _)| *set == f.set));
        // From here on only the whole ones decide what is taken; the others are looked at last.
        let (mut found, mut damaged): (Vec<Found>, Vec<Found>) = found
            .into_iter()
            .partition(|f| !in_container(f) || whole.contains(&(f.set.clone(), container(f))));
        if found.iter().any(|f| !f.older_copy) {
            found.retain(|f| !f.older_copy);
            damaged.retain(|f| !f.older_copy);
        }

        // An archive with several playthroughs: which one is meant is the player's to say, and
        // they are never mixed, not even where no save is in both.
        let of_playthroughs = |f: &Found| f.set.split('/').any(|p| p == crate::playthroughs::FOLDER);
        let sets: BTreeSet<&str> = found.iter().filter(|f| in_container(f)).map(|f| f.set.as_str()).collect();
        if sets.len() > 1 && found.iter().any(of_playthroughs) {
            return Err(NothingToImport::ManySets);
        }

        let players: BTreeSet<String> = found.iter().filter_map(|f| f.player.clone()).collect();
        if players.len() > 1 {
            let ours = default_user();
            if !players.contains(&ours) {
                return Err(NothingToImport::ManyPlayers);
            }
            found.retain(|f| f.player.as_ref().is_none_or(|p| *p == ours));
            damaged.retain(|f| f.player.as_ref().is_none_or(|p| *p == ours));
        }

        let mut set_of: BTreeMap<String, String> = BTreeMap::new();
        for f in &found {
            let Some(name) = container(f).filter(|name| is_container_dir(name)) else {
                continue;
            };
            if *set_of.entry(name).or_insert_with(|| f.set.clone()) != f.set {
                return Err(NothingToImport::ManySets);
            }
        }
        // `saves/<user>/<configuration>/<container>`, where there is no whole one of that name.
        let damaged: BTreeSet<PathBuf> = damaged
            .iter()
            .filter(|f| container(f).is_some_and(|name| !set_of.contains_key(&name)))
            .map(|f| f.rel.components().take(4).collect())
            .collect();
        Ok(ToImport {
            files: found
                .into_iter()
                .filter(|f| !f.is_folder)
                .map(|f| (f.rel, f.data))
                .collect(),
            damaged: damaged.into_iter().collect(),
        })
    }

    pub fn normalize_save_entry(raw_name: &str) -> Option<PathBuf> {
        normalize_save_entry_for_title(raw_name, DEFAULT_TITLE_ID)
    }

    struct WorkDir {
        path: PathBuf,
        keep: bool,
    }

    impl WorkDir {
        fn new_in(parent: &Path, prefix: &str) -> io::Result<Self> {
            let pid = std::process::id();
            for n in 0..1000u32 {
                let dir = parent.join(format!("{prefix}{pid}-{n}"));
                match std::fs::create_dir(&dir) {
                    Ok(()) => return Ok(Self { path: dir, keep: false }),
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                }
            }
            Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "could not allocate temporary staging directory",
            ))
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn into_kept_path(mut self) -> PathBuf {
            self.keep = true;
            self.path.clone()
        }
    }

    impl Drop for WorkDir {
        fn drop(&mut self) {
            if !self.keep {
                let _ = xiaohu_core::host_files::remove_dir_all(&self.path);
            }
        }
    }

    fn copy_dir(from: &Path, to: &Path, include_settings: bool) -> io::Result<()> {
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            let name = entry.file_name();
            let target = to.join(&name);
            let ft = entry.file_type()?;
            if ft.is_dir() {
                if !include_settings && is_settings(&name.to_string_lossy()) {
                    continue;
                }
                copy_dir(&entry.path(), &target, include_settings)?;
            } else if ft.is_file() {
                copy_file(&entry.path(), &target)?;
            }
        }
        Ok(())
    }

    /// Renames a folder of saves. Windows refuses that while anybody holds a file
    /// in it, and a virus scanner looks into the files that were just written:
    /// asked again for about a second.
    pub(crate) fn rename_folder(from: &Path, to: &Path) -> io::Result<()> {
        const RETRY_MS: [u64; 8] = [4, 8, 16, 32, 64, 128, 256, 512];
        let mut delays = RETRY_MS.into_iter();
        loop {
            match std::fs::rename(from, to) {
                Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                    let Some(ms) = delays.next() else { return Err(e) };
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                }
                done => return done,
            }
        }
    }

    /// Puts back the saves an import was just taking the place of when it was cut
    /// off (the power, the end of the process) or could not undo a failure: they
    /// are in its work folder's `previous`, the new ones still wait in `prepared`
    /// and none are in place. Returns the parts put back.
    ///
    /// Only that state is touched. Where saves are in place, whatever an import
    /// left behind stays as it is. With several such folders (older versions put
    /// nothing back) the newest counts, and none of them is removed.
    fn put_back_after_a_cut(title_dir: &Path) -> io::Result<Vec<&'static str>> {
        let mut back = Vec::new();
        for part in PARTS {
            let live = title_dir.join(part);
            if holds_a_file(&live, true)? {
                continue;
            }
            // A newer one whose import was through is no reason to take an older one unasked.
            let left = leftovers(title_dir, part)?;
            let Some(newest) = left.first().filter(|l| l.cut) else { continue };
            // Folders without a file are what a start makes.
            remove_empty(&live)?;
            rename_folder(&newest.previous.join(part), &live)?;
            back.push(part);
            // Nothing of the player's is left in it once `previous` is empty.
            if works_in(title_dir)?.len() == 1 && std::fs::remove_dir(&newest.previous).is_ok() {
                let _ = xiaohu_core::host_files::remove_dir_all(&newest.work);
            }
        }
        Ok(back)
    }

    /// For whoever starts the title or changes its saves, before they are looked
    /// at: puts those of a cut import back and names the parts. Fails while none
    /// are in place and the work folder of an import still holds some, with a text
    /// for the player that names the folder: the title would begin a new game, and
    /// with that in place the old saves would stay hidden for good.
    pub fn saves_in_place(title_dir: &Path) -> Result<Vec<&'static str>, String> {
        let back = put_back_after_a_cut(title_dir).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "saves: those of before an import that was cut off could not be put back");
            Vec::new()
        });
        if !back.is_empty() {
            tracing::warn!(parts = %back.join(", "), "saves: an import was cut off, those of before it are back");
        }
        let Some(left) = left_behind(title_dir) else { return Ok(back) };
        Err(format!(
            "Your saves are not in their place: an earlier import did not finish, and {RECOVERY_AT} {}. \
             Wait a minute and try again. If this message comes again, move the folder \"saves\" from there \
             to {}. If you do not want these saves, move {} to another place",
            left.previous.display(),
            title_dir.display(),
            left.work.display()
        ))
    }

    /// Since when the saves of a title's folder lie in the work folder of an
    /// import, with none in place; `None` if they do not.
    pub fn saves_aside_since(title_dir: &Path) -> Option<SystemTime> {
        left_behind(title_dir).map(|left| left.at)
    }

    /// The player's saves in the work folder of an import, while there are none
    /// in place. The settings alone are no save.
    fn left_behind(title_dir: &Path) -> Option<Leftover> {
        if holds_a_file(&title_dir.join(NEEDED), false).unwrap_or(false) {
            return None;
        }
        let left = leftovers(title_dir, NEEDED).ok()?;
        left.into_iter()
            .find(|l| holds_a_file(&l.previous.join(NEEDED), false).unwrap_or(true))
    }

    /// The player's `saves` or `storage` in the work folder of an import.
    struct Leftover {
        work: PathBuf,
        /// The folder in it that `part` lies in.
        previous: PathBuf,
        /// The new ones never came into place: the import was cut off.
        cut: bool,
        /// Of `saves`: the title finds at least one save in it. A clean-up that
        /// was cut off leaves a part of them.
        whole: bool,
        /// When it was put there.
        at: SystemTime,
    }

    /// The work folders of imports in a title's folder.
    fn works_in(title_dir: &Path) -> io::Result<Vec<PathBuf>> {
        let entries = match std::fs::read_dir(title_dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut works = Vec::new();
        for entry in entries {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with(APPLY_WORK) {
                works.push(entry.path());
            }
        }
        Ok(works)
    }

    /// What imports left behind of `part`, the one to take first: whole ones
    /// before others, then the newest. One that cannot be looked into counts as whole.
    fn leftovers(title_dir: &Path, part: &str) -> io::Result<Vec<Leftover>> {
        let ours = our_folder(title_dir);
        let mut left = Vec::new();
        for work in works_in(title_dir)? {
            let previous = work.join("previous");
            let old = previous.join(part);
            if !holds_a_file(&old, true).unwrap_or(true) {
                continue;
            }
            let whole = part != NEEDED
                || containers_in(&old.join(&ours)).map_or(true, |found| {
                    found.iter().any(|name| {
                        crate::modules::xgamesave::holds_a_save(&old.join(&ours).join(name)).unwrap_or(true)
                    })
                });
            left.push(Leftover {
                cut: work.join("prepared").join(part).is_dir(),
                whole,
                // The folder's own time is that of the last rename into it.
                at: std::fs::metadata(&previous).and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH),
                work,
                previous,
            });
        }
        left.sort_by_key(|l| std::cmp::Reverse((l.whole, l.at)));
        Ok(left)
    }

    /// Whether there is a file, or a link to anywhere, below `dir`; with
    /// `settings` false the player's settings do not count.
    fn holds_a_file(dir: &Path, settings: bool) -> io::Result<bool> {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            if !settings && is_settings(&entry.file_name().to_string_lossy()) {
                continue;
            }
            if !entry.file_type()?.is_dir() || holds_a_file(&entry.path(), settings)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Removes a folder with nothing but folders in it, if it is there. A file or
    /// a link stops it: neither is ever removed by this.
    fn remove_empty(dir: &Path) -> io::Result<()> {
        match std::fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(io::Error::other(format!("{} is in the way", dir.display()))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        }
        for entry in std::fs::read_dir(dir)? {
            remove_empty(&entry?.path())?;
        }
        std::fs::remove_dir(dir)
    }

    /// Where the title looks for its saves below `saves`. The title's folder is
    /// named by its ID, under whose configuration it looks.
    fn our_folder(title_dir: &Path) -> PathBuf {
        let title_id = title_dir
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| is_hex(n, 8))
            .unwrap_or(DEFAULT_TITLE_ID);
        Path::new(&default_user()).join(scid_for_title(title_id))
    }

    /// Fails where a link to another place (a junction, a symbolic link) is below
    /// `dir`: the copies and the backup of an import pass one by, and it goes with
    /// the folder it is in.
    pub fn refuse_links(dir: &Path) -> io::Result<()> {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                return Err(link_refused(&entry.path()));
            }
            if kind.is_dir() {
                refuse_links(&entry.path())?;
            }
        }
        Ok(())
    }

    /// Fails where `dir` itself is such a link: an import puts a plain folder in its
    /// place, and what is saved from then on would no longer go where the player wants it.
    fn refuse_linked_folder(dir: &Path) -> io::Result<()> {
        match std::fs::symlink_metadata(dir) {
            Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::other(
                xiaohu_core::i18n::format("saves.folder_is_link", &[&dir.display()]),
            )),
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// The error for a link among the saves.
    pub fn link_refused(link: &Path) -> io::Error {
        io::Error::other(format!(
            "{} is a link to another place, and an import would neither copy nor back up what is \
             there; put the folder itself in the link's place first",
            link.display()
        ))
    }

    /// Copies one file and waits for it to be on the drive: the folder it came
    /// from is removed once the import is in place, and the power may go right
    /// after.
    fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
        xiaohu_core::host_files::copy_writable(from, to)?;
        // The copy is whole here, also where it cannot be opened for the flush.
        match std::fs::OpenOptions::new().write(true).open(to) {
            Ok(file) => file.sync_all(),
            Err(_) => Ok(()),
        }
    }

    /// The containers in the folder of our user and title, without the player's
    /// settings; none without that folder.
    fn containers_in(ours: &Path) -> io::Result<Vec<String>> {
        let entries = match std::fs::read_dir(ours) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut found = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type()?.is_dir() && is_container_dir(&name) && !is_settings(&name) {
                found.push(name);
            }
        }
        found.sort();
        Ok(found)
    }

    fn named(name: &str, in_these: &[String]) -> bool {
        in_these.iter().any(|n| n.eq_ignore_ascii_case(name))
    }

    /// Whether these are all of a player's saves, to take the place of all there
    /// are: the title's `Player` container and at least one save. A save somebody
    /// shares comes without `Player`, and `Player` alone is no save.
    fn is_whole_set(containers: &[String]) -> bool {
        let player = |n: &String| {
            n.split_once('~')
                .is_some_and(|(kind, _)| kind.eq_ignore_ascii_case("Player"))
        };
        let slot = |n: &String| {
            n.split_once('~').is_some_and(|(kind, _)| {
                kind.len() == 8
                    && kind.as_bytes()[..4].eq_ignore_ascii_case(b"SARC")
                    && kind.as_bytes()[4..].iter().all(u8::is_ascii_digit)
            })
        };
        containers.iter().any(player) && containers.iter().any(slot)
    }

    /// Of the player's `own` containers, first those an import takes the place of
    /// and then those it leaves only in the backup, as [`apply_staged_dir`] does it:
    /// said when the import is staged, before anything of it is done.
    fn given_up(own: Vec<String>, taken: &[String], damaged: &[String]) -> (Vec<String>, Vec<String>) {
        let (replaced, others): (Vec<String>, Vec<String>) =
            own.into_iter().partition(|name| named(name, taken));
        let left_out = if is_whole_set(taken) {
            others.into_iter().filter(|name| !named(name, damaged)).collect()
        } else {
            Vec::new()
        };
        (replaced, left_out)
    }

    /// The containers of an import the title would find no save in. In the place
    /// of a save of the player's own, such a one would be a lost save.
    fn damaged_in(ours: &Path) -> io::Result<Vec<String>> {
        let mut damaged = Vec::new();
        for name in containers_in(ours)? {
            if !crate::modules::xgamesave::holds_a_save(&ours.join(&name))? {
                damaged.push(name);
            }
        }
        Ok(damaged)
    }

    /// Copies what `new` lacks of `old`: whole folders from `<user>/<configuration>`
    /// (`depth` 2) on, so that no save is put together from two. The settings are
    /// left to [`keep_settings`]; a container being deleted (`.gone`) stays deleted.
    fn keep_others(old: &Path, new: &Path, depth: usize) -> io::Result<()> {
        for entry in std::fs::read_dir(old)? {
            let entry = entry?;
            let name = entry.file_name();
            let text = name.to_string_lossy();
            let target = new.join(&name);
            let ft = entry.file_type()?;
            if is_settings(&text) || text.ends_with(".gone") {
                continue;
            }
            if ft.is_dir() && depth < 2 {
                std::fs::create_dir_all(&target)?;
                keep_others(&entry.path(), &target, depth + 1)?;
            } else if target.try_exists()? {
                continue;
            } else if ft.is_dir() {
                copy_dir(&entry.path(), &target, true)?;
            } else if ft.is_file() {
                copy_file(&entry.path(), &target)?;
            }
        }
        Ok(())
    }

    /// Recursively copies any `SettingsProfileSettings*` containers from `old` into
    /// the matching paths under `new`, preserving the player's own game settings across imports.
    fn keep_settings(old: &Path, new: &Path) -> io::Result<()> {
        for entry in std::fs::read_dir(old)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name();
            let target = new.join(&name);
            if is_settings(&name.to_string_lossy()) {
                if !target.exists() {
                    copy_dir(&entry.path(), &target, true)?;
                }
            } else {
                keep_settings(&entry.path(), &target)?;
            }
        }
        Ok(())
    }

    fn unique_backup_path(backups_dir: &Path, stamp: &str) -> PathBuf {
        let base = format!("saves-backup-{stamp}");
        let first = backups_dir.join(format!("{base}.zip"));
        if !first.exists() {
            return first;
        }
        for n in 1..1000u32 {
            let cand = backups_dir.join(format!("{base}-{n}.zip"));
            if !cand.exists() {
                return cand;
            }
        }
        backups_dir.join(format!("{base}-{}.zip", std::process::id()))
    }

    /// Zips any existing saves under `<title_dir>/saves` (excluding `SettingsProfileSettings*`)
    /// into `<backups_dir>/saves-backup-<timestamp>.zip`. Returns `Ok(None)` when no save files exist.
    pub fn backup_saves_zip(title_dir: &Path, backups_dir: &Path) -> io::Result<Option<PathBuf>> {
        let saves_dir = title_dir.join(NEEDED);
        if !saves_dir.is_dir() {
            return Ok(None);
        }
        let mut entries = Vec::new();
        collect_files(&saves_dir, Path::new(NEEDED), &mut entries)?;
        if entries.is_empty() {
            return Ok(None);
        }
        let compact_stamp = stamp().replace(' ', "_");
        let dest = unique_backup_path(backups_dir, &compact_stamp);
        write_zip(&dest, &entries)?;
        Ok(Some(dest))
    }

    /// Atomically swaps `staged_dir` (which must contain `saves/`, and optionally `storage/`)
    /// into `title_dir`, with full rollback on failure.
    ///
    /// When `keep_existing_settings` is true, existing `SettingsProfileSettings*` containers in
    /// `title_dir` are copied into the replacement before the swap. When `backups_dir` is `Some`,
    /// any existing saves are zipped into `<backups_dir>/saves-backup-<timestamp>.zip` first.
    ///
    /// An import with less than a whole set of saves (`is_whole_set`) takes the
    /// place of the containers it has and of no other. Containers the title could
    /// not read are not taken over; with none left, nothing is changed. Nor is it
    /// with a link among the saves ([`refuse_links`]).
    ///
    /// On success, `staged_dir` is removed cleanly.
    pub fn apply_staged_dir(
        title_dir: &Path,
        staged_dir: &Path,
        backups_dir: Option<&Path>,
        keep_existing_settings: bool,
    ) -> Result<Option<AppliedImport>, String> {
        saves_in_place(title_dir)?;
        if !staged_dir.join(NEEDED).is_dir() {
            return Ok(None);
        }
        std::fs::create_dir_all(title_dir)
            .map_err(|e| format!("create title data dir {}: {e}", title_dir.display()))?;

        let parts: Vec<&str> = PARTS
            .into_iter()
            .filter(|&part| part == NEEDED || staged_dir.join(part).is_dir())
            .collect();
        for part in &parts {
            refuse_linked_folder(&title_dir.join(part))
                .and_then(|()| refuse_links(&title_dir.join(part)))
                .and_then(|()| refuse_links(&staged_dir.join(part)))
                .map_err(|e| e.to_string())?;
        }
        let ours = our_folder(title_dir);
        let work = WorkDir::new_in(title_dir, APPLY_WORK)
            .map_err(|e| format!("create apply work dir: {e}"))?;
        let prepared = work.path().join("prepared");
        let previous = work.path().join("previous");
        std::fs::create_dir(&prepared).map_err(|e| format!("create prepared dir: {e}"))?;
        std::fs::create_dir(&previous).map_err(|e| format!("create previous dir: {e}"))?;

        let mut originals: Vec<&str> = Vec::with_capacity(parts.len());
        let (mut kept, mut replaced, mut left_out) = (Vec::new(), Vec::new(), Vec::new());
        let mut damaged = Vec::new();
        for &part in &parts {
            let old = title_dir.join(part);
            let next = prepared.join(part);
            copy_dir(&staged_dir.join(part), &next, false)
                .map_err(|e| format!("prepare {part}: {e}"))?;
            let next_ours = next.join(&ours);
            let mut taken = Vec::new();
            if part == NEEDED {
                let check = |e: io::Error| format!("check the import: {e}");
                damaged = damaged_in(&next_ours).map_err(check)?;
                for name in &damaged {
                    xiaohu_core::host_files::remove_dir_all(&next_ours.join(name)).map_err(check)?;
                }
                taken = containers_in(&next_ours).map_err(check)?;
                if taken.is_empty() {
                    return Err("it holds no whole save the game could read".to_owned());
                }
            }
            match std::fs::metadata(&old) {
                Ok(meta) if meta.is_dir() => {
                    if part == NEEDED {
                        let old_ours = old.join(&ours);
                        let own = containers_in(&old_ours)
                            .map_err(|e| format!("look at the saves there are: {e}"))?;
                        if is_whole_set(&taken) {
                            // Where the import's copy is damaged, the player's own stays.
                            for name in own.iter().filter(|n| named(n, &damaged)) {
                                copy_dir(&old_ours.join(name), &next_ours.join(name), true)
                                    .map_err(|e| format!("keep {name}: {e}"))?;
                            }
                        } else {
                            keep_others(&old, &next, 0)
                                .map_err(|e| format!("keep the saves it does not have: {e}"))?;
                        }
                        let now = containers_in(&next_ours)
                            .map_err(|e| format!("look at the new saves: {e}"))?;
                        for name in own {
                            if named(&name, &taken) {
                                replaced.push(name);
                            } else if named(&name, &now) {
                                kept.push(name);
                            } else {
                                left_out.push(name);
                            }
                        }
                    }
                    if keep_existing_settings {
                        keep_settings(&old, &next)
                            .map_err(|e| format!("preserve settings in {part}: {e}"))?;
                    }
                    originals.push(part);
                }
                Ok(_) => {
                    return Err(format!("{}: expected a save directory", old.display()));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("inspect {}: {e}", old.display())),
            }
        }

        let backup = if let Some(bdir) = backups_dir {
            backup_saves_zip(title_dir, bdir)
                .map_err(|e| format!("backup existing saves: {e}"))?
        } else {
            None
        };

        // Retain original directories and the staged folder until every replacement is in place.
        // On any rename failure, reverse every rename that already succeeded.
        let mut moves: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(2 * parts.len() + 1);
        let mut move_path = |from: PathBuf, to: PathBuf| -> io::Result<()> {
            rename_folder(&from, &to)?;
            moves.push((from, to));
            Ok(())
        };
        let applied = (|| -> io::Result<()> {
            for &part in &originals {
                move_path(title_dir.join(part), previous.join(part))?;
            }
            for &part in &parts {
                move_path(prepared.join(part), title_dir.join(part))?;
            }
            move_path(staged_dir.to_path_buf(), work.path().join("queued"))?;
            Ok(())
        })();

        if let Err(err) = applied {
            let mut restore_err = None;
            for (from, to) in moves.into_iter().rev() {
                if let Err(re) = rename_folder(&to, &from) {
                    let _ = restore_err.get_or_insert(re);
                }
            }
            if let Some(re) = restore_err {
                let recovery = work.into_kept_path();
                return Err(format!(
                    "could not apply save import ({err}); rollback failed ({re}); {RECOVERY_AT} {}",
                    recovery.display()
                ));
            }
            return Err(format!("could not apply save import ({err})"));
        }

        Ok(Some(AppliedImport {
            backup,
            parts: parts.into_iter().map(str::to_owned).collect(),
            kept,
            replaced,
            left_out,
            damaged,
        }))
    }

    /// Checks `<data_dir>/<title_id>/import-pending`, atomically swaps it into
    /// `<data_dir>/<title_id>/saves` (and `storage` if present) with rollback on failure,
    /// preserves existing `SettingsProfileSettings*` containers, backs up existing saves
    /// into `<data_dir>/<title_id>/save-backups/`, and removes `import-pending`.
    pub fn apply_pending_import(data_dir: &Path, title_id: &str) -> Result<Option<String>, String> {
        let title_dir = data_dir.join(title_id);
        let pending = title_dir.join(PENDING);
        let backups_dir = title_dir.join(BACKUPS);
        let back = saves_in_place(&title_dir)?;
        let Some(applied) = apply_staged_dir(&title_dir, &pending, Some(&backups_dir), true)?
        else {
            return Ok((!back.is_empty())
                .then(|| "an import was cut off; the saves of before it are back in place".to_owned()));
        };
        let parts_list = applied.parts.join(", ");
        let own = applied.own_saves();
        let mut msg = match applied.backup {
            Some(backup) => format!(
                "applied pending save import ({parts_list}); previous saves backed up to {}",
                backup.display()
            ),
            None => format!("applied pending save import ({parts_list})"),
        };
        if !own.is_empty() {
            msg.push_str("; ");
            msg.push_str(&own);
        }
        Ok(Some(msg))
    }

    /// Puts the import that waits in a title's folder aside, where no start looks for
    /// it, and returns its new place; `None` without one. Nothing of it is deleted.
    fn set_aside(title_dir: &Path) -> io::Result<Option<PathBuf>> {
        let pending = title_dir.join(PENDING);
        match std::fs::symlink_metadata(&pending) {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
        let base = format!("{NOT_APPLIED}{}", stamp().replace(' ', "_"));
        for n in 0..1000u32 {
            let place = title_dir.join(if n == 0 { base.clone() } else { format!("{base}-{n}") });
            if std::fs::symlink_metadata(&place).is_ok() {
                continue;
            }
            rename_folder(&pending, &place)?;
            return Ok(Some(place));
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{base} is there already")))
    }

    /// [`set_aside`]; the error is a text for the player, who has to do it then.
    fn set_aside_or_say(title_dir: &Path) -> Result<Option<PathBuf>, String> {
        set_aside(title_dir).map_err(|e| {
            let pending = title_dir.join(PENDING);
            xiaohu_core::i18n::format("saves.import_stuck", &[&pending.display(), &e])
        })
    }

    /// [`apply_staged_dir`] for an import made beside the game. One staged in the
    /// menu before it would go over it at the next start: it is put aside first, and
    /// its new place is returned. When this import fails, that one waits as before.
    pub fn apply_instead_of_pending(
        title_dir: &Path,
        staged_dir: &Path,
        backups_dir: &Path,
    ) -> Result<Option<(AppliedImport, Option<PathBuf>)>, String> {
        let aside = set_aside_or_say(title_dir)?;
        let failed = match apply_staged_dir(title_dir, staged_dir, Some(backups_dir), true) {
            Ok(Some(applied)) => return Ok(Some((applied, aside))),
            failed => failed,
        };
        let mut more = String::new();
        if let Some(place) = aside
            && let Err(e) = rename_folder(&place, &title_dir.join(PENDING))
        {
            tracing::warn!(error = %e, place = %place.display(), "saves: the import staged in the menu stays put aside");
            more = format!("; the import staged in the F1 menu is now in {}", place.display());
        }
        failed.map(|_| None).map_err(|why| format!("{why}{more}"))
    }

    /// Whether the title was started since the import in a title's folder was
    /// staged. A start of this version applies it or puts it aside; an earlier one
    /// left it waiting when it could not, and the player has played on since. The
    /// copy of the saves each start makes (`saves-<date>-<time>`) tells, and so does
    /// the backup of an import made after it (`saves-backup-<date>-<time>.zip`).
    fn started_since_staged(title_dir: &Path) -> bool {
        let time_of = |path: &Path| std::fs::metadata(path).and_then(|m| m.modified());
        let Ok(staged) = time_of(&title_dir.join(PENDING)) else { return false };
        let Ok(backups) = std::fs::read_dir(title_dir.join(BACKUPS)) else { return false };
        backups.flatten().any(|entry| {
            tells_of_later(&entry.file_name().to_string_lossy())
                && time_of(&entry.path()).is_ok_and(|started| started > staged)
        })
    }

    /// Makes the import staged in a title's folder newer than the backup its own
    /// failed attempt left: nobody plays before the next start, which may apply it.
    fn waits_from_now(title_dir: &Path) {
        let mark = title_dir.join(PENDING).join(".waits");
        if std::fs::write(&mark, "").is_ok() {
            let _ = std::fs::remove_file(&mark);
        }
    }

    /// Whether a name in the folder of backups tells of play or of an import: the
    /// copy a start makes, or the zip written before saves are replaced.
    fn tells_of_later(name: &str) -> bool {
        is_copy_of_a_start(name)
            || name.strip_suffix(".zip").and_then(|n| n.strip_prefix("saves-backup-")).is_some_and(|stamp| {
                stamp.starts_with(|c: char| c.is_ascii_digit())
            })
    }

    /// `saves-<8 digits>-<6 digits>`, perhaps with a number behind it.
    fn is_copy_of_a_start(name: &str) -> bool {
        let Some(stamp) = name.strip_prefix("saves-").and_then(|rest| rest.as_bytes().get(..15)) else {
            return false;
        };
        stamp.iter().enumerate().all(|(at, b)| if at == 8 { *b == b'-' } else { b.is_ascii_digit() })
    }

    /// What a start did with the import staged in the menu.
    #[derive(Debug, Default, PartialEq, Eq)]
    pub struct ImportAtStart {
        /// For the log, when it was applied.
        pub applied: Option<String>,
        /// For the player, when it was put aside: it is said this once.
        pub put_aside: Vec<String>,
    }

    /// For a start of the title, before it looks at its saves: applies the import
    /// staged in the menu, or puts it aside. It never waits on for a later start,
    /// which would put it over all that was played until then.
    ///
    /// Fails with a text for the player, and the title must not start then: the
    /// saves are not in their place, or the import can be neither applied nor put
    /// aside. As nobody plays, it may wait for the next start.
    pub fn import_at_start(data_dir: &Path, title_id: &str) -> Result<ImportAtStart, String> {
        let title_dir = data_dir.join(title_id);
        let mut done = ImportAtStart::default();
        saves_in_place(&title_dir)?;
        if started_since_staged(&title_dir) {
            if let Some(place) = set_aside_or_say(&title_dir)? {
                done.put_aside.push(xiaohu_core::i18n::format("saves.import_outdated", &[&place.display()]));
            }
        } else {
            match apply_pending_import(data_dir, title_id) {
                Ok(applied) => done.applied = applied,
                Err(why) => {
                    tracing::warn!(error = %why, "saves: the import staged in the menu failed");
                    // It may have failed half-way: never into a new game while the old saves lie aside,
                    // nor into the import's while the text says that nothing was changed.
                    let back = saves_in_place(&title_dir)?;
                    if why.contains(RECOVERY_AT) && !back.contains(&NEEDED) {
                        return Err(why);
                    }
                    // They are back in place here, whatever it says of that.
                    let why = why.split("; rollback failed").next().unwrap_or_default();
                    match set_aside_or_say(&title_dir) {
                        Ok(Some(place)) => done
                            .put_aside
                            .push(xiaohu_core::i18n::format("saves.import_failed", &[&why, &place.display()])),
                        Ok(None) => {}
                        Err(e) => {
                            waits_from_now(&title_dir);
                            return Err(e);
                        }
                    }
                }
            }
        }
        // Staged while the title ran on ID 0, which it has left now: a return to it must
        // not find it. Last, because that folder can be a link to this one.
        if title_id != ZERO_TITLE_ID {
            match set_aside(&data_dir.join(ZERO_TITLE_ID)) {
                Ok(Some(place)) => done
                    .put_aside
                    .push(xiaohu_core::i18n::format("saves.import_other_folder", &[&place.display()])),
                Ok(None) => {}
                // Nothing is played from there: no save is at risk, and the next start tries again.
                Err(e) => tracing::warn!(error = %e, "saves: the import that waits in 00000000 stays there"),
            }
        }
        Ok(done)
    }

    /// The files of `saves` and `storage` while the title runs. It goes on saving
    /// behind the menu, and a version of a save that comes or goes under the copy
    /// ended it with an error, or left a half-written one in it: no save is
    /// written as long as this reads. An error names the folder.
    fn own_files(data: &Path) -> Result<Vec<(String, Vec<u8>)>, (&'static str, io::Error)> {
        crate::modules::xgamesave::with_saves_at_rest(|| {
            let mut entries = Vec::new();
            for part in PARTS {
                let dir = data.join(part);
                if dir.is_dir() {
                    collect_files(&dir, Path::new(part), &mut entries).map_err(|e| (part, e))?;
                }
            }
            Ok(entries)
        })
    }

    /// Exports the current title's `saves` and `storage` to a timestamped `.zip`
    /// in `Saves`. Returns the created file name on success.
    pub(crate) fn export_save() -> Result<String, String> {
        let data = data_dir().ok_or_else(|| "save data folder unavailable".to_owned())?;
        let share = share_dir().ok_or_else(|| "Saves folder unavailable".to_owned())?;
        let entries = own_files(&data).map_err(|(part, e)| format!("read {part} failed: {e}"))?;
        if entries.is_empty() {
            return Err("no save files found yet".to_owned());
        }
        let playthrough = crate::playthroughs::played()
            .map(|name| format!("{} ", crate::playthroughs::in_a_file_name(name)))
            .unwrap_or_default();
        let file_name = format!("Xiaohu Save {playthrough}{}.zip", stamp());
        let dest = share.join(&file_name);
        write_zip(&dest, &entries).map_err(|e| format!("write zip failed: {e}"))?;
        if playthrough.is_empty() {
            println!("save_share     exported {} files -> {}", entries.len(), dest.display());
        } else {
            // The name is the player's own, and logs are sent to others.
            println!("save_share     exported {} files of this playthrough -> {}", entries.len(), share.display());
        }
        Ok(file_name)
    }

    /// Lists `.zip` save archives and folders in `Saves`, newest first.
    pub(crate) fn list_imports() -> Vec<String> {
        let Some(share) = share_dir() else { return Vec::new() };
        let Ok(rd) = std::fs::read_dir(&share) else { return Vec::new() };
        let mut items: Vec<(SystemTime, String)> = rd
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_str()?.to_owned();
                let p = e.path();
                let is_zip = p.is_file()
                    && p.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"));
                if !is_zip && !p.is_dir() {
                    return None;
                }
                let mtime = e
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(UNIX_EPOCH);
                Some((mtime, name))
            })
            .collect();
        items.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        items.into_iter().map(|(_, n)| n).collect()
    }

    /// Writes `entries` beside `import-pending` and puts them in its place once
    /// all are on the drive and `check` has nothing against the folder they are in.
    /// It may add to that folder.
    fn stage_entries_atomically(
        data: &Path,
        entries: &[(PathBuf, Vec<u8>)],
        check: impl FnOnce(&Path) -> Result<(), String>,
    ) -> Result<PathBuf, String> {
        use std::io::Write as _;
        std::fs::create_dir_all(data).map_err(|e| format!("create title data dir: {e}"))?;
        let work = WorkDir::new_in(data, ".tmp-import-pending-")
            .map_err(|e| format!("create staging dir: {e}"))?;
        for (rel, bytes) in entries {
            let dst = work.path().join(rel);
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
            }
            let mut f = std::fs::File::create(&dst)
                .map_err(|e| format!("create staged file failed: {e}"))?;
            f.write_all(bytes)
                .and_then(|()| f.sync_all())
                .map_err(|e| format!("write failed: {e}"))?;
        }
        check(work.path())?;
        let pending = data.join(PENDING);
        let prev = if pending.exists() {
            let old = WorkDir::new_in(data, ".tmp-import-pending-old-")
                .map_err(|e| format!("allocate old-pending dir: {e}"))?;
            let old_path = old.into_kept_path();
            let _ = std::fs::remove_dir(&old_path);
            rename_folder(&pending, &old_path)
                .map_err(|e| format!("replace existing import-pending: {e}"))?;
            Some(old_path)
        } else {
            None
        };
        if let Err(e) = rename_folder(work.path(), &pending) {
            if let Some(old_path) = prev {
                let _ = rename_folder(&old_path, &pending);
            }
            return Err(format!("publish import-pending: {e}"));
        }
        let _ = work.into_kept_path();
        if let Some(old_path) = prev {
            let _ = xiaohu_core::host_files::remove_dir_all(&old_path);
        }
        Ok(pending)
    }

    /// The folders of containers below `root`, as an archive has its folders: a copy
    /// that was cut off can have made one and written nothing into it.
    fn container_folders(
        root: &Path,
        rel: &Path,
        out: &mut Vec<(String, Vec<u8>)>,
    ) -> io::Result<()> {
        for entry in std::fs::read_dir(root)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else { continue };
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let next = rel.join(&name);
            if is_container_dir(&name) {
                out.push((format!("{}/", next.to_string_lossy().replace('\\', "/")), Vec::new()));
            } else {
                container_folders(&entry.path(), &next, out)?;
            }
        }
        Ok(())
    }

    /// Backs up current saves, then stages the saves of `name` from `Saves` into
    /// `<data>\<title>\import-pending` to apply cleanly at the next start.
    ///
    /// Only saves: `storage` holds the settings of whoever packed the archive
    /// (HDR, brightness, the picture's quality), and an export has it in it.
    pub(crate) fn stage_import(name: &str) -> Result<String, String> {
        let data = data_dir().ok_or_else(|| "save data folder unavailable".to_owned())?;
        let share = share_dir().ok_or_else(|| "Saves folder unavailable".to_owned())?;
        let src = share.join(name);
        if !src.exists() {
            return Err(format!("{name} not found in Saves"));
        }
        // Said here and not only in the log of the next start.
        refuse_linked_folder(&data.join(NEEDED))
            .and_then(|()| refuse_links(&data.join(NEEDED)))
            .map_err(|e| e.to_string())?;

        // Collect entries from zip or folder; a folder's own name counts, it can be a container's.
        let raw_entries: Vec<(String, Vec<u8>)> = if src.is_file() {
            let bytes = std::fs::read(&src).map_err(|e| format!("read zip failed: {e}"))?;
            read_zip(&bytes).map_err(|e| format!("invalid zip: {e}"))?
        } else {
            let mut out = Vec::new();
            refuse_links(&src)
                .and_then(|()| collect_files(&src, Path::new(name), &mut out))
                .and_then(|()| container_folders(&src, Path::new(name), &mut out))
                .map_err(|e| format!("read folder failed: {e}"))?;
            out
        };
        // The title looks below the configuration of the ID it runs with, which is 0 for a player whose saves stayed
        // there: an archive has the game's own.
        let ours = Path::new(NEEDED)
            .join(default_user())
            .join(scid_for_title(&format!("{:08X}", crate::runtime::title().id)));
        let found = saves_to_import(raw_entries, &current_title_id())
            .map_err(|why| why.message().to_owned())?;
        let place = |rel: &Path| ours.join(rel.components().skip(3).collect::<PathBuf>());
        let entries: Vec<(PathBuf, Vec<u8>)> =
            found.files.into_iter().map(|(rel, data)| (place(&rel), data)).collect();

        let instead = if data.join(PENDING).exists() { ", instead of the import staged before" } else { "" };
        let mut more = String::new();
        if let Err(e) = back_up_before_import(&data, &share) {
            tracing::warn!(error = %e, "save_share: no backup in Saves before the import");
            more.push_str(&format!(
                ". No copy of your saves went to Saves ({e}); the next start makes one before it applies this"
            ));
        }
        let mut damaged = Vec::new();
        let (mut replaced, mut left_out) = (Vec::new(), Vec::new());
        let pending = stage_entries_atomically(&data, &entries, |staged| {
            let check = |e: io::Error| format!("check the import: {e}");
            // The damaged ones stay in until the import is applied: there they keep the
            // player's own save of that name in its place.
            for rel in &found.damaged {
                std::fs::create_dir_all(staged.join(place(rel))).map_err(check)?;
            }
            damaged = damaged_in(&staged.join(&ours)).map_err(check)?;
            let mut taken = containers_in(&staged.join(&ours)).map_err(check)?;
            taken.retain(|name| !named(name, &damaged));
            if taken.is_empty() {
                return Err("the saves in it are damaged".to_owned());
            }
            let own = containers_in(&data.join(&ours))
                .map_err(|e| format!("look at the saves there are: {e}"))?;
            (replaced, left_out) = given_up(own, &taken, &damaged);
            Ok(())
        })?;
        if !damaged.is_empty() {
            more.push_str(&format!(
                ". Damaged in it and left out: {} (your own of that name stays)",
                save_names(&damaged)
            ));
        }
        // The player's own first: the menu has two lines for all of it.
        let mut own = String::new();
        for (key, of) in [("menu.import.only_in_backup", &left_out), ("menu.import.replaces", &replaced)] {
            if !of.is_empty() {
                own.push_str(". ");
                own.push_str(&xiaohu_core::i18n::format(key, &[&save_names(of)]));
            }
        }
        println!("save_share     staged {} files from {} into {}{own}", entries.len(), name, pending.display());
        Ok(format!(
            "Staged {name} ({} files) \u{2014} applies on next start{instead}{own}{more}",
            entries.len()
        ))
    }

    /// Zips `saves` and `storage` as they are into the `Saves` folder; without any there is nothing to do.
    fn back_up_before_import(data: &Path, share: &Path) -> io::Result<()> {
        let entries = own_files(data).map_err(|(_, e)| e)?;
        if entries.is_empty() {
            return Ok(());
        }
        write_zip(&share.join(format!("backup before import {}.zip", stamp())), &entries)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};

        static SEQ: AtomicU64 = AtomicU64::new(0);

        struct TempDir(PathBuf);

        impl TempDir {
            fn new(label: &str) -> Self {
                let n = SEQ.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!(
                    "xiaohu-save-share-{label}-{}-{n}",
                    std::process::id()
                ));
                let _ = std::fs::remove_dir_all(&path);
                std::fs::create_dir_all(&path).unwrap();
                Self(path)
            }

            fn path(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn write_file(path: &Path, text: &str) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        // The folders of the containers, as the title's names give them.
        const PLAYER: &str = "Player~333dc56ddffd8ea0";
        const SLOT_0: &str = "SARC0000~f3a9b4e1a0576c96";
        const SLOT_3: &str = "SARC0003~f3a9b3e1a0576ae3";
        const SLOT_15: &str = "SARC0015~f3ad35e1a05a7da0";
        const SETTINGS: &str = "SettingsProfileSettings~0b4e25fca06268d0";

        /// The manifest of a container with one blob, as the title's saves have it.
        fn manifest_of(folder: &str) -> Vec<u8> {
            let name = folder.split_once('~').unwrap().0;
            let mut manifest = Vec::new();
            for text in [name, "", "data"] {
                manifest.extend_from_slice(&(text.len() as u32).to_le_bytes());
                manifest.extend_from_slice(text.as_bytes());
            }
            manifest
        }

        /// A save with one blob in the `saves` folder given; returns the blob's path.
        fn write_save(saves: &Path, folder: &str, version: u32, text: &str) -> PathBuf {
            let dir = saves
                .join(default_user())
                .join(scid_for_title(DEFAULT_TITLE_ID))
                .join(folder)
                .join(format!("v{version}"));
            write_file(&dir.join("0"), text);
            std::fs::write(dir.join("manifest"), manifest_of(folder)).unwrap();
            dir.join("0")
        }

        /// Every file below `dir` with its bytes, by its path.
        fn all_files(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
            let mut found = std::collections::BTreeMap::new();
            let mut left = vec![dir.to_path_buf()];
            while let Some(at) = left.pop() {
                for entry in std::fs::read_dir(&at).into_iter().flatten().flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        left.push(path);
                    } else {
                        let bytes = std::fs::read(&path).unwrap();
                        found.insert(path.strip_prefix(dir).unwrap().to_path_buf(), bytes);
                    }
                }
            }
            found
        }

        fn text_of(path: &Path) -> String {
            std::fs::read_to_string(path).unwrap_or_else(|e| format!("({e})"))
        }

        fn title_dir_of(root: &TempDir) -> PathBuf {
            let dir = root.path().join(DEFAULT_TITLE_ID);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        #[test]
        fn one_shared_save_takes_the_place_of_no_other() {
            let root = TempDir::new("one-slot");
            let title_dir = title_dir_of(&root);
            let (live, staged) = (title_dir.join("saves"), title_dir.join("staged"));
            let player = write_save(&live, PLAYER, 10, "my player");
            let zero = write_save(&live, SLOT_0, 3, "my slot 0");
            let fifteen = write_save(&live, SLOT_15, 7, "my slot 15");
            let settings = write_save(&live, SETTINGS, 2, "my settings");
            // What is no container of the new kind stays too: an old layout's save, a copy the player made.
            let ours = live.join(default_user()).join(scid_for_title(DEFAULT_TITLE_ID));
            write_file(&ours.join("SARC0009/data"), "an older layout");
            write_file(&ours.join("my copies/notes.txt"), "notes");
            write_file(&ours.join(format!("{SLOT_3}.gone")).join("v1/0"), "deleted");
            write_save(&staged.join("saves"), SLOT_15, 1, "their slot 15");

            let backups = title_dir.join(BACKUPS);
            let applied = apply_staged_dir(&title_dir, &staged, Some(&backups), true).unwrap().unwrap();
            assert_eq!(text_of(&player), "my player");
            assert_eq!(text_of(&zero), "my slot 0");
            assert_eq!(text_of(&settings), "my settings");
            assert_eq!(text_of(&ours.join(SLOT_15).join("v1/0")), "their slot 15");
            assert!(!fifteen.exists(), "two saves are never mixed in one container");
            assert_eq!(text_of(&ours.join("SARC0009/data")), "an older layout");
            assert_eq!(text_of(&ours.join("my copies/notes.txt")), "notes");
            assert!(!ours.join(format!("{SLOT_3}.gone")).exists());
            assert_eq!(applied.kept, [PLAYER, SLOT_0]);
            assert_eq!(applied.replaced, [SLOT_15]);
            assert!(applied.left_out.is_empty() && applied.damaged.is_empty());
            let said = applied.own_saves();
            assert!(said.contains("Player, SARC0000") && said.contains("SARC0015"), "{said}");
            // The one it replaced is in the backup.
            let zip = read_zip(&std::fs::read(applied.backup.unwrap()).unwrap()).unwrap();
            assert!(zip.iter().any(|(k, v)| k.ends_with("SARC0015~f3ad35e1a05a7da0/v7/0") && v == b"my slot 15"));
        }

        #[test]
        fn a_player_container_without_a_save_takes_no_save_away() {
            let root = TempDir::new("player-alone");
            let title_dir = title_dir_of(&root);
            let (live, staged) = (title_dir.join("saves"), title_dir.join("staged"));
            let zero = write_save(&live, SLOT_0, 3, "my slot 0");
            write_save(&staged.join("saves"), PLAYER, 1, "their player");
            let applied = apply_staged_dir(&title_dir, &staged, None, true).unwrap().unwrap();
            assert_eq!(text_of(&zero), "my slot 0");
            assert_eq!(applied.kept, [SLOT_0]);
        }

        #[test]
        fn a_player_with_lowercase_settings_is_not_a_whole_set() {
            assert!(!is_whole_set(&[PLAYER.into(), "Other~0123456789abcdef".into()]));
            let menu = Menu::new("menu-settings-case");
            menu.own(SLOT_0, 3, "my slot");
            menu.own(SETTINGS, 2, "my settings");
            let mut entries = entries_of("", PLAYER, "their player");
            for (path, data) in entries_of("", SETTINGS, "their settings") {
                entries.push((path.to_ascii_lowercase(), data));
            }
            menu.stage(&entries).unwrap();
            menu.end();
            assert!(menu.start().unwrap().is_some());
            assert_eq!(menu.text(SLOT_0, 3), "my slot");
            assert_eq!(menu.text(SETTINGS, 2), "my settings");
        }

        #[test]
        fn a_whole_set_takes_the_place_of_all_and_says_what_is_gone() {
            let root = TempDir::new("whole-set");
            let title_dir = title_dir_of(&root);
            let (live, staged) = (title_dir.join("saves"), title_dir.join("staged"));
            write_save(&live, PLAYER, 10, "my player");
            let three = write_save(&live, SLOT_3, 3, "my slot 3");
            write_save(&staged.join("saves"), PLAYER, 1, "their player");
            write_save(&staged.join("saves"), SLOT_0, 1, "their slot 0");
            let applied = apply_staged_dir(&title_dir, &staged, None, true).unwrap().unwrap();
            assert!(!three.exists());
            assert_eq!(applied.left_out, [SLOT_3]);
            assert_eq!(applied.replaced, [PLAYER]);
            assert!(applied.kept.is_empty());
        }

        #[test]
        fn a_damaged_save_never_takes_the_place_of_a_whole_one() {
            for whole_set in [false, true] {
                let root = TempDir::new("damaged");
                let title_dir = title_dir_of(&root);
                let (live, staged) = (title_dir.join("saves"), title_dir.join("staged"));
                let fifteen = write_save(&live, SLOT_15, 7, "my slot 15");
                write_save(&staged.join("saves"), SLOT_0, 1, "their slot 0");
                if whole_set {
                    write_save(&staged.join("saves"), PLAYER, 1, "their player");
                }
                // The copy was cut off: the manifest is there, the blob it names is not.
                let cut = write_save(&staged.join("saves"), SLOT_15, 1, "their slot 15");
                std::fs::remove_file(cut).unwrap();
                let applied = apply_staged_dir(&title_dir, &staged, None, true).unwrap().unwrap();
                assert_eq!(text_of(&fifteen), "my slot 15", "whole set: {whole_set}");
                assert_eq!(applied.damaged, [SLOT_15]);
                assert_eq!(applied.kept, [SLOT_15]);
            }
        }

        /// The files of a save as an archive has them, below `folder`.
        fn entries_of(folder: &str, container: &str, text: &str) -> Vec<(String, Vec<u8>)> {
            vec![
                (format!("{folder}{container}/v1/manifest"), manifest_of(container)),
                (format!("{folder}{container}/v1/0"), text.as_bytes().to_vec()),
            ]
        }

        /// The names below `import-pending`, with `/` between them.
        fn staged_files(data: &Path) -> Vec<String> {
            all_files(&data.join(PENDING))
                .into_keys()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .collect()
        }

        #[test]
        fn an_import_in_the_menu_stages_the_saves_and_no_settings() {
            let home = xiaohu_core::test_home::TestHome::new("stage-saves-only");
            let (data, share) = (home.data_dir(), home.path().join("Saves"));
            write_file(&data.join("storage/settings/settings.xml"), "my picture");
            let mut entries = entries_of("saves/0009000000000ABC/", SLOT_15, "their slot 15");
            entries.extend(entries_of("saves/0009000000000ABC/", SETTINGS, "their settings"));
            entries.push(("storage/settings/settings.xml".to_owned(), b"their picture".to_vec()));
            write_zip(&share.join("theirs.zip"), &entries).unwrap();

            let said = stage_import("theirs.zip").unwrap();
            let staged = staged_files(&data);
            assert_eq!(staged.len(), 2, "{staged:?}");
            assert!(staged.iter().all(|f| f.starts_with("saves/") && f.contains(SLOT_15)), "{staged:?}");
            assert!(!said.contains("No copy") && !said.contains("staged before"), "{said}");
            // What was there went to `Saves` first, the settings with it.
            let backup = std::fs::read_dir(&share)
                .unwrap()
                .flatten()
                .find(|e| e.file_name().to_string_lossy().starts_with("backup before import"))
                .expect("a backup");
            let backup = read_zip(&std::fs::read(backup.path()).unwrap()).unwrap();
            assert!(backup.iter().any(|(k, v)| k == "storage/settings/settings.xml" && v == b"my picture"));

            // A second import takes the first one's place, and says so.
            write_zip(&share.join("second.zip"), &entries_of("Saves/", SLOT_0, "slot 0")).unwrap();
            let said = stage_import("second.zip").unwrap();
            assert!(said.contains("instead of the import staged before"), "{said}");
            assert!(staged_files(&data).iter().all(|f| f.contains(SLOT_0)));
        }

        #[test]
        fn the_menu_says_at_once_that_an_import_is_no_good_and_keeps_the_one_staged() {
            let home = xiaohu_core::test_home::TestHome::new("stage-refuses");
            let (data, share) = (home.data_dir(), home.path().join("Saves"));
            write_zip(&share.join("good.zip"), &entries_of("", SLOT_0, "slot 0")).unwrap();
            stage_import("good.zip").unwrap();
            let staged = all_files(&data.join(PENDING));

            let mut settings_only = entries_of("", SETTINGS, "x");
            settings_only.push(("storage/settings/settings.xml".to_owned(), b"x".to_vec()));
            write_zip(&share.join("settings.zip"), &settings_only).unwrap();
            write_zip(&share.join("readme.zip"), &[("Saves/readme.txt".to_owned(), b"x".to_vec())]).unwrap();
            let mut damaged = entries_of("", SLOT_15, "slot 15");
            damaged.truncate(1);
            write_zip(&share.join("damaged.zip"), &damaged).unwrap();
            write_file(&share.join("no zip.zip"), "text");
            for name in ["settings.zip", "readme.zip", "damaged.zip", "no zip.zip", "not there.zip"] {
                assert!(stage_import(name).is_err(), "{name}");
                assert_eq!(all_files(&data.join(PENDING)), staged, "{name}");
            }
        }

        #[test]
        fn a_container_unpacked_into_the_folder_of_the_imports_is_found() {
            let home = xiaohu_core::test_home::TestHome::new("stage-folder");
            let share = home.path().join("Saves");
            write_file(&share.join(SLOT_15).join("v1/0"), "slot 15");
            std::fs::write(share.join(SLOT_15).join("v1/manifest"), manifest_of(SLOT_15)).unwrap();
            stage_import(SLOT_15).unwrap();
            assert_eq!(staged_files(&home.data_dir()).len(), 2);
        }

        #[cfg(windows)]
        #[test]
        fn an_import_without_a_backup_in_the_saves_folder_says_so() {
            use std::os::windows::fs::OpenOptionsExt;
            let home = xiaohu_core::test_home::TestHome::new("stage-no-backup");
            let share = home.path().join("Saves");
            let mine = home.data_dir().join("storage/held.dat");
            write_file(&mine, "mine");
            write_zip(&share.join("slot.zip"), &entries_of("", SLOT_0, "slot 0")).unwrap();
            let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&mine).unwrap();
            let said = stage_import("slot.zip").unwrap();
            drop(held);
            assert!(said.contains("No copy of your saves went to Saves"), "{said}");
        }

        fn work_folders(title_dir: &Path) -> usize {
            std::fs::read_dir(title_dir)
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with(APPLY_WORK))
                .count()
        }

        #[test]
        fn an_import_cut_off_between_its_renames_loses_no_save() {
            for pending_left in [false, true] {
                let root = TempDir::new("cut");
                let title_dir = title_dir_of(&root);
                let saves = title_dir.join("saves");
                write_save(&saves, PLAYER, 10, "my player");
                write_save(&saves, SLOT_0, 3, "my slot 0");
                write_save(&saves, SETTINGS, 2, "my settings");
                let before = all_files(&saves);
                // The old ones are out, the new ones not yet in; then the power went. A start has made the folder since.
                let work = title_dir.join(format!("{APPLY_WORK}77-0"));
                std::fs::create_dir_all(work.join("previous")).unwrap();
                write_save(&work.join("prepared/saves"), SLOT_15, 1, "their slot 15");
                std::fs::rename(&saves, work.join("previous/saves")).unwrap();
                std::fs::create_dir(&saves).unwrap();
                if pending_left {
                    write_save(&title_dir.join(PENDING).join("saves"), SLOT_15, 1, "their slot 15");
                }

                let msg = apply_pending_import(root.path(), DEFAULT_TITLE_ID).unwrap().unwrap();
                let after = all_files(&saves);
                for (file, bytes) in &before {
                    assert_eq!(after.get(file), Some(bytes), "{} ({msg})", file.display());
                }
                assert_eq!(after.len(), before.len() + if pending_left { 2 } else { 0 }, "{msg}");
                assert_eq!(work_folders(&title_dir), 0);
                assert_eq!(apply_pending_import(root.path(), DEFAULT_TITLE_ID), Ok(None));
            }
        }

        /// An import of [`SLOT_15`] cut off between its renames, with a player's
        /// [`SLOT_0`] in `previous`: the work folder.
        fn cut_import(title_dir: &Path, name: &str, slot_0: &str) -> PathBuf {
            let work = title_dir.join(format!("{APPLY_WORK}{name}"));
            let aside = title_dir.join(format!("aside-{name}"));
            write_save(&aside, SLOT_0, 3, slot_0);
            write_save(&work.join("prepared/saves"), SLOT_15, 1, "their slot 15");
            std::fs::create_dir_all(work.join("previous")).unwrap();
            // The clock of the folders' times goes in steps of some 16 ms.
            std::thread::sleep(std::time::Duration::from_millis(40));
            std::fs::rename(&aside, work.join("previous/saves")).unwrap();
            work
        }

        fn slot_0_of(title_dir: &Path) -> String {
            let ours = title_dir.join("saves").join(our_folder(title_dir));
            text_of(&ours.join(SLOT_0).join("v3/0"))
        }

        #[test]
        fn of_several_cut_imports_the_newest_whole_one_comes_back_and_none_goes() {
            // The order of the names is not that of the time.
            for names in [["1-0", "2-0", "3-0"], ["3-0", "2-0", "1-0"]] {
                let root = TempDir::new("several");
                let title_dir = title_dir_of(&root);
                let old = cut_import(&title_dir, names[0], "weeks old");
                let newest = cut_import(&title_dir, names[1], "the newest");
                // Newer still, but only a part of it is left.
                let half = cut_import(&title_dir, names[2], "half");
                let half_ours = half.join("previous/saves").join(our_folder(&title_dir));
                std::fs::remove_file(half_ours.join(SLOT_0).join("v3/manifest")).unwrap();
                let (old_files, half_files) = (all_files(&old), all_files(&half));
                // A start made folders since.
                std::fs::create_dir_all(title_dir.join("saves").join(our_folder(&title_dir))).unwrap();

                assert!(apply_pending_import(root.path(), DEFAULT_TITLE_ID).unwrap().is_some());
                assert_eq!(slot_0_of(&title_dir), "the newest");
                assert_eq!((all_files(&old), all_files(&half)), (old_files, half_files));
                assert!(newest.is_dir() && work_folders(&title_dir) == 3);
                assert_eq!(apply_pending_import(root.path(), DEFAULT_TITLE_ID), Ok(None));
                assert_eq!(slot_0_of(&title_dir), "the newest");
            }
        }

        #[test]
        fn what_an_import_left_behind_never_goes_over_saves_in_place() {
            let root = TempDir::new("cut-later");
            let title_dir = title_dir_of(&root);
            let saves = title_dir.join("saves");
            write_save(&saves, SLOT_0, 4, "played since");
            let work = title_dir.join(format!("{APPLY_WORK}77-0"));
            write_save(&work.join("previous/saves"), SLOT_0, 3, "older");
            write_save(&work.join("prepared/saves"), SLOT_15, 1, "their slot 15");
            let before = all_files(&title_dir);
            assert_eq!(apply_pending_import(root.path(), DEFAULT_TITLE_ID), Ok(None));
            assert_eq!(all_files(&title_dir), before);
            // Without saves in place, but with the new ones gone from `prepared`, that import was through:
            // nobody knows whether the player still wants the old ones. Asked, not taken.
            std::fs::remove_dir_all(&saves).unwrap();
            std::fs::remove_dir_all(work.join("prepared/saves")).unwrap();
            let why = apply_pending_import(root.path(), DEFAULT_TITLE_ID).unwrap_err();
            assert!(why.contains(&*work.join("previous").to_string_lossy()), "{why}");
            assert!(!saves.exists());
            // Settings alone, as a start without saves makes them, are no save.
            write_save(&saves, SETTINGS, 1, "settings");
            assert!(saves_in_place(&title_dir).is_err());
            // Moved away, as the text says, nothing stands in the way of a new game.
            std::fs::rename(&work, root.path().join("elsewhere")).unwrap();
            assert_eq!(saves_in_place(&title_dir), Ok(Vec::new()));
        }

        /// A player who imports in F1's menu and starts again. A test runs with the
        /// title's ID 0, and so with the saves of that one.
        struct Menu(xiaohu_core::test_home::TestHome);

        impl Menu {
            const ID: &str = "00000000";

            fn new(label: &str) -> Self {
                Self(xiaohu_core::test_home::TestHome::new(label))
            }

            fn title_dir(&self) -> PathBuf {
                self.0.path().join(Self::ID)
            }

            /// Writes a save into a `saves` folder of this player's.
            fn write(&self, saves: &Path, folder: &str, version: u32, text: &str) {
                let dir = saves
                    .join(our_folder(&self.title_dir()))
                    .join(folder)
                    .join(format!("v{version}"));
                write_file(&dir.join("0"), text);
                std::fs::write(dir.join("manifest"), manifest_of(folder)).unwrap();
            }

            /// One of the player's own saves, before the import.
            fn own(&self, folder: &str, version: u32, text: &str) {
                self.write(&self.0.data_dir().join("saves"), folder, version, text);
            }

            /// Enter on `import.zip` in the menu.
            fn stage(&self, entries: &[(String, Vec<u8>)]) -> Result<String, String> {
                write_zip(&self.0.path().join("Saves/import.zip"), entries).unwrap();
                stage_import("import.zip")
            }

            /// The game has ended. From here on the folder has the title's ID for its
            /// name, as a start sees it.
            fn end(&self) -> PathBuf {
                std::fs::rename(self.0.data_dir(), self.title_dir()).unwrap();
                self.title_dir()
            }

            /// The next start.
            fn start(&self) -> Result<Option<String>, String> {
                apply_pending_import(self.0.path(), Self::ID)
            }

            fn text(&self, folder: &str, version: u32) -> String {
                let ours = self.title_dir().join("saves").join(our_folder(&self.title_dir()));
                text_of(&ours.join(folder).join(format!("v{version}/0")))
            }
        }

        /// The title commits a save while F1 copies the folder: the copy waits for
        /// it and has the new save whole, with nothing of the old or a half-written one.
        #[test]
        fn a_copy_from_the_menu_waits_for_the_save_being_written() {
            let menu = Menu::new("menu-copy-beside-a-save");
            let copies: [(&str, fn(&Path, &Path)); 2] = [
                ("Xiaohu Save ", |_, _| drop(export_save().unwrap())),
                ("backup before import ", |data, share| back_up_before_import(data, share).unwrap()),
            ];
            for (version, (zip_name, copy)) in (1..).zip(copies) {
                menu.own(SLOT_0, version, "old");
                let data = menu.0.data_dir();
                let slot = data.join("saves").join(our_folder(&menu.title_dir())).join(SLOT_0);
                let (half, whole) = (slot.join("v9.new"), slot.join(format!("v{}", version + 1)));
                let old = slot.join(format!("v{version}"));
                let (writes, writing) = std::sync::mpsc::channel();
                let title = std::thread::spawn(move || {
                    crate::modules::xgamesave::with_saves_at_rest(|| {
                        write_file(&half.join("0"), "ne");
                        writes.send(()).unwrap();
                        std::thread::sleep(std::time::Duration::from_millis(300));
                        write_file(&half.join("0"), "new");
                        std::fs::write(half.join("manifest"), manifest_of(SLOT_0)).unwrap();
                        std::fs::rename(&half, &whole).unwrap();
                        std::fs::remove_dir_all(&old).unwrap();
                    });
                });
                writing.recv().unwrap();
                let share = menu.0.path().join("Saves");
                copy(&data, &share);
                title.join().unwrap();
                let name = list_imports().into_iter().find(|n| n.starts_with(zip_name)).unwrap();
                let zip = read_zip(&std::fs::read(share.join(name)).unwrap()).unwrap();
                let files: Vec<_> = zip
                    .iter()
                    .map(|(path, bytes)| (path.split_once(SLOT_0).unwrap().1.to_owned(), bytes.clone()))
                    .collect();
                assert_eq!(files.len(), 2, "{files:?}");
                assert!(files.contains(&(format!("/v{}/0", version + 1), b"new".to_vec())), "{files:?}");
            }
        }

        #[test]
        fn a_player_on_id_0_can_import_the_own_backup() {
            let menu = Menu::new("menu-id-0");
            menu.own(PLAYER, 10, "my player");
            menu.own(SLOT_0, 3, "my slot 0");
            let share = menu.0.path().join("Saves");
            backup_saves_zip(&menu.0.data_dir(), &share).unwrap().unwrap();
            let name = list_imports().remove(0);
            menu.own(SLOT_0, 4, "a slot 0 gone wrong");
            stage_import(&name).unwrap();
            menu.end();
            menu.start().unwrap().unwrap();
            assert_eq!([menu.text(PLAYER, 10), menu.text(SLOT_0, 3)], ["my player", "my slot 0"]);
            assert!(menu.text(SLOT_0, 4).starts_with('('));

            // With saves under the title's own ID beside them, those count.
            let of = |id: &str| format!("data/{id}/saves/{}/{}/", default_user(), scid_for_title(id));
            let mut both = entries_of(&of(Menu::ID), SLOT_0, "older");
            both.extend(entries_of(&of(DEFAULT_TITLE_ID), SLOT_0, "newer"));
            let files = saves_to_import(both, DEFAULT_TITLE_ID).unwrap().files;
            assert!(files.len() == 2 && files.iter().any(|(_, data)| data == b"newer"));
        }

        /// What F1 staged and the start put aside: the one folder of that kind.
        fn put_aside_in(title_dir: &Path) -> PathBuf {
            let found: Vec<PathBuf> = std::fs::read_dir(title_dir)
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with(NOT_APPLIED))
                .map(|e| e.path())
                .collect();
            assert_eq!(found.len(), 1, "{found:?}");
            found[0].clone()
        }

        #[test]
        fn a_staged_import_that_fails_is_put_aside_and_never_goes_over_later_play() {
            let menu = Menu::new("menu-fails");
            menu.own(PLAYER, 10, "my player");
            menu.own(SLOT_0, 3, "my slot 0");
            menu.stage(&entries_of("", SLOT_0, "their slot 0")).unwrap();
            let title_dir = menu.end();
            let staged = all_files(&title_dir.join(PENDING));
            let saves = all_files(&title_dir.join("saves"));
            // As on a full drive: the backup's folder cannot be made.
            write_file(&title_dir.join(BACKUPS), "a file in the way");

            let done = import_at_start(menu.0.path(), Menu::ID).unwrap();
            let place = put_aside_in(&title_dir);
            assert_eq!(done.applied, None);
            assert_eq!(done.put_aside.len(), 1);
            let said = &done.put_aside[0];
            assert!(said.contains(&*place.to_string_lossy()) && said.contains("backup"), "{said}");
            assert_eq!(all_files(&title_dir.join("saves")), saves);
            assert!(!title_dir.join(PENDING).exists());
            assert_eq!(all_files(&place), staged, "nothing of it is deleted");

            // Days of play later the drive has room again.
            std::fs::remove_file(title_dir.join(BACKUPS)).unwrap();
            menu.write(&title_dir.join("saves"), SLOT_0, 40, "days later");
            assert_eq!(import_at_start(menu.0.path(), Menu::ID), Ok(ImportAtStart::default()), "said once");
            assert_eq!(menu.text(SLOT_0, 40), "days later");
            assert_eq!(all_files(&place), staged);
        }

        #[test]
        fn an_import_an_earlier_version_left_waiting_is_not_put_over_later_play() {
            let pause = || std::thread::sleep(std::time::Duration::from_millis(40));
            for started_since in [false, true] {
                let menu = Menu::new("menu-outdated");
                menu.own(SLOT_0, 3, "my slot 0");
                let copies = menu.0.data_dir().join(BACKUPS);
                // The copy of the start the import was staged in, and folders of other kinds.
                std::fs::create_dir_all(copies.join("saves-20261220-101010")).unwrap();
                pause();
                menu.stage(&entries_of("", SLOT_0, "their slot 0")).unwrap();
                pause();
                for name in ["saves-favorite", "zero-id-recovery-20261221-101010", "saves-backup-manual.zip"] {
                    std::fs::create_dir_all(copies.join(name)).unwrap();
                }
                if started_since {
                    std::fs::create_dir_all(copies.join("saves-20261221-101010-1")).unwrap();
                }
                let title_dir = menu.end();
                let done = import_at_start(menu.0.path(), Menu::ID).unwrap();
                assert_eq!(done.applied.is_some(), !started_since, "{done:?}");
                assert_eq!(done.put_aside.len(), usize::from(started_since));
                assert!(!title_dir.join(PENDING).exists());
                if started_since {
                    assert!(done.put_aside[0].contains(&*put_aside_in(&title_dir).to_string_lossy()));
                    assert_eq!(menu.text(SLOT_0, 3), "my slot 0");
                    assert!(!title_dir.join("saves").join(our_folder(&title_dir)).join(SLOT_0).join("v1").exists());
                } else {
                    assert_eq!(menu.text(SLOT_0, 1), "their slot 0");
                }
            }
        }

        #[test]
        fn an_import_made_beside_the_game_after_it_overtakes_the_one_that_waits() {
            let menu = Menu::new("menu-overtaken");
            menu.own(SLOT_0, 3, "of the later import");
            menu.stage(&entries_of("", SLOT_0, "their slot 0")).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(40));
            write_file(&menu.0.data_dir().join(BACKUPS).join("saves-backup-20261221-101010.zip"), "zip");
            let title_dir = menu.end();
            let done = import_at_start(menu.0.path(), Menu::ID).unwrap();
            assert!(done.applied.is_none() && done.put_aside.len() == 1, "{done:?}");
            assert!(!title_dir.join(PENDING).exists());
            assert_eq!(menu.text(SLOT_0, 3), "of the later import");
        }

        #[cfg(windows)]
        #[test]
        fn a_start_stops_while_an_import_can_be_neither_applied_nor_put_aside() {
            use std::os::windows::fs::OpenOptionsExt;
            let menu = Menu::new("menu-stuck-import");
            menu.own(SLOT_0, 3, "my slot 0");
            menu.stage(&entries_of("", SLOT_15, "their slot 15")).unwrap();
            let title_dir = menu.end();
            let pending = title_dir.join(PENDING);
            let (staged, saves) = (all_files(&pending), all_files(&title_dir.join("saves")));
            let theirs = pending.join("saves").join(our_folder(&title_dir)).join(SLOT_15).join("v1/0");
            // Others may read it, not rename or remove it, as with many scanners.
            let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(theirs).unwrap();
            let why = import_at_start(menu.0.path(), Menu::ID).unwrap_err();
            assert!(why.contains(&*pending.to_string_lossy()), "{why}");
            assert_eq!((all_files(&pending), all_files(&title_dir.join("saves"))), (staged, saves));
            // Nobody has played since: it may go in now.
            drop(held);
            assert!(import_at_start(menu.0.path(), Menu::ID).unwrap().applied.is_some());
            assert_eq!([menu.text(SLOT_0, 3), menu.text(SLOT_15, 1)], ["my slot 0", "their slot 15"]);
        }

        #[test]
        fn the_menu_names_the_own_saves_that_go_as_the_start_does_it() {
            let _lang_lock = super::super::I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            xiaohu_core::i18n::set_language(Some("en"));
            for whole_set in [false, true] {
                let menu = Menu::new("menu-names");
                menu.own(PLAYER, 10, "my player");
                menu.own(SLOT_0, 3, "my slot 0");
                menu.own(SLOT_3, 3, "my slot 3");
                menu.own(SLOT_15, 7, "my slot 15");
                menu.own(SETTINGS, 1, "my settings");
                let mut entries = entries_of("", SLOT_0, "their slot 0");
                // Damaged: the own one stays, and is not among those that go.
                entries.extend(entries_of("", SLOT_15, "").into_iter().take(1));
                if whole_set {
                    entries.extend(entries_of("", PLAYER, "their player"));
                }
                let said = menu.stage(&entries).unwrap();
                let applied = {
                    let title_dir = menu.end();
                    apply_staged_dir(&title_dir, &title_dir.join(PENDING), None, true).unwrap().unwrap()
                };
                if whole_set {
                    assert!(said.contains("only in the backup: SARC0003. Replaces your own: Player, SARC0000."), "{said}");
                    assert_eq!(applied.left_out, [SLOT_3]);
                    assert_eq!(applied.replaced, [PLAYER, SLOT_0]);
                } else {
                    assert!(said.contains("Replaces your own: SARC0000."), "{said}");
                    assert!(!said.contains("only in the backup") && applied.left_out.is_empty(), "{said}");
                    assert_eq!(applied.replaced, [SLOT_0]);
                }
            }
            // Without a save of the player's own nothing is said of one.
            let menu = Menu::new("menu-names-none");
            let said = menu.stage(&entries_of("", SLOT_0, "their slot 0")).unwrap();
            assert!(said.ends_with("applies on next start"), "{said}");
        }

        /// The ways a slot in a shared set can be no save.
        fn damaged_slots(folder: &str) -> Vec<(&'static str, Vec<(String, Vec<u8>)>)> {
            let whole = entries_of(folder, SLOT_15, "their slot 15");
            vec![
                ("its blob is missing", whole[..1].to_vec()),
                ("its blob is empty", vec![whole[0].clone(), (whole[1].0.clone(), Vec::new())]),
                ("no manifest", whole[1..].to_vec()),
                ("an empty manifest", vec![(whole[0].0.clone(), Vec::new()), whole[1].clone()]),
                ("never finished", vec![(format!("{folder}{SLOT_15}/v1.new/0"), b"x".to_vec())]),
                ("an empty folder", vec![(format!("{folder}{SLOT_15}/"), Vec::new())]),
                ("in a folder of its own", vec![(format!("rest/{SLOT_15}/v1/0"), b"x".to_vec())]),
            ]
        }

        #[test]
        fn a_damaged_slot_in_a_whole_set_from_the_menu_leaves_the_players_own() {
            for from_folder in [false, true] {
                for (what, slot) in damaged_slots("set/") {
                    let menu = Menu::new("menu-damaged");
                    menu.own(PLAYER, 10, "my player");
                    menu.own(SLOT_3, 3, "my slot 3");
                    menu.own(SLOT_15, 7, "my slot 15");
                    let mut entries = entries_of("set/", PLAYER, "their player");
                    entries.extend(entries_of("set/", SLOT_0, "their slot 0"));
                    entries.extend(slot);
                    let said = if from_folder {
                        let folder = menu.0.path().join("Saves/shared");
                        for (name, data) in &entries {
                            if name.ends_with('/') {
                                std::fs::create_dir_all(folder.join(name)).unwrap();
                            } else {
                                write_file(&folder.join(name), "");
                                std::fs::write(folder.join(name), data).unwrap();
                            }
                        }
                        stage_import("shared")
                    } else {
                        menu.stage(&entries)
                    }
                    .unwrap();
                    assert!(said.contains("left out: SARC0015 "), "{what}: {said}");
                    menu.end();
                    let said = menu.start().unwrap().unwrap();
                    assert_eq!(menu.text(SLOT_15, 7), "my slot 15", "{what}, folder: {from_folder}");
                    assert_eq!(menu.text(SLOT_0, 1), "their slot 0", "{what}");
                    assert_eq!(menu.text(PLAYER, 1), "their player", "{what}");
                    assert!(menu.text(SLOT_3, 3).starts_with('('), "{what}: the set is whole but for that slot");
                    assert!(said.contains("damaged in the import and left out: SARC0015"), "{what}: {said}");
                    assert!(said.contains("only in the backup: SARC0003"), "{what}: {said}");
                }
            }
        }

        /// Makes `link` a junction to `target`, which needs no rights of its own.
        #[cfg(windows)]
        fn junction(link: &Path, target: &Path) {
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                // A `/` in a path is a switch for `mklink`.
                .args([link, target].map(|p| p.to_string_lossy().replace('/', "\\")))
                .output()
                .unwrap();
            assert!(made.status.success(), "{made:?}");
        }

        #[cfg(windows)]
        #[test]
        fn a_link_among_the_saves_stops_an_import_in_the_menu_and_at_the_start() {
            for whole_user in [false, true] {
                let menu = Menu::new("menu-link");
                menu.own(PLAYER, 10, "my player");
                menu.own(SLOT_3, 3, "my slot 3");
                let mut entries = entries_of("", PLAYER, "their player");
                entries.extend(entries_of("", SLOT_0, "their slot 0"));
                // The link is made after the import was staged, then it is there before.
                menu.stage(&entries).unwrap();
                let title_dir = menu.end();
                let ours = title_dir.join("saves").join(our_folder(&title_dir));
                let linked = if whole_user { ours.parent().unwrap().to_path_buf() } else { ours.join(SLOT_3) };
                let elsewhere = menu.0.path().join("elsewhere");
                std::fs::rename(&linked, &elsewhere).unwrap();
                junction(&linked, &elsewhere);
                let (saves, there) = (all_files(&title_dir), all_files(&elsewhere));

                let why = menu.start().unwrap_err();
                assert!(why.contains(&*linked.to_string_lossy()), "{why}");
                assert_eq!((all_files(&title_dir), all_files(&elsewhere)), (saves, there.clone()));
                assert!(!title_dir.join(BACKUPS).exists() && work_folders(&title_dir) == 0);
                assert_eq!(menu.text(SLOT_3, 3), "my slot 3");

                std::fs::rename(&title_dir, menu.0.data_dir()).unwrap();
                let why = menu.stage(&entries).unwrap_err();
                assert!(why.contains("is a link"), "{why}");
                // The folder itself in the link's place, as the text says: the import goes through.
                let linked = menu.0.data_dir().join(linked.strip_prefix(&title_dir).unwrap());
                std::fs::remove_dir(&linked).unwrap();
                std::fs::rename(&elsewhere, &linked).unwrap();
                menu.stage(&entries).unwrap();
                menu.end();
                let said = menu.start().unwrap().unwrap();
                assert!(said.contains("only in the backup: SARC0003"), "{said}");
                let backup = std::fs::read_dir(title_dir.join(BACKUPS)).unwrap().flatten().next().unwrap();
                let backup = read_zip(&std::fs::read(backup.path()).unwrap()).unwrap();
                assert!(backup.iter().any(|(k, v)| k.contains(SLOT_3) && v == b"my slot 3"));
            }
        }

        #[cfg(windows)]
        #[test]
        fn a_saves_folder_that_is_a_link_is_not_replaced_by_a_plain_one() {
            let menu = Menu::new("menu-saves-link");
            menu.own(SLOT_0, 3, "my slot 0");
            menu.stage(&entries_of("", SLOT_0, "their slot 0")).unwrap();
            let title_dir = menu.end();
            let (saves, elsewhere) = (title_dir.join("saves"), menu.0.path().join("elsewhere"));
            std::fs::rename(&saves, &elsewhere).unwrap();
            junction(&saves, &elsewhere);
            let before = all_files(&title_dir);
            let why = menu.start().unwrap_err();
            assert!(why.contains(&*saves.to_string_lossy()), "{why}");
            assert_eq!(all_files(&title_dir), before);
            assert!(std::fs::symlink_metadata(&saves).unwrap().file_type().is_symlink());

            std::fs::rename(&title_dir, menu.0.data_dir()).unwrap();
            assert!(menu.stage(&entries_of("", SLOT_0, "their slot 0")).is_err());
            assert_eq!(slot_0_of_menu(&elsewhere, &title_dir), "my slot 0");
        }

        /// The player's own slot 0 in a `saves` folder that lies anywhere.
        #[cfg(windows)]
        fn slot_0_of_menu(saves: &Path, title_dir: &Path) -> String {
            text_of(&saves.join(our_folder(title_dir)).join(SLOT_0).join("v3/0"))
        }

        #[cfg(windows)]
        #[test]
        fn a_link_in_a_shared_folder_is_not_passed_by() {
            let menu = Menu::new("menu-link-shared");
            menu.own(SLOT_15, 7, "my slot 15");
            let shared = menu.0.path().join("Saves/shared");
            menu.write(&shared, PLAYER, 1, "their player");
            menu.write(&shared, SLOT_0, 1, "their slot 0");
            let elsewhere = menu.0.path().join("elsewhere");
            menu.write(&elsewhere, SLOT_15, 1, "their slot 15");
            let ours = our_folder(&menu.title_dir());
            let link = shared.join(&ours).join(SLOT_15);
            junction(&link, &elsewhere.join(&ours).join(SLOT_15));
            let why = stage_import("shared").unwrap_err();
            assert!(why.contains(SLOT_15) && why.contains("is a link"), "{why}");
            assert!(!menu.0.data_dir().join(PENDING).exists());
        }

        #[test]
        fn a_whole_copy_of_a_slot_counts_beside_a_damaged_one() {
            let menu = Menu::new("menu-damaged-twice");
            menu.own(SLOT_15, 7, "my slot 15");
            let mut entries = entries_of("set/", SLOT_15, "their slot 15");
            entries.push((format!("rest/{SLOT_15}/v1/0"), b"x".to_vec()));
            let said = menu.stage(&entries).unwrap();
            assert!(!said.contains("left out"), "{said}");
            menu.end();
            menu.start().unwrap().unwrap();
            assert_eq!(menu.text(SLOT_15, 1), "their slot 15");
        }

        #[cfg(windows)]
        #[test]
        fn a_start_stops_while_the_saves_of_a_cut_import_cannot_be_put_back() {
            use std::os::windows::fs::OpenOptionsExt;
            let menu = Menu::new("stuck");
            menu.own(PLAYER, 10, "my player");
            menu.own(SLOT_0, 3, "my slot 0");
            menu.stage(&entries_of("", SLOT_15, "their slot 15")).unwrap();
            let title_dir = menu.end();
            // The start that applies it is cut off between the renames, and a scanner holds a file at the next one.
            let work = title_dir.join(format!("{APPLY_WORK}77-0"));
            std::fs::create_dir_all(work.join("previous")).unwrap();
            menu.write(&work.join("prepared/saves"), SLOT_15, 1, "their slot 15");
            std::fs::rename(title_dir.join("saves"), work.join("previous/saves")).unwrap();
            let before = all_files(&title_dir);
            let mine = work.join("previous/saves").join(our_folder(&title_dir)).join(SLOT_0).join("v3/0");
            let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(mine).unwrap();
            assert!(menu.start().is_err(), "the import waits as well");
            let why = saves_in_place(&title_dir).unwrap_err();
            assert!(why.contains(&*work.join("previous").to_string_lossy()), "{why}");
            assert_eq!(all_files(&title_dir), before);

            drop(held);
            assert_eq!(saves_in_place(&title_dir), Ok(vec!["saves"]));
            assert_eq!(menu.text(SLOT_0, 3), "my slot 0");
            assert!(menu.start().unwrap().is_some());
            assert_eq!(menu.text(SLOT_15, 1), "their slot 15");
            assert_eq!([menu.text(PLAYER, 10), menu.text(SLOT_0, 3)], ["my player", "my slot 0"]);
        }

        #[test]
        fn an_import_that_cannot_make_its_backup_changes_nothing() {
            let root = TempDir::new("no-backup");
            let title_dir = title_dir_of(&root);
            write_save(&title_dir.join("saves"), SLOT_0, 3, "my slot 0");
            write_save(&title_dir.join("staged/saves"), SLOT_0, 9, "their slot 0");
            // As on a full drive: the backup's folder cannot be made.
            write_file(&title_dir.join(BACKUPS), "a file in the way");
            let before = all_files(&title_dir);
            let backups = title_dir.join(BACKUPS);
            assert!(apply_staged_dir(&title_dir, &title_dir.join("staged"), Some(&backups), true).is_err());
            assert_eq!(all_files(&title_dir), before);
            assert_eq!(work_folders(&title_dir), 0);
        }

        #[cfg(windows)]
        #[test]
        fn a_held_file_delays_an_import_or_stops_it_whole() {
            use std::os::windows::fs::OpenOptionsExt;
            // Others may read it, not rename or remove it (FILE_SHARE_READ), as with many scanners.
            let hold = |file: &Path| std::fs::OpenOptions::new().read(true).share_mode(1).open(file).unwrap();
            for (held_ms, of_the_import) in [(80, false), (80, true), (4_000, false)] {
                let root = TempDir::new("held");
                let title_dir = title_dir_of(&root);
                let saves = title_dir.join("saves");
                let mine = write_save(&saves, SLOT_0, 3, "my slot 0");
                let theirs = write_save(&title_dir.join("staged/saves"), SLOT_15, 1, "their slot 15");
                let before = all_files(&saves);
                let held = hold(if of_the_import { &theirs } else { &mine });
                let holder = std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(held_ms));
                    drop(held);
                });
                let done = apply_staged_dir(&title_dir, &title_dir.join("staged"), None, true);
                let after = all_files(&saves);
                holder.join().unwrap();
                assert!(done.is_ok() || held_ms > 1_000, "{done:?}");
                assert_eq!(text_of(&mine), "my slot 0");
                if done.is_err() {
                    assert_eq!(after, before, "all of the old");
                } else {
                    assert_eq!(after.len(), before.len() + 2, "the old and the new");
                }
            }
        }

        #[test]
        fn an_import_with_nothing_the_title_can_read_changes_nothing() {
            let root = TempDir::new("unreadable");
            let title_dir = title_dir_of(&root);
            write_save(&title_dir.join("saves"), PLAYER, 10, "my player");
            write_save(&title_dir.join("saves"), SLOT_0, 3, "my slot 0");
            let before = all_files(&title_dir.join("saves"));
            let ours = PathBuf::from("saves").join(default_user()).join(scid_for_title(DEFAULT_TITLE_ID));
            for (n, file) in [
                PathBuf::from("saves/readme.txt"),
                PathBuf::from("saves/7952987A/saves").join(PLAYER).join("v1/manifest"),
                ours.join(PLAYER).join("v1/0"),
                ours.join(PLAYER).join("v1.new/manifest"),
            ]
            .iter()
            .enumerate()
            {
                let staged = title_dir.join(format!("staged-{n}"));
                write_file(&staged.join(file), "x");
                assert!(apply_staged_dir(&title_dir, &staged, None, true).is_err(), "{}", file.display());
                assert_eq!(all_files(&title_dir.join("saves")), before, "{}", file.display());
            }
        }

        #[test]
        fn normalize_save_entry_handles_xuid_scid_container_and_rejects_bad_paths() {
            let user = default_user();
            let scid = scid_for_title(DEFAULT_TITLE_ID);
            let want = PathBuf::from(format!(
                "saves/{user}/{scid}/Player~333dc56ddffd8ea0/v4/0"
            ));

            // Standard saves/ path, uppercase Saves/, wrapped folder, and foreign XUID remapping.
            assert_eq!(
                normalize_save_entry(&format!(
                    "saves/{user}/{scid}/Player~333dc56ddffd8ea0/v4/0"
                )),
                Some(want.clone())
            );
            assert_eq!(
                normalize_save_entry(&format!(
                    "backup-wrap\\Saves\\0009000000000ABC\\{scid}\\Player~333dc56ddffd8ea0\\v4\\0"
                )),
                Some(want.clone())
            );

            // Starting inside saves at <XUID>, foreign <XUID>, <SCID>, or <Container>~<16hex>.
            assert_eq!(
                normalize_save_entry(&format!(
                    "{user}/{scid}/Player~333dc56ddffd8ea0/v4/0"
                )),
                Some(want.clone())
            );
            assert_eq!(
                normalize_save_entry(&format!(
                    "0009000000000ABC/{scid}/Player~333dc56ddffd8ea0/v4/0"
                )),
                Some(want.clone())
            );
            assert_eq!(
                normalize_save_entry(&format!("{scid}/Player~333dc56ddffd8ea0/v4/0")),
                Some(want.clone())
            );
            assert_eq!(
                normalize_save_entry("Player~333dc56ddffd8ea0/v4/0"),
                Some(want.clone())
            );
            assert_eq!(
                normalize_save_entry("wrapped/Player~333dc56ddffd8ea0/v4/0"),
                Some(want)
            );

            // Storage is normalized to lowercase.
            assert_eq!(
                normalize_save_entry("outer/STORAGE/settings/a"),
                Some(PathBuf::from("storage/settings/a"))
            );

            // SettingsProfileSettings*, traversal, wrong-title SCID, bare "saves", and junk files are rejected.
            assert_eq!(
                normalize_save_entry(&format!(
                    "saves/{user}/{scid}/SettingsProfileSettings~0b4e25fca06268d0/v1/0"
                )),
                None
            );
            assert_eq!(normalize_save_entry("saves/../../evil.dll"), None);
            assert_eq!(normalize_save_entry("saves/C:/evil"), None);
            assert_eq!(normalize_save_entry("saves"), None);
            assert_eq!(
                normalize_save_entry(
                    "00000000-0000-0000-0000-000012345678/Player~333dc56ddffd8ea0/v1/0"
                ),
                None
            );
            assert_eq!(normalize_save_entry("readme.txt"), None);
        }

        #[test]
        fn apply_pending_import_swaps_saves_preserves_settings_and_backs_up() {
            let root = TempDir::new("apply");
            let data_dir = root.path();
            let title_id = DEFAULT_TITLE_ID;
            let title_dir = data_dir.join(title_id);
            let user = default_user();
            let scid = scid_for_title(title_id);

            // Nothing pending yet -> Ok(None).
            assert_eq!(apply_pending_import(data_dir, title_id), Ok(None));

            // Existing live save + player's own SettingsProfileSettings*.
            let live_slot = title_dir
                .join("saves")
                .join(&user)
                .join(&scid)
                .join("Player~333dc56ddffd8ea0/v10/0");
            let live_old_slot = title_dir
                .join("saves")
                .join(&user)
                .join(&scid)
                .join("SARC0000~f3a9b4e1a0576c96/v1/0");
            let live_settings = title_dir
                .join("saves")
                .join(&user)
                .join(&scid)
                .join("SettingsProfileSettings~0b4e25fca06268d0/v3/0");
            write_file(&live_slot, "old progress");
            write_file(&live_old_slot, "old extra slot");
            write_file(&live_settings, "my display and audio settings");

            // Staged import-pending with new progress and foreign settings (which must NOT overwrite ours).
            let pending_saves = title_dir.join(PENDING).join("saves");
            let pending_settings = title_dir
                .join(PENDING)
                .join("saves")
                .join(&user)
                .join(&scid)
                .join("SettingsProfileSettings~0b4e25fca06268d0/v1/0");
            write_save(&pending_saves, PLAYER, 4, "imported progress");
            write_save(&pending_saves, SLOT_15, 1, "imported slot");
            write_file(&pending_settings, "foreign settings must be ignored");

            let msg = apply_pending_import(data_dir, title_id)
                .unwrap()
                .expect("expected pending import to be applied");
            assert!(msg.contains("saves"), "unexpected message: {msg}");

            // New save is live, old slots gone, SettingsProfileSettings* preserved, import-pending removed.
            assert_eq!(
                std::fs::read_to_string(
                    title_dir
                        .join("saves")
                        .join(&user)
                        .join(&scid)
                        .join("Player~333dc56ddffd8ea0/v4/0")
                )
                .unwrap(),
                "imported progress"
            );
            assert!(!live_slot.exists(), "old version should not linger");
            assert!(!live_old_slot.exists(), "old save container should be replaced");
            assert_eq!(
                std::fs::read_to_string(&live_settings).unwrap(),
                "my display and audio settings"
            );
            assert!(
                !title_dir.join(PENDING).exists(),
                "import-pending should be removed after applying"
            );

            // Atomic staging via stage_entries_atomically replaces existing pending cleanly
            // and leaves zero `.tmp-import-pending-*` leftovers behind.
            let staged_v1 = vec![(PathBuf::from("saves/slot/v1/0"), b"first".to_vec())];
            let p1 = stage_entries_atomically(&title_dir, &staged_v1, |_| Ok(())).unwrap();
            assert_eq!(std::fs::read(p1.join("saves/slot/v1/0")).unwrap(), b"first");
            let staged_v2 = vec![(PathBuf::from("saves/slot/v2/0"), b"second".to_vec())];
            let p2 = stage_entries_atomically(&title_dir, &staged_v2, |_| Ok(())).unwrap();
            assert!(!p2.join("saves/slot/v1/0").exists());
            assert_eq!(std::fs::read(p2.join("saves/slot/v2/0")).unwrap(), b"second");
            let leftover_staging = std::fs::read_dir(&title_dir)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with(".tmp-import-pending-"));
            assert!(!leftover_staging, "no leftover staging dirs allowed");

            // write_zip_file fails cleanly and leaves no `.new` temp file when destination is a dir.
            let bad_zip = title_dir.join("blocked.zip");
            std::fs::create_dir(&bad_zip).unwrap();
            assert!(write_zip_file(&bad_zip, &[("saves/a".to_owned(), b"x".to_vec())]).is_err());
            let leftover_zip_tmp = std::fs::read_dir(&title_dir)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().ends_with(".new"));
            assert!(!leftover_zip_tmp, "no leftover zip .new files allowed");

            // A backup zip of the previous save exists in save-backups/.
            let backups: Vec<PathBuf> = std::fs::read_dir(title_dir.join(BACKUPS))
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "zip"))
                .collect();
            assert_eq!(backups.len(), 1, "expected 1 backup zip: {backups:?}");
            let backup_bytes = std::fs::read(&backups[0]).unwrap();
            let backup_entries = read_zip_bytes(&backup_bytes).unwrap();
            assert!(
                backup_entries
                    .iter()
                    .any(|(k, v)| k.ends_with("Player~333dc56ddffd8ea0/v10/0")
                        && v == b"old progress"),
                "backup should contain replaced progress"
            );
            assert!(
                !backup_entries
                    .iter()
                    .any(|(k, _)| k.contains(SETTINGS_PREFIX)),
                "backup should not include SettingsProfileSettings"
            );

            // An import is applied once: with nothing new staged (the one the
            // staging checks above left is taken away), a start changes nothing.
            std::fs::remove_dir_all(&p2).unwrap();
            assert_eq!(apply_pending_import(data_dir, title_id), Ok(None));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;

    use xiaohu_game::settings::{BLOCK_SIZE, SETTINGS, Setting, Target, size_of};

    use super::{
        EXTRAS, ExtraOpt, LOD_KEY, LOD_WANT, Opt, Pick, QUEUED, State, TEST_STATE_LOCK,
        FrameMaker, STREAMLINE_MAKES_FRAMES, When,
        alt_enter_switched_state, apply_draw_scale, apply_draw_scale_with, applying, applying_with, asking, display_mode_fixed_by_env,
        env, env_values, env_with, file, get, legacy_ui_size, lod_governed, lod_hold, lod_say, lod_want_now, lod_want_now_with,
        lod_want_value, lod_want_value_with, menu, parse, put, render_scale, scaled_draw_value, state,
    };

    // Settings that rebuild the title's renderer wait for the next start on Intel cards alone,
    // and the reason shown has its sentence in the catalogues.
    #[test]
    fn a_change_that_rebuilds_the_renderer_waits_for_the_next_start_on_intel() {
        use super::{RESET_AT_START, ResetWait, reset_wait_for};
        assert_eq!(reset_wait_for(None, false), ResetWait::None);
        assert_eq!(reset_wait_for(None, true), ResetWait::Title);
        assert_eq!(reset_wait_for(Some(""), true), ResetWait::Title);
        assert_eq!(reset_wait_for(Some("0"), true), ResetWait::None);
        assert_eq!(reset_wait_for(Some(" on "), false), ResetWait::Title);
        assert_eq!(reset_wait_for(Some("ALL"), false), ResetWait::All);

        let target = |key: &str| SETTINGS.iter().find(|s| s.key == key).expect("the setting exists").target;
        for key in ["directional_shadow_quality", "sync_interval", "motion_blur"] {
            assert!(ResetWait::Title.holds(target(key)), "{key}");
            assert!(!ResetWait::None.holds(target(key)), "{key}");
        }
        for key in ["upscaler", "upscaler_mode"] {
            assert!(!ResetWait::Title.holds(target(key)), "{key}");
            assert!(ResetWait::All.holds(target(key)), "{key}");
        }
        let known = SETTINGS.iter().any(|s| s.when == super::When::Start(RESET_AT_START));
        assert!(known, "the sentence is the one of a setting in the table");
    }

    // Streamline makes frames with DLSS alone: another choice in the row counts at the next start.
    #[test]
    fn a_generator_chosen_while_streamline_makes_the_frames_waits_for_a_start() {
        let mut row = field_opt("frame_generator", None, None);
        assert_eq!(row.when_with(true, FrameMaker::Ours), When::Now);
        let waits = row.when_with(true, FrameMaker::Streamline);
        assert_eq!(waits, When::Start(STREAMLINE_MAKES_FRAMES));
        assert_ne!(file::when_localized(waits), file::when_localized(When::Now));
        // A start would change nothing where the player named Streamline: no restart is asked for.
        assert_eq!(row.when_with(true, FrameMaker::StreamlineAlways), When::Now);
        // The row of the count works with Streamline.
        assert_eq!(field_opt("frame_generation", None, None).when_with(true, FrameMaker::Streamline), When::Now);

        // FSR and MVFG wait; DLSS and the default are what runs.
        for (choice, pending) in [(None, false), (Some(0), false), (Some(1), true), (Some(2), true)] {
            row.wanted = choice;
            assert_eq!(row.pending_at(waits), pending, "{choice:?}");
            assert!(!row.pending_at(When::Now), "{choice:?}");
        }
    }

    #[test]
    fn a_saved_ultra_is_told_once_for_each_place_that_holds_it() {
        use super::{saved_retired_lines, victory_key_for_opt};
        use xiaohu_core::config::EnvSource::{EnvOrLauncher, SettingsFile};
        const KEY: &str = "global_illumination_quality";
        let name = victory_key_for_opt(KEY);
        assert_eq!(name, "XIAOHU_SETTING_GLOBAL_ILLUMINATION_QUALITY");
        let places = |file: Option<&str>, env| -> Vec<bool> {
            saved_retired_lines(KEY, &name, file, env)
                .iter()
                .map(|line| {
                    assert!(line.contains("read as `high`"), "{line}");
                    line.starts_with("settings: victory-settings.txt:")
                })
                .collect()
        };
        // The file's line, copied into the environment at the start.
        assert_eq!(places(Some("ultra"), Some(("ultra", SettingsFile))), [true]);
        assert_eq!(places(Some("ultra"), Some(("ultra", EnvOrLauncher))), [true, false]);
        assert_eq!(places(Some("medium"), Some(("3", EnvOrLauncher))), [false]);
        assert_eq!(places(None, Some(("ultra", EnvOrLauncher))), [false]);
        for (file, env) in [(None, None), (Some("high"), Some(("high", SettingsFile))), (Some(""), None)] {
            assert_eq!(places(file, env), Vec::<bool>::new());
        }
    }

    // The launcher and the environment hand `XIAOHU_SETTING_...` values to `parse` as they were saved.
    #[test]
    fn a_saved_ultra_global_illumination_is_read_as_high() {
        let find = |key: &str| SETTINGS.iter().find(|s| s.key == key).expect("the setting exists");
        let text = |key: &str, value: &str| {
            let s = find(key);
            parse(s, value).flatten().map(|i| s.choices[i].text)
        };
        for old in ["ultra", "ULTRA", "3", "high", "2"] {
            assert_eq!(text("global_illumination_quality", old), Some("high"), "{old}");
        }
        assert_eq!(text("global_illumination_quality", "medium"), Some("medium"));
        assert_eq!(parse(find("global_illumination_quality"), "default"), Some(None));
        assert_eq!(text("reflection_quality", "ultra"), Some("ultra"));
    }

    // The strength the layer uses where none is set is one the menu offers,
    // and the one it names as the default (kept off unless the player opts in).
    #[test]
    fn the_sharpening_left_unset_is_the_choice_the_menu_names() {
        let s = SETTINGS.iter().find(|s| s.key == "upscaler_sharpening").expect("sharpening setting exists");
        let named = s.target.layer_default().expect("a layer option names its default");
        let choice = s.choices.iter().find(|c| c.text == named).expect("the default is one of the choices");
        assert_eq!(choice.value, xiaohu_gpu::sharpen::DEFAULT);
        assert_eq!(xiaohu_gpu::sharpen::DEFAULT, 0.0, "default stays off (no sharpening)");
        assert!(s.choices.iter().any(|c| c.text == "off" && c.value == 0.0), "off stays a choice");
        assert!(s.choices.iter().any(|c| c.text == "0.2" && c.value == 0.2), "0.2 stays an opt-in choice");
    }

    // The stabiliser left unset is the mode the menu names as the default (off, opt-in),
    // and every choice reaches the mode of its name.
    #[test]
    fn the_stabiliser_left_unset_is_the_choice_the_menu_names() {
        use xiaohu_gpu::stabilise::Mode;
        let s = SETTINGS.iter().find(|s| s.key == "upscaler_stabilise").expect("stabiliser setting exists");
        let named = s.target.layer_default().expect("a layer option names its default");
        assert_eq!(named, Mode::DEFAULT.name());
        assert_eq!(Mode::DEFAULT, Mode::Off, "default stays off (opt-in)");
        assert_eq!(Mode::of_value(None), Mode::DEFAULT, "unset");
        let modes = [Mode::Off, Mode::Notch, Mode::Temporal, Mode::On, Mode::Strong];
        assert_eq!(s.choices.len(), modes.len(), "a choice for each mode, and no other");
        for mode in modes {
            let choice = s.choices.iter().find(|c| c.text == mode.name()).expect("each mode is a choice");
            assert_eq!(Mode::of_value(Some(choice.value)), mode, "{}", choice.text);
        }
        assert!(s.choices.iter().any(|c| c.text == named), "the default is one of the choices");
    }

    // The calmer reflections: taken by name or by the number the
    // variable took before there was a choice.
    #[test]
    fn the_calmer_reflections_take_their_modes_by_name_and_one_for_on() {
        use xiaohu_gpu::refl_calm::Mode;
        let s = SETTINGS.iter().find(|s| s.key == "reflection_calm").expect("the setting exists");
        assert_eq!(s.target.layer_default(), Some(Mode::DEFAULT.name()));
        assert_eq!(s.choices.len(), 3);
        for mode in [Mode::Off, Mode::On, Mode::Strong] {
            let choice = s.choices.iter().find(|c| c.text == mode.name()).expect("each mode is a choice");
            assert_eq!(Mode::of_value(Some(choice.value)), mode);
        }
        let in_env = |text: &str| {
            env_with(s, "XIAOHU_REFL_CALM", &|_| Some(text.to_owned()), &mut Vec::new()).map(|(_, v)| Mode::of_value(Some(v)))
        };
        for (text, want) in [("0", Mode::Off), ("off", Mode::Off), ("1", Mode::On), ("On", Mode::On), ("strong", Mode::Strong)] {
            assert_eq!(in_env(text), Some(want), "{text:?}");
        }
        assert_eq!(in_env("7"), None);
    }

    // settings.ini and XIAOHU_DLSS_STABILISE take the modes by name; a word or
    // number no choice has is refused (the file's line is ignored, the
    // default runs), never read as another mode.
    #[test]
    fn the_stabiliser_takes_its_modes_by_name_and_refuses_others() {
        use xiaohu_gpu::stabilise::Mode;
        let key = "upscaler_stabilise";
        let s = SETTINGS.iter().find(|s| s.key == key).expect("stabiliser setting exists");
        assert_eq!(s.env, Some("XIAOHU_DLSS_STABILISE"));
        let in_file = |text: &str| parse(s, text).map(|pick| Mode::of_value(pick.map(|i| s.choices[i].value)));
        let in_env = |text: &str| {
            env_with(s, "XIAOHU_DLSS_STABILISE", &|_| Some(text.to_owned()), &mut Vec::new())
                .map(|(_, v)| Mode::of_value(Some(v)))
        };
        for (text, want) in [
            ("off", Mode::Off),
            ("notch", Mode::Notch),
            ("Temporal", Mode::Temporal),
            (" on ", Mode::On),
            ("STRONG", Mode::Strong),
        ] {
            assert_eq!(in_env(text), Some(want), "variable {text:?}");
            assert_eq!(in_file(text.trim()), Some(want), "file {text:?}");
        }
        assert_eq!(in_file("default"), Some(Mode::DEFAULT), "the file's `default`");
        let via_alias = env_with(
            s,
            "XIAOHU_DLSS_STABILISE",
            &|name| (name == "VICTORY_DLSS_STABILISE").then(|| "strong".to_owned()),
            &mut Vec::new(),
        )
        .map(|(_, v)| Mode::of_value(Some(v)));
        assert_eq!(via_alias, Some(Mode::Strong), "VICTORY_DLSS_STABILISE alias fallback");
        for refused in ["show", "5", "mirrors"] {
            assert_eq!(in_file(refused), None, "file {refused:?}");
            assert_eq!(in_env(refused), None, "variable {refused:?}");
        }
    }

    #[test]
    #[cfg(windows)]
    fn ini_publication_retries_only_transient_locks_and_reuses_the_staged_file() {
        let path = std::env::temp_dir().join(format!("xiaohu-ini-retry-{}.ini", std::process::id()));
        for (code, failures, expected) in [(5, 1, 2), (32, 2, 3), (33, 8, 6), (183, 1, 1)] {
            let mut attempts = 0;
            let mut staged = None;
            let result = super::save_ini_with(&path, "ready", |temp, destination| {
                assert_eq!(staged.get_or_insert_with(|| temp.to_owned()), temp);
                assert_eq!(std::fs::read_to_string(temp).unwrap(), "ready");
                attempts += 1;
                if attempts <= failures {
                    return Err(std::io::Error::from_raw_os_error(code));
                }
                std::fs::rename(temp, destination)
            });
            assert_eq!(attempts, expected);
            assert!(!staged.unwrap().exists());
            if failures < expected {
                result.unwrap();
                std::fs::remove_file(&path).unwrap();
            } else {
                assert_eq!(result.unwrap_err().raw_os_error(), Some(code));
                assert!(!path.exists());
            }
        }
    }

    #[test]
    fn saving_settings_preserves_other_staged_writes_and_cleans_up_failures() {
        let root = std::env::temp_dir().join(format!("xiaohu-settings-staging-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("settings.ini");
        let staged = root.join("settings.ini.new");
        std::fs::write(&staged, "another writer").unwrap();
        super::save(&path, "first").unwrap();
        super::save(&path, "second").unwrap();
        let other = std::fs::read_to_string(&staged).ok();
        let contents = std::fs::read_to_string(&path).unwrap();
        let blocked = root.join("blocked.ini");
        std::fs::create_dir(&blocked).unwrap();
        let error = super::save(&blocked, "ignored");
        let entries = std::fs::read_dir(&root).unwrap().count();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(other.as_deref(), Some("another writer"));
        assert_eq!(contents, "second");
        assert!(error.is_err());
        assert_eq!(entries, 3);
    }

    #[test]
    fn unloaded_settings_file_refuses_to_overwrite_existing_file_on_disk() {
        let root = std::env::temp_dir().join(format!(
            "xiaohu-settings-unloaded-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("settings.ini");
        std::fs::write(&path, "[picture]\nresolution = 2560x1440\n; keep me\n").unwrap();

        // Simulate startup when `settings.ini` existed but was locked/unreadable.
        let mut unloaded = file::File::unloaded();
        unloaded.set("upscaler", "dlss", xiaohu_game::settings::Page::Picture);
        let err = super::save_file(&path, &mut unloaded);
        assert!(err.is_err(), "unloaded file must refuse to clobber existing settings.ini");
        assert!(!unloaded.can_replace());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[picture]\nresolution = 2560x1440\n; keep me\n"
        );

        // When no file exists on disk, publishing an unloaded file succeeds and enables replace.
        let fresh = root.join("fresh.ini");
        super::save_file(&fresh, &mut unloaded).unwrap();
        assert!(unloaded.can_replace());
        assert!(std::fs::read_to_string(&fresh).unwrap().contains("upscaler = dlss"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_render_scale_left_to_the_title_reads_as_the_console_default() {
        let scale = SETTINGS.iter().find(|s| s.key == "scaling_mode").expect("render scale setting exists");
        // The title's block holds 1/1, but its own upscaler renders at 2/3,
        // and on Series X resolves at 2/3 too: not the same as picking 2/3.
        let opt = Opt { def: scale, wanted: None, running: None, running_env: None, queued: None, title: Some(0.0), env: None, source: super::Source::Default };
        assert_eq!(opt.text(None), "title (console default)");
        assert_eq!(opt.title_in_effect(), scale.choices.iter().find(|c| c.text == "2/3").map(|c| c.value));
        let other = SETTINGS.iter().find(|s| s.key == "taa").expect("taa setting exists");
        let opt = Opt { def: other, wanted: None, running: None, running_env: None, queued: None, title: Some(2.0), env: None, source: super::Source::Default };
        assert_eq!(opt.text(None), "title (2)");
    }

    #[test]
    fn a_saved_render_scale_asks_for_nothing_while_the_title_keeps_its_own() {
        let saved = |key: &str| {
            let def = SETTINGS.iter().find(|s| s.key == key).expect("the setting exists");
            Opt { def, wanted: Some(0), running: Some(0), running_env: None, queued: None, title: None, env: None, source: super::Source::Default }
        };
        assert!(!xiaohu_gpu::dlss::own_sizes_active(), "nothing in this crate places them");
        assert_eq!(saved("scaling_mode").written(), None);
        let taa = saved("taa");
        assert_eq!(taa.written(), Some(taa.def.choices[0].value));
    }

    #[test]
    fn every_render_scale_choice_is_its_fraction() {
        let scale = SETTINGS.iter().find(|s| s.key == "scaling_mode").expect("render scale setting exists");
        assert_eq!(render_scale(scale, None), None);
        assert_eq!(render_scale(scale, Some(0.0)), Some((1, 1)));
        assert_eq!(render_scale(scale, Some(1.0)), Some((1, 2)));
        assert_eq!(render_scale(scale, Some(2.0)), Some((2, 3)));
        for c in scale.choices {
            let (n, d) = render_scale(scale, Some(c.value)).unwrap_or_else(|| panic!("{} is a fraction", c.text));
            assert!(n > 0 && n <= d, "{}", c.text);
        }
    }

    #[test]
    fn output_size_parses_exact_and_shorthand_presets() {
        let res = SETTINGS
            .iter()
            .find(|s| matches!(s.target, Target::OutputSize { .. }))
            .expect("resolution setting exists");
        let parsed_dims = |raw: &str| {
            parse(res, raw)
                .flatten()
                .map(|idx| size_of(res.choices[idx].value))
        };
        assert_eq!(parsed_dims("2560x1440"), Some((2560, 1440)));
        assert_eq!(parsed_dims("1440p"), Some((2560, 1440)));
        assert_eq!(parsed_dims("1080P"), Some((1920, 1080)));
        assert_eq!(parsed_dims("936p"), Some((1664, 936)));
        assert_eq!(parsed_dims("720p"), Some((1280, 720)));
        assert_eq!(parsed_dims("4k"), Some((3840, 2160)));
        assert_eq!(parsed_dims("2160p"), Some((3840, 2160)));
        assert_eq!(parse(res, "default"), Some(None));
        assert_eq!(parse(res, "800x600"), None);
    }

    #[test]
    fn legacy_ui_size_only_uses_active_virtual_hud() {
        assert_eq!(legacy_ui_size(None), (3840, 2160));
        assert_eq!(legacy_ui_size(Some((5160, 2160))), (5160, 2160));
    }
    /// The hold writes only when the title's value differs from what was
    /// asked for: a correction says its line once, an equal value and a run
    /// with nothing asked for are silent, and the log stops at sixteen.
    #[test]
    fn the_load_governors_part_of_the_lod_comes_off_and_goes_back_whole() {
        let bits = |v: f32| v.to_bits();
        // Off and untouched: only what the option asks for.
        assert_eq!(lod_governed(0, 1.0, 0, bits(1.0)), (0, 0));
        assert_eq!(lod_governed(bits(1.5), 1.0, 0, bits(1.0)), (bits(1.5), 0));
        // The title's own value: kept at the first step, never taken from our
        // own writing, and put back once.
        let (want, own) = lod_governed(0, 0.5, 0, bits(1.0));
        assert_eq!((want, own), (bits(0.5), bits(1.0)));
        assert_eq!(lod_governed(0, 0.25, own, want), (bits(0.25), bits(1.0)));
        assert_eq!(lod_governed(0, 1.0, own, bits(0.25)), (bits(1.0), 0));
        // With an option asked for, and that taken back while it is governed.
        let (want, own) = lod_governed(bits(2.0), 0.5, 0, bits(2.0));
        assert_eq!((want, own), (bits(1.0), bits(1.0)));
        assert_eq!(lod_governed(0, 0.5, own, want), (bits(0.5), bits(1.0)));
        assert_eq!(lod_governed(bits(2.0), 1.0, own, bits(1.0)), (bits(2.0), 0));
        // A title that has not started its LOD is left alone.
        assert_eq!(lod_governed(0, 0.5, 0, 0), (0, 0));
        assert_eq!(lod_governed(0, 0.5, 0, bits(f32::NAN)), (0, 0));
    }

    #[test]
    fn a_governed_scale_goes_home_without_a_frame_of_the_title() {
        let bits = f32::to_bits;
        for (want, title, home) in [(0.0f32, 1.0f32, 1.0f32), (2.0, 2.0, 2.0)] {
            let want = if want == 0.0 { 0 } else { bits(want) };
            let (governed, own) = super::lod_governed(want, 0.76, 0, bits(title));
            let mut cell = governed;
            let at = std::ptr::addr_of_mut!(cell);
            let kept = std::sync::atomic::AtomicU32::new(own);
            super::lod_home(&kept, want, at as usize);
            // SAFETY: the cell of this test.
            assert_eq!(f32::from_bits(unsafe { at.read_volatile() }), home);
            assert_eq!(kept.load(Ordering::Relaxed), 0);
            // Nothing of ours there any more: what the title writes stays.
            // SAFETY: as above.
            unsafe { at.write_volatile(bits(0.5)) };
            super::lod_home(&kept, want, at as usize);
            // SAFETY: as above.
            assert_eq!(unsafe { at.read_volatile() }, bits(0.5));
        }
    }

    #[test]
    fn the_lod_hold_corrects_only_a_differing_value_and_says_it_sixteen_times() {
        let mut cell = 1.0f32.to_bits();
        let at = std::ptr::addr_of_mut!(cell) as usize;
        let read = || unsafe { (at as *const u32).read_volatile() };
        // The title's LOD start-up stored 1.0: the asked 2.0 goes back, once.
        assert_eq!(lod_hold(2.0f32.to_bits(), at), Some(1.0f32.to_bits()));
        assert_eq!(f32::from_bits(read()), 2.0);
        // Already the asked value: nothing written, nothing said.
        assert_eq!(lod_hold(2.0f32.to_bits(), at), None);
        // Nothing asked for: the title's own value stays as it is.
        assert_eq!(lod_hold(0, at), None);
        assert_eq!(f32::from_bits(read()), 2.0);
        // No global installed yet: nothing.
        assert_eq!(lod_hold(2.0f32.to_bits(), 0), None);
        let said = std::sync::atomic::AtomicU8::new(0);
        for i in 0..16 {
            assert!(lod_say(&said), "line {i}");
        }
        assert_eq!(said.load(Ordering::Relaxed), 16);
        assert!(!lod_say(&said), "sixteen lines a run");
        assert_eq!(said.load(Ordering::Relaxed), 16);
    }

    /// The line of the title's own values: `key=value`, in order, split on
    /// `", "`.
    #[test]
    fn title_values_line_lists_every_pair_in_order() {
        let pairs = [
            ("taa", "high".to_owned()),
            ("resolution", "2560x1440".to_owned()),
            ("upscaler", "ultra performance".to_owned()),
        ];
        assert_eq!(
            super::title_values_line(&pairs),
            "settings       the title's own values: taa=high, resolution=2560x1440, upscaler=ultra performance"
        );
        assert!(super::title_values_line(&[]).ends_with("values: "));
    }

    #[test]
    fn a_chosen_4k_is_told_apart_from_the_default() {
        let _state_lock = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let def = SETTINGS
            .iter()
            .find(|s| matches!(s.target, Target::OutputSize { .. }))
            .expect("resolution setting exists");
        let requested = |text: &str| {
            let running = parse(def, text).expect("a value of the row");
            *state() = Some(State {
                path: PathBuf::new(),
                file: file::File::parse(""),
                opts: vec![Opt {
                    def,
                    wanted: running,
                    running,
                    running_env: None,
                    queued: None,
                    title: None,
                    env: None,
                    source: super::Source::Default,
                }],
                extras: Vec::new(),
                unknown_keys: Vec::new(),
                menu: menu::Menu::default(),
                manager: None,
                live: false,
                applied: false,
            });
            let size = super::requested_resolution();
            state().take();
            size
        };
        assert_eq!(requested("default"), None);
        assert_eq!(requested("3840x2160"), Some((3840, 2160)));
    }

    #[test]
    fn applying_turns_the_interface_plane_on_at_4k_only_when_asked() {
        let _state_lock = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let apply = |asked: bool| {
            super::INTERFACE_PLANE_AT_4K.store(asked, Ordering::Relaxed);
            *state() = Some(State {
                path: PathBuf::new(),
                file: file::File::parse(""),
                opts: Vec::new(),
                extras: Vec::new(),
                unknown_keys: Vec::new(),
                menu: menu::Menu::default(),
                manager: None,
                live: false,
                applied: false,
            });
            let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
            let block = copy.as_mut_ptr().cast::<u8>();
            // SAFETY: our copy, BLOCK_SIZE bytes, on this thread only.
            let plane = unsafe {
                applying(block);
                let word = |at| super::read(block, at, xiaohu_game::settings::Kind::U32) as u32;
                (block.add(0x638).read(), word(0x63C), word(0x640))
            };
            super::INTERFACE_PLANE_AT_4K.store(false, Ordering::Relaxed);
            state().take();
            plane
        };
        assert_eq!(apply(false), (0, 0, 0));
        assert_eq!(apply(true), (1, 3840, 2160));
    }

    /// The title's first [`applying`] of a block holding its own `taa`:
    /// with `taa` at default the block keeps the title's value (nothing of
    /// ours goes in); an explicit 0, 1 or 2 is written over it. Either way
    /// the title's value is read first.
    #[test]
    fn taa_at_default_leaves_the_titles_value_untouched() {
        let _state_lock = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let taa = SETTINGS
            .iter()
            .find(|s| s.key == "taa")
            .expect("setting exists");
        let values: Vec<f64> = taa.choices.iter().map(|c| c.value).collect();
        assert_eq!(values, [0.0, 1.0, 2.0]);
        // Non-zero title value (`1` or `2` depending on profile).
        const TITLE: f64 = 2.0;
        // With `taa` at `pick`: the block's `taa` after the apply, and the
        // title's value as read.
        let apply = |pick: Pick| {
            *state() = Some(State {
                path: PathBuf::new(),
                file: file::File::parse(""),
                opts: vec![Opt {
                    def: taa,
                    wanted: pick,
                    running: pick,
                    running_env: None,
                    queued: None,
                    title: None,
                    env: None,
                    source: super::Source::Default,
                }],
                extras: Vec::new(),
                unknown_keys: Vec::new(),
                menu: menu::Menu::default(),
                manager: None,
                live: false,
                applied: false,
            });
            let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
            let block = copy.as_mut_ptr().cast::<u8>();
            // SAFETY: our copy, BLOCK_SIZE bytes, on this thread only.
            let after = unsafe {
                put(block, taa.target, TITLE);
                applying(block);
                get(block, taa.target)
            };
            let title = state().take().and_then(|s| s.opts[0].title);
            (after, title)
        };
        assert_eq!(apply(None), (Some(TITLE), Some(TITLE)));
        for (i, c) in taa.choices.iter().enumerate() {
            assert_eq!(apply(Some(i)), (Some(c.value), Some(TITLE)), "taa {}", c.text);
        }
    }

    #[test]
    fn alt_enter_keeps_the_display_mode_for_the_next_start() {
        if display_mode_fixed_by_env() {
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "xiaohu-settings-alt-enter-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let path = dir.join("settings.ini");
        let extras: Vec<ExtraOpt> = EXTRAS
            .iter()
            .map(|def| ExtraOpt {
                def,
                wanted: def.default_idx,
                running: def.default_idx,
                env_fixed: None,
                source: super::Source::Default,
            })
            .collect();
        let mut s = State {
            path: path.clone(),
            file: file::File::parse(""),
            opts: Vec::new(),
            extras,
            unknown_keys: Vec::new(),
            menu: menu::Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        // Out of a window left by an older version (no choice of the row's) into the filled screen.
        alt_enter_switched_state(&mut s, AUTOMATIC, false);
        let after_old = s.file.get("display_mode").map(str::to_owned);
        alt_enter_switched_state(&mut s, FULL_SCREEN, false);
        let after_on = s.file.get("display_mode").map(str::to_owned);
        let file_on = std::fs::read_to_string(&path).unwrap_or_default();
        alt_enter_switched_state(&mut s, FULL_SCREEN, false);
        let after_again = s.file.get("display_mode").map(str::to_owned);
        alt_enter_switched_state(&mut s, WINDOW, false);
        let after_off = s.file.get("display_mode").map(str::to_owned);
        let file_off = std::fs::read_to_string(&path).unwrap_or_default();
        alt_enter_switched_state(&mut s, AUTOMATIC, false);
        let after_automatic = s.file.get("display_mode").map(str::to_owned);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(after_old.as_deref(), Some("automatic"));
        assert_eq!(after_on.as_deref(), Some("borderless"));
        assert!(file_on.contains("display_mode = borderless"), "{file_on:?}");
        assert_eq!(after_again.as_deref(), Some("borderless"));
        // A window gone back to is a choice, and is written as one.
        assert_eq!(after_off.as_deref(), Some("windowed"));
        assert!(file_off.contains("display_mode = windowed"), "{file_off:?}");
        assert_eq!(after_automatic.as_deref(), Some("automatic"));
    }

    const AUTOMATIC: usize = super::window_idx(xiaohu_gpu::WindowChoice::Automatic);
    const WINDOW: usize = super::window_idx(xiaohu_gpu::WindowChoice::Window);
    const FULL_SCREEN: usize = super::window_idx(xiaohu_gpu::WindowChoice::FullScreen);

    /// Every way the files of an older version can say "Window", and what is not one.
    #[test]
    fn a_window_chosen_in_an_older_version_is_told_from_no_choice() {
        let file = |lines: &[(&str, &str)]| -> Vec<(String, String)> {
            lines.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect()
        };
        let old = |ini: Option<&str>, lines: &[(&str, &str)]| super::window_of_old(ini, &file(lines));
        // Never touched, with other settings saved.
        assert!(!old(None, &[]));
        assert!(!old(None, &[("XIAOHU_VSYNC", ""), ("VICTORY_HW_RT", "1")]));
        // The launcher and Alt+Enter left the empty line; the menu left `windowed` in settings.ini as well.
        assert!(old(None, &[("XIAOHU_DISPLAY_MODE", "")]));
        assert!(old(None, &[("XIAOHU_DISPLAY_MODE", " "), ("VICTORY_DISPLAY_MODE", "")]));
        assert!(old(Some("windowed"), &[("XIAOHU_DISPLAY_MODE", "")]));
        assert!(old(Some("windowed"), &[]));
        // Of a name written twice the last line counts.
        assert!(old(None, &[("XIAOHU_DISPLAY_MODE", "borderless"), ("XIAOHU_DISPLAY_MODE", "")]));
        assert!(!old(None, &[("XIAOHU_DISPLAY_MODE", ""), ("XIAOHU_DISPLAY_MODE", "borderless")]));
        // A mode by name is what it says, in whichever line.
        for word in ["windowed", "borderless", "automatic"] {
            assert!(!old(Some("windowed"), &[("XIAOHU_DISPLAY_MODE", word)]), "{word}");
            assert!(!old(None, &[("XIAOHU_DISPLAY_MODE", ""), ("VICTORY_DISPLAY_MODE", word)]), "{word}");
        }
        assert!(!old(Some("borderless"), &[]));
        assert!(!old(Some("automatic"), &[]));
    }

    #[test]
    fn the_window_row_names_all_three_and_reads_the_old_words() {
        let def = EXTRAS.iter().find(|e| e.key == "display_mode").unwrap();
        assert_eq!(def.default_idx, AUTOMATIC);
        assert_eq!([def.choices[AUTOMATIC].0, def.choices[WINDOW].0, def.choices[FULL_SCREEN].0], ["automatic", "windowed", "borderless"]);
        // Each is written with a word: an empty line is what older versions left.
        assert!(def.choices.iter().all(|c| !c.1.is_empty()));
        for (word, idx) in [
            ("automatic", AUTOMATIC),
            ("Auto", AUTOMATIC),
            ("windowed", WINDOW),
            ("window", WINDOW),
            ("borderless", FULL_SCREEN),
            ("fullscreen", FULL_SCREEN),
            ("exclusive", FULL_SCREEN),
        ] {
            assert_eq!(super::parse_extra(def, word), Some(idx), "{word}");
        }
        assert_eq!(super::parse_extra(def, ""), None);
        for idx in [AUTOMATIC, WINDOW, FULL_SCREEN] {
            assert_eq!(super::window_idx(super::window_choice_of(idx)), idx);
        }
    }

    /// The player is told once that the screen is filled, and never when they have chosen.
    #[test]
    fn automatic_is_written_down_once_and_never_over_a_choice() {
        let dir = std::env::temp_dir().join(format!("xiaohu-settings-window-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let with = |wanted: usize, source: super::Source| State {
            path: dir.join("settings.ini"),
            file: file::File::parse(""),
            opts: Vec::new(),
            extras: EXTRAS
                .iter()
                .filter(|def| def.key == "display_mode")
                .map(|def| ExtraOpt { def, wanted, running: wanted, env_fixed: None, source })
                .collect(),
            unknown_keys: Vec::new(),
            menu: menu::Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        let mut never = with(AUTOMATIC, super::Source::Default);
        let first = super::keep_automatic(&mut never, false);
        let kept = never.file.get("display_mode").map(str::to_owned);
        let second = super::keep_automatic(&mut never, false);
        let mut window = with(WINDOW, super::Source::AltEnter);
        let over_a_window = super::keep_automatic(&mut window, false);
        let mut chosen = with(AUTOMATIC, super::Source::F1Menu);
        let over_automatic = super::keep_automatic(&mut chosen, false);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(first && !second);
        assert_eq!(kept.as_deref(), Some("automatic"));
        assert!(!over_a_window && !over_automatic);
        assert_eq!(window.file.get("display_mode"), None);
    }

    /// `upscaler_mode` read from a variable of its own, so no other test
    /// or the user's environment can race it.
    fn scale_from_env(value: &str) -> Option<(String, f64)> {
        const VAR: &str = "XIAOHU_TEST_663_UPSCALER_SCALE";
        let def = SETTINGS
            .iter()
            .find(|s| s.target == Target::UpscalerScale)
            .unwrap();
        let s = Setting {
            env: Some(VAR),
            ..*def
        };
        // SAFETY: only this test reads or writes this variable.
        unsafe { std::env::set_var(VAR, value) };
        let got = env(&s, &mut Vec::new());
        // SAFETY: as above.
        unsafe { std::env::remove_var(VAR) };
        got
    }

    #[test]
    fn upscaler_scale_env_takes_the_choice_names() {
        assert_eq!(scale_from_env("native"), Some(("native".to_owned(), 1.0)));
        assert_eq!(scale_from_env("DLAA"), Some(("DLAA".to_owned(), 1.0)));
        for alias in ["ultra quality", "ultra_quality", "ultra-quality", "ultraquality", " Ultra Quality "] {
            assert_eq!(
                scale_from_env(alias),
                Some((alias.trim().to_owned(), 0.77)),
                "{alias}"
            );
        }
        assert_eq!(
            scale_from_env("quality"),
            Some(("quality".to_owned(), 2.0 / 3.0))
        );
        assert_eq!(
            scale_from_env(" Ultra Performance "),
            Some(("Ultra Performance".to_owned(), 1.0 / 3.0))
        );
        assert_eq!(
            scale_from_env("ultra-performance"),
            Some(("ultra-performance".to_owned(), 1.0 / 3.0))
        );
        assert_eq!(scale_from_env("BALANCED"), Some(("BALANCED".to_owned(), 0.58)));
        // A number still works, in range only.
        assert_eq!(scale_from_env("0.75"), Some(("0.75".to_owned(), 0.75)));
        assert_eq!(scale_from_env("1.0"), Some(("1.0".to_owned(), 1.0)));
        assert_eq!(scale_from_env("0.2"), None);
        assert_eq!(scale_from_env("junk"), None);
    }

    #[test]
    fn frame_rate_env_refuses_absurdly_low_caps() {
        const VAR: &str = "XIAOHU_TEST_FPS3_FRAME_RATE";
        let def = SETTINGS.iter().find(|s| s.key == "frame_rate").unwrap();
        let s = Setting { env: Some(VAR), ..*def };
        let read = |value: &str| {
            // SAFETY: only this test reads or writes this variable.
            unsafe { std::env::set_var(VAR, value) };
            let got = env(&s, &mut Vec::new());
            // SAFETY: as above.
            unsafe { std::env::remove_var(VAR) };
            got
        };
        assert_eq!(read("3"), None);
        assert_eq!(read("9"), None);
        assert_eq!(read("10"), Some(("10".to_owned(), 10.0)));
        assert_eq!(read("30"), Some(("30".to_owned(), 30.0)));
        assert_eq!(read("uncapped"), Some(("uncapped".to_owned(), 1000.0)));
        assert_eq!(read("0"), Some(("0".to_owned(), 1000.0)));
        assert_eq!(read("1000"), Some(("1000".to_owned(), 1000.0)));
        assert_eq!(read("1001"), None);
        // Whatever the environment may ask for is a place on the menu's bar.
        for n in 10..=1000 {
            let (_, v) = read(&n.to_string()).unwrap();
            assert!(def.choices.iter().any(|c| c.value == v), "{n}");
        }
    }

    #[test]
    fn a_frame_rate_of_the_settings_file_is_any_whole_number_of_ten_or_more() {
        let def = SETTINGS.iter().find(|s| s.key == "frame_rate").unwrap();
        let read = |text: &str| parse(def, text).map(|pick| pick.map(|i| def.choices[i].text));
        for old in ["15", "20", "25", "30", "40", "60", "90", "120", "uncapped"] {
            assert_eq!(read(old), Some(Some(old)));
        }
        assert_eq!(read("Default"), Some(None));
        assert_eq!(read("Uncapped"), Some(Some("uncapped")));
        assert_eq!(read("1000"), Some(Some("uncapped")));
        for new in ["10", "47", "97", "144", "999"] {
            assert_eq!(read(new), Some(Some(new)));
        }
        for refused in ["0", "3", "9", "1001", "-60", "59.94", "fast", ""] {
            assert_eq!(read(refused), None, "{refused}");
        }
        assert_eq!(file::values(def), "default, a whole number from 10 to 999, uncapped");
        // The title is told the number itself, and 59 for no cap, as before.
        assert_eq!(super::effective_title_value("frame_rate", 47.0, false, false), 47.0);
        assert_eq!(super::effective_title_value("frame_rate", 1000.0, false, false), 59.0);
    }

    #[test]
    fn ray_tracing_menu_round_trip_on_rtx50_and_display_labels() {
        use super::{layer_value_in, ray_tracing_display, resolve_ray_tracing_menu_idx};
        use xiaohu_gpu::hwrt_policy::{
            HwRtInputs, HwRtSource, NVIDIA_VENDOR_ID, RTX50_DEFAULT_MIN_VRAM_MB, decide,
        };

        let rtx50 = |ini: Option<&str>, vic: Option<&str>, x: Option<&str>| {
            decide(&HwRtInputs {
                xiaohu_hw_rt: x,
                victory_hw_rt: vic,
                ini_ray_tracing: ini,
                vendor_id: Some(NVIDIA_VENDOR_ID),
                device_id: Some(0x2F04),
                adapter_name: Some("NVIDIA GeForce RTX 5070"),
                vram_mb: Some(12_010),
                min_vram_mb: RTX50_DEFAULT_MIN_VRAM_MB,
                ..Default::default()
            })
        };

        let def = EXTRAS.iter().find(|e| e.key == "ray_tracing").unwrap();
        assert_eq!(def.choices, &[("default", "", "default"), ("off", "0", "off"), ("on", "1", "on")]);

        // 1. Fresh start with no settings files: on by default on RTX 50.
        let mut ini_file = file::File::parse("");
        let idx0 = resolve_ray_tracing_menu_idx(ini_file.get("ray_tracing"), None, None);
        assert_eq!(idx0, 0);
        let d0 = rtx50(ini_file.get("ray_tracing"), None, None);
        assert!(d0.enabled);
        assert_eq!(d0.source, HwRtSource::DefaultOnRtx50);
        assert_eq!(ray_tracing_display(idx0, d0.card_default_on), "On (default)");

        // 2. Player turns Ray Tracing OFF in F1 menu (choice index 1 -> ini="off", victory="0").
        let (ini_off, vic_off, _) = def.choices[1];
        ini_file.set_in_section(def.key, ini_off, "xiaohu");
        let saved_ini = ini_file.text();
        assert_eq!(layer_value_in(&saved_ini, "ray_tracing").as_deref(), Some("off"));
        assert_eq!(vic_off, "0");

        // 3. Next start (both via launcher victory-settings.txt AND direct start reading settings.ini): stays OFF.
        let d_off_launcher = rtx50(layer_value_in(&saved_ini, "ray_tracing").as_deref(), Some(vic_off), None);
        assert!(!d_off_launcher.enabled);
        assert_eq!(d_off_launcher.source, HwRtSource::ExplicitEnv);
        let d_off_direct = rtx50(layer_value_in(&saved_ini, "ray_tracing").as_deref(), None, None);
        assert!(!d_off_direct.enabled);
        assert_eq!(d_off_direct.source, HwRtSource::ExplicitIni);
        let idx1 = resolve_ray_tracing_menu_idx(
            layer_value_in(&saved_ini, "ray_tracing").as_deref(),
            Some(vic_off),
            None,
        );
        assert_eq!(idx1, 1);
        assert_eq!(ray_tracing_display(idx1, d_off_launcher.card_default_on), "Off (chosen)");

        // 4. Player sets Ray Tracing back to "default" in F1 menu (choice index 0 -> ini="default", victory="").
        let (ini_def, vic_def, _) = def.choices[0];
        ini_file.set_in_section(def.key, ini_def, "xiaohu");
        let saved_ini_def = ini_file.text();
        assert_eq!(layer_value_in(&saved_ini_def, "ray_tracing").as_deref(), Some("default"));
        assert_eq!(vic_def, "");

        // 5. Next start: back ON by default on RTX 50!
        let d_def_launcher = rtx50(
            layer_value_in(&saved_ini_def, "ray_tracing").as_deref(),
            Some(vic_def),
            None,
        );
        assert!(d_def_launcher.enabled);
        assert_eq!(d_def_launcher.source, HwRtSource::DefaultOnRtx50);
        let d_def_direct = rtx50(layer_value_in(&saved_ini_def, "ray_tracing").as_deref(), None, None);
        assert!(d_def_direct.enabled);
        assert_eq!(d_def_direct.source, HwRtSource::DefaultOnRtx50);
        let idx2 = resolve_ray_tracing_menu_idx(
            layer_value_in(&saved_ini_def, "ray_tracing").as_deref(),
            Some(vic_def),
            None,
        );
        assert_eq!(idx2, 0);
        assert_eq!(ray_tracing_display(idx2, d_def_launcher.card_default_on), "On (default)");
        assert_eq!(ray_tracing_display(0, false), "Off (default)");
        assert_eq!(ray_tracing_display(2, false), "On (chosen)");
    }

    #[test]
    fn antilag2_env_parsing_and_settings_ini_round_trip() {
        const VAR: &str = "XIAOHU_TEST_ANTILAG2_ENV";
        let def = SETTINGS
            .iter()
            .find(|s| s.key == "antilag2")
            .expect("antilag2 setting exists");
        assert_eq!(def.label, "Radeon Anti-Lag 2");
        assert_eq!(def.target, Target::AntiLag2);
        assert_eq!(def.target.layer_default(), Some("off"));
        assert_eq!(def.env, Some("XIAOHU_ANTILAG2"));

        let s = Setting { env: Some(VAR), ..*def };
        for (raw, want) in [
            ("1", Some(1.0)),
            ("on", Some(1.0)),
            ("TRUE", Some(1.0)),
            ("yes", Some(1.0)),
            ("0", Some(0.0)),
            ("off", Some(0.0)),
            (" OFF ", Some(0.0)),
            ("false", Some(0.0)),
            ("no", Some(0.0)),
            (" yes\t", Some(1.0)),
            ("", None),
            ("2", None),
            ("maybe", None),
            ("0.5", None),
            ("bogus", None),
        ] {
            // SAFETY: only this test reads or writes `VAR`.
            unsafe { std::env::set_var(VAR, raw) };
            let got = env(&s, &mut Vec::new()).map(|(_, v)| v);
            // SAFETY: as above.
            unsafe { std::env::remove_var(VAR) };
            assert_eq!(got, want, "raw={raw:?}");
        }

        // Round-trip in settings.ini: default -> on -> off -> default.
        let mut f = file::File::parse("[picture]\nreflex = on\n");
        assert_eq!(f.get("antilag2"), None);
        f.set("antilag2", "on", def.page);
        let text_on = f.text();
        let reparsed_on = file::File::parse(&text_on);
        assert_eq!(reparsed_on.get("antilag2"), Some("on"));
        assert_eq!(parse(def, reparsed_on.get("antilag2").unwrap()), Some(Some(1)));

        f.set("antilag2", "off", def.page);
        let text_off = f.text();
        let reparsed_off = file::File::parse(&text_off);
        assert_eq!(reparsed_off.get("antilag2"), Some("off"));
        assert_eq!(parse(def, reparsed_off.get("antilag2").unwrap()), Some(Some(0)));

        // Env value wins over settings.ini just like other rows (`Opt::written`).
        let opt_env_wins = Opt {
            def,
            wanted: Some(0),
            running: Some(0),
            running_env: None,
            queued: None,
            title: None,
            env: Some(("1".to_owned(), 1.0)),
            source: super::Source::Default,
        };
        assert_eq!(opt_env_wins.written(), Some(1.0));
        let opt_env_off_wins = Opt {
            def,
            wanted: Some(1),
            running: Some(1),
            running_env: None,
            queued: None,
            title: None,
            env: Some(("0".to_owned(), 0.0)),
            source: super::Source::Default,
        };
        assert_eq!(opt_env_off_wins.written(), Some(0.0));
    }

    #[test]
    fn the_antilag2_rejected_value_hint_lists_every_accepted_word() {
        let s = SETTINGS
            .iter()
            .find(|s| s.key == "antilag2")
            .expect("antilag2 setting exists");
        let hint = super::env_values(s);
        for word in ["on", "off", "1", "0", "true", "false", "yes", "no"] {
            assert!(hint.contains(word), "hint {hint:?} is missing {word:?}");
        }
    }

    #[test]
    #[should_panic(expected = "relative path")]
    fn save_refuses_relative_settings_ini_in_tests() {
        let _ = super::save(std::path::Path::new("settings.ini"), "[picture]\n");
    }

    #[test]
    #[should_panic(expected = "real user profile")]
    fn save_refuses_real_profile_settings_ini_in_tests() {
        if let Some(real) = xiaohu_core::test_home::real_user_victory_dir() {
            let _ = super::save(&real.join("data").join("7952987A").join("settings.ini"), "");
        } else {
            panic!("real user profile");
        }
    }

    #[test]
    fn vsync_setting_parses_defaults_and_writes_victory_txt() {
        let def = SETTINGS.iter().find(|s| s.key == "vsync").expect("vsync setting");
        assert_eq!(def.label, "V-Sync (no tearing)");
        assert_eq!(def.target, Target::Vsync);
        assert_eq!(def.target.layer_default(), Some("off"));
        assert!(matches!(def.when, super::When::Start(_)));
        assert_eq!(def.env, Some("XIAOHU_VSYNC"));
        assert_eq!(parse(def, "default"), Some(None));
        assert_eq!(parse(def, "off"), Some(Some(0)));
        assert_eq!(parse(def, "on"), Some(Some(1)));
        assert_eq!(parse(def, "0"), Some(Some(0)));
        assert_eq!(parse(def, "1"), Some(Some(1)));
        assert_eq!(parse(def, "bogus"), None);

        assert_eq!(super::victory_key_for_opt("vsync"), "XIAOHU_VSYNC");
        assert_eq!(
            super::victory_writes_for_opt("vsync", None),
            vec![("XIAOHU_VSYNC".to_owned(), String::new())]
        );
        assert_eq!(
            super::victory_writes_for_opt("vsync", Some("off")),
            vec![("XIAOHU_VSYNC".to_owned(), "0".to_owned())]
        );
        assert_eq!(
            super::victory_writes_for_opt("vsync", Some("on")),
            vec![("XIAOHU_VSYNC".to_owned(), "1".to_owned())]
        );

        let default_ini = file::default_text();
        assert!(default_ini.contains("vsync = default"), "{default_ini}");
    }

    #[test]
    fn mfg_unlocker_setting_parses_defaults_and_writes_victory_txt() {
        let def = SETTINGS
            .iter()
            .find(|s| s.key == "mfg_unlocker")
            .expect("mfg_unlocker setting");
        assert_eq!(def.label, "MFG Unlocker: DLSS frame generation on RTX 20/30, 3x/4x on RTX 40 (beta)");
        assert_eq!(def.target, Target::MfgUnlocker);
        assert_eq!(def.target.layer_default(), Some("off"));
        assert!(matches!(def.when, super::When::Start(_)));
        assert_eq!(def.env, Some("XIAOHU_MFG_UNLOCKER"));
        assert_eq!(super::victory_env_alias("XIAOHU_MFG_UNLOCKER"), Some("VICTORY_MFG_UNLOCKER"));
        assert_eq!(parse(def, "default"), Some(None));
        assert_eq!(parse(def, "off"), Some(Some(0)));
        assert_eq!(parse(def, "on"), Some(Some(1)));
        assert_eq!(parse(def, "0"), Some(Some(0)));
        assert_eq!(parse(def, "1"), Some(Some(1)));
        assert_eq!(parse(def, "bogus"), None);

        assert_eq!(super::victory_key_for_opt("mfg_unlocker"), "XIAOHU_MFG_UNLOCKER");
        assert_eq!(
            super::victory_writes_for_opt("mfg_unlocker", None),
            vec![("XIAOHU_MFG_UNLOCKER".to_owned(), String::new())]
        );
        assert_eq!(
            super::victory_writes_for_opt("mfg_unlocker", Some("off")),
            vec![("XIAOHU_MFG_UNLOCKER".to_owned(), "0".to_owned())]
        );
        assert_eq!(
            super::victory_writes_for_opt("mfg_unlocker", Some("on")),
            vec![("XIAOHU_MFG_UNLOCKER".to_owned(), "1".to_owned())]
        );

        let default_ini = file::default_text();
        assert!(default_ini.contains("mfg_unlocker = default"), "{default_ini}");
    }

    /// `s` read from a variable of its own (`XIAOHU_TEST_ENV_<key>`), so no
    /// other test or the user's environment can race it.
    fn own_env(def: &Setting, value: &str) -> Option<(String, f64)> {
        let var: &'static str =
            Box::leak(format!("XIAOHU_TEST_ENV_{}", def.key.to_ascii_uppercase()).into_boxed_str());
        let s = Setting {
            env: Some(var),
            ..*def
        };
        // SAFETY: only this test reads or writes this variable.
        unsafe { std::env::set_var(var, value) };
        let got = env(&s, &mut Vec::new());
        // SAFETY: as above.
        unsafe { std::env::remove_var(var) };
        got
    }

    /// Every value a variable's warning lists by name is one the variable
    /// takes, and a blank variable counts as unset.
    #[test]
    fn env_warning_lists_values_the_variable_takes() {
        let reflex = SETTINGS.iter().find(|s| s.target == Target::Reflex).unwrap();
        let selected = env_with(reflex, "XIAOHU_REFLEX", &|_| Some(" 1 ".into()), &mut Vec::new());
        assert_eq!(selected.map(|(_, value)| value), Some(1.0));
        // `resolution` also reads XIAOHU_NATIVE_OUTPUT/XIAOHU_NATIVE_SIZE first.
        for def in SETTINGS
            .iter()
            .filter(|s| s.env.is_some() && !matches!(s.target, Target::OutputSize { .. }))
        {
            let listed = env_values(def);
            for c in def.choices {
                assert!(
                    own_env(def, c.text).is_some(),
                    "{}: {} not taken",
                    def.key,
                    c.text
                );
                let named = !matches!(
                    def.target,
                    Target::Field { .. } | Target::Sharpening | Target::ShadowSharpness | Target::Exposure
                ) && !(def.target == Target::UpscalerScale && c.text.parse::<f64>().is_ok());
                if named {
                    assert!(
                        listed.split(", ").any(|v| v == c.text),
                        "{}: {} not listed in `{listed}`",
                        def.key,
                        c.text
                    );
                }
            }
            assert_eq!(own_env(def, " "), None, "{}", def.key);
        }
        let by_key = |k: &str| SETTINGS.iter().find(|s| s.key == k).unwrap();
        assert_eq!(
            env_values(by_key("upscaler_mode")),
            "native, ultra quality, quality, balanced, performance, ultra performance, or a number from 0.33 to 1"
        );
        assert_eq!(
            env_values(by_key("upscaler")),
            "off, dlss, fsr, xess, or 0 to 3"
        );
        assert_eq!(own_env(by_key("upscaler_mode"), "perf"), None);
        assert_eq!(own_env(by_key("upscaler"), "dlss3"), None);
        // The numbers the lists name are taken too.
        assert_eq!(
            own_env(by_key("upscaler"), "3"),
            Some(("3".to_owned(), 3.0))
        );
        assert_eq!(
            own_env(by_key("frame_generator"), "3"),
            Some(("3".to_owned(), 3.0))
        );
        assert_eq!(
            own_env(by_key("frame_generation"), "6"),
            Some(("6".to_owned(), 5.0))
        );
        assert_eq!(
            own_env(by_key("texture_detail"), "2"),
            Some(("2".to_owned(), 2.0))
        );
        assert_eq!(
            own_env(by_key("language"), "auto"),
            Some(("auto".to_owned(), -1.0))
        );
    }

    fn opt_with_title(key: &str, title: f64) -> Opt {
        let def = SETTINGS.iter().find(|s| s.key == key).expect("setting exists");
        Opt {
            def,
            wanted: None,
            running: None,
            running_env: None,
            queued: None,
            title: Some(title),
            env: None,
            source: super::Source::Default,
        }
    }

    #[test]
    fn quality_title_values_name_custom_and_special_without_offering_them() {
        let vol_custom = opt_with_title("volumetrics_quality", 4.0);
        let vol_special = opt_with_title("volumetrics_quality", 5.0);
        let ssro = opt_with_title("ssro_sample_count", 4.0);

        assert_eq!(vol_custom.number(4.0), "custom");
        assert_eq!(vol_custom.text(None), "title (custom)");
        assert_eq!(vol_special.number(5.0), "special");
        assert_eq!(vol_special.text(None), "title (special)");
        assert_eq!(ssro.number(4.0), "4");
        assert_eq!(ssro.text(None), "title (4)");

        // Custom (4) and Special (5) stay title-only, never accepted as user choices.
        assert_eq!(parse(vol_custom.def, "custom"), None);
        assert_eq!(parse(vol_custom.def, "4"), None);
        assert_eq!(parse(vol_custom.def, "special"), None);
        assert_eq!(parse(vol_custom.def, "5"), None);
    }

    #[test]
    fn display_text_localizes_title_defaults() {
        let _lang_lock = super::I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        struct RestoreEnglish;
        impl Drop for RestoreEnglish {
            fn drop(&mut self) {
                xiaohu_core::i18n::set_language(Some("en"));
            }
        }
        let _guard = RestoreEnglish;

        let vol_custom = opt_with_title("volumetrics_quality", 4.0);
        let vol_special = opt_with_title("volumetrics_quality", 5.0);
        let shadow_med = opt_with_title("directional_shadow_quality", 1.0);
        let blur_on = opt_with_title("motion_blur", 1.0);
        let ssro_four = opt_with_title("ssro_sample_count", 4.0);

        xiaohu_core::i18n::set_language(Some("en"));
        assert_eq!(vol_custom.display_text(None), "Title (Custom)");
        assert_eq!(vol_special.display_text(None), "Title (Special)");
        assert_eq!(shadow_med.display_text(None), "Title (Medium)");
        assert_eq!(blur_on.display_text(None), "Title (On)");
        assert_eq!(ssro_four.display_text(None), "Title (4)");

        xiaohu_core::i18n::set_language(Some("zh-CN"));
        assert_eq!(vol_custom.display_text(None), "游戏原值 (自定义)");
        assert_eq!(vol_special.display_text(None), "游戏原值 (特殊)");
        assert_eq!(shadow_med.display_text(None), "游戏原值 (中)");
        assert_eq!(blur_on.display_text(None), "游戏原值 (开)");
        assert_eq!(ssro_four.display_text(None), "游戏原值 (4)");
    }

    /// The output size read from the three variables in their precedence
    /// order, with the environment injected (no process-global variable is
    /// set, so no other test can race it).
    fn resolution_from_env(lookup: &[(&str, Option<&str>)]) -> Option<(String, f64)> {
        let def = SETTINGS
            .iter()
            .find(|s| matches!(s.target, Target::OutputSize { .. }))
            .expect("resolution setting exists");
        let s = Setting {
            env: Some("XIAOHU_RESOLUTION"),
            ..*def
        };
        env_with(
            &s,
            "XIAOHU_RESOLUTION",
            &|name| lookup.iter().find(|(n, _)| *n == name).and_then(|(_, v)| v.map(str::to_owned)),
            &mut Vec::new(),
        )
    }

    #[test]
    fn invalid_environment_overrides_are_reported_with_rejected_and_accepted_values() {
        let lookup = |name: &str| {
            Some(match name {
                "XIAOHU_NATIVE_OUTPUT" => "960x540",
                "XIAOHU_RESOLUTION" => "720p",
                "XIAOHU_UPSCALER_SCALE" => "super-turbo",
                "XIAOHU_FRAME_GENERATOR" => "off",
                "XIAOHU_TEXTURE_DETAIL" => "3",
                _ => return None,
            }.to_owned())
        };
        let mut rejected = Vec::new();
        for (var, accepted) in [
            ("XIAOHU_RESOLUTION", Some("720p")),
            ("XIAOHU_UPSCALER_SCALE", None),
            ("XIAOHU_FRAME_GENERATOR", None),
            ("XIAOHU_TEXTURE_DETAIL", None),
        ] {
            let s = SETTINGS.iter().find(|s| s.env == Some(var)).expect("setting exists");
            let result = env_with(s, var, &lookup, &mut rejected);
            assert_eq!(result.as_ref().map(|(text, _)| text.as_str()), accepted, "{var}");
        }
        assert_eq!(rejected.len(), 4);
        // Check the exact warning payload for both rejected and accepted values.
        assert!(super::invalid_environment_warning(&[]).is_none());
        let warning = super::invalid_environment_warning(&rejected).expect("rejections produce a warning");
        for (entry, (var, rejected_value, accepted_value)) in rejected.iter().zip([
            ("XIAOHU_NATIVE_OUTPUT", "960x540", "1280x720"),
            ("XIAOHU_UPSCALER_SCALE", "super-turbo", "ultra quality"),
            ("XIAOHU_FRAME_GENERATOR", "off", "fsr"),
            ("XIAOHU_TEXTURE_DETAIL", "3", "2 levels down"),
        ]) {
            assert!(entry.starts_with(var), "{entry}");
            assert!(entry.contains(rejected_value), "{entry}");
            assert!(entry.contains(accepted_value), "{entry}");
            assert!(warning.contains(entry), "{warning}");
        }
    }

    /// A variable that is set and valid still wins in the documented order:
    /// `XIAOHU_NATIVE_OUTPUT`, then `XIAOHU_NATIVE_SIZE`, then `XIAOHU_RESOLUTION`.
    #[test]
    fn output_size_env_keeps_its_precedence_for_valid_values() {
        let at = |text: &str| {
            resolution_from_env(&[("XIAOHU_NATIVE_OUTPUT", Some(text))])
                .expect("XIAOHU_NATIVE_OUTPUT is used")
                .1
        };
        assert_eq!(
            resolution_from_env(&[
                ("XIAOHU_NATIVE_OUTPUT", Some("1280x720")),
                ("XIAOHU_NATIVE_SIZE", Some("2560x1440")),
                ("XIAOHU_RESOLUTION", Some("1080p")),
            ]),
            Some(("1280x720".to_owned(), at("1280x720")))
        );
        assert_eq!(
            resolution_from_env(&[
                ("XIAOHU_NATIVE_SIZE", Some("2560x1440")),
                ("XIAOHU_RESOLUTION", Some("1080p")),
            ]),
            Some(("2560x1440".to_owned(), at("2560x1440")))
        );
        assert_eq!(
            resolution_from_env(&[("XIAOHU_RESOLUTION", Some("1080p"))]),
            Some(("1080p".to_owned(), at("1080p")))
        );
    }

    /// Empty, whitespace-only, or invalid values in a higher-priority variable
    /// no longer hide a valid lower-priority variable, and surrounding
    /// whitespace around a valid value is trimmed before lookup.
    #[test]
    fn output_size_env_falls_past_an_invalid_value() {
        // Empty or blank higher-priority variable is treated as unset.
        for blank in ["", "   "] {
            let got = resolution_from_env(&[
                ("XIAOHU_NATIVE_OUTPUT", Some(blank)),
                ("XIAOHU_RESOLUTION", Some("1080p")),
            ]);
            assert_eq!(got.as_ref().map(|(t, _)| t.as_str()), Some("1080p"));
            assert_eq!(got.map(|(_, v)| size_of(v)), Some((1920, 1080)));
        }

        // Non-empty invalid higher-priority variable falls through to a valid one.
        let got = resolution_from_env(&[
            ("XIAOHU_NATIVE_OUTPUT", Some("216p")),
            ("XIAOHU_RESOLUTION", Some("1080p")),
        ]);
        assert_eq!(got.as_ref().map(|(t, _)| t.as_str()), Some("1080p"));
        assert_eq!(got.map(|(_, v)| size_of(v)), Some((1920, 1080)));

        // Valid value with leading/trailing whitespace is trimmed and wins.
        let got = resolution_from_env(&[
            ("XIAOHU_NATIVE_OUTPUT", Some(" 2560x1440 ")),
            ("XIAOHU_RESOLUTION", Some("1080p")),
        ]);
        assert_eq!(got.as_ref().map(|(t, _)| t.as_str()), Some("2560x1440"));
        assert_eq!(got.map(|(_, v)| size_of(v)), Some((2560, 1440)));

        // An invalid value in every set variable still gives nothing.
        assert_eq!(
            resolution_from_env(&[("XIAOHU_NATIVE_OUTPUT", Some("junk"))]),
            None
        );

        // The VICTORY_ names in between fall through the same way.
        let got = resolution_from_env(&[
            ("VICTORY_NATIVE_OUTPUT", Some("junk")),
            ("VICTORY_NATIVE_SIZE", Some("1440p")),
            ("XIAOHU_RESOLUTION", Some("1080p")),
        ]);
        assert_eq!(got.map(|(_, v)| size_of(v)), Some((2560, 1440)));
    }

    fn setting_by_key(key: &str) -> &'static Setting {
        SETTINGS.iter().find(|s| s.key == key).expect("the setting exists")
    }

    fn field_opt(key: &str, pick: Pick, title: Option<f64>) -> Opt {
        Opt {
            def: setting_by_key(key),
            wanted: pick,
            running: pick,
            running_env: None,
            queued: None,
            title,
            env: None,
            source: super::Source::Default,
        }
    }

    fn draw_scale_setting() -> &'static Setting {
        setting_by_key("draw_scale")
    }

    fn draw_scale_choice(text: &str) -> usize {
        draw_scale_setting()
            .choices
            .iter()
            .position(|c| c.text == text)
            .expect("a draw scale choice")
    }

    fn draw_scale_opt(pick: Pick) -> Opt {
        Opt {
            def: draw_scale_setting(),
            wanted: pick,
            running: pick,
            running_env: None,
            queued: None,
            title: None,
            env: None,
            source: super::Source::Default,
        }
    }

    fn lod_choice(text: &str) -> usize {
        setting_by_key(LOD_KEY)
            .choices
            .iter()
            .position(|c| c.text == text)
            .expect("an object_detail_distance choice")
    }

    #[test]
    fn draw_scale_is_neutral_by_default_and_live() {
        let def = draw_scale_setting();
        assert_eq!(def.target.layer_default(), Some("100%"));
        assert!(def.target.in_block());
        assert_eq!(def.env, Some("XIAOHU_DRAW_SCALE"));
        assert_eq!(
            super::victory_env_alias("XIAOHU_DRAW_SCALE"),
            Some("VICTORY_DRAW_SCALE")
        );
        assert!(def.choices.iter().any(|c| c.text == "100%" && c.value == 1.0));
        // Scale 1.0 leaves every controlled field untouched, even outside clamp bounds.
        assert_eq!(scaled_draw_value(LOD_KEY, 0.05, 1.0), 0.05);
        assert_eq!(scaled_draw_value("grass_lod", 0.05, 1.0), 0.05);
        assert_eq!(scaled_draw_value("small_cull_threshold", 0.0, 1.0), 0.0);
        // Env accepts percentage labels and numeric scales in [0.2, 1.5].
        assert_eq!(own_env(def, "100%"), Some(("100%".to_owned(), 1.0)));
        assert_eq!(own_env(def, "1.0"), Some(("1.0".to_owned(), 1.0)));
        assert_eq!(own_env(def, "0.5"), Some(("0.5".to_owned(), 0.5)));
        assert_eq!(own_env(def, "1.25"), Some(("1.25".to_owned(), 1.25)));
        assert_eq!(own_env(def, "0.1"), None);
        assert_eq!(own_env(def, "2.0"), None);
    }

    #[test]
    fn draw_scale_relationship_preserves_baseline_and_scales_each_target() {
        assert_eq!(scaled_draw_value(LOD_KEY, 2.0, 0.5), 1.0);
        assert_eq!(scaled_draw_value("grass_lod", 2.0, 0.5), 1.0);
        assert_eq!(scaled_draw_value("small_cull_threshold", 2.0, 0.5), 4.0);
        assert_eq!(scaled_draw_value("small_cull_threshold", 0.0, 0.5), 1.25);
        assert_eq!(scaled_draw_value("small_cull_threshold", 2.0, 1.5), 2.0);
        assert_eq!(scaled_draw_value(LOD_KEY, 0.01, 0.5), 0.15);
        assert_eq!(scaled_draw_value("grass_lod", 0.01, 0.5), 0.10);
        assert_eq!(scaled_draw_value(LOD_KEY, 3.0, 1.5), 4.0);
        assert!(scaled_draw_value(LOD_KEY, f64::NAN, 0.5).is_nan());
    }

    #[test]
    fn draw_scale_updates_the_world_lod_hold_but_raw_lod_wins_and_unit_is_noop() {
        let title_lod = field_opt(LOD_KEY, None, Some(2.0));
        let half = draw_scale_opt(Some(draw_scale_choice("50%")));
        assert_eq!(lod_want_value(&[title_lod, half]), Some(1.0));

        // 100% / 1.0 and unset hold the title's own value, and nothing where that is 1 (both
        // consoles), not known or no distance at all.
        for (title, want) in [
            (Some(2.0), Some(2.0)),
            (Some(0.75), Some(0.75)),
            (Some(1.0), None),
            (Some(0.0), None),
            (Some(f64::NAN), None),
            (None, None),
        ] {
            let unit = draw_scale_opt(Some(draw_scale_choice("100%")));
            assert_eq!(lod_want_value(&[field_opt(LOD_KEY, None, title), unit]), want, "{title:?}");
            let unset = draw_scale_opt(None);
            assert_eq!(lod_want_value(&[field_opt(LOD_KEY, None, title), unset]), want, "{title:?}");
        }

        // Explicit raw object_detail_distance always wins over draw_scale.
        let half = draw_scale_opt(Some(draw_scale_choice("50%")));
        let raw_lod = field_opt(LOD_KEY, Some(lod_choice("0.75")), Some(2.0));
        assert_eq!(lod_want_value(&[raw_lod, half]), Some(0.75));
    }

    #[test]
    fn draw_scale_applies_to_the_block_and_respects_raw_overrides() {
        let lod = field_opt(LOD_KEY, None, Some(2.0));
        let grass_pick = 0;
        let grass = field_opt("grass_lod", Some(grass_pick), Some(2.0));
        let cull = field_opt("small_cull_threshold", None, Some(0.0));
        let opts = [lod, grass, cull, draw_scale_opt(Some(draw_scale_choice("50%")))];
        let mut block = vec![0u128; BLOCK_SIZE.div_ceil(16)];
        let block = block.as_mut_ptr().cast::<u8>();
        // SAFETY: this test owns a BLOCK_SIZE-aligned, writable block.
        unsafe {
            put(block, opts[0].def.target, 2.0);
            put(block, opts[1].def.target, opts[1].def.choices[grass_pick].value);
            put(block, opts[2].def.target, 0.0);
            apply_draw_scale(block, &opts, Some(0.5));
            assert_eq!(get(block, opts[0].def.target), Some(1.0));
            assert_eq!(
                get(block, opts[1].def.target),
                Some(opts[1].def.choices[grass_pick].value)
            );
            assert_eq!(get(block, opts[2].def.target), Some(1.25));
        }
    }

    #[test]
    fn preset_ownership_skips_draw_scale_and_raw_lod_overrides() {
        let owns = |t: Target| crate::title_presets::covers(t, true, true, true);
        let half = draw_scale_opt(Some(draw_scale_choice("50%")));
        let lod = field_opt(LOD_KEY, Some(lod_choice("2")), Some(0.75));
        assert_eq!(lod_want_value_with(&[lod, half], owns), Some(0.75));

        let perf_state = preset_state(vec![field_opt(LOD_KEY, None, Some(1.5)), draw_scale_opt(None)], true, true);
        assert_eq!(lod_want_now_with(&perf_state, owns), Some(1.5));
        assert_eq!(lod_want_now_with(&perf_state, |_| false), Some(0.75));

        let lod_b = field_opt(LOD_KEY, None, Some(0.75));
        let grass_b = field_opt("grass_lod", Some(0), Some(0.75));
        let cull_b = field_opt("small_cull_threshold", None, Some(0.25));
        let opts = [lod_b, grass_b, cull_b, draw_scale_opt(Some(draw_scale_choice("50%")))];
        let mut block = vec![0u128; BLOCK_SIZE.div_ceil(16)];
        let block = block.as_mut_ptr().cast::<u8>();
        // SAFETY: this test owns a BLOCK_SIZE-aligned, writable block.
        unsafe {
            put(block, opts[0].def.target, 0.75);
            put(block, opts[1].def.target, 0.75);
            put(block, opts[2].def.target, 0.25);
            apply_draw_scale_with(block, &opts, Some(0.5), owns);
            assert_eq!(get(block, opts[0].def.target), Some(0.75));
            assert_eq!(get(block, opts[1].def.target), Some(0.75));
            assert_eq!(get(block, opts[2].def.target), Some(0.25));
        }
    }

    #[test]
    fn applying_lets_preset_picture_settings_win_and_restores_player_values_when_off() {
        let _state_lock = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved_want = LOD_WANT.swap(0, Ordering::Relaxed);
        let pick = |key: &str, text: &str| {
            setting_by_key(key)
                .choices
                .iter()
                .position(|c| c.text == text)
                .expect(text)
        };
        let make_opts = || {
            vec![
                field_opt("water_quality", Some(pick("water_quality", "ultra")), None),
                field_opt("directional_shadow_quality", Some(pick("directional_shadow_quality", "high")), None),
                field_opt(LOD_KEY, Some(lod_choice("2")), None),
                field_opt("grass_lod", Some(pick("grass_lod", "0.25")), None),
                field_opt("small_cull_threshold", Some(pick("small_cull_threshold", "4")), None),
                field_opt("gamma", Some(pick("gamma", "20")), None),
                field_opt("frame_rate", Some(pick("frame_rate", "60")), None),
                draw_scale_opt(Some(draw_scale_choice("50%"))),
            ]
        };
        let run = |preset_wins: fn(Target) -> bool| {
            LOD_WANT.store(0, Ordering::Relaxed);
            *state() = Some(preset_state(make_opts(), true, false));
            let mut block = vec![0u128; BLOCK_SIZE.div_ceil(16)];
            let ptr = block.as_mut_ptr().cast::<u8>();
            // SAFETY: owned BLOCK_SIZE buffer on this thread.
            let out = unsafe {
                put(ptr, setting_by_key("water_quality").target, 0.0);
                put(ptr, setting_by_key("directional_shadow_quality").target, 1.0);
                put(ptr, setting_by_key(LOD_KEY).target, 0.75);
                put(ptr, setting_by_key("grass_lod").target, 0.75);
                put(ptr, setting_by_key("small_cull_threshold").target, 0.25);
                put(ptr, setting_by_key("gamma").target, 15.0);
                put(ptr, setting_by_key("frame_rate").target, 30.0);
                applying_with(ptr, preset_wins);
                (
                    get(ptr, setting_by_key("water_quality").target),
                    get(ptr, setting_by_key("directional_shadow_quality").target),
                    get(ptr, setting_by_key(LOD_KEY).target),
                    get(ptr, setting_by_key("grass_lod").target),
                    get(ptr, setting_by_key("small_cull_threshold").target),
                    get(ptr, setting_by_key("gamma").target),
                    get(ptr, setting_by_key("frame_rate").target),
                    f32::from_bits(LOD_WANT.load(Ordering::Relaxed)),
                )
            };
            let _ = state().take();
            out
        };
        // Series S + Low (kept_sun=true): preset owns picture fields; sun shadows, KEPT (gamma) and video (frame_rate) stay the player's.
        assert_eq!(
            run(|t| crate::title_presets::covers(t, true, true, true)),
            (Some(0.0), Some(2.0), Some(0.75), Some(0.75), Some(0.25), Some(20.0), Some(60.0), 0.75)
        );
        // Series X + Low (kept_sun=false): preset owns sun shadows too.
        assert_eq!(
            run(|t| crate::title_presets::covers(t, true, true, false)),
            (Some(0.0), Some(1.0), Some(0.75), Some(0.75), Some(0.25), Some(20.0), Some(60.0), 0.75)
        );
        // Switch off (leaving the preset): every saved player choice takes effect again.
        assert_eq!(
            run(|_| false),
            (Some(3.0), Some(2.0), Some(2.0), Some(0.25), Some(4.0), Some(20.0), Some(60.0), 2.0)
        );
        LOD_WANT.store(saved_want, Ordering::Relaxed);
    }

    /// A state of these options with the Performance preset on or off.
    fn preset_state(opts: Vec<Opt>, performance: bool, applied: bool) -> State {
        let def = EXTRAS.iter().find(|e| e.key == "performance_preset").expect("the preset's row");
        let at = usize::from(performance);
        State {
            path: PathBuf::new(),
            file: file::File::parse(""),
            opts,
            extras: vec![ExtraOpt {
                def,
                wanted: at,
                running: at,
                env_fixed: None,
                source: super::Source::Default,
            }],
            unknown_keys: Vec::new(),
            menu: menu::Menu::default(),
            manager: None,
            live: false,
            applied,
        }
    }

    #[test]
    fn the_performance_preset_holds_its_object_distance_unless_the_player_chose_one() {
        let want = |performance: bool, pick: Pick, title: Option<f64>, scale: Pick| {
            let opts = vec![field_opt(LOD_KEY, pick, title), draw_scale_opt(scale)];
            lod_want_now(&preset_state(opts, performance, true))
        };
        let full = Some(draw_scale_choice("100%"));
        assert_eq!(want(true, None, Some(1.0), None), Some(0.75));
        assert_eq!(want(true, None, Some(1.0), full), Some(0.75));
        // It only lowers.
        assert_eq!(want(true, None, Some(2.0), None), Some(0.75));
        assert_eq!(want(true, None, Some(0.5), None), Some(0.5));
        // What the player chose wins, more or less than the preset's.
        assert_eq!(want(true, Some(lod_choice("1.5")), Some(1.0), None), Some(1.5));
        assert_eq!(want(true, Some(lod_choice("1")), Some(1.0), None), Some(1.0));
        assert_eq!(want(true, None, Some(1.0), Some(draw_scale_choice("50%"))), Some(0.5));
        // Not known yet, and the preset off: as without it.
        assert_eq!(want(true, None, None, None), None);
        assert_eq!(want(false, None, Some(1.0), None), None);
    }

    /// The preset puts its values in at every apply. A later one, which finds
    /// them in the block, does not take the object distance for the title's.
    #[test]
    fn the_performance_preset_does_not_forget_the_titles_object_distance() {
        let _state_lock = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved_want = LOD_WANT.swap(0, Ordering::Relaxed);
        let sun = "directional_shadow_quality";
        let opts = vec![field_opt(LOD_KEY, None, None), field_opt(sun, None, None), draw_scale_opt(None)];
        *state() = Some(preset_state(opts, true, false));
        let mut block = vec![0u128; BLOCK_SIZE.div_ceil(16)];
        let ptr = block.as_mut_ptr().cast::<u8>();
        let mut seen = Vec::new();
        // SAFETY: owned BLOCK_SIZE buffer on this thread.
        unsafe {
            put(ptr, setting_by_key(LOD_KEY).target, 1.0);
            // Series S: medium stays.
            put(ptr, setting_by_key(sun).target, 1.0);
            for _ in 0..2 {
                applying(ptr);
                seen.push((
                    get(ptr, setting_by_key(LOD_KEY).target),
                    get(ptr, setting_by_key(sun).target),
                    f32::from_bits(LOD_WANT.load(Ordering::Relaxed)),
                ));
            }
        }
        let s = state().take().expect("the state is there");
        LOD_WANT.store(saved_want, Ordering::Relaxed);
        assert_eq!(seen, [(Some(0.75), Some(1.0), 0.75); 2]);
        assert_eq!(s.opts[0].title, Some(1.0));
    }

    /// Proves that default (unset) and explicit 100% (1.0) leave the title's
    /// settings block bit-identical during `applying`, and that nothing is
    /// held where the title has the consoles' world LOD of 1.
    #[test]
    fn draw_scale_default_and_unit_leave_applying_block_bit_identical() {
        let _state_lock = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved_want = LOD_WANT.swap(0, Ordering::Relaxed);
        let full = Some(draw_scale_choice("100%"));
        for (pick, title, want) in [(None, 1.0, 0.0f32), (full, 1.0, 0.0), (None, 1.25, 1.25), (full, 1.25, 1.25)] {
            LOD_WANT.store(0, Ordering::Relaxed);
            *state() = Some(State {
                path: PathBuf::new(),
                file: file::File::parse(""),
                opts: vec![
                    field_opt(LOD_KEY, None, None),
                    field_opt("grass_lod", None, None),
                    field_opt("small_cull_threshold", None, None),
                    draw_scale_opt(pick),
                ],
                extras: Vec::new(),
                unknown_keys: Vec::new(),
                menu: menu::Menu::default(),
                manager: None,
                live: false,
                applied: false,
            });
            let mut block = vec![0u128; BLOCK_SIZE.div_ceil(16)];
            let ptr = block.as_mut_ptr().cast::<u8>();
            // SAFETY: owned BLOCK_SIZE buffer on this thread.
            unsafe {
                put(ptr, setting_by_key(LOD_KEY).target, title);
                put(ptr, setting_by_key("grass_lod").target, 0.75);
                put(ptr, setting_by_key("small_cull_threshold").target, 0.5);
                let before = block.clone();
                applying(ptr);
                assert_eq!(block, before, "block mutated for pick={pick:?}");
                let held = f32::from_bits(LOD_WANT.load(Ordering::Relaxed));
                assert_eq!(held, want, "LOD_WANT for pick={pick:?}, the title's {title}");
            }
            let _ = state().take();
        }
        LOD_WANT.store(saved_want, Ordering::Relaxed);
    }

    extern "system" fn draw_scale_fake_set(manager: usize, block: usize) -> u8 {
        // SAFETY: test manager places its current block at +16.
        unsafe {
            std::ptr::copy_nonoverlapping(
                block as *const u8,
                (manager + 16) as *mut u8,
                BLOCK_SIZE,
            );
        }
        0
    }

    /// A settings manager of the test's own, its current block a copy of
    /// `initial`; and its address.
    fn fake_manager(initial: *const u8) -> (&'static xiaohu_game::hooks::SettingsManager, usize) {
        use xiaohu_game::hooks::{Function, SettingsManager};
        const NONE: Function = Function {
            rva: 0,
            entry: &[],
            rip_relative: &[],
        };
        let m: &'static SettingsManager = Box::leak(Box::new(SettingsManager {
            apply: NONE,
            update: NONE,
            needs_update: NONE,
            current_at: 16,
            pending_flag_at: 8,
            restart_flag_at: 9,
            set_slot: 0,
        }));
        type Set = extern "system" fn(usize, usize) -> u8;
        let vtable: &'static [usize; 1] =
            Box::leak(Box::new([draw_scale_fake_set as Set as usize]));
        let at = Box::leak(vec![0u128; 1 + BLOCK_SIZE.div_ceil(16)].into_boxed_slice())
            .as_mut_ptr() as usize;
        // SAFETY: the first word of our manager, aligned (u128s), and its
        // current block at +16; `initial` is a block of the caller's.
        unsafe {
            (at as *mut usize).write(vtable.as_ptr() as usize);
            std::ptr::copy_nonoverlapping(initial, (at + 16) as *mut u8, BLOCK_SIZE);
        }
        (m, at)
    }

    /// From medium or higher back to low, the title's next frame reset stops
    /// it: a change of "Ray-traced local shadows" does not reach the title,
    /// one handed over with it does.
    #[test]
    fn an_option_of_the_next_start_never_reaches_the_running_title() {
        let _state_lock = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved_want = LOD_WANT.swap(0, Ordering::Relaxed);
        let saved_queued = QUEUED.swap(false, Ordering::Relaxed);
        let (shadows, water) = ("rt_local_shadows", "water_simulation_quality");
        let mut opts = vec![field_opt(shadows, Some(2), Some(0.0)), field_opt(water, None, Some(1.0))];
        opts[0].queued = Some(None);
        opts[1].queued = Some(Some(0));
        let mut initial = vec![0u128; BLOCK_SIZE.div_ceil(16)];
        let initial = initial.as_mut_ptr().cast::<u8>();
        // SAFETY: this test owns a writable settings block.
        unsafe {
            put(initial, opts[0].def.target, 2.0);
            put(initial, opts[1].def.target, 1.0);
        }
        let (m, at) = fake_manager(initial);
        *state() = Some(State {
            path: PathBuf::new(),
            file: file::File::parse(""),
            opts,
            extras: Vec::new(),
            unknown_keys: Vec::new(),
            menu: menu::Menu::default(),
            manager: Some(m),
            live: true,
            applied: true,
        });
        QUEUED.store(true, Ordering::Release);
        // SAFETY: the fake manager is not busy, and its current block is readable.
        let (shadows_now, water_now) = unsafe {
            asking(at);
            let current = (at + 16) as *mut u8;
            (get(current, setting_by_key(shadows).target), get(current, setting_by_key(water).target))
        };
        let s = state().take().expect("the state is there");
        LOD_WANT.store(saved_want, Ordering::Relaxed);
        QUEUED.store(saved_queued, Ordering::Relaxed);
        assert_eq!((shadows_now, water_now), (Some(2.0), Some(0.0)));
        assert_eq!(s.opts[0].running, Some(2), "what the title draws with");
        assert_eq!(s.opts[0].queued, None, "it is not asked for again in every frame");
        assert_eq!(s.opts[1].running, Some(0));
    }

    /// The title's globals of its frame reset (`xiaohu_gpu::framereset`), the
    /// process's: tests that change them hold `TEST_STATE_LOCK` and leave them
    /// steady, as every hand-over reads them once they are placed.
    fn reset_globals() -> &'static [std::sync::atomic::AtomicU64; 6] {
        use std::sync::atomic::AtomicU64;
        static WORDS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
        let at = |i: usize| WORDS[i].as_ptr() as usize;
        for i in [4, 5] {
            WORDS[i].store(1, Ordering::Relaxed);
        }
        // SAFETY: a static of ours, each word aligned for what is read there.
        unsafe {
            xiaohu_gpu::framereset::placed(xiaohu_gpu::framereset::Places {
                request: at(0),
                running: at(1),
                forced: at(2),
                blockers: at(3),
                target: at(4),
                effect: at(5),
            });
        }
        &WORDS
    }

    /// While the frame reset could not run to its end, an option that takes
    /// one stays queued and one that takes none goes; then the first goes too,
    /// and the title's request for the reset is the render thread's to raise.
    #[test]
    fn a_change_that_takes_the_frame_reset_waits_until_it_can_run() {
        const REQUEST: usize = 0;
        const EFFECT: usize = 5;
        /// The title's set for a change of its restart list: held back, and
        /// the reset asked for on this thread.
        extern "system" fn restarting_set(manager: usize, block: usize) -> u8 {
            // SAFETY: the fake manager's restart flag.
            unsafe { ((manager + 9) as *mut u8).write_volatile(1) };
            reset_globals()[REQUEST].store(1, Ordering::Relaxed);
            draw_scale_fake_set(manager, block);
            1
        }
        type Set = extern "system" fn(usize, usize) -> u8;
        let _state_lock = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved_want = LOD_WANT.swap(0, Ordering::Relaxed);
        let saved_queued = QUEUED.swap(false, Ordering::Relaxed);
        let words = reset_globals();
        let initial = vec![0u128; BLOCK_SIZE.div_ceil(16)];
        let (m, at) = fake_manager(initial.as_ptr().cast::<u8>());
        let pick = |key: &str, text: &str| parse(setting_by_key(key), text).unwrap();
        let (reset, now) = ("reflection_quality", "decal_quality");
        let value = |key: &str| {
            let def = setting_by_key(key);
            // SAFETY: the fake manager's current block.
            unsafe { get((at + 16) as *const u8, def.target) }.map(|v| def.choices[v as usize].text)
        };
        let mut opts = vec![field_opt(reset, None, None), field_opt(now, None, None)];
        for o in &mut opts {
            o.queued = Some(pick(o.def.key, "high"));
        }
        *state() = Some(State {
            path: PathBuf::new(),
            file: file::File::parse(""),
            opts,
            extras: Vec::new(),
            unknown_keys: Vec::new(),
            menu: menu::Menu::default(),
            manager: Some(m),
            live: true,
            applied: true,
        });
        QUEUED.store(true, Ordering::Release);

        words[EFFECT].store(0, Ordering::Relaxed);
        // SAFETY: our manager, not busy, here and below.
        unsafe { asking(at) };
        words[EFFECT].store(1, Ordering::Relaxed);
        assert_eq!((value(reset), value(now)), (Some("low"), Some("high")));
        assert_eq!(state().as_ref().unwrap().opts[0].queued, Some(pick(reset, "high")));
        assert!(QUEUED.load(Ordering::Acquire), "tried again at the next frame");

        let vtable: &'static [usize; 1] = Box::leak(Box::new([restarting_set as Set as usize]));
        // SAFETY: the first word of our manager.
        unsafe { (at as *mut usize).write(vtable.as_ptr() as usize) };
        unsafe { asking(at) };
        assert_eq!(value(reset), Some("high"));
        assert!(!QUEUED.load(Ordering::Acquire));
        assert_eq!(words[REQUEST].load(Ordering::Relaxed), 0, "not from the update thread");
        assert!(xiaohu_gpu::framereset::frame_begins(false), "guarded");
        assert_eq!(words[REQUEST].load(Ordering::Relaxed) & 0xFF, 1, "from the render thread's frame");
        // SAFETY: the fake manager's restart flag: the reset has taken the change.
        unsafe { ((at + 9) as *mut u8).write_volatile(0) };
        words[REQUEST].store(0, Ordering::Relaxed);
        let _ = state().take();
        LOD_WANT.store(saved_want, Ordering::Relaxed);
        QUEUED.store(saved_queued, Ordering::Relaxed);
    }

    #[test]
    fn the_shadow_textures_switches_are_live_only_with_the_guard_off() {
        for key in xiaohu_game::settings::SHADOW_TEXTURE_KEYS {
            let o = field_opt(key, None, None);
            let start = super::When::Start(xiaohu_game::settings::MADE_AT_THE_START);
            assert_eq!(o.when_guarded(true, super::FrameMaker::Ours, true), start, "{key}");
            assert_eq!(o.when_guarded(true, super::FrameMaker::Ours, false), super::When::Now, "{key}");
        }
        // Another option of the same reason is no matter of the switch.
        let other = field_opt("rt_local_shadows", None, None);
        assert!(matches!(other.when_guarded(true, super::FrameMaker::Ours, false), super::When::Start(_)));
    }

    /// A live draw-scale change can arrive before the first apply hook.
    /// Capture the title's baseline from the manager's current block before
    /// scaling the copy, so the title values are preserved even if the
    /// manager never runs `applying` afterwards.
    #[test]
    fn draw_scale_handed_over_before_first_apply_uses_title_baseline() {
        let _state_lock = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved_want = LOD_WANT.swap(0, Ordering::Relaxed);
        let saved_queued = QUEUED.swap(false, Ordering::Relaxed);
        let opts = vec![
            field_opt(LOD_KEY, None, None),
            field_opt("grass_lod", None, None),
            field_opt("small_cull_threshold", None, None),
            draw_scale_opt(None),
        ];
        let mut initial = vec![0u128; BLOCK_SIZE.div_ceil(16)];
        let initial = initial.as_mut_ptr().cast::<u8>();
        // SAFETY: this test owns a writable settings block.
        unsafe {
            put(initial, opts[0].def.target, 2.0);
            put(initial, opts[1].def.target, 2.0);
            put(initial, opts[2].def.target, 0.0);
        }
        let (m, at) = fake_manager(initial);

        *state() = Some(State {
            path: PathBuf::new(),
            file: file::File::parse(""),
            opts,
            extras: Vec::new(),
            unknown_keys: Vec::new(),
            menu: menu::Menu::default(),
            manager: Some(m),
            live: true,
            applied: false,
        });
        {
            let mut guard = state();
            let scale = &mut guard.as_mut().unwrap().opts[3];
            scale.queued = Some(Some(draw_scale_choice("50%")));
            // The start's own came from the environment and is no choice of the row's.
            scale.running_env = Some(("0.62".to_owned(), 0.62));
        }
        QUEUED.store(true, Ordering::Release);
        // SAFETY: fake manager has the layout above and is not busy.
        unsafe { asking(at) };
        assert!(state().as_ref().unwrap().opts[3].running_env.is_none(), "the row's choice is in effect now");

        let current = (at + 16) as *mut u8;
        // SAFETY: the fake manager's current settings block is readable.
        unsafe {
            let guard = state();
            let opts = &guard.as_ref().unwrap().opts;
            assert_eq!(get(current, opts[0].def.target), Some(1.0));
            assert_eq!(get(current, opts[1].def.target), Some(1.0));
            assert_eq!(get(current, opts[2].def.target), Some(1.25));
            assert_eq!(opts[0].title, Some(2.0));
            assert_eq!(opts[1].title, Some(2.0));
            assert_eq!(opts[2].title, Some(0.0));
            assert!(!guard.as_ref().unwrap().applied);
            assert_eq!(f32::from_bits(LOD_WANT.load(Ordering::Relaxed)), 1.0);
        }
        let _ = state().take();
        LOD_WANT.store(saved_want, Ordering::Relaxed);
        QUEUED.store(saved_queued, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod hdr_settings_tests {
    use super::{EXTRAS, ExtraDef, hdr_display, parse_extra};

    fn def(key: &str) -> &'static ExtraDef {
        EXTRAS.iter().find(|e| e.key == key).unwrap_or_else(|| panic!("{key} in EXTRAS"))
    }

    fn chosen(key: &str, raw: &str) -> Option<&'static str> {
        let d = def(key);
        parse_extra(d, raw).map(|i| d.choices[i].0)
    }

    #[test]
    fn hdr_switch_reads_the_values_the_runtime_reads() {
        assert_eq!(def("hdr").default_idx, 0, "HDR stays off by default");
        assert!(!def("hdr").live, "HDR takes effect at the next start");
        assert_eq!(chosen("hdr", ""), None, "blank is the default (handled by the loader)");
        for on in ["1", "on", "On"] {
            assert_eq!(chosen("hdr", on), Some("on"), "{on}");
        }
        for off in ["0", "off"] {
            assert_eq!(chosen("hdr", off), Some("off"), "{off}");
        }
    }

    #[test]
    fn peak_brightness_reads_auto_listed_and_typed_numbers() {
        assert_eq!(def("hdr_peak").choices[def("hdr_peak").default_idx].0, "auto");
        assert_eq!(chosen("hdr_peak", ""), Some("auto"));
        assert_eq!(chosen("hdr_peak", "auto"), Some("auto"));
        assert_eq!(chosen("hdr_peak", "1000"), Some("1000"));
        // Typed by hand: shown as the nearest listed number.
        assert_eq!(chosen("hdr_peak", "1100"), Some("1000"));
        assert_eq!(chosen("hdr_peak", " 650 "), Some("600"));
        assert_eq!(chosen("hdr_peak", "10000"), Some("4000"));
        assert_eq!(chosen("hdr_peak", "bright"), None);
    }

    #[test]
    fn paper_white_reads_default_listed_and_typed_numbers() {
        let d = def("hdr_paper_white");
        assert_eq!(d.choices[d.default_idx].0, "default");
        assert_eq!(chosen("hdr_paper_white", ""), Some("default"));
        assert_eq!(chosen("hdr_paper_white", "150"), Some("default"));
        assert_eq!(chosen("hdr_paper_white", "160"), Some("default"));
        assert_eq!(chosen("hdr_paper_white", "200"), Some("200"));
        // Half way: the lower one (the first of equals).
        assert_eq!(chosen("hdr_paper_white", "90"), Some("80"));
        assert_eq!(chosen("hdr_paper_white", "80"), Some("80"));
        // The nits numbers stay in what the runtime accepts.
        for &(_, vic, _) in d.choices {
            if !vic.is_empty() {
                let n: f32 = vic.parse().unwrap();
                assert!((80.0..=500.0).contains(&n));
            }
        }
    }

    #[test]
    fn hdr_row_says_unavailable_when_windows_hdr_is_off() {
        assert_eq!(hdr_display("On", Some(true)), "On");
        assert_eq!(hdr_display("On", None), "On");
        assert_eq!(hdr_display("On", Some(false)), "On (unavailable: Windows HDR is off)");
        assert_eq!(hdr_display("Off", Some(false)), "Off (unavailable: Windows HDR is off)");
    }

    #[test]
    fn the_switch_rows_read_the_words_their_switches_take() {
        for key in super::SWITCH_ROWS {
            let def = def(key);
            for word in ["0", "off", "OFF", "false", "no"] {
                assert_eq!(parse_extra(def, word), Some(0), "{key} {word}");
            }
            for word in ["1", "on", " On ", "true", "yes"] {
                assert_eq!(parse_extra(def, word), Some(1), "{key} {word}");
            }
            for unset in ["", "default"] {
                assert_eq!(parse_extra(def, unset), Some(def.default_here()), "{key} {unset:?}");
            }
            assert_eq!(parse_extra(def, "7"), None, "{key}");
            let two = match key {
                "steady_shadows" | "fast_detail" | "road_ahead" => Some(1),
                "reflection_rays" | "indoor_light" => Some(2),
                _ => None,
            };
            assert_eq!(parse_extra(def, "2"), two, "{key}");
        }
        for (key, numbers, not) in [
            ("fg_by_load", ["40", "125", "1000"], "39"),
            ("steady_fps", ["20", "50", "144"], "145"),
            ("road_ahead", ["2", "2.5", "4"], "4.5"),
        ] {
            for number in numbers {
                assert_eq!(parse_extra(def(key), number), Some(1), "{key} {number}");
            }
            assert_eq!(parse_extra(def(key), not), None, "{key} {not}");
        }
        // The row's words are the switch's own ("more": as it was called with two choices).
        for word in ["Normal", "off", "0", "more", "better", "1", "Best", "2", "reconstructed", "RR", "Ray Reconstruction", "3"] {
            let level = xiaohu_game::reflections::Level::parse(word).map(|level| level as usize);
            assert!(level.is_some(), "{word}");
            assert_eq!(parse_extra(def("reflection_rays"), word), level, "{word}");
        }
        assert_eq!(parse_extra(def("room_light"), "more"), None);
        for (word, idx) in [("Off", 0), ("metal", 1), ("All", 2)] {
            assert_eq!(parse_extra(def("indoor_light"), word), Some(idx), "{word}");
        }
    }

    #[test]
    fn the_graphics_preset_row_writes_the_key_its_switch_takes() {
        let row = def("graphics_preset");
        assert_eq!(row.choices[0].1, "", "the console's own: nothing set");
        assert_eq!(crate::title_presets::parse_key(row.choices[1].1), Some(crate::title_presets::LOW));
        for own in ["", "default", "series_s"] {
            assert_eq!(parse_extra(row, own), Some(0), "{own:?}");
        }
        for low in ["low", "Low", "0x7c3f7b63", " 7C3F7B63 "] {
            assert_eq!(parse_extra(row, low), Some(1), "{low}");
        }
        for other in ["0xcafebabe", "high"] {
            assert_eq!(parse_extra(row, other), None, "{other}");
        }
    }

    /// "Quicker controls" and "Neural forecast" are on by themselves; an off that was saved
    /// or set stays, under both names, and an empty line is the default again.
    #[test]
    fn an_off_of_the_players_goes_before_a_default_that_is_on() {
        for key in ["adaptive_frame", "neural_forecast"] {
            let def = super::EXTRAS.iter().find(|def| def.key == key).unwrap();
            assert_eq!(def.default_idx, 1, "{key}: the launcher shows it as on");
            let none = |_: &str| None;
            for name in [def.victory_var, def.xiaohu_var.unwrap()] {
                for off in ["0", "off", "false"] {
                    let file = [(name.to_owned(), off.to_owned())];
                    let got = super::resolve_extra_from_victory_and_env(def, &file, &none);
                    assert_eq!(got, Some((0, super::Source::VictorySettings)), "{name}={off}");
                    let set = |asked: &str| (asked == name).then(|| off.to_owned());
                    let (idx, _) = super::resolve_extra_from_victory_and_env(def, &[], &set).unwrap();
                    assert_eq!(idx, 0, "{name}={off} in the environment");
                }
                let file = [(name.to_owned(), String::new())];
                let got = super::resolve_extra_from_victory_and_env(def, &file, &none);
                assert_eq!(got, Some((def.default_here(), super::Source::Default)), "{name}=");
            }
            assert_eq!(parse_extra_of(key, "off"), Some(0));
        }
    }

    fn parse_extra_of(key: &str, word: &str) -> Option<usize> {
        super::parse_extra(super::EXTRAS.iter().find(|def| def.key == key).unwrap(), word)
    }

    #[test]
    fn even_frames_nobody_chose_is_left_to_frame_generation() {
        let row = |key: &str| super::EXTRAS.iter().find(|def| def.key == key).unwrap();
        let even = row("even_frames");
        assert!(!super::applied_at_start(even, super::Source::Default));
        for source in [super::Source::SettingsIni, super::Source::VictorySettings, super::Source::EnvOrLauncher] {
            assert!(super::applied_at_start(even, source), "{source:?}");
        }
        for key in ["fg_by_load", "fg_room", "adaptive_frame", "neural_forecast", "skip_hidden", "tune_pc", "fast_detail"] {
            assert!(!super::applied_at_start(row(key), super::Source::Default), "{key}");
            assert!(super::applied_at_start(row(key), super::Source::VictorySettings), "{key}");
        }
        assert!(super::applied_at_start(row("steady_shadows"), super::Source::Default));
        assert!(!super::applied_at_start(row("room_light"), super::Source::SettingsIni));
    }

    #[test]
    fn a_controller_rows_number_counts_as_the_nearest_listed() {
        for (key, typed, want) in [
            ("pad_left_sens", "", "100"),
            ("pad_left_sens", "100", "100"),
            ("pad_left_sens", "87", "90"),
            ("pad_right_sens", "1000", "200"),
            ("pad_right_sens", "120 %", "120"),
            ("pad_left_dead", "0", "off"),
            ("pad_right_dead", "12", "10"),
            ("pad_trigger_dead", "off", "off"),
            ("pad_vibration", "0", "off"),
            ("pad_vibration", "150", "150"),
            ("color_filter", "", "100"),
            ("color_filter", "0", "0"),
            ("color_filter", "44 %", "40"),
        ] {
            assert_eq!(chosen(key, typed), Some(want), "{key} {typed:?}");
        }
        for (key, typed) in [("pad_left_sens", "fast"), ("pad_left_dead", "-3"), ("pad_left_curve", "7")] {
            assert_eq!(chosen(key, typed), None, "{key} {typed:?}");
        }
        assert_eq!(chosen("pad_left_curve", "Quadratic"), Some("quadratic"));
        // Every choice is one the engine knows.
        for key in crate::modules::gameinput::feel::PERCENT_ROWS {
            for &(choice, _, _) in def(key).choices {
                assert!(crate::modules::gameinput::feel::percent(choice).is_some(), "{key} {choice}");
            }
        }
    }

    #[test]
    fn the_playstation_rows_read_the_words_their_switches_take() {
        for (typed, want) in [("", "auto"), ("both", "direct"), ("1", "direct"), ("0", "xbox"), ("off", "xbox")] {
            assert_eq!(chosen("ps_input", typed), Some(want), "{typed:?}");
        }
        assert_eq!(chosen("ds_light", "off"), Some("off"));
        assert_eq!(chosen("ds_light", "game"), Some("game"));
        assert_eq!(chosen("ds_light", "FF0080"), None, "a colour by its number is the pad's to read");
        assert!(!super::applied_at_start(def("ds_light"), super::Source::Default));
        assert!(super::applied_at_start(def("ds_light"), super::Source::VictorySettings));
    }

    #[test]
    fn other_extras_do_not_snap_numbers() {
        assert_eq!(chosen("ds5_triggers", "7"), None);
    }

    #[test]
    fn native_size_as_series_s_is_quality() {
        assert!(super::is_series_s_native_clamped(1.0, true));
        assert!(super::is_series_s_native_clamped(0.995, true));
        assert!(!super::is_series_s_native_clamped(1.0, false));
        assert!(!super::is_series_s_native_clamped(0.77, true));
        assert_eq!(super::series_s_scale(1.0, true), 2.0 / 3.0);
        assert_eq!(super::series_s_scale(0.995, true), 2.0 / 3.0);
        assert_eq!(super::series_s_scale(1.0, false), 1.0);
        assert_eq!(super::series_s_scale(0.77, true), 0.77);
        // What the slider gives as Series X and Series S has no room for.
        assert_eq!([0.78, 0.9, 0.99].map(|part| super::series_s_scale(part, true)), [0.77; 3]);
        assert_eq!([0.78, 0.9, 0.99].map(|part| super::series_s_scale(part, false)), [0.78, 0.9, 0.99]);
        assert_eq!(super::series_s_scale(0.67, true), 0.67);
        assert_eq!(super::series_s_scale(0.58, true), 0.58);
    }

    #[test]
    fn upscaler_mode_ini_parse_and_victory_writes_cover_ultra_quality_and_native() {
        let def = super::SETTINGS.iter().find(|s| s.key == "upscaler_mode").unwrap();
        let names: Vec<&str> = def.choices.iter().map(|c| c.text).collect();
        assert_eq!(
            names[..6],
            ["native", "ultra quality", "quality", "balanced", "performance", "ultra performance"]
        );
        // A number between the names is itself, one beside a name or between two percents the nearest.
        for (text, is) in [("0.71", "0.71"), ("71%", "0.71"), ("0.712", "0.71"), ("0.6667", "quality"), ("0.67", "quality"), ("0.333", "ultra performance"), ("100%", "native")] {
            let pick = super::parse(def, text).flatten().expect(text);
            assert_eq!(def.choices[pick].text, is, "{text}");
        }
        assert_eq!(["0.2", "1.2", "71", "turbo"].map(|text| super::parse(def, text)), [None; 4]);
        assert_eq!(
            super::victory_writes_for_opt("upscaler_mode", Some("0.71")),
            vec![("VICTORY_MENU_DLSS".to_owned(), "0.71".to_owned())]
        );
        for alias in ["native", "dlaa", "DLAA", "1.0"] {
            let pick = super::parse(def, alias).flatten().expect(alias);
            assert_eq!(def.choices[pick].text, "native", "{alias}");
        }
        for alias in ["ultra quality", "ultra_quality", "ultra-quality", "ultraquality", "0.77"] {
            let pick = super::parse(def, alias).flatten().expect(alias);
            assert_eq!(def.choices[pick].text, "ultra quality", "{alias}");
            assert!((def.choices[pick].value - 0.77).abs() < 1e-6);
        }
        assert_eq!(
            super::victory_writes_for_opt("upscaler_mode", Some("native")),
            vec![("VICTORY_MENU_DLSS".to_owned(), "dlaa".to_owned())]
        );
        assert_eq!(
            super::victory_writes_for_opt("upscaler_mode", Some("ultra quality")),
            vec![("VICTORY_MENU_DLSS".to_owned(), "ultraquality".to_owned())]
        );
        assert_eq!(
            super::victory_writes_for_opt("upscaler_mode", Some("ultra performance")),
            vec![("VICTORY_MENU_DLSS".to_owned(), "ultraperformance".to_owned())]
        );
    }

    #[test]
    fn save_data_and_share_prefer_xiaohu_over_victory() {
        use std::ffi::OsStr;
        use std::path::PathBuf;

        assert_eq!(super::save_share::save_env_path(None, None), None);
        assert_eq!(
            super::save_share::save_env_path(None, Some(OsStr::new(r"D:\legacy-saves"))),
            Some(PathBuf::from(r"D:\legacy-saves"))
        );
        assert_eq!(
            super::save_share::save_env_path(
                Some(OsStr::new(r"D:\xiaohu-saves")),
                Some(OsStr::new(r"D:\legacy-saves")),
            ),
            Some(PathBuf::from(r"D:\xiaohu-saves"))
        );
        assert_eq!(
            super::save_share::save_env_path(
                Some(OsStr::new("")),
                Some(OsStr::new(r"D:\legacy-saves")),
            ),
            Some(PathBuf::from(r"D:\legacy-saves"))
        );
    }

    #[test]
    fn fps_pill_save_clears_stale_xiaohu_fps_line() {
        let home = xiaohu_core::test_home::TestHome::new("fps-pill-alias");
        let path = home.victory_settings();
        std::fs::write(&path, "XIAOHU_FPS_LINE=1\r\nXIAOHU_RT_COUNTERS=1\r\n").unwrap();

        let d = def("fps_pill");
        assert_eq!(d.xiaohu_var, Some("XIAOHU_FPS_LINE"));
        super::sync_victory_for_extra(d, "0").expect("save fps_pill");

        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("VICTORY_FPS_LINE=0\r\n"), "{saved:?}");
        assert!(saved.contains("XIAOHU_FPS_LINE=\r\n"), "{saved:?}");
        assert!(saved.contains("XIAOHU_RT_COUNTERS=1\r\n"), "{saved:?}");
    }

    #[test]
    fn frame_generation_save_clears_stale_xiaohu_framegen_aliases() {
        let home = xiaohu_core::test_home::TestHome::new("framegen-alias");
        let path = home.victory_settings();
        std::fs::write(
            &path,
            "XIAOHU_FRAMEGEN=1\r\nXIAOHU_FRAMEGEN_X=4\r\nXIAOHU_FRAME_GENERATION=4x\r\nXIAOHU_RT_COUNTERS=1\r\n",
        )
        .unwrap();

        super::sync_victory_for_opt("frame_generation", Some("off"));

        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("VICTORY_MENU_FRAMEGEN=0\r\n"), "{saved:?}");
        assert!(saved.contains("XIAOHU_FRAMEGEN=\r\n"), "{saved:?}");
        assert!(saved.contains("XIAOHU_FRAMEGEN_X=\r\n"), "{saved:?}");
        assert!(saved.contains("XIAOHU_FRAME_GENERATION=\r\n"), "{saved:?}");
        assert!(saved.contains("XIAOHU_RT_COUNTERS=1\r\n"), "{saved:?}");
    }

    #[test]
    fn frame_rate_save_clears_stale_xiaohu_frame_interval_ms() {
        let home = xiaohu_core::test_home::TestHome::new("frame-rate-alias");
        let path = home.victory_settings();
        std::fs::write(
            &path,
            "XIAOHU_FRAME_INTERVAL_MS=33\r\nXIAOHU_FRAME_RATE=30\r\nXIAOHU_RT_COUNTERS=1\r\n",
        )
        .unwrap();

        // Any whole number is saved as it is, and stands alone.
        super::sync_victory_for_opt("frame_rate", Some("47"));
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("VICTORY_MENU_FPS=47\r\n"), "{saved:?}");
        assert!(saved.contains("VICTORY_FRAME_INTERVAL_MS=\r\n"), "{saved:?}");

        super::sync_victory_for_opt("frame_rate", Some("uncapped"));

        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("VICTORY_MENU_FPS=1000\r\n"), "{saved:?}");
        assert!(saved.contains("VICTORY_FRAME_INTERVAL_MS=0\r\n"), "{saved:?}");
        assert!(saved.contains("XIAOHU_FRAME_INTERVAL_MS=\r\n"), "{saved:?}");
        assert!(saved.contains("XIAOHU_FRAME_RATE=\r\n"), "{saved:?}");
        assert!(saved.contains("XIAOHU_RT_COUNTERS=1\r\n"), "{saved:?}");
    }

    /// Settings-menu start options are written to the settings file and read at
    /// startup, so any option variable that entered the warm manifest's identity
    /// would discard `warm-map.bin` on the next start. Every start option keeps
    /// the warm manifest except hardware ray tracing, which changes translated
    /// shaders and pipelines, and the calmer indoor light, which takes another build
    /// of one replacement and so another pipeline; an option added later must be
    /// classified here.
    #[test]
    fn every_start_variable_is_classified_for_the_warm_manifest() {
        const IN_THE_IDENTITY: [&str; 4] =
            ["XIAOHU_HW_RT", "VICTORY_HW_RT", "XIAOHU_GI_HOLD", "VICTORY_GI_HOLD"];
        let mut vars = Vec::new();
        for def in super::EXTRAS {
            vars.push(def.victory_var);
            if let Some(x) = def.xiaohu_var
                && x != def.victory_var
            {
                vars.push(x);
            }
        }
        for named in ["XIAOHU_DISPLAY_MODE", "XIAOHU_PERF_OVERLAY"]
            .iter()
            .chain(&IN_THE_IDENTITY)
        {
            assert!(vars.contains(named), "{named} is no start option's variable: {vars:?}");
        }
        for var in vars {
            assert_eq!(
                xiaohu_gpu::pipeline::keeps_warm_manifest(var),
                !IN_THE_IDENTITY.contains(&var),
                "{var}: a start option's variable the warm manifest treats otherwise than listed here"
            );
        }
    }

    #[test]
    fn effective_title_value_preserves_jitter_only_when_opt_in_and_external_upscaler() {
        assert_eq!(super::effective_title_value("taa", 0.0, false, true), 0.0);
        assert_eq!(super::effective_title_value("taa", 0.0, true, false), 0.0);
        assert_eq!(super::effective_title_value("taa", 0.0, true, true), 1.0);
        assert_eq!(super::effective_title_value("taa", 2.0, true, true), 2.0);
        assert_eq!(super::effective_title_value("frame_rate", 1000.0, false, false), 59.0);
    }

    #[test]
    fn reset_debounce_holds_until_quiet_or_menu_close() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let hold = Some(t0 + super::RESET_DEBOUNCE);
        assert!(super::reset_hold_due(None, t0));
        assert!(!super::reset_hold_due(hold, t0));
        assert!(!super::reset_hold_due(hold, t0 + super::RESET_DEBOUNCE - Duration::from_millis(1)));
        assert!(super::reset_hold_due(hold, t0 + super::RESET_DEBOUNCE));
        // Rapid second click shifts the deadline forward; closing clears it to None.
        let t1 = t0 + Duration::from_millis(200);
        let shifted = Some(t1 + super::RESET_DEBOUNCE);
        assert!(!super::reset_hold_due(shifted, t0 + super::RESET_DEBOUNCE));
        assert!(super::reset_hold_due(shifted, t1 + super::RESET_DEBOUNCE));
        assert!(super::reset_hold_due(None, t1));
    }

    #[test]
    fn the_upscalers_rest_reads_a_number_of_milliseconds() {
        use std::time::Duration;
        for (raw, ms) in [(None, 1500), (Some("0"), 0), (Some(" 750 "), 750), (Some("soon"), 1500), (Some("99999"), 10_000)] {
            assert_eq!(super::upscaler_rest_for(raw), Duration::from_millis(ms), "{raw:?}");
        }
    }
}

#[cfg(test)]
mod screen_gradient_legacy_tests {
    use super::*;

    fn empty_opts() -> Vec<Opt> {
        SETTINGS
            .iter()
            .map(|def| Opt {
                def,
                wanted: None,
                running: None,
                running_env: None,
                queued: None,
                title: None,
                env: None,
                source: Source::Default,
            })
            .collect()
    }

    #[test]
    fn legacy_screen_gradient_follows_vignette_until_explicitly_set() {
        let file = file::File::parse("vignette = off\n");
        let mut opts = empty_opts();
        let vignette = opts.iter().position(|o| o.def.key == "vignette").unwrap();
        let gradient = opts.iter().position(|o| o.def.key == "screen_gradient").unwrap();
        opts[vignette].wanted = parse(opts[vignette].def, "off").unwrap();

        assert_eq!(
            legacy_screen_gradient_pick(&file, &opts),
            Some(opts[vignette].wanted)
        );

        opts[vignette].wanted = parse(opts[vignette].def, "on").unwrap();
        assert_eq!(
            legacy_screen_gradient_pick(&file, &opts),
            Some(opts[vignette].wanted)
        );

        // Chosen outside settings.ini: not the vignette's to change.
        for source in [Source::VictorySettings, Source::EnvOrLauncher] {
            opts[gradient].wanted = parse(opts[gradient].def, "off").unwrap();
            opts[gradient].source = source;
            assert_eq!(legacy_screen_gradient_pick(&file, &opts), None);
            // Set back to its default there, it follows again.
            opts[gradient].wanted = None;
            assert_eq!(legacy_screen_gradient_pick(&file, &opts), Some(opts[vignette].wanted));
        }
        opts[gradient].source = Source::Default;

        let mut explicit = file.clone();
        explicit.set("screen_gradient", "off", xiaohu_game::settings::Page::Picture);
        opts[gradient].wanted = parse(opts[gradient].def, "off").unwrap();
        assert_eq!(legacy_screen_gradient_pick(&explicit, &opts), None);
        assert_eq!(
            opts[gradient].wanted,
            parse(opts[gradient].def, "off").unwrap()
        );
    }

    #[test]
    fn unknown_env_key_in_settings_ini_hints_victory_settings_txt() {
        let p = Path::new("settings.ini");
        let env_msg = unknown_key_warning(p, 3, "XIAOHU_SHADER_REPLACE");
        assert!(env_msg.starts_with("settings: settings.ini line 3: unknown key `XIAOHU_SHADER_REPLACE`, ignored"));
        assert!(env_msg.contains("victory-settings.txt"));

        let legacy_env = unknown_key_warning(p, 4, "victory_nan_scrub");
        assert!(legacy_env.contains("victory-settings.txt"));

        let typo = unknown_key_warning(p, 5, "old_typo");
        assert_eq!(typo, "settings: settings.ini line 5: unknown key `old_typo`, ignored");
    }
}

#[cfg(test)]
mod menu_audit_tests {
    use super::*;

    #[test]
    fn sync_victory_clears_shadowing_aliases_for_opts_and_extras() {
        let _guard = test_globals();
        let home = xiaohu_core::test_home::TestHome::new("menu-audit-alias-clear");
        let seed = concat!(
            "XIAOHU_SHARPENING=0.5\r\n",
            "VICTORY_SHADOW_SHARPNESS=50%\r\n",
            "XIAOHU_TEARING=0\r\n",
            "VICTORY_HDR=1\r\n",
            "VICTORY_HDR_MAX_NITS=1000\r\n",
            "VICTORY_HDR_PAPER_WHITE=200\r\n",
        );
        std::fs::write(home.victory_settings(), seed).unwrap();

        sync_victory_for_opt("upscaler_sharpening", Some("off"));
        sync_victory_for_opt("shadow_sharpness", Some("75%"));
        sync_victory_for_opt("vsync", Some("off"));

        let hdr = EXTRAS.iter().find(|e| e.key == "hdr").unwrap();
        let peak = EXTRAS.iter().find(|e| e.key == "hdr_peak").unwrap();
        let pw = EXTRAS.iter().find(|e| e.key == "hdr_paper_white").unwrap();
        sync_victory_for_extra(hdr, "0").unwrap();
        sync_victory_for_extra(peak, "").unwrap();
        sync_victory_for_extra(pw, "").unwrap();

        let out = std::fs::read_to_string(home.victory_settings()).unwrap();
        assert!(out.contains("VICTORY_NIS_SHARPEN=off\r\n"), "{out:?}");
        assert!(out.contains("XIAOHU_SHARPENING=\r\n"), "{out:?}");
        assert!(out.contains("XIAOHU_SHADOW_SHARPNESS=75%\r\n"), "{out:?}");
        assert!(out.contains("VICTORY_SHADOW_SHARPNESS=\r\n"), "{out:?}");
        assert!(out.contains("XIAOHU_VSYNC=0\r\n"), "{out:?}");
        assert!(out.contains("XIAOHU_TEARING=\r\n"), "{out:?}");
        assert!(out.contains("XIAOHU_HDR=0\r\n"), "{out:?}");
        assert!(out.contains("VICTORY_HDR=\r\n"), "{out:?}");
        assert!(out.contains("XIAOHU_HDR_MAX_NITS=\r\n"), "{out:?}");
        assert!(out.contains("VICTORY_HDR_MAX_NITS=\r\n"), "{out:?}");
        assert!(out.contains("XIAOHU_HDR_PAPER_WHITE=\r\n"), "{out:?}");
        assert!(out.contains("VICTORY_HDR_PAPER_WHITE=\r\n"), "{out:?}");
    }

    /// The rows as `load` has them after `settings.ini` named the choices given.
    fn rows_from_ini(chosen: &[(&str, &str)]) -> Vec<ExtraOpt> {
        EXTRAS
            .iter()
            .map(|def| {
                let idx = chosen
                    .iter()
                    .find(|(key, _)| *key == def.key)
                    .map(|(key, value)| parse_extra(def, value).unwrap_or_else(|| panic!("{key} = {value}")));
                ExtraOpt {
                    def,
                    wanted: idx.unwrap_or(def.default_idx),
                    running: idx.unwrap_or(def.default_idx),
                    env_fixed: None,
                    source: if idx.is_some() { Source::SettingsIni } else { Source::Default },
                }
            })
            .collect()
    }

    #[test]
    fn a_choice_only_settings_ini_has_waits_for_the_next_start_and_gets_its_line() {
        let mut rows = rows_from_ini(&[
            ("hdr", "on"),
            ("hdr_peak", "1000"),
            ("graphics_preset", "low"),
            ("road_ahead", "off"),   // its default
            ("room_light", "on"),    // has an empty line: the player's "default"
            ("ray_tracing", "on"),   // read from settings.ini itself
            ("skip_intro", "on"),    // the same
            ("steady_shadows", "on"), // live
        ]);
        let found = choices_without_effect(&mut rows, |name| name == "VICTORY_AMBIENT_ROOM_NEAR");
        assert_eq!(
            found,
            [("XIAOHU_PRESET_KEY", "0x7c3f7b63"), ("XIAOHU_HDR", "1"), ("XIAOHU_HDR_MAX_NITS", "1000")]
        );
        for row in &rows {
            let waits = ["hdr", "hdr_peak", "graphics_preset"].contains(&row.def.key);
            if row.def.key != "ray_tracing" {
                assert_eq!(row.pending_restart(), waits, "{}", row.def.key);
            }
            assert_eq!(row.running != row.wanted, waits, "{}", row.def.key);
        }
        // What a Reset leaves in settings.ini brings nothing back.
        let mut rows = rows_from_ini(&[("hdr", "off"), ("graphics_preset", "default"), ("ps_input", "default")]);
        assert!(choices_without_effect(&mut rows, |_| false).is_empty());
        for def in EXTRAS {
            assert!(parse_extra(def, "default").is_none_or(|idx| idx == def.default_here()), "{} = default", def.key);
        }
    }

    /// Windows' HDR was off at the start: the title draws SDR, whatever the row was on.
    #[test]
    fn hdr_that_never_came_up_is_turned_off_without_a_restart() {
        let mut rows = rows_from_ini(&[("hdr", "on")]);
        let row = rows.iter_mut().find(|row| row.def.key == "hdr").unwrap();
        assert_eq!(row.in_effect_idx_with(|| true), row.wanted, "left on, it is what the next start takes");
        row.wanted = 0;
        assert_eq!(row.in_effect_idx_with(|| true), 0);
        assert_eq!(row.def.choices[0].0, "off");
        assert_eq!(row.in_effect_idx_with(|| false), row.running, "HDR is shown: off waits for a restart");
        let mut peak = rows_from_ini(&[("hdr_peak", "1000")]);
        let peak = peak.iter_mut().find(|row| row.def.key == "hdr_peak").unwrap();
        peak.wanted = 0;
        assert_eq!(peak.in_effect_idx_with(|| panic!("asked for the HDR row alone")), peak.running);
    }

    #[test]
    fn every_row_that_needs_a_line_has_a_word_for_each_choice() {
        let rows: Vec<&ExtraDef> =
            EXTRAS.iter().filter(|def| !def.live && !READ_FROM_THE_INI.contains(&def.key)).collect();
        assert_eq!(rows.len(), 24, "a new restart row: does its switch read settings.ini, or the environment alone?");
        for def in rows {
            for (idx, choice) in def.choices.iter().enumerate() {
                assert!(idx == def.default_idx || !choice.1.is_empty(), "{} = {}", def.key, choice.0);
            }
        }
    }

    /// Where a folder without a file is played with an older one, the start writes no first line by itself.
    #[test]
    fn an_older_settings_file_is_not_hidden_by_the_start() {
        let _guard = test_globals();
        let home = xiaohu_core::test_home::TestHome::new("older-counts");
        let own = home.victory_settings();
        let older = own.with_file_name("older-settings.txt");
        std::fs::write(&older, "XIAOHU_HDR=1\r\n").unwrap();
        let _ = std::fs::remove_file(&own);
        assert!(file::victory_txt::stands_in_for(&own, Some(&older)));
        // None read, or the folder's own: nothing is hidden.
        assert!(!file::victory_txt::stands_in_for(&own, None));
        assert!(!file::victory_txt::stands_in_for(&own, Some(&own)));
        std::fs::write(&own, "# mine\r\n").unwrap();
        assert!(!file::victory_txt::stands_in_for(&own, Some(&older)));
    }

    #[test]
    fn the_carried_lines_go_beside_what_the_player_wrote() {
        let _guard = test_globals();
        let home = xiaohu_core::test_home::TestHome::new("carry-choices");
        std::fs::write(home.victory_settings(), "# mine\r\nVICTORY_CUSTOM_KEEP=42\r\n").unwrap();
        let lines = file::victory_txt::read_all();
        let mut rows = rows_from_ini(&[("mnk_preset", "modern"), ("ds5_triggers", "classic")]);
        carry_choices(&mut rows, &lines);
        let text = std::fs::read_to_string(home.victory_settings()).unwrap();
        for line in ["# mine", "VICTORY_CUSTOM_KEEP=42", "XIAOHU_MNK_PRESET=modern", "VICTORY_DS5_TRIGGERS=classic"] {
            assert!(text.lines().any(|l| l == line), "{line}: {text:?}");
        }
        // At the next start the file names them: in effect, and nothing to carry.
        let lines = file::victory_txt::read_all();
        let mut rows = rows_from_ini(&[("mnk_preset", "modern"), ("ds5_triggers", "classic")]);
        carry_choices(&mut rows, &lines);
        assert!(rows.iter().all(|row| row.running == row.wanted));
        assert_eq!(std::fs::read_to_string(home.victory_settings()).unwrap(), text);
    }

    /// The console chosen in F1 goes along into a new folder, though the launcher names the mode's at every start.
    #[test]
    fn the_modes_console_does_not_hide_the_chosen_one() {
        let set = |name: &str| name == "VICTORY_MENU_CONSOLE";
        let found = |lines: &[(String, String)]| choices_without_effect(&mut rows_from_ini(&[("console", "series_s")]), |name| is_named(name, lines, set));
        assert_eq!(found(&[]), [("XIAOHU_CONSOLE", "series-s")]);
        // A line of the player's own counts, by the old name too.
        assert!(found(&[("VICTORY_MENU_CONSOLE".to_owned(), "series-x".to_owned())]).is_empty());
        assert!(found(&[("XIAOHU_CONSOLE".to_owned(), String::new())]).is_empty());
        // Any other variable that is set is a choice as before.
        assert!(is_named("XIAOHU_CONSOLE", &[], |_| true) && !is_named("VICTORY_MENU_CONSOLE", &[], |_| true));
    }

    #[test]
    fn extras_resolve_victory_aliases_and_preserve_victory_source_for_display_mode() {
        let peak = EXTRAS.iter().find(|e| e.key == "hdr_peak").unwrap();
        let pw = EXTRAS.iter().find(|e| e.key == "hdr_paper_white").unwrap();
        let disp = EXTRAS.iter().find(|e| e.key == "display_mode").unwrap();
        let mnk = EXTRAS.iter().find(|e| e.key == "mnk_mode").unwrap();
        let ds_icons = EXTRAS.iter().find(|e| e.key == "ds5_icons").unwrap();

        let vmap = vec![
            ("VICTORY_HDR_MAX_NITS".to_owned(), "1000".to_owned()),
            ("VICTORY_HDR_PAPER_WHITE".to_owned(), "200".to_owned()),
            ("XIAOHU_DISPLAY_MODE".to_owned(), "borderless".to_owned()),
        ];
        assert_eq!(
            resolve_extra_from_victory_and_env(peak, &vmap, &|_| None),
            Some((4, Source::VictorySettings))
        );
        assert_eq!(
            resolve_extra_from_victory_and_env(pw, &vmap, &|_| None),
            Some((4, Source::VictorySettings))
        );
        assert_eq!(
            resolve_extra_from_victory_and_env(disp, &vmap, &|k| {
                (k == "XIAOHU_DISPLAY_MODE").then(|| "borderless".to_owned())
            }),
            Some((2, Source::VictorySettings))
        );
        assert_eq!(parse_extra(mnk, "pad"), Some(0));
        assert_eq!(parse_extra(mnk, "mnk"), Some(1));
        assert_eq!(parse_extra(ds_icons, "0"), Some(0));
        assert_eq!(parse_extra(ds_icons, "xbox"), Some(0));
        assert_eq!(parse_extra(ds_icons, "playstation"), Some(1));
        assert_eq!(parse_extra(ds_icons, ""), Some(2));
    }

    #[test]
    fn alt_enter_persists_when_display_mode_was_saved_in_victory_settings() {
        let _guard = test_globals();
        let home = xiaohu_core::test_home::TestHome::new("menu-audit-alt-enter");
        let ini_path = home.path().join("settings.ini");
        std::fs::write(&ini_path, "[xiaohu]\ndisplay_mode = borderless\n").unwrap();
        std::fs::write(
            home.victory_settings(),
            "XIAOHU_DISPLAY_MODE=borderless\r\nVICTORY_DISPLAY_MODE=borderless\r\n",
        )
        .unwrap();
        let mut extras: Vec<ExtraOpt> = EXTRAS
            .iter()
            .map(|def| ExtraOpt {
                def,
                wanted: def.default_idx,
                running: def.default_idx,
                env_fixed: None,
                source: Source::Default,
            })
            .collect();
        let dm = extras.iter_mut().find(|e| e.def.key == "display_mode").unwrap();
        dm.wanted = 2;
        dm.running = 2;
        dm.source = Source::VictorySettings;
        let mut s = State {
            path: ini_path.clone(),
            file: file::File::parse("[xiaohu]\ndisplay_mode = borderless\n"),
            opts: Vec::new(),
            extras,
            unknown_keys: Vec::new(),
            menu: menu::Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        alt_enter_switched_state(&mut s, 1, true);
        let vic = std::fs::read_to_string(home.victory_settings()).unwrap();
        assert!(vic.contains("XIAOHU_DISPLAY_MODE=windowed\r\n"), "{vic:?}");
        assert!(vic.contains("VICTORY_DISPLAY_MODE=\r\n"), "{vic:?}");
        assert_eq!(s.file.get("display_mode"), Some("windowed"));
    }

    /// An open menu shows the mode Alt+Enter switched to at once; a closed one stays closed.
    #[test]
    fn alt_enter_shows_an_open_menu_again() {
        let _guard = test_globals();
        let home = xiaohu_core::test_home::TestHome::new("menu-alt-enter-open");
        let ini_path = home.path().join("settings.ini");
        let mut extras: Vec<ExtraOpt> = EXTRAS
            .iter()
            .map(|def| ExtraOpt {
                def,
                wanted: def.default_idx,
                running: def.default_idx,
                env_fixed: None,
                source: Source::Default,
            })
            .collect();
        let dm = extras.iter_mut().find(|e| e.def.key == "display_mode").unwrap();
        dm.wanted = 0;
        dm.running = 0;
        dm.source = Source::VictorySettings;
        let mut s = State {
            path: ini_path,
            file: file::File::parse(""),
            opts: Vec::new(),
            extras,
            unknown_keys: Vec::new(),
            menu: menu::Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        let mut shown = |open: bool, to: usize| {
            s.menu.open = open;
            let before = menu::SHOW_COUNT.get();
            alt_enter_switched_state(&mut s, to, false);
            menu::SHOW_COUNT.get() - before
        };
        let counts = [shown(false, 2), shown(true, 1), shown(true, 2)];
        assert_eq!(counts, [0, 1, 1]);
    }

    #[test]
    fn console_and_ram_profile_default_to_mode_and_ignore_launcher_env_console() {
        let _guard = test_globals();
        let home = xiaohu_core::test_home::TestHome::new("console-ram-profile");
        let console = EXTRAS.iter().find(|e| e.key == "console").unwrap();
        let ram = EXTRAS.iter().find(|e| e.key == "ram_profile").unwrap();

        assert_eq!(parse_extra(console, ""), Some(0));
        assert_eq!(parse_extra(console, "default"), Some(0));
        assert_eq!(parse_extra(console, "series-s"), Some(1));
        assert_eq!(parse_extra(console, "series_s"), Some(1));
        assert_eq!(parse_extra(console, "Series X"), Some(2));
        assert_eq!(parse_extra(console, "ps5"), None);

        assert_eq!(parse_extra(ram, ""), Some(0));
        assert_eq!(parse_extra(ram, "default"), Some(0));
        assert_eq!(parse_extra(ram, "0"), Some(1));
        assert_eq!(parse_extra(ram, "off"), Some(1));
        assert_eq!(parse_extra(ram, "1"), Some(2));
        assert_eq!(parse_extra(ram, "true"), Some(2));
        assert_eq!(parse_extra(ram, "maybe"), None);

        // Launcher-set VICTORY_MENU_CONSOLE in process env leaves Console at Default (as the mode has it).
        assert_eq!(
            resolve_extra_from_victory_and_env(console, &[], &|k| {
                (k == "VICTORY_MENU_CONSOLE").then(|| "series-s".to_owned())
            }),
            None
        );
        // Saved VICTORY_MENU_CONSOLE in victory-settings.txt is still read.
        let from_file = vec![("VICTORY_MENU_CONSOLE".to_owned(), "series-s".to_owned())];
        assert_eq!(
            resolve_extra_from_victory_and_env(console, &from_file, &|_| None),
            Some((1, Source::VictorySettings))
        );
        // Saving to default writes an empty XIAOHU_CONSOLE= and clears stale aliases.
        std::fs::write(
            home.victory_settings(),
            "VICTORY_MENU_CONSOLE=series-s\r\nVICTORY_CONSOLE=series-s\r\nVICTORY_RAM16_PROFILE=1\r\n",
        )
        .unwrap();
        sync_victory_for_extra(console, "").unwrap();
        sync_victory_for_extra(ram, "1").unwrap();
        let text = std::fs::read_to_string(home.victory_settings()).unwrap();
        assert!(text.contains("XIAOHU_CONSOLE=\r\n"), "{text:?}");
        assert!(text.contains("VICTORY_CONSOLE=\r\n"), "{text:?}");
        assert!(text.contains("VICTORY_MENU_CONSOLE=\r\n"), "{text:?}");
        assert!(text.contains("XIAOHU_RAM16_PROFILE=1\r\n"), "{text:?}");
        assert!(text.contains("VICTORY_RAM16_PROFILE=\r\n"), "{text:?}");
    }
}
