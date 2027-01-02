//! The settings menu's look, as Xiaohu Native's F1 menu draws it (`crate::panels::f1::base::gpu::overlay::dmenu`, from
//! Xiaohu Native's own menu): the tabs along the top, the rows of the tab on the left, what the row
//! picked does and the values it takes on the right. The rows, their values and what
//! changing them does are the menu's (`super::menu`); this file says which tab and section a
//! row is in and hands what the box shows to Xiaohu Native's painter, which paints a picture the
//! size of the box only when something changes; the overlay blends it over the middle of the
//! game's picture. M switches to the classic panel; if the picture cannot be painted the
//! classic panel is shown instead.

use super::base::ready::not_ready;
use std::sync::Arc;
#[path = "studio.rs"]
pub(super) mod studio;
#[path = "front.rs"]
pub(super) mod front;

use crate::panels::f1::base::game::settings::{Page, When};

use crate::panels::f1::base::gpu::overlay::dmenu::{self, BarSpot};

use crate::panels::f1::base::modules::gameinput::bindings::{self, Action};
use crate::panels::f1::base::modules::gameinput::mouse;

use super::{State, icons, neural};
use crate::panels::f1::base::core::i18n::{said, said_whole};
use crate::panels::brand::canvas::MenuIcon;
use super::menu::{self, BACK, CONFIRM, DOWN, LEFT, NEXT_PAGE, PREV_PAGE, RESET, RESET_ALL, RIGHT, UP};

/// Where the cursor is in the new look.
#[derive(Default)]
pub(super) struct Place {
    pub(super) shortcut: Option<dmenu::Hit>,
    studio: studio::Studio,
    pub(super) expert: bool,
    /// A bar menu (Profile, or the save button's chevron) opened from the simple view's
    /// footer: it is drawn over the footer, and closing it gives the footer its focus back.
    footer_menu: bool,
    tab: usize,
    /// Per tab: the row picked (an index into the tab's rows).
    row: Vec<usize>,
    /// Asking whether to reset the tab's options to their defaults.
    ask_reset: bool,
    /// After a preset is applied: `(ray_reconstruction, frame_generation)` that stayed on, offering one click to turn off.
    pub(super) ask_stay: Option<(bool, bool)>,
    /// Choosing a value of the row from its list (Enter opened it): the
    /// value the cursor is on.
    pub(super) choosing: Option<usize>,
    /// The last input came from a pad: its buttons are shown at the foot.
    pub(super) pad: bool,
    /// Where the mouse was at the last poll: hover picks a row only when it moved.
    last_cursor: Option<(u32, u32)>,
    /// The last click, if it opened a page or asked something: the second press of a double click is no click of its own there.
    last_press: Option<(mouse::MenuClick, std::time::Instant)>,
    /// The tab under the mouse (lit).
    hover_tab: Option<usize>,
    /// The list's first row on a tab, as last painted or as the wheel put it, and whether the
    /// picked row may be off it (the wheel moved the page): `dmenu::MenuView::top`.
    top: Option<(usize, usize, bool)>,
    /// The search box: the words typed while it is open ('/' opens it, Esc closes it), and
    /// the tab it was opened from (the results are a tab of their own, the last).
    search: Option<String>,
    search_from: usize,
    /// When the live card was last read (it is read again every second while F1 shows).
    pub(super) live_at: Option<std::time::Instant>,
    /// The action bar under the list has the focus: the place on it (none: the list).
    pub(super) bar: Option<BarSpot>,
    /// The bar's menu that is open (from which place) and its entry with the focus, an
    /// index into [`entries`].
    pub(super) open: Option<(BarSpot, usize)>,
    /// CONTROLLER BINDINGS' FIND A BUTTON is waiting for a pad button ([`find_poll`]):
    /// whether for everything to be let go first, and since when.
    finding: Option<(bool, std::time::Instant)>,
    /// MAP CONTROLLER BUTTONS is asking for a generic pad's buttons one by one ([`map_poll`]).
    mapping: Option<Mapping>,
    /// The render scale's bar was moved, and its value is not given yet.
    pub(super) moved: Option<super::render_scale::Moved>,
    /// The first page shows the rows of the screen, which its row "Screen" opens ([`front`]).
    screen: bool,
}

/// MAP CONTROLLER BUTTONS under way: the step (an index into [`MAP_STEPS`]), the
/// button numbers taken so far (0 none), whether it waits for everything to be let
/// go, and since when the step waits for a press.
#[derive(Clone, Copy, Debug)]
pub(super) struct Mapping {
    step: usize,
    taken: [u16; 20],
    wait: bool,
    since: std::time::Instant,
    /// The pad's D-pad is a hat (read as the D-pad already): its four steps are left out.
    skip_dpad: bool,
}

/// MAP_STEPS' D-pad steps.
const MAP_DPAD: std::ops::Range<usize> = 12..16;

/// What MAP CONTROLLER BUTTONS asks for, in `XIAOHU_NATIVE_PAD_BUTTONS`' order.
const MAP_STEPS: [&str; 20] = [
    "A", "B", "X", "Y", "LB", "RB", "LT", "RT", "View / Back / Select", "Menu / Start", "LS (left stick click)",
    "RS (right stick click)", "D-pad up", "D-pad down", "D-pad left", "D-pad right", "R4 / right back paddle",
    "L4 / left back paddle", "PR / second right paddle", "PL / second left paddle",
];

/// How long a step waits for a press before it is left empty.
const MAP_SKIP_AFTER: std::time::Duration = std::time::Duration::from_secs(8);

/// The rows changed while the game runs, oldest first: QUICK's CHANGED THIS SESSION.
static RECENT: std::sync::Mutex<Vec<Item>> = std::sync::Mutex::new(Vec::new());
const RECENT_MAX: usize = 6;

/// A row was changed: it joins CHANGED THIS SESSION (where it stays put, so the cursor on
/// it does not jump).
fn note_recent(item: Item) {
    let setting = matches!(
        item,
        Item::Opt(_) | Item::Start(_) | Item::Text | Item::See | Item::Console | Item::KeyboardDriving | Item::Mnk | Item::Profile
    );
    let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
    if setting && !recent.contains(&item) {
        recent.push(item);
        if recent.len() > RECENT_MAX {
            recent.remove(0);
        }
    }
}

/// A row of a tab: an option (an index into the state's) or the menu's style.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Item {
    Opt(usize),
    Console,
    See,
    /// The size of the new look's text.
    Text,
    /// NVIDIA's shader heap.
    Neural(&'static str),
    /// One of `super::extra::STARTS`.
    Start(usize),
    /// Writes every F10 setting to a shareable `.ini` (`super::share`).
    Export,
    /// Reads such a file, chosen in a dialog, and applies it.
    Import,
    /// Writes only the key bindings and the controller's bindings and macros (`super::share`).
    ExportControls,
    /// Reads such a file (or a whole settings export) and applies only those.
    ImportControls,
    /// Starts the game again (two presses): at once (`look.restart`), after
    /// preloading the shaders (`look.preload`) or after clearing them
    /// (`look.clear_shaders`); the text keys' prefix.
    Restart(&'static str),
    /// Keyboard driving (takes effect after a restart).
    KeyboardDriving,
    /// Xiaohu Native's Tools actions (`super::tools`): reset all to play defaults,
    /// export and import the game's save, auto-detect run again, zip logs
    /// for a bug report, close, save and close the game, save.
    ResetAll,
    ExportSave,
    ImportSave,
    AutoDetect,
    ZipLogs,
    /// Opens the settings advisor (`super::studio`), where the benchmark is.
    Benchmark,
    /// "Tune my PC" (`super::tune`): its page, where a goal is picked.
    Tune,
    /// The page of the player's own picture settings under names (`super::mine`).
    MyProfiles,
    /// Player profiles (`crate::panels::f1::base::profiles`): add one, and restart to choose who plays.
    AddPlayer,
    SwitchPlayer,
    Close,
    SaveQuit,
    SaveNow,
    /// Xiaohu Native's MOUSE AND KEYBOARD: `enabled` in `controls.ini`, at once.
    Mnk,
    /// One of Xiaohu Native's KEY BINDINGS: a control of `mouse::CONTROLS`; Enter,
    /// then a key or mouse button puts it on it.
    Bind(usize),
    /// The key layout (`mouse::Profile`: classic, modern, custom), at once.
    Profile,
    /// KEYBIND PRESETS: Enter lists the saved and shared presets (`super::keybinds`).
    KeybindPresets,
    /// An action: every key, the mouse's sensitivity and its switches back to
    /// their defaults (`mouse::reset_defaults`), on a second press.
    ResetControls,
    /// CONTROLLER BINDINGS: Enter, then a pad button takes the cursor to its row.
    PadFind,
    /// OTHER CONTROLLERS' MAP CONTROLLER BUTTONS: Enter asks for a generic pad's buttons
    /// one by one (kept in `controls.ini`); reset goes back to the pad's own layout.
    PadMap,
    /// A pad button's binding (`bindings::BUTTONS`' index): what it does, one of
    /// `bindings::ACTIONS`, kept in `settings.ini`'s `[controller]`.
    PadBind(usize),
    /// Whether mods of a kind are loaded at the start (`super::mods`).
    Mods(super::mods::Which),
    /// A mod: its place in `super::mods::entries`. Enter lists what can be done with it.
    Mod(usize),
    /// Copies a mod chosen in a dialog into its folder.
    ModAdd,
    /// Copies an unpacked mod folder chosen in a dialog as one entry.
    ModAddFolder,
    /// Shows the folder of the mods in File Explorer.
    ModOpen,
    /// How many of the game's textures are a mod's (`super::mods::textures`). To be read only.
    ModTextures,
    /// What our calls into the loaded mods take (`super::bench_mods`). To be read only.
    ModCost,
    /// Starts the comparison with and without mods; wants a second press.
    ModCompare,
    /// The first page's own rows ([`front`]): the render scale in three words, the upscaler, ray tracing as on or off, ...
    Sharp,
    Way,
    Rays,
    /// ... the page of the screen and the way back from it, and the pages as they always were.
    Screen,
    ToFront,
    AllSettings,
}

struct Section {
    title: &'static str,
    items: Vec<Item>,
}

struct Tab {
    name: &'static str,
    sections: Vec<Section>,
}

/// The tested options' places: tab, then its sections and their keys. A
/// key that is not an option is passed over; `*style` is the menu's style.
const LAYOUT: &[(&str, &[(&str, &[&str])])] = &[
    // QUICK: the rows players change most, drawn as cards (each still in its own tab), then
    // the rows changed this session (`tabs`).
    (
        QUICK,
        &[("look.section.quick", &["+picture_preset", "resolution", "frame_rate", "upscaler", "upscaler_mode", "frame_generation", "+ray_tracing", "reflex"])],
    ),
    // Xiaohu Native's F1 order: picture, screen effects, lighting, memory, frame
    // generation, display and info, stats panel, controls, tools.
    (
        "look.tab.picture",
        // Xiaohu Native's Picture rows in Xiaohu Native's order (`super::picture`): PRESETS, RESOLUTION, CONSOLE, ASPECT
        // RATIO, DLSS, FRAME RATE CAP, REFLEX, GPU, DLSS MODEL, SHARPEN AMOUNT,
        // SHARPENER, TEXTURE LOD BIAS; the base's own beside the Xiaohu Native row
        // nearest them.
        &[
            ("look.section.presets", &["+picture_preset", "+fps60", "+extra_fps", "+optimised"]),
            ("look.mine.title", &["*my_profiles"]),
            (
                "look.section.output",
                &["resolution", "*console", "+aspect_ratio", "+ultrawide", "+ultrawide_scale", "+supersampling", "+stretch", "+pause_bars", "+cutscene_bars", "upscaler", "upscaler_mode", "scaling_mode", "frame_rate", "reflex", "+reflex_own_lead", "+second_queue", "+shorter_waits", "frame_warp", "frame_warp_reach", "+adapter"],
            ),
            ("look.section.upscaler", &["+dlss_preset", "upscaler_sharpening", "+sharpener"]),
            ("look.section.detail", &["+mip_bias", "+aniso", "taa", "draw_distance", "car_detail_distance", "+far_detail", "+leaner_objects", "+fine_hair"]),
            ("look.section.world", &["crowd_density", "traffic_density"]),
            ("look.section.ray_tracing", &["+ray_tracing", "+rayless_light", "+rt_faster", "+faster_rays", "+ray_reconstruction", "+rr_preset", "+rr_raw", "+water_filter", "reflection_quality", "+hw_rt_host", "+hw_rt_positions", "+hw_rt_compact"]),
        ],
    ),
    (
        "look.tab.effects",
        &[
            (
                "look.section.effects",
                &["+vignette", "+aim_vignette", "+darkening_strength", "+screen_gradient", "+screen_overlay", "+film_grain", "+lens_flare", "+depth_of_field", "+heat_haze", "+fog_filter", "+deband", "+weather"],
            ),
            ("look.section.blur", &["motion_blur", "motion_blur_limit", "motion_blur_scale"]),
        ],
    ),
    (
        "look.tab.lighting",
        &[(
            "look.section.image",
            &[
                "+light_estimate",
                "+shadow_lift",
                "exposure",
                "color_temperature",
                "+picture_grade",
                "+picture_contrast",
                "+picture_saturation",
                "+picture_highlights",
                "+picture_shadows",
                "gamma",
                "+neutral_probe",
                "+reflection_estimate",
                "+fog_cap",
                "+water_light",
                "+leave_out",
                "+repainted_textures",
                "+chroma_scrub",
                "+mirror_light",
            ],
        )],
    ),
    // Shadows: sun shadows and ray-traced ones here, the title's own shadow settings (untested) under them.
    (
        "look.tab.shadows",
        &[
            ("look.section.sun_shadows", &["+crisp_shadows", "+far_car_shadows"]),
            ("look.section.rt_shadows", &["+distant_rt_shadows"]),
        ],
    ),
    (
        "look.tab.memory",
        &[
            ("look.section.memory", &["+eight_gb", "+card_budget", "+stream_budget", "+texture_store", "+rebar", "+rrb", "nvapi_cvv"]),
            // Xiaohu Native's Memory rows: its texture quality is the base's texture
            // detail (one row); the rest from `extra::STARTS`.
            ("look.section.copies", &["+wc_no_back", "+inplace_view", "+soft_views", "+texture_no_wait"]),
            ("look.section.texture_memory", &["texture_detail", "+texture_nearest", "+texture_near", "sharper_textures", "+sharp_at_speed", "+texture_pass_budget"]),
            ("look.section.ram", &["+host_cache", "+ram_trim", "+pipeline_release", "+audio_heap_lock"]),
        ],
    ),
    (
        "look.tab.frames",
        &[
            ("look.section.generation", &["frame_generation", "frame_generator", "+fg_keep_full", "+fg_room", "+fg_few_real_warn", "stay_under_screen", "quicker_controls", "neural_forecast", "+fg_backend", "+fsr4_int8", "+cutscene_gate", "+movie_gate"]),
        ],
    ),
    (
        "look.tab.display",
        &[
            // Xiaohu Native's order: what is on the screen, then the window, the start and the rest.
            ("look.section.indicators", &["+what_limits_fps", "+fps_line", "+panel_corner", "+advisor"]),
            ("look.section.hud", &["hud_placement", "hud_scale"]),
            ("look.section.language", &["language"]),
            ("look.section.output", &["+display_mode", "+monitor", "+hdr", "+hdr_paper_white", "+hdr_max_nits", "sync_interval", "+tearing", "+pace"]),
            ("look.section.start", &["+skip_intro", "+skip_start", "+dark_title"]),
            ("look.section.power", &["+keep_awake", "+background_fps", "+pause_idle", "+record_side", "+cores"]),
            ("look.section.achievements", &["+achievements", "+pause_entries"]),
            ("look.section.screenshots", &["+screenshot_folder", "+phone_photos", "+photo_mode"]),
            ("look.section.sound", &["+quiet_behind", "+dsp_gain"]),
        ],
    ),
    (
        "look.tab.stats",
        &[
            (
                "look.section.panels",
                &[
                    "+panel_shown",
                    "+building_notice",
                    "+perf_overlay",
                    "+stats_see",
                    "+stats_fps",
                    "+stats_game",
                    "+stats_picture",
                    "+stats_gpu",
                    "+stats_gpu_temp",
                    "+stats_memory",
                    "+stats_cpu",
                    "+stats_specs",
                    "+stats_graphs",
                    "+stats_cost",
                    "+panel_scale",
                    "+panel_opacity",
                ],
            ),
            ("look.section.panel_small", &["+panel_small_detail"]),
        ],
    ),
    (
        "look.tab.controls",
        &[
            // Xiaohu Native's Controls page: CONTROLS, MOUSE AND KEYBOARD, MOUSE CAPTURE,
            // ENGLISH KEYBOARD; the mouse's rows with DIRECT MOUSE AIM and MAP KEY
            // SPEED; the pads' with OTHER CONTROLLERS and STADIA CONTROLLER; and
            // KEY BINDINGS' list (`fill_bindings`).
            (SHARE_CONTROLS, &[]),
            ("look.section.input", &["+controls", "*mnk", "+pc_controls", "+game_keyboard", "+mouse_capture", "+english_keyboard"]),
            (
                "look.section.mouse",
                &["+sensitivity", "+native_mouse", "+invert_y", "+lmb_melee", "+menu_mouse", "+wheel_invert",
                    "+mouse_linear_look", "+wheel_sensitivity", "+map_drag_invert", "+map_drag_sensitivity", "+map_key_speed"],
            ),
            (
                "look.section.camera",
                &[
                    "first_person",
                    "+view_notice",
                    "+view_key",
                    "first_person_fov",
                    "first_person_vehicle_fov",
                    "third_person_fov",
                    "third_person_vehicle_fov",
                    "+vehicle_auto_center",
                ],
            ),
            ("look.section.vehicle", &["*keyboard_driving", "+gas_rise", "+fly_keys", "+wheel_hold"]),
            ("look.section.binding_options", &["+bindings_only"]),
            (
                "look.section.pad",
                &[
                    "+prompts",
                    "+dualsense",
                    "+ds_link",
                    "+generic_pads",
                    "*pad_map",
                    "+hid_pads",
                    "+sc_haptics",
                    "+sc_gyro",
                    "+pad_left_dead",
                    "+pad_left_sens",
                    "+pad_left_curve",
                    "+pad_right_dead",
                    "+pad_right_sens",
                    "+pad_right_curve",
                    "+pad_trigger_dead",
                ],
            ),
            (
                "look.section.dualsense",
                &[
                    "+ds_haptics", "+ds_haptics_boost", "+ds_triggers", "+ds_speed_limiter", "+ds_trigger_strength", "+ds_aim_trigger", "+ds_shoot_trigger",
                    "+ds_brake_trigger", "+ds_gas_trigger", "+ds_stiffness", "+ds_gyro", "+ds_speaker", "+ds_speaker_volume", "+ds_phone", "+ds_police_radio",
                    "+ds_mute_button", "+ds_lightbar", "+ds_lightbar_first", "+ds_lightbar_second", "+ds_police_lights", "+ds_wanted_stars",
                ],
            ),
            (
                "look.section.touchpad",
                &[
                    "+ds_touchpad", "+ds_touch_speed", "+ds_touch_invert", "+ds_swipe_up", "+ds_swipe_down", "+ds_swipe_left", "+ds_swipe_right",
                    "+ds_swipe_up_hold", "+ds_swipe_down_hold", "+ds_swipe_left_hold", "+ds_swipe_right_hold",
                ],
            ),
            (
                "look.section.vibration",
                &[
                    "+vibration_strength",
                    "+trigger_vibration_strength",
                    "+vibration_game",
                    "+vibration_braking",
                    "+vibration_traction",
                    "+vibration_shifts",
                    "+vibration_damage",
                    "+vibration_crashes",
                    "+vibration_landings",
                    "+vibration_gunfire",
                ],
            ),
            (PAD_BINDINGS, &[]),
            ("look.section.key_strength", &["+lt_strength", "+rt_strength", "+strength_step"]),
            (BINDINGS, &[]),
        ],
    ),
    (
        "look.tab.tools",
        // What the menu does (profiles, export, preload, save...) is on the action bar under
        // every tab ([`entries`]), not here.
        &[
            ("look.section.menu", &["*benchmark", "*tune", "*see", "*text", "+menu_key", "+menu_opens", "+menu_layout", "+menu_graphs"]),
            ("look.section.folders", &["*zip_logs"]),
            ("look.section.shaders", &["+preload_workers", "+more_shaders"]),
        ],
    ),
    // Xiaohu Native's last tab (`super::advanced`), its rows in Xiaohu Native's order.
    (
        "look.tab.advanced",
        &[
            (
                "look.section.renderer",
                &[
                    "+early_depth",
                    "+relay",
                    "+card_steps",
                    "+placed_fills",
                    "+narrow_barriers",
                    "+indirect_batch",
                    "+card_buffers_min_kb",
                    "+port_constants",
                    "+thin",
                    "+join_parts",
                    "+async_submit",
                    "+recording_threads",
                    "+light_halves",
                    "+bake_flush_narrow",
                ],
            ),
            ("look.section.title_fixes", &["+rain_range", "+record_guard", "+skip_title_asserts"]),
        ],
    ),
];

/// The section of KEY BINDINGS (Xiaohu Native's): a row per control of
/// `mouse::CONTROLS`, filled in by [`fill_bindings`].
const BINDINGS: &str = "look.section.bindings";

/// CONTROLLER BINDINGS: FIND A BUTTON, then a row per pad button
/// (`bindings::BUTTONS`), filled in by [`fill_pad_bindings`].
const PAD_BINDINGS: &str = "look.section.pad_bindings";
/// The Controls page's first section: Import controls and Export controls (key bindings and
/// the controller's bindings and macros only), filled in by [`fill_share_controls`].
const SHARE_CONTROLS: &str = "look.section.share_controls";

fn fill_share_controls(tabs: &mut [Tab]) {
    for section in tabs.iter_mut().flat_map(|t| t.sections.iter_mut()).filter(|s| s.title == SHARE_CONTROLS) {
        section.items = vec![Item::ImportControls, Item::ExportControls];
    }
}

fn fill_pad_bindings(tabs: &mut [Tab]) {
    for section in tabs.iter_mut().flat_map(|t| t.sections.iter_mut()).filter(|s| s.title == PAD_BINDINGS) {
        section.items = std::iter::once(Item::PadFind).chain((0..bindings::BUTTONS.len()).map(Item::PadBind)).collect();
    }
}

/// How long FIND A BUTTON waits for a press.
const FIND_FOR: std::time::Duration = std::time::Duration::from_secs(10);

/// A pad button's name in the language shown.
fn pad_button_name(i: usize) -> String {
    t(&format!("look.padbind.button.{}", bindings::BUTTONS[i].key)).to_owned()
}

/// An action's name in the language shown.
fn pad_action_name(a: Action) -> String {
    match a {
        Action::Title => t("look.padbind.action.default").to_owned(),
        Action::Off => t("look.padbind.action.none").to_owned(),
        Action::Menu => t("look.padbind.action.menu").to_owned(),
        Action::StatsPanel => t("look.padbind.action.stats_panel").to_owned(),
        Action::FirstPerson => t("look.padbind.action.first_person").to_owned(),
        Action::Screenshot => t("look.padbind.action.screenshot").to_owned(),
        Action::Macro(m) => crate::panels::f1::base::core::i18n::format("look.padbind.action.macro", &[&(m + 1)]),
        Action::Pad(bit) => {
            let name = bindings::BUTTONS.iter().position(|b| b.bit == bit).map(pad_button_name).unwrap_or_default();
            crate::panels::f1::base::core::i18n::format("look.padbind.action.pad", &[&name])
        }
    }
}

/// The index in `bindings::ACTIONS` of what button `i` is bound to.
fn pad_action_index(i: usize) -> usize {
    let now = bindings::binding(i);
    bindings::ACTIONS.iter().position(|&a| a == now).unwrap_or(0)
}

/// Button `i` bound to `bindings::ACTIONS[to]`: at once, and kept in `settings.ini`.
fn set_pad_binding(s: &mut State, i: usize, to: usize) {
    let Some(&action) = bindings::ACTIONS.get(to) else { return };
    if bindings::binding(i) == action || !super::file_again(s) {
        return;
    }
    bindings::set_binding(i, action);
    s.file.set_in(&bindings::key_of(i), &action.text(), bindings::SECTION);
    match super::save(&s.path, &s.file.text()) {
        Ok(()) => tracing::info!(
            "settings       menu: controller {} -> {} ({})",
            bindings::key_of(i),
            action.text(),
            s.path.display()
        ),
        Err(e) => s.menu.note = Some(crate::panels::f1::base::core::i18n::format("look.padbind.not_saved", &[&e])),
    }
}

/// Whether MAP CONTROLLER BUTTONS is asking.
pub(super) fn mapping_now(s: &State) -> bool {
    s.menu.look.mapping.is_some()
}

/// MAP CONTROLLER BUTTONS starts: with a generic pad open, it asks for A first.
fn start_mapping(s: &mut State) {
    use crate::panels::f1::base::modules::gameinput::generic_count;
    if generic_count() == 0 {
        s.menu.note = Some(t("look.padmap.no_pad").to_owned());
        return;
    }
    let skip_dpad = crate::panels::f1::base::modules::gameinput::generic_has_hat();
    s.menu.look.mapping = Some(Mapping { step: 0, taken: [0; 20], wait: true, since: std::time::Instant::now(), skip_dpad });
    bindings::finding(true);
    s.menu.note = Some(map_prompt(0));
}

fn map_prompt(step: usize) -> String {
    crate::panels::f1::base::core::i18n::format("look.padmap.prompt", &[&said_whole(MAP_STEPS[step]), &(step + 1)])
}

/// The map's end: kept when anything was taken (`save`), the note given.
fn finish_mapping(s: &mut State, taken: [u16; 20], save: bool) {
    s.menu.look.mapping = None;
    bindings::finding(false);
    if !save || taken.iter().all(|&n| n == 0) {
        s.menu.note = Some(t("look.padmap.cancelled").to_owned());
        return;
    }
    let text = crate::panels::f1::base::modules::gameinput::generic_text_of(&taken);
    tracing::info!("controls       generic pad buttons mapped: {text}");
    s.menu.note = Some(match mouse::set_pad_buttons(Some(&text)) {
        Ok(_) if std::env::var_os("XIAOHU_NATIVE_PAD_BUTTONS").is_some() => crate::panels::f1::base::core::i18n::format("look.padmap.env_wins", &[&text]),
        Ok(_) => crate::panels::f1::base::core::i18n::format("look.padmap.done", &[&text]),
        Err(e) => crate::panels::f1::base::core::i18n::format("look.padmap.not_saved", &[&e]),
    });
}

/// One poll while MAP CONTROLLER BUTTONS asks: none when it does not; else whether the
/// menu needs drawing again. Each step waits for everything to be let go, then takes
/// the next generic pad button pressed (one already taken is refused); Backspace, or
/// [`MAP_SKIP_AFTER`] without a press, leaves the step empty; Enter keeps what was
/// taken and ends; Esc ends without keeping anything.
pub(super) fn map_poll(s: &mut State, raw_vks: &[u8], now: std::time::Instant) -> Option<bool> {
    let mut m = s.menu.look.mapping?;
    let pad = crate::panels::f1::base::modules::gameinput::generic_held();
    let step = map_step(&mut m, &pad, raw_vks, now);
    s.menu.look.mapping = Some(m);
    match step {
        MapStep::Waiting => Some(false),
        MapStep::Cancel => {
            finish_mapping(s, m.taken, false);
            Some(true)
        }
        MapStep::Done => {
            finish_mapping(s, m.taken, true);
            Some(true)
        }
        MapStep::Taken(other) => {
            s.menu.note = Some(crate::panels::f1::base::core::i18n::format("look.padmap.taken", &[&said_whole(MAP_STEPS[other]), &said_whole(MAP_STEPS[m.step])]));
            Some(true)
        }
        MapStep::Next => {
            s.menu.note = Some(map_prompt(m.step));
            Some(true)
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum MapStep {
    Waiting,
    Cancel,
    Done,
    /// The button pressed is already the one for that step.
    Taken(usize),
    Next,
}

/// [`map_poll`]'s steps on their own: `pad` the generic buttons held, `keys` the keys.
fn map_step(m: &mut Mapping, pad: &[u16], keys: &[u8], now: std::time::Instant) -> MapStep {
    if keys.contains(&0x1B) {
        return MapStep::Cancel;
    }
    if m.wait {
        if pad.is_empty() && keys.is_empty() {
            m.wait = false;
            m.since = now;
        }
        return MapStep::Waiting;
    }
    if keys.contains(&0x0D) {
        return MapStep::Done;
    }
    let number = if keys.contains(&0x08) || now.duration_since(m.since) >= MAP_SKIP_AFTER {
        0
    } else if let Some(&b) = pad.first() {
        if let Some(other) = m.taken.iter().position(|&n| n == b) {
            m.wait = true;
            return MapStep::Taken(other);
        }
        b
    } else {
        return MapStep::Waiting;
    };
    m.taken[m.step] = number;
    m.step += 1;
    if m.skip_dpad && MAP_DPAD.contains(&m.step) {
        m.step = MAP_DPAD.end;
    }
    m.wait = true;
    m.since = now;
    if m.step >= MAP_STEPS.len() { MapStep::Done } else { MapStep::Next }
}

/// FIND A BUTTON no longer waits (F1 closed, or it found one).
pub(super) fn stop_finding(s: &mut State) {
    s.menu.look.finding = None;
    // MAP CONTROLLER BUTTONS too (F1 closed): nothing is kept.
    s.menu.look.mapping = None;
    bindings::finding(false);
}

/// One poll while FIND A BUTTON waits: none when it does not; else whether it is over (a
/// button found, Esc, or [`FIND_FOR`] passed). It waits for everything to be let go, then
/// takes the cursor to the row of the next pad button pressed: the most particular of
/// what is down (the touchpad's click over the View it also gives).
pub(super) fn find_poll(s: &mut State, held: u32, raw_vks: &[u8], now: std::time::Instant) -> Option<bool> {
    let (wait, since) = s.menu.look.finding?;
    let down = bindings::raw_held();
    if raw_vks.contains(&0x1B) || now.duration_since(since) >= FIND_FOR {
        stop_finding(s);
        s.menu.note = Some(t("look.padbind.find.none").to_owned());
        return Some(true);
    }
    if wait {
        if down == 0 && held & CONFIRM == 0 {
            s.menu.look.finding = Some((false, since));
        }
        return Some(false);
    }
    let Some(i) = bindings::BUTTONS.iter().rposition(|b| down & b.bit != 0) else {
        return Some(false);
    };
    stop_finding(s);
    let tabs = tabs(s);
    let found = tabs.iter().enumerate().filter(|(_, tab)| !matches!(tab.name, front::FRONT | QUICK | SEARCH)).find_map(|(ti, tab)| {
        rows(tab).iter().position(|&item| item == Item::PadBind(i)).map(|ri| (ti, ri))
    });
    if let Some((ti, ri)) = found {
        s.menu.look.tab = ti;
        s.menu.look.row.resize(tabs.len().max(ti + 1), 0);
        s.menu.look.row[ti] = ri;
        s.menu.look.top = None;
        s.menu.look.bar = None;
    }
    s.menu.note = Some(crate::panels::f1::base::core::i18n::format("look.padbind.find.found", &[&pad_button_name(i)]));
    Some(true)
}

/// The rows of KEY BINDINGS' section: the key layout (the classic F10
/// Controls tab's profile), every control the keys and mouse buttons can be
/// put on, then the action that resets them all (its Reset defaults).
fn fill_bindings(tabs: &mut [Tab], profile: mouse::Profile) {
    for section in tabs.iter_mut().flat_map(|t| t.sections.iter_mut()).filter(|s| s.title == BINDINGS) {
        section.items = [Item::Profile, Item::KeybindPresets].into_iter()
            .chain(mouse::CONTROLS.iter().enumerate()
                .filter(|(_, meta)| mouse::supports_binding(profile, meta.key))
                .map(|(i, _)| Item::Bind(i)))
            .chain(std::iter::once(Item::ResetControls))
            .collect();
    }
}

/// The key layouts' names, in `mouse::Profile::ALL`'s order.
fn profile_name(p: mouse::Profile) -> &'static str {
    t(match p {
        mouse::Profile::XiaohuNative => "look.profile.xiaohu_native",
        mouse::Profile::Classic => "look.profile.classic",
        mouse::Profile::Modern => "look.profile.modern",
        mouse::Profile::Custom => "look.profile.custom",
    })
}

fn profile_index() -> usize {
    mouse::Profile::ALL.iter().position(|&p| p == mouse::profile()).unwrap_or(0)
}

/// The key layout set (live, kept in `controls.ini`), as the classic tab does.
fn set_profile(s: &mut State, to: usize) {
    let p = mouse::Profile::ALL[to.min(mouse::Profile::ALL.len() - 1)];
    if p == mouse::profile() {
        return;
    }
    match mouse::set_profile(p) {
        Ok(path) => tracing::info!("settings       menu: key layout -> {} ({})", p.as_str(), path.display()),
        Err(e) => s.menu.note = Some(crate::panels::f1::base::core::i18n::format("look.mnk.not_saved", &[&e])),
    }
}

/// Whether MOUSE AND KEYBOARD is fixed by what goes first: `XIAOHU_NATIVE_CONTROLS`
/// (pad or mnk) or `XIAOHU_NATIVE_MNK`.
fn mnk_fixed() -> Option<&'static str> {
    if mouse::controls_mode() != mouse::ControlsMode::Auto {
        Some("XIAOHU_NATIVE_CONTROLS")
    } else if std::env::var_os("XIAOHU_NATIVE_MNK").is_some_and(|v| !v.is_empty()) && !super::by_menu("XIAOHU_NATIVE_MNK") {
        Some("XIAOHU_NATIVE_MNK")
    } else {
        None
    }
}

/// A control's keys as KEY BINDINGS shows them: none in the language shown.
fn binding_shown(control: usize) -> String {
    let shown = mouse::format_binding(mouse::CONTROLS[control].key);
    if shown == "(unbound)" { t("look.bind.none").to_owned() } else { shown }
}

/// The untested options' tabs, by their keys.
const UNTESTED_TABS: [&str; 4] = ["look.tab.quality", "look.tab.shadows", "look.tab.textures", "look.tab.water"];

/// The Xiaohu Native tab each group of untested options sits in (as [`UNTESTED_TABS`]): the
/// title's quality settings under Picture, its shadows and water under Lighting, its
/// textures under Memory (where Xiaohu Native keeps texture quality), each a section of its own
/// named by the group.
const UNTESTED_INTO: [&str; 4] = ["look.tab.picture", "look.tab.shadows", "look.tab.memory", "look.tab.lighting"];

/// The QUICK tab, first: its first section's rows drawn as cards.
const QUICK: &str = "look.tab.quick";
/// The search's results: a tab after the others, shown while the box is open.
const SEARCH: &str = "look.tab.search";
/// The results' section (its heading says how many match).
const RESULTS: &str = "look.section.results";

fn untested_tab(key: &str) -> usize {
    if key.contains("shadow") || key.starts_with("rt_") {
        1
    } else if key.starts_with("water") || key.starts_with("volumetrics") {
        3
    } else if key.starts_with("tex_")
        || key.contains("lod")
        || key.contains("texture")
        || key.contains("mip")
        || key.contains("cull")
        || key.contains("decoration")
        || key == "object_detail_distance"
    {
        2
    } else {
        0
    }
}

/// The tabs with the options there are, every option in one of them.
fn tabs(s: &State) -> Vec<Tab> {
    let find = |key: &str| s.opts.iter().position(|o| o.def.key == key);
    let mut placed = vec![false; s.opts.len()];
    let mut tabs: Vec<Tab> = LAYOUT
        .iter()
        .map(|(name, sections)| Tab {
            name,
            sections: sections
                .iter()
                .map(|(title, keys)| Section {
                    title,
                    items: keys
                        .iter()
                        .filter_map(|&k| {
                            if k == "*see" {
                                return Some(Item::See);
                            }
                            if k == "*text" {
                                return Some(Item::Text);
                            }
                            if let Some(item) = tools_item(k) {
                                return Some(item);
                            }
                            if k == "*keyboard_driving" {
                                return Some(Item::KeyboardDriving);
                            }
                            if k == "*mnk" {
                                return Some(Item::Mnk);
                            }
                            if k == "*pad_map" {
                                return Some(Item::PadMap);
                            }
                            if let Some(key) = k.strip_prefix('+') {
                                if key == "ultrawide_scale" && !crate::engine::budget::wide() {
                                    return None;
                                }
                                return super::extra::start(key).map(Item::Start);
                            }
                            if k == "*console" {
                                return Some(Item::Console);
                            }
                            // Tested options, and an untested one a section names (it then
                            // leaves the untested group).
                            let o = find(k).filter(|&o| matches!(s.opts[o].def.page, Page::Picture | Page::Untested))?;
                            placed[o] = true;
                            // The native wide plane replaces the two corner-only radar controls.
                            if matches!(k, "hud_placement" | "hud_scale") && crate::engine::budget::wide() {
                                return None;
                            }
                            // Frame Warp only where the card offers it (NGX ready).
                            if (k == "frame_warp" || k == "frame_warp_reach") && !crate::panels::f1::base::gpu::dlss::framewarp::offered() {
                                return None;
                            }
                            Some(Item::Opt(o))
                        })
                        .collect(),
                })
                .collect(),
        })
        .collect();
    let after_picture = tabs.iter().position(|t| t.name == "look.tab.picture").map_or(1, |i| i+1);
    tabs.insert(after_picture, Tab {
        name: "DLSS 5",
        sections: vec![Section {
            title: "Neural rendering",
            items: neural::rows().map(Item::Neural).collect(),
        }],
    });
    fill_bindings(&mut tabs, mouse::profile());
    fill_pad_bindings(&mut tabs);
    // Controls was a mile long: Input mode Controller leaves out the keyboard's and mouse's
    // sections, Keyboard and mouse the controller's; Auto leaves out the keyboard's while a
    // pad is in hand. Search finds them all (anth_iv, 12-17).
    if s.menu.look.search.is_none() {
        let mode = menu::value(s, "controls").or_else(|| std::env::var("XIAOHU_NATIVE_CONTROLS").ok()).unwrap_or_default();
        let (no_keys, no_pad) = match mode.trim() {
            "pad" | "dualsense" => (true, false),
            "mnk" => (false, true),
            _ => (s.menu.look.pad, false),
        };
        if let Some(controls) = tabs.iter_mut().find(|t| t.name == "look.tab.controls") {
            for sec in &mut controls.sections {
                sec.items.retain(|&item| !super::base::ready::left_out(item));
            }
            controls.sections.retain(|sec| !sec.items.is_empty() || sec.title == SHARE_CONTROLS);
            controls.sections.retain(|sec| {
                let keys = matches!(sec.title, BINDINGS | "look.section.mouse" | "look.section.key_strength" | "look.section.binding_options");
                let pad = matches!(sec.title, PAD_BINDINGS | "look.section.pad" | "look.section.vibration");
                !(keys && no_keys || pad && no_pad)
            });
        }
    }
    fill_share_controls(&mut tabs);
    // Tested options this layout does not name: under "Other" in the first tab.
    let other: Vec<Item> = (0..s.opts.len())
        .filter(|&o| !placed[o] && s.opts[o].def.page == Page::Picture)
        .map(Item::Opt)
        .collect();
    if let Some(picture) = tabs.iter_mut().find(|t| t.name == "look.tab.picture") {
        picture.sections.push(Section { title: "look.section.other", items: other });
    }
    let mut untested: Vec<Vec<Item>> = vec![Vec::new(); UNTESTED_TABS.len()];
    for (o, opt) in s.opts.iter().enumerate() {
        // (One the title does not read has no row: `base::settings::shown`.)
        if opt.def.page == Page::Untested && !placed[o] && super::base::settings::shown(opt.def.key) {
            untested[untested_tab(opt.def.key)].push(Item::Opt(o));
        }
    }
    for ((title, into), items) in UNTESTED_TABS.iter().zip(UNTESTED_INTO).zip(untested) {
        match tabs.iter_mut().find(|t| t.name == into) {
            Some(tab) => tab.sections.push(Section { title, items }),
            None => tabs.push(Tab { name: title, sections: vec![Section { title, items }] }),
        }
    }
    // MODS: the two switches; once one is on, how to add one and what there is.
    let mut switches = vec![Item::Mods(super::mods::Which::Plain), Item::Mods(super::mods::Which::Vise)];
    if super::mods::any_on(s) {
        switches.extend([Item::ModAdd, Item::ModAddFolder, Item::ModOpen]);
    }
    tabs.push(Tab {
        name: "look.tab.mods",
        sections: vec![
            Section { title: "look.section.mods", items: switches },
            Section { title: "look.section.mods_installed", items: super::mods::textures().map(|_| Item::ModTextures).into_iter().chain((0..super::mods::entries(s).len()).map(Item::Mod)).collect() },
            Section { title: "look.section.mods_cost", items: if xiaohu_native_loader::loaded_mods().is_some() { vec![Item::ModCost, Item::ModCompare] } else { Vec::new() } },
        ],
    });
    for t in &mut tabs {
        t.sections.retain(|s| !s.items.is_empty());
    }
    tabs.retain(|t| !t.sections.is_empty());
    if !s.menu.look.expert {
        // Preserve each section and its settings, including dynamically populated bindings.
        let mut pages: Vec<Tab> = Vec::new();
        for page in tabs {
            let name = match page.name {
                "look.tab.effects" | "look.tab.lighting" | "look.tab.shadows"
                | "look.tab.frames" | "look.tab.memory" => "look.tab.picture",
                "look.tab.stats" => "look.tab.display",
                "look.tab.tools" => "look.tab.advanced",
                other => other,
            };
            if let Some(group) = pages.iter_mut().find(|g| g.name == name) {
                group.sections.extend(page.sections);
            } else {
                pages.push(Tab { name, sections: page.sections });
            }
        }
        let order = [QUICK, "look.tab.picture", "DLSS 5", "look.tab.controls", "look.tab.display", "look.tab.advanced", "look.tab.mods"];
        pages.sort_by_key(|p| order.iter().position(|&k| k == p.name).unwrap_or(order.len()));
        tabs = pages;
    }
    // Search keeps the full catalog. Outside search, keep specialized controls in Expert.
    if !s.menu.look.expert && s.menu.look.search.is_none() {
        for page in &mut tabs {
            if page.name == "look.tab.controls" {
                for section in &mut page.sections {
                    section.items.retain(|i| !matches!(*i, Item::Start(n) if super::extra::FINE.contains(&super::extra::STARTS[n].key)));
                }
            }
            if !matches!(page.name,"look.tab.picture"|"look.tab.advanced"|"DLSS 5") {continue}
            for section in &mut page.sections {
                section.items.retain(|i|match *i {
                    Item::Opt(o)=>simple(s.opts[o].def.key)&&!unused(s,&s.opts[o]),
                    Item::Start(n) if matches!(super::extra::STARTS[n].key, "faster_rays" | "leaner_objects") => true,
                    Item::Start(n)=>matches!(super::extra::STARTS[n].key,
                        "picture_preset"|"fps60"|"extra_fps"|"optimised"|"reflex_own_lead"|"second_queue"|"aspect_ratio"|"ultrawide"|"ultrawide_scale"|"ray_tracing"|"rayless_light"|"rt_faster"|"ray_reconstruction"|"sharpener"|"shadow_lift"
                        |"shorter_waits"
                        |"fg_keep_full"|"fg_room"|"eight_gb"|"texture_nearest"|"texture_near"|"sharp_at_speed"|"far_detail"|"crisp_shadows"|"far_car_shadows"|"fine_hair"
                        // The menu's own layout: never only in Expert, or a column with its
                        // switch out of reach leaves no way back (anth_iv, 12-17).
                        |"menu_key"|"menu_opens"|"menu_layout"|"menu_graphs"
                        // (Off in every preset, as motion blur is, whose row is here too: who wants it back finds it.)
                        |"depth_of_field"
                        // (On by itself: who has trouble with it finds it without Expert.)
                        |"light_halves"
                        |"more_shaders"),
                    Item::Neural(_)=>true,
                    _=>true,
                });
            }
            page.sections.retain(|sec|!sec.items.is_empty());
            if page.sections.is_empty(){page.sections.push(Section{title:"look.section.presets",items:vec![Item::Text,Item::See]});}
        }
    }
    // "Extra fps" stands under "60 fps" as well while that is on: the same row twice, so what one of them has the other has. (The search names it once.)
    if let (Some(sixty), Some(more)) = (super::extra::start("fps60"), super::extra::start(super::base::extra_fps::ROW))
        && super::extra::STARTS[sixty].values.get(super::extra::shown(s, sixty)).is_some_and(|value| value.0 == "1")
    {
        for section in tabs.iter_mut().filter(|t| t.name == "look.tab.picture").flat_map(|t| t.sections.iter_mut()) {
            if let Some(at) = section.items.iter().position(|item| *item == Item::Start(sixty)) {
                section.items.insert(at + 1, Item::Start(more));
            }
        }
    }
    // QUICK's second part: the rows changed this session that are not cards already.
    if let Some(quick) = tabs.iter_mut().find(|t| t.name == QUICK) {
        if let Some(first) = quick.sections.first_mut() {
            first.items.insert(6.min(first.items.len()), Item::Neural("enabled"));
        }
        let cards: Vec<Item> = quick.sections.first().map(|s| s.items.clone()).unwrap_or_default();
        // (Below the cards: "Tune my PC" finds their values by measuring. The simple view has no tab of the tools, where its own place is, and
        // nobody looks for it at the end of Advanced.)
        quick.sections.push(Section { title: "look.section.tune", items: vec![Item::Tune] });
        let pinned:Vec<_>=studio::pins(s).iter().copied().filter(|i|!cards.contains(i)).collect();
        if !pinned.is_empty(){quick.sections.push(Section{title:"look.simple.favorites",items:pinned.clone()});}
        let recent: Vec<Item> = RECENT.lock().unwrap_or_else(|e| e.into_inner()).iter().copied().filter(|i| !cards.contains(i) && !pinned.contains(i)).collect();
        if !recent.is_empty() {
            quick.sections.push(Section { title: "look.section.recent", items: recent });
        }
    }
    // The first page, over the same settings.
    tabs.insert(0, front::tab(s));
    // The search's results: every row whose name has all the words typed, once, in the
    // order of the tabs (not QUICK's copies). The English names count too: a language typed
    // through an input method (Chinese, Japanese, Korean) reaches the box as plain letters.
    if let Some(words) = &s.menu.look.search {
        let words: Vec<String> = words.split_whitespace().map(str::to_lowercase).collect();
        let mut found: Vec<Item> = Vec::new();
        for t in tabs.iter().filter(|t| !matches!(t.name, front::FRONT | QUICK)) {
            for section in &t.sections {
                for &item in &section.items {
                    if !found.contains(&item) && named(&words, || format!("{} {} {}", label_of(s, item), t_section(section.title), front::also(s, item))) {
                        found.push(item);
                    }
                }
            }
        }
        tabs.push(Tab { name: SEARCH, sections: vec![Section { title: RESULTS, items: found }] });
    }
    tabs
}

/// Whether the search's `words` (small letters) are all in `name`, in the language shown or
/// all in English; no words, no match.
fn named(words: &[String], name: impl Fn() -> String) -> bool {
    use crate::panels::f1::base::core::i18n;
    let has = |name: String| {
        let name = name.to_lowercase();
        words.iter().all(|w| name.contains(w.as_str()))
    };
    !words.is_empty() && (has(name()) || (i18n::language() != "en" && has(i18n::in_english(&name))))
}

/// The letter a key puts in the search box: the keyboard layout's own where it is a letter
/// or a digit (Cyrillic, umlauts), else the key's plain one.
fn search_letter(vk: u8) -> Option<char> {
    let plain = match vk {
        0x30..=0x39 | 0x41..=0x5A => Some((vk as char).to_ascii_lowercase()),
        0x60..=0x69 => Some((b'0' + (vk - 0x60)) as char),
        0x20 => Some(' '),
        0xBD | 0x6D => Some('-'),
        _ => None,
    };
    let own = if matches!(vk, 0x41..=0x5A | 0xBA..=0xC0 | 0xDB..=0xDF | 0xE2) { letter_typed(vk) } else { None };
    own.filter(|c| c.is_alphanumeric()).and_then(|c| c.to_lowercase().next()).or(plain)
}

/// A key's letter in the keyboard's layout, with Shift, Caps Lock and AltGr as held now.
fn letter_typed(vk: u8) -> Option<char> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyState, GetKeyboardLayout, MapVirtualKeyW, ToUnicodeEx};
    let mut state = [0u8; 256];
    // SAFETY: plain Win32 reads of the keyboard; the buffers are ours and sized as passed.
    unsafe {
        let down = |k: i32| GetAsyncKeyState(k) < 0;
        if down(0x10) {
            state[0x10] = 0x80;
            state[0xA0] = 0x80;
        }
        if GetKeyState(0x14) & 1 != 0 {
            state[0x14] = 0x01;
        }
        if down(0xA5) {
            // AltGr is Ctrl + Alt to the layout.
            state[0x11] = 0x80;
            state[0x12] = 0x80;
            state[0xA2] = 0x80;
            state[0xA5] = 0x80;
        }
        let mut buf = [0u16; 4];
        let scan = MapVirtualKeyW(u32::from(vk), 0);
        // Flag 4: the keyboard's dead-key state is left as it is.
        let n = ToUnicodeEx(u32::from(vk), scan, state.as_ptr(), buf.as_mut_ptr(), buf.len() as i32, 4, GetKeyboardLayout(0));
        if n == 1 {
            return char::from_u32(u32::from(buf[0])).filter(|c| !c.is_control());
        }
    }
    None
}

/// A section's heading in the language shown (the untested groups are named by tab keys).
fn t_section(title: &'static str) -> &'static str {
    t(title)
}

/// Which page is shown.
#[cfg(test)]
pub(super) fn page_now(s: &State) -> usize {
    s.menu.look.tab
}

/// Whether the settings advisor (or another page of the tools) is open.
#[cfg(test)]
pub(super) fn tools_open(s: &State) -> bool {
    studio::active(s)
}

/// Every row: its page, its place there and what it is.
#[cfg(test)]
pub(super) fn all_rows(s: &State) -> Vec<(usize, usize, Item)> {
    let of = |(tab, page): (usize, &Tab)| rows(page).into_iter().enumerate().map(|(at, item)| (tab, at, item)).collect::<Vec<_>>();
    tabs(s).iter().enumerate().flat_map(of).collect()
}

/// Turns to row `at` of a page, as the mouse over it does, and says what a click on it hits.
#[cfg(test)]
pub(super) fn point_to(s: &mut State, tab: usize, at: usize) -> dmenu::Hit {
    let n = tabs(s).len();
    let place = &mut s.menu.look;
    place.tab = tab;
    place.row.resize(n, 0);
    place.row[tab] = at;
    place.top = None;
    place.bar = None;
    place.shortcut = None;
    place.choosing = None;
    place.last_press = None;
    let lines = view(s).lines;
    let row = (0..lines.len()).filter(|&i| !matches!(lines[i], Line::Heading(_))).nth(at).expect("the row has a line");
    dmenu::Hit::Row { row, back: false, tag: false }
}

/// The values the list shows, and what is said of the row picked.
#[cfg(test)]
pub(super) fn reads(s: &State) -> (Vec<String>, String) {
    let v = view(s);
    let values = v.lines.into_iter().filter_map(|line| if let Line::Row { value, .. } = line { Some(value) } else { None }).collect();
    (values, v.help_text)
}

/// The last click, which opened or asked something, was so long ago.
#[cfg(test)]
pub(super) fn last_press_was(s: &mut State, ago: std::time::Duration) {
    let (_, at) = s.menu.look.last_press.as_mut().expect("a click that opened or asked something");
    *at = std::time::Instant::now() - ago;
}

/// What a press left behind: the page or the list that is open, what is said, and what the menu waits for.
#[cfg(test)]
pub(super) fn left_by(s: &State) -> String {
    let heading = view(s).lines.into_iter().find_map(|line| match line {
        Line::Heading(name) => Some(name),
        Line::Row { .. } => None,
    });
    let page = heading.filter(|_| page_open(s));
    let place = &s.menu.look;
    let waits = (menu::rebinding(s), place.finding.is_some(), place.mapping.is_some(), place.choosing);
    format!("page {page:?}, note {:?}, waits {waits:?}", s.menu.note)
}

/// What is in the search box, if it is open.
#[cfg(test)]
pub(super) fn searched(s: &State) -> Option<String> {
    s.menu.look.search.clone()
}

/// The names of the rows the search has found.
#[cfg(test)]
pub(super) fn found(s: &State) -> Vec<String> {
    let all = tabs(s);
    let results = all.iter().find(|tab| tab.name == SEARCH);
    results.iter().flat_map(|tab| &tab.sections).flat_map(|section| &section.items).map(|&item| label_of(s, item)).collect()
}

/// The rows that the menu says wait for a start.
#[cfg(test)]
pub(super) fn waiting_now(s: &State) -> Vec<String> {
    waiting_card(s, &tabs(s), false).map(|card| card.rows).unwrap_or_default()
}

/// Every row that does nothing here: its page, its name and why.
#[cfg(test)]
pub(super) fn dim_rows(s: &State) -> Vec<(String, String, &'static str)> {
    let of = |tab: &Tab| -> Vec<_> {
        let items = tab.sections.iter().flat_map(|section| &section.items);
        items.filter_map(|&item| Some((t(tab.name).to_owned(), label_of(s, item), not_ready(s, item)?))).collect()
    };
    tabs(s).iter().flat_map(of).collect()
}

/// A row's name as the list shows it (for the search).
fn label_of(s: &State, item: Item) -> String {
    match item {
        Item::Opt(o) => menu::setting_label(s.opts[o].def).to_owned(),
        Item::Start(i) => super::extra::words(super::extra::STARTS[i].key, "label").to_owned(),
        Item::Bind(i) => t(&mouse::name_key(mouse::CONTROLS[i].key)).to_owned(),
        Item::Text => t("look.text.label").to_owned(),
        Item::Neural(k) => neural::label(k),
        Item::See => t("look.see.label").to_owned(),
        Item::Console => t("look.console.label").to_owned(),
        Item::KeyboardDriving => t("controls.keyboard_driving.label").to_owned(),
        Item::Mnk => t("look.mnk.label").to_owned(),
        Item::Profile => t("look.profile.label").to_owned(),
        Item::ResetControls => t("look.reset_controls.label").to_owned(),
        Item::PadFind => t("look.padbind.find.label").to_owned(),
        Item::PadMap => t("look.padmap.label").to_owned(),
        Item::PadBind(i) => pad_button_name(i),
        Item::Mods(which) => which.label().to_owned(),
        Item::ModTextures => t("look.mods.textures.label").to_owned(),
        Item::ModCost => t("look.mods.cost.label").to_owned(),
        Item::Mod(i) => super::mods::entries(s).get(i).map(super::mods::name).unwrap_or_default(),
        Item::Sharp | Item::Way | Item::Rays | Item::Screen | Item::ToFront | Item::AllSettings => front::label(s, item),
        item => action_key(item).map(|key| t(&format!("{key}.label")).to_owned()).unwrap_or_default(),
    }
}

/// Whether the search box is open (its letters are not the menu's keys then).
pub(super) fn searching(s: &State) -> bool {
    s.menu.look.search.is_some()
}

/// The keys pressed this poll (down now, not at the last), for the search box: '/' opens
/// it; while open, letters, digits and spaces type, Backspace takes one back and Esc
/// closes it. Whether the menu is to be painted again.
pub(super) fn search_input(s: &mut State, pressed: &[u8]) -> bool {
    if s.menu.look.choosing.is_some() || s.menu.look.ask_reset || s.menu.look.ask_stay.is_some() || super::tools::list_open() {
        return false;
    }
    let Some(mut words) = s.menu.look.search.clone() else {
        if pressed.iter().any(|&vk| vk == 0xBF || vk == 0x6F) {
            s.menu.look.shortcut = None;
            s.menu.look.search_from = s.menu.look.tab;
            s.menu.look.search = Some(String::new());
            s.menu.look.tab = tabs(s).len() - 1;
            s.menu.look.row.resize(s.menu.look.tab + 1, 0);
            s.menu.look.row[s.menu.look.tab] = 0;
            s.menu.look.top = None;
            return true;
        }
        return false;
    };
    // A tab clicked while searching: the search is left for it.
    let results = tabs(s).len() - 1;
    if s.menu.look.tab != results {
        s.menu.look.search = None;
        return true;
    }
    let mut changed = false;
    for &vk in pressed {
        let typed = match vk {
            0x1B => {
                s.menu.look.search = None;
                s.menu.look.tab = s.menu.look.search_from;
                s.menu.look.top = None;
                return true;
            }
            0x08 => {
                changed |= words.pop().is_some();
                continue;
            }
            _ => match search_letter(vk) {
                Some(c) => c,
                None => continue,
            },
        };
        changed |= into_search(&mut words, typed);
    }
    if changed {
        search_for(s, words);
    }
    changed
}

/// One more letter for the search box, if there is room.
fn into_search(words: &mut String, letter: char) -> bool {
    let room = words.chars().count() < 32;
    if room {
        words.push(letter);
    }
    room
}

/// The search box has these words now: its first result is picked.
fn search_for(s: &mut State, words: String) {
    s.menu.look.search = Some(words);
    let results = tabs(s).len() - 1;
    s.menu.look.tab = results;
    s.menu.look.row.resize(results + 1, 0);
    s.menu.look.row[results] = 0;
    s.menu.look.top = None;
}

/// Words the player's input method (Chinese, Japanese, Korean) has finished: they go into
/// the search box. Whether the menu is to be painted again.
pub(super) fn typed(s: &mut State, text: &str) -> bool {
    if studio::types(s) {
        return studio::typed(s, text);
    }
    if s.menu.look.choosing.is_some() || s.menu.look.ask_reset || s.menu.look.ask_stay.is_some() || super::tools::list_open() {
        return false;
    }
    let Some(mut words) = s.menu.look.search.clone() else { return false };
    let mut changed = false;
    for c in text.chars().filter(|c| !c.is_control()).flat_map(char::to_lowercase) {
        // (An input method's space is as wide as its letters.)
        changed |= into_search(&mut words, if c.is_whitespace() { ' ' } else { c });
    }
    if changed {
        search_for(s, words);
    }
    changed
}

/// The note of a `STARTS` row this build cannot act on yet (Xiaohu Native's feature not in it):
/// shown dimmed, with the note in place of its help; none for a row that works.
/// Lighting rows that do nothing with the ray tracing the menu shows are dimmed too, live:
/// they open as soon as the Ray tracing row is set OFF.
fn waiting(s: &State, i: usize) -> Option<&'static str> {
    let key = super::extra::STARTS[i].key;
    if key == "aspect_ratio" {
        let size = opt_of(s, "resolution").and_then(value_of).map(crate::panels::f1::base::game::settings::size_of);
        return shape_note(size, super::extra::current(s, i));
    }
    if key == "ds_speed_limiter" {
        let triggers = super::extra::start("ds_triggers")?;
        let shown = super::extra::STARTS[triggers].values.get(super::extra::shown(s, triggers))?.0;
        return (shown == "0").then_some("look.start.ds_speed_limiter.needs_triggers");
    }
    if super::base::ready::start(key) {
        return None;
    }
    if let Some(why) = not_ready(s, Item::Start(i)) {
        return Some(why);
    }
    if super::advanced::waiting(i) {
        return Some("look.start.waiting");
    }
    let key = super::extra::STARTS[i].key;
    super::extra::not_in_build(key)
        .or_else(|| super::lighting::locked_note(key))
        .or_else(|| super::lighting::rays_note(s, key))
}

/// The note of the Aspect ratio row where it does nothing: a Resolution the player chose may have a shape of its own (`crate::settings`). A row that has
/// another shape stays open, to be put back.
fn shape_note(chosen: Option<(u32, u32)>, at: usize) -> Option<&'static str> {
    let has_its_own = chosen.is_some_and(|size| !crate::settings::can_be_reshaped(size));
    (at == 0 && has_its_own).then_some("look.shape.own")
}

#[test]
fn another_shape_is_offered_where_the_start_makes_one() {
    assert_eq!([None, Some((2560, 1440)), Some((1920, 1080)), Some((3840, 2160))].map(|chosen| shape_note(chosen, 0)), [None; 4]);
    assert!(shape_note(Some((3840, 1600)), 0).is_some());
    assert_eq!(shape_note(Some((3840, 1600)), 2), None, "a shape kept from before can be put back");
}

/// Xiaohu Native's Tools rows by their `LAYOUT` keys.
fn tools_item(key: &str) -> Option<Item> {
    Some(match key {
        // (On the bar too, which the simple view has not and the search does not look at.)
        "*zip_logs" => Item::ZipLogs,
        // (Else only behind T, Tools, where nobody looks for it and the search does not go.)
        "*benchmark" => Item::Benchmark,
        "*tune" => Item::Tune,
        "*my_profiles" => Item::MyProfiles,
        _ => return None,
    })
}

/// The label, value and help key prefix of a Xiaohu Native Tools action.
fn tools_action(item: Item) -> Option<&'static str> {
    Some(match item {
        Item::ResetAll => "look.reset_all",
        Item::ExportSave => "look.export_save",
        Item::ImportSave => "look.import_save",
        Item::ExportControls => "look.share.export_controls",
        Item::ImportControls => "look.share.import_controls",
        Item::KeybindPresets => "look.keybinds",
        Item::AutoDetect => "look.auto",
        Item::ZipLogs => "look.zip_logs",
        Item::Benchmark => "look.benchmark",
        Item::Tune => "look.tune",
        Item::MyProfiles => "look.mine",
        Item::AddPlayer => "look.add_player",
        Item::SwitchPlayer => "look.switch_player",
        Item::Close => "look.close",
        Item::SaveQuit => "look.save_quit",
        Item::SaveNow => "look.save_now",
        Item::ModAdd => "look.mods.add",
        Item::ModAddFolder => "look.mods.add_folder",
        Item::ModOpen => "look.mods.open",
        Item::ModCompare => "look.mods.compare",
        _ => return None,
    })
}

/// The text keys' prefix of anything the menu does (its `.label`, `.value`, `.about`).
fn action_key(item: Item) -> Option<&'static str> {
    match item {
        Item::Export => Some("look.share.export"),
        Item::Import => Some("look.share.import"),
        Item::Restart(key) => Some(key),
        item => tools_action(item),
    }
}

// ---------------------------------------------------------------- the action bar

/// What an entry of a bar menu does: an action (the handler its old button called), or a
/// profile of the list (the one playing, or another to switch to).
#[derive(Clone, Debug, PartialEq)]
enum Entry {
    Run(Item),
    Profile { name: String, playing: bool },
}

/// The bar's menus by name, for the few places one behaves on its own (the Profile menu).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BarMenuId {
    Profile,
    Settings,
    SaveData,
    Shaders,
}

/// A menu of the bar: its trigger's text key, the panel's least width in units (the
/// design's), and its entries in order (`None`: a divider).
struct BarMenuRow {
    id: BarMenuId,
    label: &'static str,
    min_width: f32,
    entries: &'static [Option<Item>],
}

/// The bar's menus, left to right, each a trigger with its menu. Everything about them (the
/// triggers' labels, the menus' entries, the description, Left and Right) is read from
/// here, so a menu is one row (and its label in `locales/`) and an entry is one item of its
/// row. The Profile menu lists the profiles before its own entries ([`entries`]).
const BAR_MENUS: &[BarMenuRow] = &[
    BarMenuRow { id: BarMenuId::Profile, label: "look.bar.profile", min_width: 210.0, entries: &[Some(Item::AddPlayer)] },
    BarMenuRow {
        id: BarMenuId::Settings,
        label: "look.bar.settings",
        min_width: 250.0,
        entries: &[
            Some(Item::Import),
            Some(Item::Export),
            Some(Item::ImportControls),
            Some(Item::ExportControls),
            Some(Item::AutoDetect),
            None,
            Some(Item::ResetAll),
        ],
    },
    BarMenuRow { id: BarMenuId::SaveData, label: "look.bar.save_data", min_width: 290.0, entries: &[Some(Item::ImportSave), Some(Item::ExportSave)] },
    BarMenuRow {
        id: BarMenuId::Shaders,
        label: "look.section.shaders",
        min_width: 210.0,
        entries: &[Some(Item::Restart("look.preload")), Some(Item::Restart("look.clear_shaders"))],
    },
];

/// The save button's chevron menu and its least width: the bar's right group is the
/// design's fixed one, not a row of [`BAR_MENUS`].
const SAVE_MORE: &[Option<Item>] = &[Some(Item::Restart("look.save_restart")), Some(Item::SaveQuit)];
const SAVE_MORE_WIDTH: f32 = 230.0;

/// The row of [`BAR_MENUS`] a bar place triggers (none for the right group).
fn bar_menu(spot: BarSpot) -> Option<&'static BarMenuRow> {
    match spot {
        BarSpot::Menu(i) => BAR_MENUS.get(i),
        _ => None,
    }
}

/// Whether a bar place is the Profile menu's trigger.
fn is_profile(spot: BarSpot) -> bool {
    bar_menu(spot).is_some_and(|m| m.id == BarMenuId::Profile)
}

/// A bar menu's entries, from the place `from` (`None`: a divider); `profiles` is each
/// profile's name and whether it plays (only the Profile menu lists them, then a divider).
fn entries(from: BarSpot, profiles: &[(String, bool)]) -> Vec<Option<Entry>> {
    let own = match from {
        BarSpot::SaveMore => SAVE_MORE,
        spot => bar_menu(spot).map_or(&[][..], |m| m.entries),
    };
    let own = own.iter().map(|e| e.map(Entry::Run));
    if !is_profile(from) {
        return own.collect();
    }
    let names = profiles.iter().map(|(name, playing)| Some(Entry::Profile { name: name.clone(), playing: *playing }));
    let divider = (!profiles.is_empty()).then_some(None);
    names.chain(divider).chain(own).collect()
}

/// What a place of the bar does at once (none: it opens a menu).
fn spot_item(spot: BarSpot) -> Option<Item> {
    match spot {
        BarSpot::Zip => Some(Item::ZipLogs),
        BarSpot::Close => Some(Item::Close),
        BarSpot::Save => Some(Item::SaveNow),
        _ => None,
    }
}

/// The Profile menu's place on the bar.
fn profile_spot() -> BarSpot {
    BarSpot::Menu(BAR_MENUS.iter().position(|m| m.id == BarMenuId::Profile).unwrap_or(0))
}

/// The simple view's footer, left to right: the profile playing (its menu: switch, add),
/// the save data, the zip of the logs, the tools, Close, Save changes and its chevron (save and restart, save and quit).
fn footer() -> [dmenu::Hit; 7] {
    use dmenu::Hit::{Bar, More};
    [Bar(profile_spot()), Bar(save_data_spot()), Bar(BarSpot::Zip), More, Bar(BarSpot::Close), Bar(BarSpot::Save), Bar(BarSpot::SaveMore)]
}

/// The Save data menu's place: in the simple footer too, so importing a save is found
/// without the full bar (Albagon, 12-17).
fn save_data_spot() -> BarSpot {
    BarSpot::Menu(BAR_MENUS.iter().position(|m| m.id == BarMenuId::SaveData).unwrap_or(0))
}

/// Opens a footer menu (Profile, or the save chevron) over the simple view's footer.
fn open_footer_menu(s: &mut State, spot: BarSpot) {
    s.menu.look.choosing = None;
    s.menu.look.shortcut = None;
    s.menu.look.footer_menu = true;
    open_menu(s, spot);
}

/// The menu beside SAVE, with "Save and close game" chosen: one more press closes the game, and its text says what is lost.
pub(super) fn ask_to_quit(s: &mut State) {
    let spot = BarSpot::SaveMore;
    if s.menu.look.expert {
        s.menu.look.choosing = None;
        open_menu(s, spot);
    } else {
        open_footer_menu(s, spot);
    }
    let at = entries_of(spot).iter().position(|e| matches!(e, Some(Entry::Run(Item::SaveQuit))));
    s.menu.look.open = at.map(|at| (spot, at));
}

#[cfg(test)]
pub(super) fn quit_is_chosen(s: &State) -> bool {
    s.menu.look.open.is_some_and(|(from, at)| matches!(entries_of(from).get(at), Some(Some(Entry::Run(Item::SaveQuit)))))
}

/// A footer menu that closed (picked, back, clicked shut): the footer has the focus again
/// on its trigger, and the full bar stays shut.
fn settle_footer(s: &mut State) {
    if s.menu.look.footer_menu && s.menu.look.open.is_none() {
        s.menu.look.footer_menu = false;
        if let Some(spot) = s.menu.look.bar.take() {
            s.menu.look.shortcut = Some(dmenu::Hit::Bar(spot));
        }
    }
}

/// The profiles (`crate::panels::f1::base::profiles`), each one's name and whether it plays: read from the
/// list's file, so only while the Profile menu is open.
fn profiles() -> Vec<(String, bool)> {
    let list = super::tools::profiles_data().map(|data| crate::panels::f1::base::profiles::load(&data)).unwrap_or_default();
    let playing = crate::panels::f1::base::profiles::active().map_or_else(|| crate::panels::f1::base::profiles::MAIN.to_owned(), |p| p.id);
    list.into_iter()
        .map(|p| {
            let on = p.id == playing;
            (p.name, on)
        })
        .collect()
}

/// The entries of the menu open from `from` (the profiles read only for the Profile menu).
fn entries_of(from: BarSpot) -> Vec<Option<Entry>> {
    entries(from, &if is_profile(from) { profiles() } else { Vec::new() })
}

/// What the bar's focus stands for, for the description beside the list and a restart's
/// second press: the entry focused in the open menu, else the place (the Profile trigger is
/// the old SWITCH PROFILE); none for a trigger with nothing of its own.
fn bar_subject(s: &State) -> Option<Item> {
    let spot = s.menu.look.bar?;
    match s.menu.look.open {
        Some((from, at)) => match entries_of(from).get(at)? {
            Some(Entry::Run(item)) => Some(*item),
            Some(Entry::Profile { .. }) => Some(Item::SwitchPlayer),
            None => None,
        },
        None if is_profile(spot) => Some(Item::SwitchPlayer),
        None => spot_item(spot),
    }
}

/// The next entry of `list` after (or, `!down`, before) `at`, round the ends, past dividers.
fn step_entry(list: &[Option<Entry>], at: usize, down: bool) -> usize {
    let n = list.len();
    (1..=n)
        .map(|d| if down { (at + d) % n } else { (at + n - d) % n })
        .find(|&i| list[i].is_some())
        .unwrap_or(at)
}

/// Opens the menu of `spot`, its focus on the profile playing (Profile) or the first entry.
fn open_menu(s: &mut State, spot: BarSpot) {
    let list = entries_of(spot);
    let at = list
        .iter()
        .position(|e| matches!(e, Some(Entry::Profile { playing: true, .. })))
        .or_else(|| list.iter().position(Option::is_some))
        .unwrap_or(0);
    s.menu.look.bar = Some(spot);
    s.menu.look.open = Some((spot, at));
}

/// An entry picked. The menu closes, except where the old button asked for a second press
/// (a restart, switching profile): it stays open for that press, the note saying so.
fn pick(s: &mut State, entry: Option<Entry>, armed: bool) {
    match entry {
        Some(Entry::Profile { playing: true, .. }) => s.menu.look.open = None,
        // Another profile: a restart with it.
        Some(Entry::Profile { name, .. }) => super::tools::switch_player(s, Some(&name)),
        Some(Entry::Run(item)) => {
            if !matches!(item, Item::Restart(_)) || armed {
                s.menu.look.open = None;
            }
            run_action(s, item, armed);
        }
        None => {}
    }
}

/// Does what the action's old button did; `armed`: a restart was pressed once already.
fn run_action(s: &mut State, item: Item, armed: bool) {
    if let Some(why) = not_ready(s, item) {
        s.menu.note = Some(why.to_owned());
        return;
    }
    match item {
        Item::Export => s.menu.note = Some(super::share::export(s)),
        Item::Import => s.menu.note = Some(super::share::start_import(s)),
        Item::ExportControls => s.menu.note = Some(super::share::export_controls(s)),
        Item::ImportControls => s.menu.note = Some(super::share::start_import_controls(s)),
        Item::Restart(key) if !armed => s.menu.note = Some(t(&format!("{key}.again")).to_owned()),
        Item::Restart(key) => {
            let done = match key {
                "look.preload" => super::extra::restart_to_preload(),
                "look.clear_shaders" => super::extra::restart_to_clear_shaders(),
                "look.save_restart" => {
                    super::tools::save_now(s);
                    super::extra::restart()
                }
                _ => super::extra::restart(),
            };
            if !done {
                s.menu.note = Some(t(&format!("{key}.failed")).to_owned());
            }
        }
        Item::ResetAll => super::tools::reset_all(s),
        Item::ExportSave => super::tools::export_save(s),
        Item::ImportSave => super::tools::open_import(s),
        Item::KeybindPresets => super::tools::open_keybinds(),
        Item::AutoDetect => super::tools::run_auto(s),
        Item::ZipLogs => super::tools::zip_logs(s),
        Item::Benchmark => {
            // (The page takes the keys: an open search box would have its letters.)
            if s.menu.look.search.take().is_some() {
                s.menu.look.tab = s.menu.look.search_from;
            }
            studio::launch(s, true);
        }
        Item::Tune => {
            if s.menu.look.search.take().is_some() {
                s.menu.look.tab = s.menu.look.search_from;
            }
            studio::launch_tune(s);
        }
        Item::MyProfiles => {
            if s.menu.look.search.take().is_some() {
                s.menu.look.tab = s.menu.look.search_from;
            }
            studio::my_profiles(s);
        }
        Item::AddPlayer => super::tools::add_player(s),
        Item::SwitchPlayer => super::tools::switch_player(s, None),
        Item::Close => menu::close(s),
        Item::SaveQuit => super::tools::save_and_quit(s),
        Item::SaveNow => super::tools::save_now(s),
        Item::ModAdd => super::mods::start_add(s),
        Item::ModAddFolder => super::mods::start_add_folder(s),
        Item::ModOpen => super::mods::open_folder(s),
        Item::ModCompare if !armed => s.menu.note = Some(t("look.mods.compare.again").to_owned()),
        Item::ModCompare => {
            if let Err(why) = super::bench_mods::begin(s) {
                s.menu.note = Some(why);
            }
        }
        _ => {}
    }
    if super::tools::list_open() {
        dmenu::forget();
    }
}

/// Into the bar from the list: at its first place going down, at the save button going up
/// (where the old buttons' wrap from the top landed).
fn enter_bar(s: &mut State, up: bool) {
    if !s.menu.look.expert && !searching(s) {
        s.menu.look.shortcut = Some(if up { dmenu::Hit::Bar(BarSpot::Save) } else { dmenu::Hit::More });
        return;
    }
    enter_full_bar(s, up);
}

fn enter_full_bar(s: &mut State, up: bool) {
    s.menu.look.bar = Some(if up { BarSpot::Save } else { BarSpot::order(BAR_MENUS.len())[0] });
    s.menu.look.open = None;
}

/// A press while the bar has the focus. Left and Right move along it, Enter opens a menu or
/// acts, Up goes back to the list's last row and Down to its first (the bar sits between
/// them, as the old buttons did), back closes the settings. With a menu open, Up and Down
/// move in it, Enter picks, and back (Esc, the pad's B) closes only the menu.
fn bar_act(s: &mut State, act: u32, armed: bool, rows: usize, tabs: usize) {
    let Some(spot) = s.menu.look.bar else { return };
    if let Some((from, at)) = s.menu.look.open {
        let list = entries_of(from);
        if act & BACK != 0 {
            s.menu.look.open = None;
        } else if act & (UP | DOWN) != 0 {
            s.menu.look.open = Some((from, step_entry(&list, at, act & DOWN != 0)));
        } else if act & CONFIRM != 0 {
            pick(s, list.get(at).cloned().flatten(), armed);
        }
        return;
    }
    let order = BarSpot::order(BAR_MENUS.len());
    let place = order.iter().position(|&b| b == spot).unwrap_or(0);
    let tab = s.menu.look.tab;
    if act & LEFT != 0 {
        s.menu.look.bar = Some(order[place.saturating_sub(1)]);
    } else if act & RIGHT != 0 {
        s.menu.look.bar = Some(order[(place + 1).min(order.len() - 1)]);
    } else if act & (UP | DOWN) != 0 {
        s.menu.look.bar = None;
        s.menu.look.row[tab] = if act & UP != 0 { rows.saturating_sub(1) } else { 0 };
    } else if act & CONFIRM != 0 {
        match spot_item(spot) {
            Some(item) => run_action(s, item, armed),
            None => open_menu(s, spot),
        }
    } else if act & PREV_PAGE != 0 {
        s.menu.look.tab = (tab + tabs - 1) % tabs;
    } else if act & NEXT_PAGE != 0 {
        s.menu.look.tab = (tab + 1) % tabs;
    } else if act & RESET_ALL != 0 {
        s.menu.look.ask_reset = true;
    } else if act & BACK != 0 {
        menu::close(s);
    }
}

/// The bar as the painter takes it: its labels in the language shown, the focus, the menu.
fn action_bar(s: &State, chinese: bool) -> dmenu::ActionBar {
    let open = s.menu.look.open.map(|(from, focus)| {
        let list = entries_of(from);
        dmenu::BarMenu {
            from,
            header: is_profile(from).then(|| upper(t("look.switch_player.label"), chinese)),
            lines: list
                .iter()
                .map(|e| match entry_line(e) {
                    dmenu::BarLine::Entry { label, hint, look } => dmenu::BarLine::Entry { label: upper(&label, chinese), hint: upper(&hint, chinese), look },
                    divider => divider,
                })
                .collect(),
            focus: Some(focus),
            min_width: bar_menu(from).map_or(SAVE_MORE_WIDTH, |m| m.min_width),
        }
    });
    // The name of the profile playing (the list is read only when no run said one).
    let playing = crate::panels::f1::base::profiles::active()
        .map(|p| p.name)
        .or_else(|| profiles().into_iter().find(|p| p.1).map(|p| p.0))
        .unwrap_or_default();
    dmenu::ActionBar {
        // The Profile trigger is its word, then the name playing; the others their label.
        menus: BAR_MENUS
            .iter()
            .map(|m| match m.id {
                BarMenuId::Profile => dmenu::Trigger { prefix: Some(upper(t(m.label), chinese)), label: upper(&playing, chinese) },
                _ => dmenu::Trigger { prefix: None, label: upper(t(m.label), chinese) },
            })
            .collect(),
        zip: upper(t("look.zip_logs.label"), chinese),
        close: upper(t("look.close.label"), chinese),
        save: upper(t("look.save_now.label"), chinese),
        focus: s.menu.look.bar,
        open,
        save_data: BAR_MENUS.iter().position(|m| m.id == BarMenuId::SaveData),
    }
}

/// An entry's line, its words as written ("…" after a label that opens a further list).
fn entry_line(entry: &Option<Entry>) -> dmenu::BarLine {
    let (label, hint, look) = match entry {
        None => return dmenu::BarLine::Divider,
        Some(Entry::Profile { name, playing }) => (name.clone(), String::new(), dmenu::EntryLook::Radio(*playing)),
        Some(Entry::Run(item)) => {
            let label = |item| action_key(item).map(|key| t(&format!("{key}.label")).to_owned()).unwrap_or_default();
            match *item {
                Item::AddPlayer => (format!("{}\u{2026}", label(Item::AddPlayer)), String::new(), dmenu::EntryLook::UnderRadios),
                Item::Import => (format!("{}\u{2026}", label(Item::Import)), String::new(), dmenu::EntryLook::Plain),
                Item::ImportSave => (t("look.bar.import_save").to_owned(), t("look.bar.import_save_hint").to_owned(), dmenu::EntryLook::Plain),
                Item::ExportSave => (t("look.bar.export_save").to_owned(), t("look.bar.export_save_hint").to_owned(), dmenu::EntryLook::Plain),
                Item::ResetAll => (label(Item::ResetAll), String::new(), dmenu::EntryLook::Warn),
                item => (label(item), String::new(), dmenu::EntryLook::Plain),
            }
        }
    };
    dmenu::BarLine::Entry { label, hint, look }
}

/// A bar place's name, for the description while it has the focus (the chevron's is the
/// save button's).
fn spot_label(spot: BarSpot) -> String {
    t(bar_menu(spot).map_or("look.save_now.label", |m| m.label)).to_owned()
}

fn rows(tab: &Tab) -> Vec<Item> {
    tab.sections.iter().flat_map(|s| s.items.iter().copied()).collect()
}

fn t(key: &str) -> &str {
    if matches!(key, "DLSS 5" | "Neural rendering") { return key; }
    crate::panels::f1::base::core::i18n::text(key)
}

/// Picks offered for an option row (default `None` first, then selectable choice indices).
/// XeSS as frame generator is offered only when its files are present and the card has Shader Model 6.4,
/// unless already saved so the player can see and change it.
/// Of the render scale's percents the modes, and the one it stands at: the others are on its bar.
pub(super) fn opt_picks(opt: &super::Opt, xess_ready: bool) -> Vec<super::Pick> {
    (0..=opt.def.choices.len())
        .map(menu::pick)
        .filter(|&pick| {
            !pick.is_some_and(|i| {
                opt.def.key == "frame_generator"
                    && opt.def.choices[i].text == "xess"
                    && !xess_ready
                    && opt.wanted != Some(i)
                    || super::render_scale::is(opt.def)
                        && !super::render_scale::is_mode(opt.def.choices[i].text)
                        && opt.wanted != Some(i)
            })
        })
        .collect()
}

fn opt_index(opt: &super::Opt, picks: &[super::Pick]) -> usize {
    if picks.len() == opt.def.choices.len() + 1 {
        menu::index(opt.wanted)
    } else {
        picks.iter().position(|&p| p == opt.wanted).unwrap_or(0)
    }
}

/// The word with a large first letter.
fn large_first(word: &str) -> String {
    let mut letters = word.chars();
    letters.next().map(|first| first.to_uppercase().chain(letters).collect()).unwrap_or_default()
}

/// What the simple view calls an option nobody chose here. One that the player has in the launcher or in Classic counts all the same, and is named: frame
/// generation from the launcher ran at 2x, and the row said "Off (Default)".
pub(super) fn name_of_nobodys(opt: &super::Opt) -> String {
    match opt.def.target.layer_default() {
        _ if opt.classic.is_some() => opt.display_text(None),
        _ if opt.def.key == "upscaler" => large_first(t("menu.choice.auto")),
        Some(usual @ ("off" | "on")) => format!("{} ({})", large_first(t(if usual == "on" { "menu.choice.on" } else { "menu.choice.off" })), t("menu.value.default")),
        None => t("look.default.title_name").to_owned(),
        _ => opt.display_text(None),
    }
}

/// Which choice the default of `opt` is, if it is one of them.
fn usual_choice(opt: &super::Opt) -> Option<usize> {
    if opt.def.key == "upscaler" && opt.classic.is_none() {
        // (The best there is.)
        let best = if crate::render::dlss::there() { "dlss" } else { "fsr" };
        return opt.def.choices.iter().position(|c| c.text == best);
    }
    if let Some(classic) = opt.classic.as_deref() {
        return super::parse(opt.def, classic).flatten();
    }
    let usual = opt.by_screen().map(f64::from).or(opt.title)?;
    opt.def.choices.iter().position(|c| (c.value - usual).abs() < 1e-4)
}

/// The place in `picks` one step from `now`. The default stands first in the list, but a step from it goes to a neighbour of the choice it is (`usual`): a click
/// on "Default (0.2)" of the sharpening gives 0.3, and not the "off" that stands behind it in the list.
fn stepped(picks: &[super::Pick], now: usize, usual: Option<usize>, back: bool) -> usize {
    let n = picks.len();
    let is = usual.filter(|_| now == 0 && n > 2 && picks[0].is_none()).and_then(|usual| picks.iter().position(|&pick| pick == Some(usual)));
    match (is, back) {
        // (Round the choices alone: one stands on the default already.)
        (Some(at), true) => if at == 1 { n - 1 } else { at - 1 },
        (Some(at), false) => if at + 1 == n { 1 } else { at + 1 },
        (None, true) => (now + n - 1) % n,
        (None, false) => (now + 1) % n,
    }
}

/// Plain-words note shown on `frame_generator` when XeSS is unavailable and `running` does not already say why.
pub(super) fn xess_missing_note(key: &str, offered: Result<(), String>, running: &str) -> Option<String> {
    if key != "frame_generator" {
        return None;
    }
    let Err(why) = offered else { return None };
    (!running.contains(&why)).then(|| format!("XeSS is not offered: {why}"))
}

/// How many values a row has and the index of the one it has, in the order
/// the help lists them; none for a row whose value is not chosen here.
fn values_of(s: &State, item: &Item) -> Option<(usize, usize)> {
    if not_ready(s, *item).is_some() {
        return None;
    }
    match *item {
        Item::Neural(k) => {
            let r = neural::row(k);
            Some((r.values.len(), r.at))
        }
        Item::Opt(o) if s.opts[o].env.is_none() => {
            let picks = opt_picks(&s.opts[o], crate::render::generate::xess_offered().is_ok());
            Some((picks.len(), opt_index(&s.opts[o], &picks)))
        }
        Item::Text => Some((TEXTS.len(), TEXTS.iter().position(|t| t.0 == text_size(s).0).unwrap_or(TEXT_DEFAULT))),
        // (PRESETS is stepped and applied by its own keys.)
        Item::Start(i) if super::picture::is_preset(i) => None,
        Item::Start(i) if !super::extra::fixed(i) && waiting(s, i).is_none() => Some((super::extra::STARTS[i].values.len(), super::picture::current(s, i))),
        Item::See => Some((menu::SEES.len(), menu::SEES.iter().position(|&v| v == menu::see(s)).unwrap_or(0))),
        Item::Console if !menu::console_fixed() => Some((2, usize::from(menu::series_s(s)))),
        Item::KeyboardDriving => Some((2, usize::from(mouse::keyboard_driving_wanted()))),
        Item::Mnk if mnk_fixed().is_none() => Some((2, usize::from(mouse::live_enabled()))),
        Item::Profile => Some((mouse::Profile::ALL.len(), profile_index())),
        Item::PadBind(i) => Some((bindings::ACTIONS.len(), pad_action_index(i))),
        Item::Sharp | Item::Way | Item::Rays => front::values(s, *item),
        Item::Mods(which) => Some(super::mods::switch(s, which)).filter(|now| now.fixed.is_none()).map(|now| (2, usize::from(now.on))),
        _ => None,
    }
}

/// The row given its value `to`, an index as [`values_of`] counts.
fn set_to(s: &mut State, item: Item, to: usize) {
    match item {
        Item::Neural(k) => {
            s.menu.note = neural::set(&s.path, k, Some(to)).err();
        }
        Item::Opt(o) => {
            let picks = opt_picks(&s.opts[o], crate::render::generate::xess_offered().is_ok());
            if let Some(&pick) = picks.get(to)
                && s.opts[o].wanted != pick
            {
                // (Chosen from the row's list beside "60 fps": the row is the player's from here on.)
                super::base::sixty_own::by_hand(s, item);
                menu::change(s, o, pick);
            }
        }
        Item::Text => menu::set_value(s, "text", (to != TEXT_DEFAULT).then_some(TEXTS[to].0)),
        Item::Start(i) => {
            if super::extra::current(s, i) != to {
                super::base::sixty_own::by_hand(s, item);
                super::extra::pick(s, i, to);
                let o = &super::extra::STARTS[i];
                super::picture::after_set(o.key, o.values[to].0);
            }
        }
        Item::See => menu::set_see(s, menu::SEES[to]),
        Item::Console => {
            if (to == 1) != menu::series_s(s) {
                menu::switch_console(s);
            }
        }
        Item::KeyboardDriving => menu::set_keyboard_driving(s, to != 0),
        Item::Mnk => set_mnk(s, to != 0),
        Item::Profile => set_profile(s, to),
        Item::PadBind(i) => set_pad_binding(s, i, to),
        Item::Mods(which) => super::mods::set(s, which, to != 0),
        Item::Sharp | Item::Way | Item::Rays => front::set(s, item, to),
        Item::Screen | Item::ToFront | Item::AllSettings => {}
        Item::PadFind
        | Item::PadMap
        | Item::Restart(_)
        | Item::Export
        | Item::Import
        | Item::ResetAll
        | Item::ExportSave
        | Item::ExportControls
        | Item::ImportControls
        | Item::ImportSave
        | Item::KeybindPresets
        | Item::AutoDetect
        | Item::ZipLogs
        | Item::Benchmark
        | Item::Tune
        | Item::MyProfiles
        | Item::AddPlayer
        | Item::SwitchPlayer
        | Item::Close
        | Item::SaveQuit
        | Item::SaveNow
        | Item::Bind(_)
        | Item::Mod(_)
        | Item::ModAdd
        | Item::ModAddFolder
        | Item::ModOpen
        | Item::ModTextures
        | Item::ModCost
        | Item::ModCompare
        | Item::ResetControls => {}
    }
}

/// MOUSE AND KEYBOARD set (live, kept in `controls.ini`).
fn set_mnk(s: &mut State, on: bool) {
    if on == mouse::live_enabled() {
        return;
    }
    match mouse::set_live_enabled(on) {
        Ok(path) => tracing::info!("settings       menu: mouse and keyboard -> {} ({})", if on { "on" } else { "off" }, path.display()),
        Err(e) => s.menu.note = Some(crate::panels::f1::base::core::i18n::format("look.mnk.not_saved", &[&e])),
    }
}

/// The mouse on the menu, as Xiaohu Native's menu takes it: a click on a tab turns to it, on Q or E
/// turns back or on, on a row picks it and does what Enter does there, but for a row of many
/// values, which goes to the next one (back on its `<`, [`row_press`]), on the bar opens
/// a menu or acts (twice for a restart), on an answer answers; the wheel moves the cursor.
/// True if anything changed.
pub(super) fn mouse(s: &mut State) -> bool {
    // Clicks come from their window messages, each where it landed: the button's state, read
    // once a frame, misses a quick click at the menu's frame rate (it needed a slow "focused"
    // click).
    let mut clicks = mouse::take_menu_clicks();
    let notches = mouse::take_menu_wheel();
    if menu::rebinding(s).is_some() { return false; }
    let mut changed = false;
    if studio::active(s) && notches != 0 {
        studio::act(s,if notches>0 { UP } else { DOWN });
        return true;
    }
    if notches != 0 {
        if s.menu.look.choosing.is_some() || s.menu.look.ask_reset || s.menu.look.ask_stay.is_some() {
            // A value list or the question: the wheel steps through it.
            let act = if notches > 0 { UP } else { DOWN };
            for _ in 0..notches.unsigned_abs().min(8) {
                act_on(s, act);
            }
        } else {
            // The wheel scrolls the page, three rows a notch; the selection stays.
            let (tab, top, total, shown) = settle_top(s);
            let most = total.saturating_sub(shown) as i64;
            let to = (top as i64 - i64::from(notches) * 3).clamp(0, most) as usize;
            s.menu.look.top = Some((tab, to, true));
        }
        changed = true;
    }
    let point = cursor_on_output();
    let holds = |s: &State| s.menu.look.moved.is_some_and(|moved| moved.held);
    if !holds(s) && hover(s, point) {
        changed = true;
    }
    let hit_of = |(at, size): mouse::MenuClick| dmenu::painted_output().and_then(|output| client_to_output(at, size, output)).and_then(dmenu::hit_at);
    clicks.retain(|&next| !second_press(s, next));
    if let Some((press, hit)) = first_hit(clicks, hit_of) {
        // (Another page or an open list is something to read first, too.)
        let place = |s: &State| (s.menu.look.tab, s.menu.look.screen, s.menu.look.choosing.is_some());
        let (before, was, steps) = (page_open(s), place(s), steps(s, hit));
        click(s, hit);
        let to_read = !before && page_open(s) || was != place(s) || !steps && asks(s);
        s.menu.look.last_press = to_read.then(|| (press, std::time::Instant::now()));
        if menu::rebinding(s).is_some() {
            menu::mouse_began_rebind(s);
        }
        changed = true;
    }
    // The render scale's bar goes with the mouse that holds it, and gives its value when that lets go.
    if let Some(moved) = s.menu.look.moved.filter(|moved| moved.held) {
        if !left_button_down() {
            super::render_scale::give(s);
            changed = true;
        } else if let Some(at) = point.and_then(|(x, _)| dmenu::slide_under(x)) {
            changed |= super::render_scale::drag(s, moved.opt, place_of(at), std::time::Instant::now());
        }
    }
    settle_top(s);
    changed
}

/// Whether a page of the tools or a list stands in place of the tab's rows.
fn page_open(s: &State) -> bool {
    studio::active(s) || super::tools::list_open()
}

/// Whether something is asked that the next press on the same place would answer. (Outside the tools' pages every note counts as a question: most of them are,
/// and one that is not costs no more than a second press in the same half second.)
fn asks(s: &State) -> bool {
    if studio::active(s) { studio::asks(s) } else { s.menu.note.is_some() || s.menu.look.ask_reset || s.menu.look.ask_stay.is_some() }
}

/// Whether a click on `hit` only steps a row's value, which may be done as fast as anybody clicks.
fn steps(s: &State, hit: dmenu::Hit) -> bool {
    let dmenu::Hit::Row { row, back, .. } = hit else { return false };
    !page_open(s) && item_at(s, row_item(s, row)).is_some_and(|item| row_press(s, item, back) != CONFIRM)
}

/// Whether `next` is the second press of a double click whose first one opened a page or asked something: it was made before anybody could read that.
fn second_press(s: &State, next: mouse::MenuClick) -> bool {
    s.menu.look.last_press.is_some_and(|(first, at)| at.elapsed() < double_click() && same_place(first, next))
}

/// Whether two clicks are on one place of the window, as far as a hand keeps it: less than half a row apart.
fn same_place((a, size): mouse::MenuClick, (b, now): mouse::MenuClick) -> bool {
    size == now && (a.0 - b.0).abs().max((a.1 - b.1).abs()) <= size.1 / 90
}

/// How soon after the first the second press of a double click comes, as the player has it in Windows.
pub(super) fn double_click() -> std::time::Duration {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
    // SAFETY: a plain question.
    std::time::Duration::from_millis(u64::from(unsafe { GetDoubleClickTime() }))
}

/// A place on a bar from 0 to 1.
fn place_of(at: u16) -> f32 {
    f32::from(at) / f32::from(u16::MAX)
}

/// The render scale's option, if its row is the one picked.
fn scale_row(s: &State) -> Option<usize> {
    if s.menu.look.bar.is_some() || super::tools::list_open() {
        return None;
    }
    let tabs = tabs(s);
    let tab = s.menu.look.tab.min(tabs.len() - 1);
    let at = s.menu.look.row.get(tab).copied().unwrap_or(0);
    match rows(&tabs[tab]).get(at) {
        Some(&Item::Opt(o)) if super::render_scale::is(s.opts[o].def) => Some(o),
        _ => None,
    }
}

/// The variable an option cannot be changed for. None: it can be, also where "60 fps" says what it is, which gives way to the player's hand.
fn fixed_by(s: &State, o: usize) -> Option<&'static str> {
    s.opts[o].def.env.filter(|var| s.opts[o].env.is_some() && !super::base::sixty_own::gives_way(var))
}

/// The one click a menu frame takes: the first of its clicks that lands on something. The
/// click places are those of the last painted menu, and a click that lands changes the menu
/// (another tab, a value list, the question), which is painted again only at the next present.
/// A second click tested against the old places would hit what was there before, such as a
/// row of the old tab, and change a setting on the new one. So the rest are dropped.
fn first_hit(clicks: Vec<mouse::MenuClick>, hit_of: impl Fn(mouse::MenuClick) -> Option<dmenu::Hit>) -> Option<(mouse::MenuClick, dmenu::Hit)> {
    clicks.into_iter().find_map(|click| Some((click, hit_of(click)?)))
}

/// The place among the tab's rows of line `row` of the painted list: the lines before it that
/// are rows.
fn row_item(s: &State, row: usize) -> usize {
    let v = view(s);
    v.lines[..row.min(v.lines.len())].iter().filter(|l| !matches!(l, Line::Heading(_))).count()
}

/// What row `at` of the tab shown is.
fn item_at(s: &State, at: usize) -> Option<Item> {
    let tabs = tabs(s);
    let tab = s.menu.look.tab.min(tabs.len() - 1);
    rows(&tabs[tab]).get(at).copied()
}

/// The mouse moved to `point` (none: off the box): the row, bar place or open menu's entry
/// under it takes the focus (a row's value left as it is), and the tab under it is lit, as
/// Xiaohu Native's menu does on hover. True if anything changed.
fn hover(s: &mut State, point: Option<(u32, u32)>) -> bool {
    if studio::active(s) {return false}
    let hit = point.and_then(dmenu::hit_at);
    let hit = match hit {
        Some(dmenu::Hit::Slide { row, .. }) => Some(dmenu::Hit::Row { row, back: false, tag: false }),
        hit => hit,
    };
    let tab = match hit {
        Some(dmenu::Hit::Tab(tab)) => Some(tab),
        _ => None,
    };
    let mut changed = s.menu.look.hover_tab != tab;
    s.menu.look.hover_tab = tab;
    if point == s.menu.look.last_cursor {
        return changed;
    }
    s.menu.look.last_cursor = point;
    if s.menu.look.choosing.is_some() || s.menu.look.ask_reset || s.menu.look.ask_stay.is_some() {
        return changed;
    }
    // A restart's "press again" stands only where it was said: a new focus drops it.
    match hit {
        // (The rows are the list's: the tab's, which are under it, keep their place.)
        Some(dmenu::Hit::Row { row, .. }) if super::tools::list_open() => {
            let line = row_item(s, row);
            if super::tools::list_point(line) == Some(true) {
                s.menu.note = None;
                changed = true;
            }
        }
        Some(dmenu::Hit::Row { row, .. }) => {
            changed |= s.menu.look.shortcut.take().is_some();
            let item = row_item(s, row);
            let tab = s.menu.look.tab;
            if s.menu.look.row.len() <= tab {
                s.menu.look.row.resize(tab + 1, 0);
            }
            if s.menu.look.row[tab] != item || s.menu.look.bar.is_some() {
                s.menu.look.row[tab] = item;
                s.menu.look.bar = None;
                s.menu.note = None;
                changed = true;
            }
        }
        Some(target @ (dmenu::Hit::Optimize | dmenu::Hit::More | dmenu::Hit::Bar(BarSpot::Zip | BarSpot::Close | BarSpot::Save | BarSpot::SaveMore | BarSpot::Menu(_))))
            if !s.menu.look.expert && s.menu.look.bar.is_none() && !searching(s) => {
                changed |= s.menu.look.shortcut != Some(target);
                s.menu.look.shortcut = Some(target);
            }
        // The bar's places while no menu is open (one open keeps its trigger lit).
        Some(dmenu::Hit::Bar(spot)) if s.menu.look.open.is_none() && s.menu.look.bar != Some(spot) => {
            s.menu.look.bar = Some(spot);
            s.menu.note = None;
            changed = true;
        }
        Some(dmenu::Hit::Entry(line)) => {
            if let Some((from, at)) = s.menu.look.open
                && at != line
            {
                s.menu.look.open = Some((from, line));
                s.menu.note = None;
                changed = true;
            }
        }
        _ => {}
    }
    changed
}

/// Works out the list's first row for the picked row and keeps it (one rule, `dmenu::list_top`,
/// the painter's own: the list stays while the picked row is on it or the bar has the focus,
/// and the wheel's page stays until a key moves the selection). Returns the tab, the first
/// row, the rows in all and the rows shown.
pub(super) fn settle_top(s: &mut State) -> (usize, usize, usize, usize) {
    let v = view(s);
    let tab = v.tab;
    let shown = dmenu::rows_shown(v.bar.is_some());
    let total = v.lines.len();
    let at = (v.picked < total).then_some(v.picked);
    let kept = s.menu.look.top.filter(|&(t, ..)| t == tab).map(|(_, top, free)| (top, free));
    let top = dmenu::list_top(kept, at, total, shown);
    s.menu.look.top = Some((tab, top, kept.is_some_and(|(_, free)| free)));
    (tab, top, total, shown)
}

// Conservative heuristics for a preview, never an automatic change to the user's settings.
fn suggested_tier(height: u32, budget: u64) -> &'static str {
    suggested_tier_with(height, budget, super::base::rig::small_picks())
}

/// `small_picks`: a card of 6 GB (5.1 to 5.4 GB are to be had) is suggested Performance, as the launcher starts it. "medium" is Balanced here.
fn suggested_tier_with(height: u32, budget: u64, small_picks: bool) -> &'static str {
    match budget >> 30 {
        5 if small_picks => "low",
        0..=4 => "low",
        5..=7 => "medium",
        12.. if height >= 1440 => "veryhigh",
        12.. => "high",
        8.. if height > 1080 => "high",
        _ => "medium",
    }
}

/// What a click on a row presses: Enter, so that the mouse too opens, asks or starts what the row is for. (Once every click came as Right, which does
/// nothing on most of those rows.) A row of more than two values goes to the next one, or back on its `<`, where Enter opens their list; so does the row of
/// the presets, where Enter applies the one it shows.
fn row_press(s: &State, item: Item, back: bool) -> u32 {
    let steps = match item {
        // (Those open their list: "Change", and "Sharper or faster" at a percent of the player's own.)
        _ if front::only_lists(s, item) => false,
        Item::Start(i) if super::picture::is_preset(i) => true,
        _ => values_of(s, &item).is_some_and(|(n, _)| n > 2),
    };
    match (steps, back) {
        (true, true) => LEFT,
        (true, false) => RIGHT,
        (false, _) => CONFIRM,
    }
}

/// Flips Expert mode as the header's switch does (a pad's View tap).
pub(super) fn toggle_expert(s: &mut State) {
    click(s, dmenu::Hit::Expert);
}

/// What a click on `hit` does.
pub(super) fn click(s: &mut State, hit: dmenu::Hit) {
    click_inner(s, hit);
    settle_footer(s);
}

fn click_inner(s: &mut State, hit: dmenu::Hit) {
    s.menu.look.shortcut = None;
    if studio::active(s){studio::click(s,hit);return}
    if !matches!(hit, dmenu::Hit::Slide { .. }) {
        super::render_scale::give(s);
    }
    if matches!(hit,dmenu::Hit::More|dmenu::Hit::Optimize) && (super::tools::list_open() || searching(s)) {return}
    if super::tools::list_open() && matches!(hit, dmenu::Hit::Expert | dmenu::Hit::Search | dmenu::Hit::Preset(_) | dmenu::Hit::Optimize) {
        return;
    }
    match hit {
        dmenu::Hit::Expert => {
            let place = &mut s.menu.look;
            place.expert = !place.expert;
            let expert = place.expert;
            // (The first page is the same with every setting and without: the others are what changes.)
            place.tab = front::BEHIND;
            place.row.clear();
            place.top = None;
            place.search = None;
            place.hover_tab = None;
            place.bar = None;
            place.choosing = None;
            s.menu.note = None;
            // Kept for the next start (read back in `menu::input_with_state`).
            super::menu::set_value(s, "expert_mode", expert.then_some("1"));
        }
        dmenu::Hit::Search => {
            if s.menu.look.search.is_none() {
                s.menu.look.bar = None;
                s.menu.look.choosing = None;
                search_input(s, &[0xBF]);
            }
        }
        dmenu::Hit::More => studio::launch(s,false),
        dmenu::Hit::Optimize => studio::launch(s,true),
        dmenu::Hit::Preset(index) => {
            if s.menu.look.tab == front::BEHIND && s.menu.look.search.is_none()
                && let Some(i) = super::extra::start("picture_preset")
                && index < super::extra::STARTS[i].values.len()
            {
                s.menu.look.bar = None;
                s.menu.look.choosing = None;
                s.menu.look.row.resize(s.menu.look.row.len().max(front::BEHIND + 1), 0);
                s.menu.look.row[front::BEHIND] = 0;
                if super::picture::pending() == Some(index) {
                    super::picture::apply_preset(s, i, index);
                } else {
                    super::picture::set_pending(Some(index));
                    s.menu.note = Some(t("look.simple.confirm").to_owned());
                }
            }
        }
        dmenu::Hit::Value(n) => {
            if s.menu.look.choosing.is_some() {
                s.menu.look.choosing = Some(n);
                act_on(s, CONFIRM);
            }
        }
        dmenu::Hit::Answer(yes) => act_on(s, if yes { CONFIRM } else { BACK }),
        dmenu::Hit::Tab(tab) => {
            super::tools::close_list();
            s.menu.look.tab = tab;
            s.menu.look.choosing = None;
            s.menu.note = None;
        }
        // A line of a list (IMPORT SAVE and its like): as Enter on it.
        dmenu::Hit::Row { row, .. } if super::tools::list_open() => {
            let line = row_item(s, row);
            if super::tools::list_point(line).is_some() {
                act_on(s, CONFIRM);
            }
        }
        dmenu::Hit::Row { row, back, .. } => {
            let item = row_item(s, row);
            let tab = s.menu.look.tab;
            if s.menu.look.row.len() <= tab {
                s.menu.look.row.resize(tab + 1, 0);
            }
            // A restart's "press again" stands only on the row that said it.
            if s.menu.look.row[tab] != item || s.menu.look.bar.is_some() {
                s.menu.note = None;
            }
            s.menu.look.row[tab] = item;
            s.menu.look.bar = None;
            s.menu.look.choosing = None;
            // (Beside its bar a click only picks the render scale's row.)
            if scale_row(s).is_none()
                && let Some(press) = item_at(s, item).map(|item| row_press(s, item, back))
            {
                act_on(s, press);
            }
        }
        dmenu::Hit::Slide { row, at } => {
            let item = row_item(s, row);
            let tab = s.menu.look.tab;
            if s.menu.look.row.len() <= tab {
                s.menu.look.row.resize(tab + 1, 0);
            }
            s.menu.look.row[tab] = item;
            s.menu.look.bar = None;
            s.menu.look.choosing = None;
            s.menu.look.ask_reset = false;
            s.menu.note = None;
            let Some(o) = scale_row(s) else { return };
            if let Some(why) = not_ready(s, Item::Opt(o)) {
                s.menu.note = Some(why.to_owned());
            } else if let Some(var) = fixed_by(s, o) {
                s.menu.note = Some(crate::panels::f1::base::core::i18n::format("menu.note.fixed_by_env", &[&var]));
            } else {
                note_recent(Item::Opt(o));
                super::render_scale::drag(s, o, place_of(at), std::time::Instant::now());
            }
        }
        // A trigger opens its menu and closes it again; another place acts at once.
        dmenu::Hit::Bar(spot) => {
            if s.menu.look.open.is_some_and(|(from, _)| from == spot) {
                s.menu.look.open = None;
                return;
            }
            if s.menu.look.bar != Some(spot) {
                s.menu.note = None;
            }
            if !s.menu.look.expert && s.menu.look.bar.is_none() && !searching(s)
                && matches!(spot, BarSpot::Zip | BarSpot::Close | BarSpot::Save)
            {
                s.menu.look.choosing = None;
                run_action(s, spot_item(spot).unwrap(), false);
                return;
            }
            if !s.menu.look.expert && s.menu.look.bar.is_none() && !searching(s)
                && (spot == BarSpot::SaveMore || is_profile(spot) || spot == save_data_spot())
            {
                open_footer_menu(s, spot);
                return;
            }
            s.menu.look.open = None;
            s.menu.look.bar = Some(spot);
            s.menu.look.choosing = None;
            act_on(s, CONFIRM);
        }
        dmenu::Hit::Entry(line) => {
            if let Some((from, at)) = s.menu.look.open {
                if at != line {
                    s.menu.note = None;
                }
                s.menu.look.open = Some((from, line));
                act_on(s, CONFIRM);
            }
        }
        dmenu::Hit::OffMenu => s.menu.look.open = None,
    }
}

/// Whether the left mouse button is down with one of our windows in front.
pub(super) fn rebind_mouse_down() -> bool {
    left_button_down()
}

fn left_button_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    // SAFETY: a plain key-state query.
    our_window().is_some() && unsafe { GetAsyncKeyState(0x01) } < 0
}

/// Whether the game is silent while another window is in front.
pub(super) fn quiet_behind(on: bool) {
    xiaohu_native_sound::quiet_behind(on, || our_window().is_some(), xiaohu_native_core::config::home().map(|home| home.join("quiet-outputs.txt")));
}

/// One of our windows in front, if one is.
fn our_window() -> Option<windows_sys::Win32::Foundation::HWND> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    // SAFETY: plain window queries.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut process = 0;
        GetWindowThreadProcessId(hwnd, &mut process);
        (process == std::process::id()).then_some(hwnd)
    }
}

/// The mouse's place in pixels of the output the menu was painted for, scaled from the
/// window's client area (as Xiaohu Native's `client_to_backbuffer`); none outside it.
fn cursor_on_output() -> Option<(u32, u32)> {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, GetCursorPos};
    let hwnd = our_window()?;
    let output = dmenu::painted_output()?;
    let mut pt = POINT { x: 0, y: 0 };
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: plain cursor and window queries into locals.
    let ok = unsafe { GetCursorPos(&mut pt) != 0 && ScreenToClient(hwnd, &mut pt) != 0 && GetClientRect(hwnd, &mut rect) != 0 };
    ok.then_some(())?;
    client_to_output((pt.x, pt.y), (rect.right - rect.left, rect.bottom - rect.top), output)
}

/// `(cx, cy)` in a client area of `client` scaled to an output of `(width, height)`.
fn client_to_output((cx, cy): (i32, i32), (cw, ch): (i32, i32), (width, height): (u32, u32)) -> Option<(u32, u32)> {
    if cw <= 0 || ch <= 0 || width == 0 || height == 0 || cx < 0 || cy < 0 || cx >= cw || cy >= ch {
        return None;
    }
    let x = (cx as u64 * u64::from(width) / cw as u64) as u32;
    let y = (cy as u64 * u64::from(height) / ch as u64) as u32;
    Some((x.min(width - 1), y.min(height - 1)))
}

/// The new look's share of a press: `act`, the actions pressed or repeating.
pub(super) fn act_on(s: &mut State, act: u32) {
    if studio::active(s){studio::act(s,act);return}
    if act==RESET_ALL && s.menu.look.pad && s.menu.look.tab<=front::BEHIND && s.menu.look.bar.is_none() &&
        !s.menu.look.ask_reset && s.menu.look.ask_stay.is_none() && !super::tools::list_open() && s.menu.look.choosing.is_none(){
        studio::launch(s,false);
        return
    }
    // Whatever does not move the render scale's bar finds its value given; its reset takes the place of it.
    if s.menu.look.moved.is_some() {
        match scale_row(s) {
            Some(_) if act & RESET != 0 => s.menu.look.moved = None,
            Some(_) if act & !(LEFT | RIGHT) == 0 && s.menu.look.choosing.is_none() => {}
            _ => super::render_scale::give(s),
        }
    }
    // A key (or a click) moves the selection: the list follows it again.
    if let Some((.., free)) = s.menu.look.top.as_mut() {
        *free = false;
    }
    // Unhandled keys must leave an armed list entry's confirmation visible.
    if super::tools::list_open() {
        if act & (UP | DOWN | CONFIRM | BACK) == 0 {
            return;
        }
        s.menu.note = None;
        if act & (CONFIRM | BACK) != 0 {
            // The page or confirmation prompt must be painted before another click.
            dmenu::forget();
        }
        super::tools::list_act(s, act);
        return;
    }
    let tabs = tabs(s);
    let n = tabs.len();
    s.menu.look.row.resize(n, 0);
    s.menu.look.tab = s.menu.look.tab.min(n - 1);
    let tab = s.menu.look.tab;
    let list = rows(&tabs[tab]);
    let at = s.menu.look.row[tab].min(list.len().saturating_sub(1));
    // A restart (on the bar) or the controls' reset pressed once: its "press again" note stands.
    let subject = if s.menu.look.bar.is_some() { bar_subject(s) } else { list.get(at).copied() };
    let armed = match subject {
        Some(Item::Restart(key)) => s.menu.note.as_deref() == Some(t(&format!("{key}.again"))),
        Some(Item::ResetControls) => s.menu.note.as_deref() == Some(t("look.reset_controls.again")),
        Some(Item::ModCompare) => s.menu.note.as_deref() == Some(t("look.mods.compare.again")),
        _ => false,
    };
    s.menu.note = super::tools::take_zip_note().map(str::to_owned);
    // Reset the tab? Yes or no, nothing else.
    if s.menu.look.ask_reset {
        if act & CONFIRM != 0 {
            for item in &list {
                if let Item::Opt(o) = front::real(s, *item).unwrap_or(*item)
                    && s.opts[o].env.is_none()
                {
                    menu::change(s, o, None);
                }
            }
            s.menu.look.ask_reset = false;
        } else if act & BACK != 0 {
            s.menu.look.ask_reset = false;
        }
        return;
    }
    // After a preset: Ray Reconstruction and/or frame generation stayed on. Nothing changes unless confirmed.
    if let Some((rr, fg)) = s.menu.look.ask_stay {
        if act & CONFIRM != 0 {
            super::picture::turn_off_stay(s, rr, fg);
            s.menu.look.ask_stay = None;
        } else if act & BACK != 0 {
            s.menu.look.ask_stay = None;
        }
        return;
    }
    // The header and compact footer use the same action targets as mouse clicks.
    let quick = tabs[tab].name == QUICK && !searching(s);
    if let Some(target) = s.menu.look.shortcut.take() {
        use dmenu::Hit::{Bar, Expert, Optimize};
        let footer = footer();
        if act & CONFIRM != 0 {
            click(s, target);
            // The switch, the zip and the save button keep the focus, so a second press is at hand.
            if matches!(target, Expert | Bar(BarSpot::Zip | BarSpot::Save)) && s.menu.look.bar.is_none() {
                s.menu.look.shortcut = Some(target);
            }
        } else if act & (PREV_PAGE | NEXT_PAGE) != 0 {
            s.menu.look.tab = if act & PREV_PAGE != 0 { (tab+n-1)%n } else { (tab+1)%n };
        } else if act & BACK != 0 {
            // Restore the row that had focus before leaving the list.
        } else if act & UP != 0 {
            // Up from the list's head goes to the Expert switch in the header, and up from
            // the switch to the bar or footer (the old wrap from the top).
            match target {
                Optimize => s.menu.look.shortcut = Some(Expert),
                Expert => enter_bar(s, true),
                _ => s.menu.look.row[tab] = list.len().saturating_sub(1),
            }
        } else if act & DOWN != 0 {
            s.menu.look.row[tab] = 0;
            if target != Optimize && quick {
                s.menu.look.shortcut = Some(Optimize);
            }
        } else {
            let next = footer.iter().position(|&x| x == target).map(|i| {
                if act & LEFT != 0 { footer[i.saturating_sub(1)] }
                else if act & RIGHT != 0 { footer[(i+1).min(footer.len() - 1)] }
                else { target }
            });
            s.menu.look.shortcut = Some(next.unwrap_or(target));
        }
        return;
    }
    if s.menu.look.bar.is_some() {
        bar_act(s, act, armed, list.len(), n);
        settle_footer(s);
        return;
    }
    // Choosing from the row's list: up and down move, Enter takes, back leaves.
    if let Some(k) = s.menu.look.choosing {
        let Some((n, _)) = list.get(at).and_then(|i| values_of(s, i)) else {
            s.menu.look.choosing = None;
            return;
        };
        if act & UP != 0 {
            s.menu.look.choosing = Some((k + n - 1) % n);
        } else if act & DOWN != 0 {
            s.menu.look.choosing = Some((k + 1) % n);
        } else if act & CONFIRM != 0 {
            s.menu.look.choosing = None;
            note_recent(front::real(s, list[at]).unwrap_or(list[at]));
            set_to(s, list[at], k);
        } else if act & BACK != 0 {
            s.menu.look.choosing = None;
        }
        return;
    }
    // The rows that only the first page has.
    if act & (LEFT | RIGHT | CONFIRM | RESET) != 0
        && act & (UP | DOWN | PREV_PAGE | NEXT_PAGE | RESET_ALL) == 0
        && let Some(&item) = list.get(at)
        && front::acts(s, item, act)
    {
        return;
    }
    // The bar sits after the last row and before the first: down from the one and up from
    // the other go to it, where the old buttons' wrap went.
    if act & UP != 0 {
        if at == 0 && quick {
            s.menu.look.shortcut = Some(dmenu::Hit::Optimize);
            s.menu.look.top = None;
        } else if at == 0 && !searching(s) {
            // The Expert switch in the header, a pad's only way to it; the bar is one more up.
            s.menu.look.shortcut = Some(dmenu::Hit::Expert);
            s.menu.look.top = None;
        } else if at == 0 {
            enter_bar(s, true);
        } else {
            s.menu.look.row[tab] = at - 1;
        }
    } else if act & DOWN != 0 {
        if at + 1 >= list.len() {
            enter_bar(s, false);
        } else {
            s.menu.look.row[tab] = at + 1;
        }
    } else if act & PREV_PAGE != 0 {
        s.menu.look.tab = (tab + n - 1) % n;
    } else if act & NEXT_PAGE != 0 {
        s.menu.look.tab = (tab + 1) % n;
    } else if act & RESET_ALL != 0 {
        s.menu.look.ask_reset = true;
    } else if act & CONFIRM != 0
        && let Some((n, now)) = list.get(at).and_then(|i| values_of(s, i))
        && n > 2
    {
        s.menu.look.choosing = Some(now);
    } else if act & (LEFT | RIGHT | CONFIRM | RESET) != 0 {
        let back = act & LEFT != 0;
        if let Some(&item) = list.get(at) {
            if let Some(why) = not_ready(s, item) {
                s.menu.note = Some(why.to_owned());
                return;
            }
            note_recent(item);
            // (A row "60 fps" sets is the player's from this click on, and the click goes on from what "60 fps" gave it.)
            // (The bar of the render scale says it when it has moved: `render_scale::give`.)
            if act & RESET != 0 || !matches!(item, Item::Opt(o) if super::render_scale::is(s.opts[o].def)) {
                super::base::sixty_own::by_hand(s, item);
            }
        }
        match list.get(at) {
            // The menu's actions are on the bar, not in a tab's rows; one put there would act
            // as on the bar.
            Some(&item @ (Item::Export | Item::Import | Item::Restart(_) | Item::ResetAll | Item::ExportSave | Item::ImportSave | Item::ExportControls | Item::ImportControls | Item::KeybindPresets | Item::AutoDetect | Item::ZipLogs | Item::Benchmark | Item::Tune | Item::AddPlayer | Item::SwitchPlayer | Item::Close | Item::SaveQuit | Item::SaveNow | Item::ModAdd | Item::ModAddFolder | Item::ModOpen | Item::ModCompare)) => {
                // (Right opens these too.)
                if act & CONFIRM != 0 || act & RIGHT != 0 && matches!(item, Item::ModAdd | Item::ModAddFolder | Item::ModOpen) {
                    run_action(s, item, armed);
                }
            }
            Some(&Item::MyProfiles) => {
                // (So does Right.)
                if act & (CONFIRM | RIGHT) != 0 {
                    run_action(s, Item::MyProfiles, armed);
                }
            }
            Some(Item::Text) => {
                let now = TEXTS.iter().position(|t| t.0 == text_size(s).0).unwrap_or(TEXT_DEFAULT);
                let n = TEXTS.len();
                let to = if act & RESET != 0 { TEXT_DEFAULT } else if back { (now + n - 1) % n } else { (now + 1) % n };
                menu::set_value(s, "text", (to != TEXT_DEFAULT).then_some(TEXTS[to].0));
            }
            Some(&Item::Neural(k)) => {
                let r = neural::row(k);
                let n = r.values.len();
                let to = (act & RESET == 0).then_some((r.at + if back { n - 1 } else { 1 }) % n);
                s.menu.note = neural::set(&s.path, k, to).err();
            }
            Some(&Item::Start(i)) if super::picture::is_preset(i) => {
                if act & RESET != 0 {
                    super::picture::reset_preset(s);
                } else if act & CONFIRM != 0 {
                    let at = super::picture::current(s, i);
                    super::picture::apply_preset(s, i, at);
                } else {
                    super::picture::step_preset(s, i, back);
                }
            }
            Some(&Item::Start(i)) if super::extra::fixed(i) => {
                // (Ray tracing beside "60 fps" on a Radeon: why it does not give way.)
                let held = super::base::sixty_own::variable_of(super::extra::STARTS[i].key).and_then(|variable| super::base::sixty_own::note(s, variable));
                s.menu.note = Some(held.unwrap_or_else(|| t(if super::extra::follows_controller(i) { "look.start.follows_controller" } else { "look.start.fixed" }).to_owned()));
            }
            // Xiaohu Native's rows this build has no feature for yet: shown, not changed.
            Some(&Item::Start(i)) if waiting(s, i).is_some() => {
                s.menu.note = waiting(s, i).map(|n| t(n).to_owned());
            }
            Some(&Item::Start(i)) => {
                if act & RESET != 0 && super::extra::clear(s, i) {
                    return;
                }
                let n = super::extra::STARTS[i].values.len();
                let now = super::extra::current(s, i);
                let default = if super::extra::STARTS[i].key == "vehicle_auto_center"
                    && mouse::profile() == mouse::Profile::XiaohuNative { 2 } else { 0 };
                let to = if act & RESET != 0 { default } else if back { (now + n - 1) % n } else { (now + 1) % n };
                super::extra::pick(s, i, to);
                let o = &super::extra::STARTS[i];
                super::picture::after_set(o.key, o.values[to].0);
            }
            Some(Item::See) => {
                let now = menu::SEES.iter().position(|&v| v == menu::see(s)).unwrap_or(2);
                let count = menu::SEES.len();
                let to = if act & RESET != 0 {
                    menu::SEE_DEFAULT
                } else {
                    menu::SEES[if back { (now + count - 1) % count } else { (now + 1) % count }]
                };
                menu::set_see(s, to);
            }
            Some(Item::Console) if menu::console_fixed() => {
                s.menu.note = Some(t("look.console.cli").to_owned());
            }
            Some(Item::Console) => {
                if act & RESET == 0 || menu::series_s(s) {
                    menu::switch_console(s);
                }
            }
            Some(Item::KeyboardDriving) => {
                let now = usize::from(mouse::keyboard_driving_wanted());
                let to = if act & RESET != 0 { 0 } else { 1 - now };
                if to != now {
                    menu::set_keyboard_driving(s, to != 0);
                }
            }
            Some(Item::Mnk) => match mnk_fixed() {
                Some(var) => s.menu.note = Some(crate::panels::f1::base::core::i18n::format("look.start.fixed_by", &[&var])),
                // Off by default: the mouse is not captured unless it is on.
                None => set_mnk(s, act & RESET == 0 && !mouse::live_enabled()),
            },
            Some(Item::Profile) => {
                let n = mouse::Profile::ALL.len();
                let now = profile_index();
                let to = if act & RESET != 0 { 0 } else if back { (now + n - 1) % n } else { (now + 1) % n };
                set_profile(s, to);
            }
            Some(Item::ResetControls) => {
                if act & CONFIRM != 0 {
                    if !armed {
                        s.menu.note = Some(t("look.reset_controls.again").to_owned());
                    } else {
                        s.menu.note = Some(match mouse::reset_defaults() {
                            Ok(_) => t("look.reset_controls.done").to_owned(),
                            Err(e) => crate::panels::f1::base::core::i18n::format("look.mnk.not_saved", &[&e]),
                        });
                    }
                }
            }
            Some(Item::PadMap) => {
                if act & CONFIRM != 0 {
                    start_mapping(s);
                } else if act & RESET != 0 {
                    s.menu.note = Some(match mouse::set_pad_buttons(None) {
                        Ok(_) => t("look.padmap.reset").to_owned(),
                        Err(e) => crate::panels::f1::base::core::i18n::format("look.padmap.not_saved", &[&e]),
                    });
                }
            }
            Some(Item::PadFind) => {
                if act & CONFIRM != 0 {
                    s.menu.look.finding = Some((true, std::time::Instant::now()));
                    bindings::finding(true);
                    s.menu.note = Some(t("look.padbind.find.listening").to_owned());
                }
            }
            Some(&Item::PadBind(i)) => {
                let n = bindings::ACTIONS.len();
                let now = pad_action_index(i);
                let to = if act & RESET != 0 { 0 } else if back { (now + n - 1) % n } else { (now + 1) % n };
                set_pad_binding(s, i, to);
            }
            Some(&Item::Bind(i)) => {
                // Enter replaces the row's first key; Right adds one more.
                let add = act & RIGHT != 0;
                if act & CONFIRM != 0 || add {
                    if mouse::live_enabled() {
                        menu::start_rebind(s, i, add);
                        let hint = if add { "look.bind.listening_add" } else { "look.bind.listening" };
                        s.menu.note = Some(t(hint).to_owned());
                    } else {
                        s.menu.note = Some(t("look.bind.needs_mnk").to_owned());
                    }
                }
            }
            Some(&Item::Mods(which)) => {
                let on = act & RESET == 0 && !super::mods::switch(s, which).on;
                super::mods::set(s, which, on);
            }
            Some(Item::ModTextures | Item::ModCost) => {}
            // (Theirs is above: `front::acts`.)
            Some(Item::Sharp | Item::Way | Item::Rays | Item::Screen | Item::ToFront | Item::AllSettings) => {}
            Some(&Item::Mod(i)) => {
                if act & (CONFIRM | RIGHT) != 0 {
                    super::mods::open(s, i);
                }
            }
            Some(&Item::Opt(o)) => match fixed_by(s, o) {
                Some(var) => s.menu.note = Some(crate::panels::f1::base::core::i18n::format("menu.note.fixed_by_env", &[&var])),
                None if act & RESET != 0 => menu::change(s, o, None),
                None if super::render_scale::is(s.opts[o].def) => super::render_scale::key(s, o, !back, std::time::Instant::now()),
                None => {
                    let picks = opt_picks(&s.opts[o], crate::render::generate::xess_offered().is_ok());
                    let next = stepped(&picks, opt_index(&s.opts[o], &picks), usual_choice(&s.opts[o]), back);
                    menu::change(s, o, picks[next]);
                }
            },
            None => {}
        }
    } else if act & BACK != 0 {
        if tabs[tab].name == front::FRONT && s.menu.look.screen {
            front::leaves_the_screen(s);
        } else {
            menu::close(s);
        }
    }
}

/// A row's control at the right of the list.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Control {
    /// Off or on, as a switch.
    Switch(bool),
    /// One of a list: the value, its place ("2 / 5") and both arrows.
    Choice,
    /// A place on a bar.
    Slider(dmenu::Knob),
}

/// A line of the list as it is laid out.
#[derive(Clone)]
enum Line {
    Heading(String),
    Row { label: String, value: String, values: Vec<String>, control: Control, dim: bool, pending: bool },
}

/// What the picture shows, read from the state under its lock, so that the
/// painting (at the present) needs nothing of it.
#[derive(Clone)]
struct View {
    shortcut: Option<dmenu::Hit>,
    phase:u8,
    preview:bool,
    graph: Vec<[f32;3]>,
    scale: u32,
    compact: bool,
    expert: bool,
    presets: Option<(usize, Vec<String>)>,
    chinese: bool,
    title: String,
    tabs: Vec<String>,
    /// The signs of the tabs, and of each line's row.
    tab_icons: Vec<MenuIcon>,
    icons: Vec<MenuIcon>,
    tab: usize,
    lines: Vec<Line>,
    picked: usize,
    help_title: String,
    help_text: String,
    options: Vec<(String, bool)>,
    /// The option the cursor is on while a value is chosen from the list.
    pub(super) choosing: Option<usize>,
    notes: Vec<String>,
    foot_note: Option<String>,
    pad: bool,
    /// The pad is a PlayStation one: its buttons' names (Cross, Circle, L1...) are shown.
    playstation: bool,
    ask_reset: bool,
    ask_stay: Option<(bool, bool)>,
    /// The tab under the mouse (lit).
    hover_tab: Option<usize>,
    /// The list's first row (`dmenu::MenuView::top`).
    top: Option<(usize, bool)>,
    see: u8,
    /// The box as a column down the left edge (`dmenu::MenuView::dock`), or the right.
    dock: bool,
    dock_right: bool,
    /// The text's own scale (letters and button prompts, not the layout).
    text: f32,
    words: Words,
    /// Per line: the tags beside its value.
    tags: Vec<Vec<(String, dmenu::Mark)>>,
    /// Per line: how its row is drawn.
    kinds: Vec<dmenu::RowKind>,
    /// On the first page, per line: what stands beside and under it. Empty on every other.
    front: Vec<dmenu::Front>,
    /// A line on each of `options`, and the one marked as the best with its word, where the open list has them.
    explain: Vec<String>,
    best: Option<(usize, String)>,
    /// QUICK's cards (`dmenu::MenuView::quick`), the search's words, and the cards beside the values.
    quick: usize,
    search: Option<String>,
    live: Option<dmenu::Live>,
    waiting: Option<dmenu::Waiting>,
    /// The action bar under the list (none while IMPORT SAVE's or AUTO-DETECT's list shows).
    bar: Option<dmenu::ActionBar>,
}

/// The look's own words in the language shown.
#[derive(Clone)]
struct Words {
    buttons: [(String, char); 5],
    reset_title: String,
    reset_text: String,
    yes: String,
    no: String,
    stay_title: String,
    stay_rr: String,
    stay_fg: String,
    stay_both: String,
    stay_off: String,
    stay_keep: String,
}

/// The menu's layout: `middle`, `left` or `right` (the menu's file, else
/// `XIAOHU_NATIVE_MENU_LAYOUT`).
/// Whether the Frame ms / GPU % / VRAM % graphs are drawn (Menu > Graphs; anth_iv, 12-17).
fn menu_graphs(s: &State) -> bool {
    menu::value(s, "menu_graphs").or_else(|| std::env::var("XIAOHU_NATIVE_MENU_GRAPHS").ok()).is_none_or(|v| v.trim() != "0")
}

fn menu_layout(s: &State) -> String {
    menu::value(s, "menu_layout").or_else(|| std::env::var("XIAOHU_NATIVE_MENU_LAYOUT").ok()).unwrap_or_default()
}

fn upper(text: &str, chinese: bool) -> String {
    if chinese { text.to_owned() } else { text.to_uppercase() }
}

/// The sizes of the new look's text, smallest first: kept value, message key, scale (as
/// Xiaohu Native's). Extra small (12-16, for long row descriptions) comes before the default, Small.
const TEXTS: [(&str, &str, f32); 5] = [
    ("xsmall", "look.text.xsmall", 0.88),
    ("small", "look.text.small", 1.0),
    ("medium", "look.text.medium", 1.12),
    ("large", "look.text.large", 1.25),
    ("xlarge", "look.text.xlarge", 1.4),
];
/// The default text size (Small): kept as no value.
const TEXT_DEFAULT: usize = 1;

fn text_size(s: &State) -> (&'static str, &'static str, f32) {
    let kept = menu::value(s, "text");
    TEXTS.iter().copied().find(|t| Some(t.0) == kept.as_deref()).unwrap_or(TEXTS[TEXT_DEFAULT])
}

/// The text size kept in the menu's file, by its name (`small` when none).
pub(super) fn text_name(s: &State) -> &'static str {
    text_size(s).0
}

/// The names of the text sizes, the default first.
pub(super) fn text_names() -> Vec<&'static str> {
    let mut names = vec![TEXTS[TEXT_DEFAULT].0];
    names.extend(TEXTS.iter().enumerate().filter(|&(i, _)| i != TEXT_DEFAULT).map(|(_, t)| t.0));
    names
}

fn console_name(series_s: bool) -> &'static str {
    if series_s { "Xbox Series S" } else { "Xbox Series X" }
}

fn view(s: &State) -> View {
    let chinese = crate::panels::f1::base::core::i18n::language().starts_with("zh");
    let tabs = tabs(s);
    let tab = s.menu.look.tab.min(tabs.len() - 1);
    let list = rows(&tabs[tab]);
    let at = s.menu.look.row.get(tab).copied().unwrap_or(0).min(list.len().saturating_sub(1));
    let console_words = [console_name(false).to_owned(), console_name(true).to_owned()];
    let mut lines = Vec::new();
    let mut picked = 0;
    let mut n = 0;
    let mut pending_any = false;
    let mut line_items: Vec<(usize, Item)> = Vec::new();
    // (How full the card is, over the rows that fill it. Without Expert the rows of Frame generation are in Graphics.)
    if matches!(tabs[tab].name, "look.tab.picture" | "look.tab.frames") {
        lines.extend(super::fits::card_line::now().map(Line::Heading));
    }
    for section in &tabs[tab].sections {
        if section.title == RESULTS {
            let words = s.menu.look.search.clone().unwrap_or_default();
            let found = crate::panels::f1::base::core::i18n::format("look.search.found", &[&section.items.len(), &words.trim()]);
            lines.push(Line::Heading(upper(&found, chinese)));
        } else if !section.title.is_empty() {
            lines.push(Line::Heading(upper(t(section.title), chinese || !s.menu.look.expert)));
        }
        for item in &section.items {
            if n == at {
                picked = lines.len();
            }
            n += 1;
            line_items.push((lines.len(), *item));
            let line = match *item {
                item @ (Item::Export | Item::Import | Item::Restart(_) | Item::ResetAll | Item::ExportSave | Item::ImportSave | Item::ExportControls | Item::ImportControls | Item::KeybindPresets | Item::AutoDetect | Item::ZipLogs | Item::Benchmark | Item::Tune | Item::AddPlayer | Item::SwitchPlayer | Item::Close | Item::SaveQuit | Item::SaveNow | Item::ModAdd | Item::ModAddFolder | Item::ModOpen | Item::ModCompare) => {
                    let key = action_key(item).unwrap_or_default();
                    Line::Row {
                        label: t(&format!("{key}.label")).to_owned(),
                        value: t(&format!("{key}.value")).to_owned(),
                        values: vec![t(&format!("{key}.value")).to_owned()],
                        control: Control::Choice,
                        dim: false,
                        pending: false,
                    }
                }
                item @ (Item::Sharp | Item::Way | Item::Rays | Item::Screen | Item::ToFront | Item::AllSettings) => {
                    let line = front::line(s, item);
                    pending_any |= matches!(line, Line::Row { pending: true, .. });
                    line
                }
                Item::MyProfiles => Line::Row {
                    label: t("look.mine.label").to_owned(),
                    value: t("look.keybinds.value").to_owned(),
                    values: vec![t("look.keybinds.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::KeyboardDriving => {
                    let on = mouse::keyboard_driving_wanted();
                    let pending = on != crate::panels::f1::base::vehicle::keyboard_driving();
                    pending_any |= pending;
                    Line::Row {
                        label: t("controls.keyboard_driving.label").to_owned(),
                        value: t(if on { "menu.choice.on" } else { "menu.choice.off" }).to_owned(),
                        values: vec![t("menu.choice.off").to_owned(), t("menu.choice.on").to_owned()],
                        control: Control::Switch(on),
                        dim: false,
                        pending,
                    }
                }
                Item::Mnk => {
                    let on = mouse::live_enabled();
                    Line::Row {
                        label: t("look.mnk.label").to_owned(),
                        value: t(if on { "menu.choice.on" } else { "menu.choice.off" }).to_owned(),
                        values: vec![t("menu.choice.off").to_owned(), t("menu.choice.on").to_owned()],
                        control: Control::Switch(on),
                        dim: mnk_fixed().is_some(),
                        pending: false,
                    }
                }
                Item::Profile => {
                    let values: Vec<String> = mouse::Profile::ALL.iter().map(|&p| profile_name(p).to_owned()).collect();
                    Line::Row {
                        label: t("look.profile.label").to_owned(),
                        value: values[profile_index()].clone(),
                        values,
                        control: Control::Choice,
                        dim: !mouse::live_enabled(),
                        pending: false,
                    }
                }
                Item::ResetControls => Line::Row {
                    label: t("look.reset_controls.label").to_owned(),
                    value: t("look.reset_controls.value").to_owned(),
                    values: vec![t("look.reset_controls.value").to_owned()],
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Bind(i) => {
                    let value = if menu::rebinding(s) == Some(i) { t("look.bind.press").to_owned() } else { binding_shown(i) };
                    Line::Row {
                        label: t(&mouse::name_key(mouse::CONTROLS[i].key)).to_owned(),
                        values: vec![value.clone()],
                        value,
                        control: Control::Choice,
                        // Xiaohu Native's: the keys play only with mouse and keyboard on.
                        dim: !mouse::live_enabled(),
                        pending: false,
                    }
                }
                Item::PadMap => {
                    let value = match s.menu.look.mapping {
                        Some(m) => crate::panels::f1::base::core::i18n::format("look.padmap.press", &[&said_whole(MAP_STEPS[m.step.min(19)]), &(m.step + 1)]),
                        None if crate::panels::f1::base::modules::gameinput::generic_mapped().is_some() => t("look.padmap.mapped").to_owned(),
                        None => t("look.padmap.default").to_owned(),
                    };
                    Line::Row {
                        label: t("look.padmap.label").to_owned(),
                        values: vec![value.clone()],
                        value,
                        control: Control::Choice,
                        dim: false,
                        pending: false,
                    }
                }
                Item::PadFind => {
                    let value = t(if s.menu.look.finding.is_some() { "look.padbind.find.press" } else { "look.padbind.find.value" }).to_owned();
                    Line::Row {
                        label: t("look.padbind.find.label").to_owned(),
                        values: vec![value.clone()],
                        value,
                        control: Control::Choice,
                        dim: false,
                        pending: false,
                    }
                }
                Item::PadBind(i) => Line::Row {
                    label: pad_button_name(i),
                    value: pad_action_name(bindings::binding(i)),
                    values: bindings::ACTIONS.iter().map(|&a| pad_action_name(a)).collect(),
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Mods(which) => {
                    let now = super::mods::switch(s, which);
                    let pending = super::mods::waits(s, which);
                    pending_any |= pending;
                    Line::Row {
                        label: which.label().to_owned(),
                        value: t(if now.on { "menu.choice.on" } else { "menu.choice.off" }).to_owned(),
                        values: vec![t("menu.choice.off").to_owned(), t("menu.choice.on").to_owned()],
                        control: Control::Switch(now.on),
                        dim: now.fixed.is_some(),
                        pending,
                    }
                }
                Item::ModTextures => {
                    let value = super::mods::textures().unwrap_or_default();
                    Line::Row { label: label_of(s, *item), values: vec![value.clone()], value, control: Control::Choice, dim: false, pending: false }
                }
                Item::ModCost => {
                    let value = super::bench_mods::cost_value();
                    Line::Row { label: label_of(s, *item), values: vec![value.clone()], value, control: Control::Choice, dim: false, pending: false }
                }
                Item::Mod(i) => {
                    let entries = super::mods::entries(s);
                    let entry = entries.get(i);
                    let value = entry.map(super::mods::state).unwrap_or_default().to_owned();
                    Line::Row {
                        label: entry.map(super::mods::name).unwrap_or_default(),
                        values: vec![value.clone()],
                        value,
                        control: Control::Choice,
                        dim: entry.is_none_or(|entry| !entry.on),
                        pending: false,
                    }
                }
                Item::Text => Line::Row {
                    label: t("look.text.label").to_owned(),
                    value: t(text_size(s).1).to_owned(),
                    values: TEXTS.iter().map(|x| t(x.1).to_owned()).collect(),
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Neural(k) => {
                    let r = neural::in_words(k);
                    Line::Row {
                        label: neural::label(k), value: r.values[r.at].clone(), values: r.values,
                        control: if matches!(k, "enabled" | "mask" | "ui") { Control::Switch(r.at == 1) } else { Control::Choice }, dim: false, pending: false,
                    }
                }
                Item::Start(i) => {
                    let o = &super::extra::STARTS[i];
                    let here = super::base::ready::has_here(o.key).and_then(|v| o.values.iter().position(|(value, _)| *value == v));
                    let at = here.unwrap_or_else(|| super::extra::shown(s, i));
                    let fixed = super::extra::fixed(i);
                    let values: Vec<String> = o.values.iter().map(|v| super::picture::value_name(o.key, v.0, v.1)).collect();
                    let off_on = o.values.len() == 2 && o.values.iter().all(|v| v.1.starts_with("menu.choice.o"));
                    let pending = super::extra::waits(s, i);
                    pending_any |= pending;
                    // ("Extra fps" under "60 fps" is the first of the two there are then: set in, as what belongs to the row above it.)
                    let under = o.key == super::base::extra_fps::ROW
                        && section.items.iter().filter(|other| *other == item).count() > 1
                        && !line_items[..line_items.len() - 1].iter().any(|(_, other)| other == item);
                    let label = t(&format!("look.start.{}.label", o.key)).to_owned();
                    Line::Row {
                        label: if under { format!("      {label}") } else { label },
                        value: if o.key == "sensitivity" { format!("{:.2}", mouse::look_sensitivity()) } else { values[at].clone() },
                        control: if off_on { Control::Switch(o.values[at].0 == "1") } else { Control::Choice },
                        values,
                        // (What "60 fps" sets can be changed: the click makes the row the player's.)
                        dim: (fixed && !super::base::sixty_own::variable_of(o.key).is_some_and(super::base::sixty_own::gives_way)) || waiting(s, i).is_some(),
                        pending,
                    }
                }
                Item::See => Line::Row {
                    label: t("look.see.label").to_owned(),
                    value: format!("{} %", menu::see(s)),
                    values: menu::SEES.iter().map(|v| format!("{v} %")).collect(),
                    control: Control::Choice,
                    dim: false,
                    pending: false,
                },
                Item::Console => {
                    let chosen = menu::series_s(s);
                    let running = crate::panels::f1::base::console::current() == crate::panels::f1::base::console::Console::SeriesS;
                    let pending = !menu::console_fixed() && chosen != running;
                    pending_any |= pending;
                    Line::Row {
                        label: t("look.console.label").to_owned(),
                        value: console_words[usize::from(chosen)].clone(),
                        values: console_words.to_vec(),
                        control: Control::Choice,
                        dim: menu::console_fixed(),
                        pending,
                    }
                }
                Item::Opt(o) if super::render_scale::is(s.opts[o].def) => {
                    use super::render_scale as scale;
                    let opt = &s.opts[o];
                    let part = scale::shown_part(s, o);
                    let mut value = scale::words(part, scale::by_dlss(s));
                    if opt.wanted.is_none() && opt.env.is_none() && s.menu.look.moved.is_none() {
                        value = format!("{} ({value})", t("menu.value.default"));
                    }
                    let [w, h] = scale_size(s, part);
                    let value = format!("{value} · {w} × {h}");
                    Line::Row {
                        label: menu::setting_label(opt.def).to_owned(),
                        values: vec![value.clone()],
                        value,
                        control: Control::Slider(scale::knob(part, scale::end_now(s).0)),
                        dim: (opt.env.is_some() && !opt.def.env.is_some_and(super::base::sixty_own::gives_way)) || unused(s, opt),
                        pending: false,
                    }
                }
                Item::Opt(o) => {
                    let opt = &s.opts[o];
                    let label = menu::setting_label(opt.def).to_owned();
                    match &opt.env {
                        Some((text, _)) => Line::Row {
                            label,
                            value: text.clone(),
                            values: vec![text.clone()],
                            control: Control::Choice,
                            dim: !opt.def.env.is_some_and(super::base::sixty_own::gives_way),
                            pending: false,
                        },
                        None => {
                            let picks = opt_picks(opt, crate::render::generate::xess_offered().is_ok());
                            let values: Vec<String> = picks
                                .iter()
                                .map(|&pick| with_size(s, opt, pick, opt.display_text(pick)))
                                .collect();
                            let texts: Vec<&str> = opt.def.choices.iter().map(|c| c.text).collect();
                            let control = match opt.wanted {
                                Some(i) if texts == ["off", "on"] => Control::Switch(i == 1),
                                _ => Control::Choice,
                            };
                            let pending = opt.wanted != opt.running && matches!(opt.when(s.live), When::Start(_));
                            pending_any |= pending;
                            let value = if !s.menu.look.expert && opt.wanted.is_none() {
                                with_size(s, opt, None, name_of_nobodys(opt))
                            } else {with_size(s, opt, opt.wanted, opt.display_text(opt.wanted))};
                            Line::Row { label, value, values, control, dim: unused(s, opt), pending }
                        }
                    }
                }
            };
            let line = match line {
                Line::Row { label, value, values, control, .. } if not_ready(s, *item).is_some() => Line::Row { label, value, values, control, dim: true, pending: false },
                line => line,
            };
            lines.push(line);
        }
    }
    let on_front = tabs[tab].name == front::FRONT;
    let front = if on_front { front::dress(s, &mut lines, &line_items) } else { Vec::new() };
    // What the description beside the list is about: the bar's focus, else the row picked.
    let subject = if s.menu.look.bar.is_some() { bar_subject(s) } else { list.get(at).copied() };
    let front_name = subject.filter(|_| on_front && s.menu.look.bar.is_none()).map(|item| front::label(s, item)).filter(|name| !name.is_empty());
    let (explain, best) = subject.filter(|_| s.menu.look.choosing.is_some()).map(|item| front::explained(s, item)).unwrap_or_default();
    // (Ray tracing is said of as on its other page.)
    let subject = subject.map(|item| if item == Item::Rays { front::real(s, item).unwrap_or(item) } else { item });
    let (help_title, help_text, options, mut notes) = match subject.as_ref() {
        Some(Item::Export) => (
            t("look.share.export.label").to_owned(),
            crate::panels::f1::base::core::i18n::format("look.share.export.about", &[&super::share::FILE_NAME]),
            Vec::new(),
            vec![t("look.share.effect").to_owned()],
        ),
        Some(Item::Import) => (
            t("look.share.import.label").to_owned(),
            t("look.share.import.about").to_owned(),
            Vec::new(),
            vec![t("look.share.effect").to_owned()],
        ),
        Some(Item::Restart(key)) => (
            t(&format!("{key}.label")).to_owned(),
            t(&format!("{key}.about")).to_owned(),
            Vec::new(),
            Vec::new(),
        ),
        // (Its help names how long it takes. Seen on the bench: the row said "about {0} minutes".)
        Some(&Item::Tune) => (t("look.tune.label").to_owned(), crate::panels::f1::base::core::i18n::format("look.tune.about", &[&super::tune::minutes()]), Vec::new(), Vec::new()),
        Some(&item @ (Item::ResetAll | Item::ExportSave | Item::ImportSave | Item::ExportControls | Item::ImportControls | Item::KeybindPresets | Item::AutoDetect | Item::ZipLogs | Item::Benchmark | Item::Tune | Item::AddPlayer | Item::SwitchPlayer | Item::Close | Item::SaveQuit | Item::SaveNow | Item::ModAdd | Item::ModAddFolder | Item::ModOpen)) => {
            let key = tools_action(item).unwrap_or_default();
            (t(&format!("{key}.label")).to_owned(), t(&format!("{key}.about")).to_owned(), Vec::new(), Vec::new())
        }
        Some(&item @ (Item::Sharp | Item::Way | Item::Rays | Item::Screen | Item::ToFront | Item::AllSettings)) => front::help(s, item),
        Some(Item::MyProfiles) => (t("look.mine.title").to_owned(), t("look.mine.about").to_owned(), Vec::new(), Vec::new()),
        Some(Item::KeyboardDriving) => (
            t("controls.keyboard_driving.label").to_owned(),
            t("controls.about.keyboard_driving").to_owned(),
            vec![
                (t("menu.choice.off").to_owned(), !mouse::keyboard_driving_wanted()),
                (t("menu.choice.on").to_owned(), mouse::keyboard_driving_wanted()),
            ],
            Vec::new(),
        ),
        Some(Item::Mnk) => {
            let on = mouse::live_enabled();
            let mut notes = vec![t("look.console.next").to_owned()];
            if let Some(var) = mnk_fixed() {
                notes.push(crate::panels::f1::base::core::i18n::format("look.start.fixed_by", &[&var]));
            }
            (
                t("look.mnk.label").to_owned(),
                t("look.mnk.about").to_owned(),
                vec![(t("menu.choice.off").to_owned(), !on), (t("menu.choice.on").to_owned(), on)],
                notes,
            )
        }
        Some(Item::Profile) => (
            t("look.profile.label").to_owned(),
            t("look.profile.about").to_owned(),
            mouse::Profile::ALL.iter().map(|&p| (profile_name(p).to_owned(), p == mouse::profile())).collect(),
            vec![t("look.bind.saved").to_owned()],
        ),
        Some(Item::ResetControls) => (
            t("look.reset_controls.label").to_owned(),
            t("look.reset_controls.about").to_owned(),
            Vec::new(),
            vec![t("look.bind.saved").to_owned()],
        ),
        Some(Item::PadMap) => (
            t("look.padmap.label").to_owned(),
            t("look.padmap.about").to_owned(),
            Vec::new(),
            match crate::panels::f1::base::modules::gameinput::generic_mapped() {
                Some(now) => vec![t("look.padmap.saved").to_owned(), crate::panels::f1::base::core::i18n::format("look.padmap.now", &[&now])],
                None => vec![t("look.padmap.saved").to_owned()],
            },
        ),
        Some(Item::PadFind) => (
            t("look.padbind.find.label").to_owned(),
            t("look.padbind.find.about").to_owned(),
            Vec::new(),
            vec![t("look.padbind.saved").to_owned(), t("look.padbind.extra_note").to_owned()],
        ),
        Some(&Item::PadBind(i)) => {
            let now = bindings::binding(i);
            let mut notes = vec![t("look.padbind.saved").to_owned()];
            if let Action::Macro(m) = now {
                notes.push(match bindings::macro_text(m) {
                    None => crate::panels::f1::base::core::i18n::format("look.padbind.macro_empty", &[&(m + 1)]),
                    Some((text, true)) => crate::panels::f1::base::core::i18n::format("look.padbind.macro_is", &[&(m + 1), &text]),
                    Some((text, false)) => crate::panels::f1::base::core::i18n::format("look.padbind.macro_bad", &[&(m + 1), &text]),
                });
            }
            if bindings::BUTTONS[i].bit & crate::panels::f1::base::modules::gameinput::extra_pad_buttons() != 0 {
                notes.push(t("look.padbind.extra_note").to_owned());
            }
            notes.push(t("look.padbind.while_menu").to_owned());
            (
                pad_button_name(i),
                t("look.padbind.about").to_owned(),
                bindings::ACTIONS.iter().map(|&a| (pad_action_name(a), a == now)).collect(),
                notes,
            )
        }
        Some(&Item::Mods(which)) => {
            let on = super::mods::switch(s, which).on;
            (
                which.label().to_owned(),
                which.about().to_owned(),
                vec![(t("menu.choice.off").to_owned(), !on), (t("menu.choice.on").to_owned(), on)],
                super::mods::notes(s, which),
            )
        }
        Some(&item @ Item::ModTextures) => (label_of(s, item), t("look.mods.textures.about").to_owned(), Vec::new(), Vec::new()),
        Some(&item @ Item::ModCost) => (label_of(s, item), super::bench_mods::cost_about(), Vec::new(), Vec::new()),
        Some(&item @ Item::ModCompare) => (label_of(s, item), t("look.mods.compare.about").to_owned(), Vec::new(), super::bench_mods::compare_notes()),
        Some(&Item::Mod(i)) => {
            let entries = super::mods::entries(s);
            let entry = entries.get(i);
            (entry.map(super::mods::name).unwrap_or_default(), entry.map(super::mods::about).unwrap_or_default().to_owned(), Vec::new(), Vec::new())
        }
        Some(&Item::Bind(i)) => {
            let mut notes = vec![t("look.bind.saved").to_owned()];
            if let Some(other) = mouse::shares_with(mouse::CONTROLS[i].key) {
                notes.insert(0, crate::panels::f1::base::core::i18n::format("look.bind.shared", &[&t(&mouse::name_key(other))]));
            }
            if !mouse::live_enabled() {
                notes.push(t("look.bind.needs_mnk").to_owned());
            }
            (
                t(&mouse::name_key(mouse::CONTROLS[i].key)).to_owned(),
                t("look.bind.about").to_owned(),
                vec![(binding_shown(i), true)],
                notes,
            )
        }
        Some(Item::Text) => (
            t("look.text.label").to_owned(),
            t("look.text.about").to_owned(),
            TEXTS.iter().map(|x| (t(x.1).to_owned(), x.0 == text_size(s).0)).collect(),
            Vec::new(),
        ),
        Some(&Item::Neural(k)) => {
            let r = neural::in_words(k);
            let options = r.values.into_iter().enumerate().map(|(i,v)| (v, i == r.at)).collect();
            (neural::label(k), r.help, options, vec![crate::panels::f1::base::gpu::dlss::neural::status()])
        }
        Some(&Item::Start(i)) => {
            let o = &super::extra::STARTS[i];
            let at = super::extra::shown(s, i);
            let mut notes = match super::extra::this_run(s, i) {
                Some(was) => {
                    let (value, name) = o.values[was];
                    let now = crate::panels::f1::base::core::i18n::format("menu.status.this_run", &[&super::picture::value_name(o.key, value, name)]);
                    vec![format!("{}\t{now}", t("look.console.next"))]
                }
                None if super::extra::from_next_start(o.key) => vec![t("look.console.next").to_owned()],
                None => Vec::new(),
            };
            // (That "60 fps" sets the row on this PC, or that it is the player's own beside it: in the place of the variable's name.)
            if let Some(says) = super::base::sixty_own::variable_of(o.key).and_then(|variable| super::base::sixty_own::note(s, variable)) {
                notes.push(says);
            } else if super::extra::follows_controller(i) {
                notes.push(t("look.start.follows_controller").to_owned());
            } else if super::extra::fixed(i) {
                notes.push(crate::panels::f1::base::core::i18n::format("look.start.fixed_by", &[&o.first.unwrap_or("")]));
            }
            if o.key == "controls" {
                // Xiaohu Native's fourth value, which the row's text came before.
                notes.push(t("look.controls.dualsense_about").to_owned());
            }
            if o.key == "fg_backend" {
                // Which one runs now: automatic does not say, and a pick waits for the next start.
                let streamline = crate::panels::f1::base::gpu::slfg::live();
                let now = if streamline { "Streamline" } else { t("look.fg_backend.xiaohu_native") };
                notes.push(crate::panels::f1::base::core::i18n::format("look.fg_backend.now", &[&now]));
                notes.push(crate::render::streamline::status());
            }
            if o.key == "pc_controls"
                && let Some(file) = xiaohu_native_input::truekeys::file()
            {
                notes.push(file.display().to_string());
            }
            if o.key == "ray_reconstruction" {
                notes.push(format!("\t{}", crate::render::rr::status()));
            }
            if o.key == "rr_raw" {
                notes.push(format!("\t{}", crate::render::rr::raw_status()));
            }
            if o.key == "hdr" {
                // (That it waits for a start, or for Windows; nothing where it is as chosen.)
                notes.extend(Some(crate::render::hdr::status()).filter(|says| !says.is_empty()));
            }
            if o.key == "native_mouse" && !mouse::live_enabled() {
                notes.push(t("look.native_mouse.needs_mnk").to_owned());
            }
            if o.key == "mouse_capture" && !mouse::live_enabled() {
                notes.push(t("look.mouse_capture.needs_mnk").to_owned());
            }
            if o.key == "pause_entries" && crate::panels::f1::base::achievements::pause::changed_by_another() {
                notes.insert(0, t("look.start.pause_entries.changed").to_owned());
            }
            if let Some(note) = waiting(s, i) {
                notes = vec![t(note).to_owned()];
            }
            // (The words name no row.)
            if matches!(o.key, "second_queue" | "light_halves") && crate::engine::threads_async::is_left_out(o.key) {
                notes.insert(0, t("look.start.second_queue.left_out").to_owned());
            }
            if o.key == "fps60" {
                if at == 0 && super::base::begin::sixty_left_out() {
                    notes.insert(0, t("look.sixty.left_out").to_owned());
                }
                notes.extend(super::base::sixty::note());
                // (The rows the player changed himself beside it: it leaves them alone.)
                notes.extend(super::base::sixty_own::left_to_you());
            }
            // (What one may see of the step that is chosen, part by part: a part that goes out of the table goes out of this too.)
            if o.key == super::base::extra_fps::ROW {
                let itself = menu::value(s, o.key).is_none() && super::base::begin::by_itself(o.key);
                notes.extend(super::base::extra_fps::note(at, itself));
            }
            if o.key == "ray_tracing" && crate::render::rays_are_on_trial() {
                notes.push(t("look.start.ray_tracing.experimental").to_owned());
            }
            (
                super::extra::words(o.key, "label").to_owned(),
                super::extra::words(o.key, "about").to_owned(),
                o.values.iter().enumerate().map(|(j, v)| (super::picture::value_name(o.key, v.0, v.1), j == at)).collect(),
                notes,
            )
        }
        Some(Item::See) => (
            t("look.see.label").to_owned(),
            t("look.see.about").to_owned(),
            menu::SEES.iter().map(|&v| (format!("{v} %"), v == menu::see(s))).collect(),
            Vec::new(),
        ),
        Some(Item::Console) => {
            let chosen = menu::series_s(s);
            let running = crate::panels::f1::base::console::current() == crate::panels::f1::base::console::Console::SeriesS;
            let mut notes = vec![t("look.console.next").to_owned()];
            if menu::console_fixed() {
                notes.push(t("look.console.cli").to_owned());
            }
            notes.push(format!("\t{}", crate::panels::f1::base::core::i18n::format("menu.status.this_run", &[&console_name(running)])));
            (
                t("look.console.label").to_owned(),
                t("look.console.about").to_owned(),
                vec![(console_words[0].clone(), !chosen), (console_words[1].clone(), chosen)],
                notes,
            )
        }
        Some(&Item::Opt(o)) => {
            let opt = &s.opts[o];
            // The default named for whose it is: the game's or the layer's.
            let layer = opt.def.target.layer_default().is_some() || opt.by_screen().is_some();
            let short = crate::panels::f1::base::core::i18n::text(if layer { "menu.value.default" } else { "menu.value.title" });
            let shown = opt.display_text(None);
            let whose = t(if layer { "look.default.layer_name" } else { "look.default.title_name" });
            // "Default (Xiaohu Native): DLSS ...", the value known after a colon.
            let detail = shown.strip_prefix(short).map(str::trim).and_then(|d| d.strip_prefix('(')).and_then(|d| d.strip_suffix(')'));
            let default_text = match detail {
                Some(d) if !d.is_empty() => format!("{whose}: {d}"),
                _ => whose.to_owned(),
            };
            let picks = opt_picks(opt, crate::render::generate::xess_offered().is_ok());
            let options: Vec<(String, bool)> = picks
                .iter()
                .map(|&pick| {
                    let label = match pick {
                        None => default_text.clone(),
                        Some(i) => opt.display_text(Some(i)),
                    };
                    (with_size(s, opt, pick, label), opt.wanted == pick)
                })
                .collect();
            let mut notes = Vec::new();
            if opt.def.key == "upscaler" {
                notes.push(t("look.upscaler.neural").to_owned());
                if let Some(ver) = crate::render::fsr::active_version() {
                    notes.push(format!("\t{}", crate::panels::f1::base::core::i18n::format("look.upscaler.fsr", &[&ver])));
                }
            }
            if matches!(opt.def.key, "frame_generation" | "frame_generator")
                && let Some(ver) = crate::render::fsr::active_fg_version()
            {
                notes.push(format!("\t{}", crate::panels::f1::base::core::i18n::format("look.upscaler.fsr_fg", &[&ver])));
            }
            let scale = super::render_scale::is(opt.def);
            if scale {
                // The size that is drawn, and why the bar ends where it does.
                let part = super::render_scale::shown_part(s, o);
                let ((w, h), [a, b]) = (output_size(s), scale_size(s, part));
                notes.push(crate::panels::f1::base::core::i18n::format("look.scale.size", &[&a, &b, &w, &h]));
                if let (end, Some(why)) = super::render_scale::end_now(s)
                    && (opt.env.is_none() || super::render_scale::percent(part) <= end)
                {
                    notes.push(crate::panels::f1::base::core::i18n::format(why, &[&end]));
                }
                if fixed_by(s, o).is_none() {
                    notes.push(format!("\t{}", t("look.scale.hint")));
                }
            } else if opt.def.key == "scaling_mode" {
                let (w, h) = output_size(s);
                notes.push(crate::panels::f1::base::core::i18n::format("look.res.output", &[&format!("{w} × {h}")]));
            }
            // (What sharpens, or that nothing does, is said below.)
            if unused(s, opt) && opt.def.key != "upscaler_sharpening" {
                notes.push(t(if scale { "look.res.needs_upscaler" } else { "look.res.unused_upscaler" }).to_owned());
            }
            match (&opt.env, opt.def.env) {
                // (In plain words, and that a click here makes the row the player's.)
                (Some(_), Some(var)) if crate::panels::f1::base::begin::of_sixty(var) => notes.extend(super::base::sixty_own::note(s, var)),
                (Some((text, _)), Some(var)) => notes.push(crate::panels::f1::base::core::i18n::format("menu.effect.env", &[&var, text])),
                _ => {
                    let when = opt.when(s.live);
                    let soon = matches!(when, When::Now | When::Reset);
                    if matches!(opt.def.key, "frame_generation" | "frame_generator") {
                        super::fits::refresh_fg_tip(s);
                    }
                    let running = if opt.wanted != opt.running && !soon {
                        crate::panels::f1::base::core::i18n::format("menu.status.this_run", &[&opt.display_text(opt.running)])
                    } else {
                        super::ours_status(opt.def.target)
                    };
                    if matches!(opt.def.key, "frame_generation" | "frame_generator")
                        && (opt.wanted == opt.running || soon)
                        && crate::render::generate::is_resting_for_memory()
                    {
                        notes.insert(0, format!("{}{running}", dmenu::WARNS));
                        notes.push(super::file::when_localized(when));
                    } else {
                        // A line after a tab: plain help under the note, quieter.
                        notes.push(format!("{}\t{running}", super::file::when_localized(when)));
                    }
                    if let Some(note) = xess_missing_note(opt.def.key, crate::render::generate::xess_offered(), &running) {
                        notes.push(note);
                    }
                }
            }
            if opt.env.is_none()
                && let Some(says) = opt.def.env.and_then(|var| super::base::sixty_own::note(s, var))
            {
                // (Changed by the player beside "60 fps": the row is his own.)
                notes.push(says);
            }
            if opt.env.is_none() {
                // What the first value, the default, is.
                let key = if opt.def.target.layer_default().is_some() { "look.default.layer" } else { "look.default.title" };
                notes.push(format!("	{}", t(key)));
            }
            if !s.live && opt.def.target.in_block() {
                notes.push(t("menu.status.no_hooks").to_owned());
            }
            (menu::setting_label(opt.def).to_owned(), menu::setting_about(opt.def).to_owned(), options, notes)
        }
        // A bar trigger with nothing of its own: its name, and what its menu holds.
        None => match s.menu.look.bar {
            Some(spot) => {
                let held: Vec<String> = entries_of(spot)
                    .iter()
                    .filter_map(|e| match entry_line(e) {
                        dmenu::BarLine::Entry { label, .. } => Some(label),
                        dmenu::BarLine::Divider => None,
                    })
                    .collect();
                (spot_label(spot), held.join(" · "), Vec::new(), Vec::new())
            }
            None => (String::new(), String::new(), Vec::new(), Vec::new()),
        },
    };
    let help_title = front_name.unwrap_or(help_title);
    let help_text = subject.filter(|_| on_front && s.menu.look.bar.is_none()).and_then(|item| front::about(s, item)).unwrap_or(help_text);
    // (What a row of the first page stands for. Its list is another one than that row's, so nothing is reckoned for a place in it.)
    let (memory, choosing) = match subject.and_then(|item| front::real(s, item)) {
        Some(real) => (Some(real), None),
        None => (subject, s.menu.look.choosing),
    };
    if let Some(says) = memory.and_then(|item| super::fits::card_line::choice(s, item, choosing)) {
        notes.insert(0, format!("\t{says}"));
    }
    if let Some(why) = subject.and_then(|item| not_ready(s, item)) {
        notes = vec![why.to_owned()];
    } else if (s.menu.look.choosing.is_some() || !notes.first().is_some_and(|n| n.starts_with(dmenu::WARNS)))
        && let Some(line) = memory.and_then(|item| super::fits::for_row(s, item, choosing))
    {
        // (The row it speaks of has another name on the first page.)
        let line = if on_front { line.replace(t("look.fits.tip.resolution"), t("look.front.size.tip")) } else { line };
        notes.insert(0, format!("{}{line}", dmenu::WARNS));
    }
    // An untested option of the title's: its effect here is not known.
    if matches!(subject, Some(Item::Opt(o)) if s.opts[o].def.page == Page::Untested) {
        notes.push(format!("\t{}", t("menu.page_about.untested")));
    }
    let foot_note = match &s.menu.note {
        Some(note) => Some(note.clone()),
        None if pending_any => Some(t("look.pending_restart").to_owned()),
        None => None,
    };
    // (A press on a row that does nothing says why, and its help says the same below.)
    let notes = not_said_twice(notes, foot_note.as_deref());
    // (What the renderer and others say, they say in English, for the log as well.)
    let (notes, foot_note, help_text) = (notes.iter().map(|note| said(note)).collect::<Vec<_>>(), foot_note.map(|note| said(&note)), said(&help_text));
    // The tags beside the values: the tab a search result is in, untested, waiting for a
    // restart, listening for a key, and a key two controls share (that did not by default).
    let bound: Vec<String> = (0..mouse::CONTROLS.len()).map(binding_shown).collect();
    let unbound = t("look.bind.none");
    let mut tags = vec![Vec::new(); lines.len()];
    let over = super::fits::over(s);
    for &(line, item) in &line_items {
        let mut row: Vec<(String, dmenu::Mark)> = Vec::new();
        if tabs[tab].name == SEARCH
            && let Some(home) = tabs.iter().find(|t_| {
                !matches!(t_.name, front::FRONT | QUICK | SEARCH) && t_.sections.iter().any(|sec| sec.items.contains(&item))
            })
        {
            row.push((upper(t(home.name), chinese), dmenu::Mark::Quiet));
        }
        match item {
            Item::Opt(o) if s.opts[o].def.page == Page::Untested => row.push((upper(t("look.tag.untested"), chinese), dmenu::Mark::Quiet)),
            // (Why is said below the row once it is picked.)
            Item::Opt(o) if s.opts[o].def.key == "frame_generation" && s.live && crate::render::generate::is_missing() => {
                row.push((upper(t("look.tag.no_frames"), chinese), dmenu::Mark::Warn))
            }
            Item::Bind(i) if menu::rebinding(s) == Some(i) => row.push((upper(t("look.tag.listening"), chinese), dmenu::Mark::Info)),
            Item::PadFind if s.menu.look.finding.is_some() => row.push((upper(t("look.padbind.find.tag"), chinese), dmenu::Mark::Info)),
            Item::Bind(i) if bound[i] != unbound => {
                let clash = (0..bound.len()).find(|&j| {
                    j != i && bound[j] == bound[i] && mouse::CONTROLS[j].default_text != mouse::CONTROLS[i].default_text
                });
                if let Some(j) = clash {
                    let other = t(&mouse::name_key(mouse::CONTROLS[j].key)).to_owned();
                    row.push((upper(&crate::panels::f1::base::core::i18n::format("look.tag.same_key", &[&other]), chinese), dmenu::Mark::Bad));
                }
            }
            _ => {}
        }
        if matches!(lines.get(line), Some(Line::Row { pending: true, .. })) {
            row.push((upper(t("look.tag.restart"), chinese), dmenu::Mark::Warn));
        }
        if over && super::fits::helps(s, front::real(s, item).unwrap_or(item)) {
            row.push((upper(t("look.tag.memory"), chinese), dmenu::Mark::Warn));
        }
        // (The first page says what a row costs only where that was measured.)
        if on_front {
            row.extend(front::cost(s, item).map(|says| (says, dmenu::Mark::Quiet)));
            tags[line] = row;
            continue;
        }
        if s.menu.look.studio.initial.iter().find(|(i,_)|*i==item)
            .is_some_and(|val| !s.menu.look.studio.last.contains(val)) {
            row.push((t("look.tag.changed").to_owned(),dmenu::Mark::Info));
        }
        if let Item::Opt(o)=item {
            let impact=match s.opts[o].def.key {
                "resolution"|"upscaler_mode"|"scaling_mode"|"reflection_quality"=>Some("look.tag.cost.high"),
                "texture_detail"|"sharper_textures"|"motion_blur"|"frame_generation"=>Some("look.tag.cost.medium"),
                "exposure"|"color_temperature"|"gamma"|"upscaler_sharpening"=>Some("look.tag.cost.low"),
                _=>None,
            };
            if let Some(cost)=impact {row.push((t(cost).to_owned(),dmenu::Mark::Quiet));}
        }
        // (The last one is the first to have room.)
        if matches!(lines.get(line), Some(Line::Row { dim: false, .. })) {
            row.extend(super::fits::card_line::tag(s, item).map(|says| (says, dmenu::Mark::Quiet)));
        }
        tags[line] = row;
    }
    // (No tab has a grid of cards or rows drawn as buttons.)
    let quick = 0;
    let kinds = vec![dmenu::RowKind::Plain; lines.len()];
    let mut icons = vec![MenuIcon::StarGear; lines.len()];
    for &(line, item) in &line_items {
        icons[line] = match item {
            item if on_front => front::icon(s, item),
            Item::Opt(o) => icons::of(s.opts[o].def.key),
            Item::Start(i) => icons::of(super::extra::STARTS[i].key),
            Item::Neural(_) => MenuIcon::Spark,
            Item::Console | Item::PadMap | Item::PadFind | Item::PadBind(_) => MenuIcon::Gamepad,
            Item::Mnk | Item::Profile | Item::Bind(_) | Item::KeyboardDriving => MenuIcon::Keyboard,
            Item::See | Item::Text => MenuIcon::Layers,
            Item::MyProfiles => MenuIcon::StarGear,
            Item::Mods(_) | Item::Mod(_) | Item::ModTextures => MenuIcon::Cube,
            Item::ModCost | Item::ModCompare => MenuIcon::Gauge,
            item => action_key(item).map_or(MenuIcon::StarGear, icons::of),
        };
    }
    let mut view = View {
        kinds,
        front,
        explain,
        best,
        shortcut: s.menu.look.shortcut,
        phase: s.menu.look.studio.phase,
        preview: !s.menu.look.expert && !studio::active(s) && !super::tools::list_open()
            && s.menu.look.choosing.is_none() && matches!(subject,Some(Item::Opt(o)) if matches!(s.opts[o].when(s.live),When::Now|When::Reset)),
        scale: s.menu.look.studio.scale.max(1),
        graph: if s.menu.look.expert && menu_graphs(s) {s.menu.look.studio.graph.clone()}else{vec![]},
        compact: !s.menu.look.expert && (s.menu.look.footer_menu || s.menu.look.bar.is_none() && s.menu.look.open.is_none()),
        expert: s.menu.look.expert,
        presets: match list.first() {
            Some(&Item::Start(i)) if tabs[tab].name == QUICK && super::picture::is_preset(i) => {
                let names = super::extra::STARTS[i].values.iter().map(|&(_, key)| t(key).to_owned()).collect();
                Some((super::picture::current(s, i), names))
            }
            _ => None,
        },
        tags,
        quick,
        search: s.menu.look.search.clone(),
        live: live_card(chinese),
        waiting: waiting_card(s, &tabs, chinese),
        bar: Some(action_bar(s, chinese)),
        hover_tab: s.menu.look.hover_tab,
        top: s.menu.look.top.filter(|&(t, ..)| t == tab).map(|(_, top, free)| (top, free)),
        chinese,
        title: upper(t("look.bar.settings"), chinese),
        tab_icons: tabs.iter().map(|page| icons::of_tab(page.name)).collect(),
        icons,
        tabs: tabs.iter().map(|page| {
            let key = match page.name {
                QUICK => "look.section.quick",
                "look.tab.picture" if !s.menu.look.expert => "look.simple.graphics",
                "look.tab.display" if !s.menu.look.expert => "look.simple.interface",
                "look.tab.advanced" if !s.menu.look.expert => "look.simple.advanced",
                name => name,
            };
            t(key).to_owned()
        }).collect(),
        tab,
        lines,
        // The bar has the focus: no row is lit.
        picked: match s.menu.look.shortcut {
            Some(dmenu::Hit::Optimize) => 0,
            Some(_) => usize::MAX,
            None if s.menu.look.bar.is_some() => usize::MAX,
            None => picked,
        },
        help_title: upper(&help_title, chinese || !s.menu.look.expert),
        help_text,
        options,
        choosing: s.menu.look.choosing,
        notes,
        foot_note,
        pad: s.menu.look.pad,
        playstation: s.menu.look.pad && crate::panels::f1::base::modules::gameinput::playstation_pad_present(),
        ask_reset: s.menu.look.ask_reset,
        ask_stay: s.menu.look.ask_stay,
        see: menu::see(s),
        dock: matches!(menu_layout(s).as_str(), "left" | "right"),
        dock_right: menu_layout(s) == "right",
        text: text_size(s).2,
        words: Words {
            buttons: [
                (upper(t("look.foot.reset_all"), chinese), 'Y'),
                (upper(t("look.foot.reset_default"), chinese), 'X'),
                (upper(t("look.foot.switch_tab"), chinese), 'T'),
                (upper(t("look.foot.select"), chinese), 'A'),
                (upper(t("look.foot.back"), chinese), 'B'),
            ],
            reset_title: upper(t("look.reset.title"), chinese),
            reset_text: t("look.reset.text").to_owned(),
            yes: upper(t("look.reset.yes"), chinese),
            no: upper(t("look.reset.no"), chinese),
            stay_title: upper(t("look.preset.stay.title"), chinese),
            stay_rr: t("look.preset.stay.rr").to_owned(),
            stay_fg: t("look.preset.stay.fg").to_owned(),
            stay_both: t("look.preset.stay.both").to_owned(),
            stay_off: upper(t("look.preset.stay.off"), chinese),
            stay_keep: upper(t("look.preset.stay.keep"), chinese),
        },
    };
    // IMPORT SAVE's or AUTO-DETECT's list in place of the tab's rows (Xiaohu Native's lists).
    if let Some(list) = super::tools::list_view(s) {
        view.lines = std::iter::once(Line::Heading(upper(&list.title, chinese)))
            .chain(list.rows.into_iter().map(|(label, value)| Line::Row {
                label,
                values: vec![value.clone()],
                value,
                control: Control::Choice,
                dim: false,
                pending: false,
            }))
            .collect();
        view.picked = list.picked + 1;
        view.help_title = upper(&list.about_title, chinese);
        view.help_text = list.about;
        view.options = Vec::new();
        view.notes = Vec::new();
        view.choosing = None;
        view.tags = vec![Vec::new(); view.lines.len()];
        view.icons = vec![MenuIcon::KeyList; view.lines.len()];
        view.kinds = vec![dmenu::RowKind::Plain; view.lines.len()];
        view.quick = 0;
        view.presets = None;
        view.front.clear();
        view.explain.clear();
        view.bar = None;
    }
    if let Some(target) = s.menu.look.shortcut {
        let (name, help) = match target {
            dmenu::Hit::Optimize => (t("look.simple.optimize"), t("look.simple.optimize.about")),
            dmenu::Hit::More => (t("look.more.label"), t("look.more.about")),
            dmenu::Hit::Bar(BarSpot::Zip) => (t("look.zip_logs.label"), t("look.zip_logs.about")),
            dmenu::Hit::Bar(BarSpot::Close) => (t("look.close.label"), t("look.close.about")),
            dmenu::Hit::Expert => (t("look.simple.expert"), t("look.simple.expert.about")),
            dmenu::Hit::Bar(BarSpot::SaveMore) => (t("look.save_more.label"), t("look.save_more.about")),
            dmenu::Hit::Bar(spot) if spot == save_data_spot() => (t("look.bar.save_data"), t("look.import_save.about")),
            dmenu::Hit::Bar(BarSpot::Menu(_)) => (t("look.bar.profile"), t("look.switch_player.about")),
            _ => (t("look.save_now.label"), t("look.save_now.about")),
        };
        view.help_title = name.into();
        view.help_text = help.into();
        view.options.clear();
        view.notes.clear();
        view.preview = false;
    }
    studio::decorate(s,&mut view);
    view
}

/// The notes without the one that stands over the help already.
fn not_said_twice(mut notes: Vec<String>, said: Option<&str>) -> Vec<String> {
    notes.retain(|note| Some(note.as_str()) != said);
    notes
}

#[test]
fn what_a_press_says_does_not_stand_below_again() {
    let notes = || ["why", "more\tplain"].map(str::to_owned).to_vec();
    assert_eq!(not_said_twice(notes(), Some("why")), ["more\tplain"]);
    assert_eq!((not_said_twice(notes(), None), not_said_twice(notes(), Some("saved"))), (notes(), notes()));
}

/// The card's line under the big figure: the label, the frame generation rate when it is on
/// (as the corner panel shows it), and the card's busy share.
fn live_line(rates: Option<crate::panels::f1::base::gpu::overlay::display::Rates>, busy: Option<f64>) -> String {
    let mut line = vec![t("look.live.fps").to_owned()];
    if let Some(generated) = rates.and_then(|r| r.generated) {
        line.push(crate::panels::f1::base::core::i18n::format("look.live.generated", &[&format!("{generated:.0}")]));
    }
    if let Some(busy) = busy {
        line.push(crate::panels::f1::base::core::i18n::format("look.live.busy", &[&format!("{busy:.0}")]));
    }
    line.join(" · ")
}

/// Whether what the game needs of the card's memory leaves hardly any room. (`later`: what only stays there for later goes as soon as anything needs
/// the room. With it a card is nearly always full.)
fn memory_full(used: u64, budget: u64, later: u64) -> bool {
    budget > 0 && used.saturating_sub(later) as f64 >= 0.9 * budget as f64
}

/// What the game runs at now, for the card beside the values.
fn live_card(chinese: bool) -> Option<dmenu::Live> {
    let (rates, busy, memory) = crate::panels::f1::base::gpu::overlay::perf::live();
    if rates.is_none() && memory.is_none() {
        return None;
    }
    let line = live_line(rates, busy);
    let gb = |bytes: u64| format!("{:.1}", bytes as f64 / (1u64 << 30) as f64);
    let mut memory_line = memory.map_or_else(String::new, |(used, budget)| {
        crate::panels::f1::base::core::i18n::format("look.live.memory", &[&gb(used), &gb(budget)])
    });
    if let Some(mb) = crate::rows::shader_heap() {
        if !memory_line.is_empty() {
            memory_line.push_str(" · ");
        }
        memory_line.push_str(&crate::panels::f1::base::core::i18n::format("look.live.heap", &[&format!("{mb} MiB")]));
    }
    Some(dmenu::Live {
        title: upper(t("look.live.title"), chinese),
        figure: rates.map_or_else(|| "--".to_owned(), |r| format!("{:.0}", r.fps)),
        line,
        memory: memory.filter(|&(_, budget)| budget > 0).map(|(used, budget)| used as f32 / budget as f32),
        memory_full: memory.is_some_and(|(used, budget)| memory_full(used, budget, crate::render::figures::kept().later)),
        memory_line,
    })
}

/// The rows changed that wait for a restart, in every tab, for the card beside the values.
fn waiting_card(s: &State, tabs: &[Tab], chinese: bool) -> Option<dmenu::Waiting> {
    let mut rows: Vec<String> = Vec::new();
    let mut seen: Vec<Item> = Vec::new();
    for item in tabs.iter().flat_map(|t_| t_.sections.iter()).flat_map(|sec| sec.items.iter().copied()) {
        if seen.contains(&item) || not_ready(s, item).is_some() {
            continue;
        }
        seen.push(item);
        let pending = match item {
            Item::Opt(o) => {
                let opt = &s.opts[o];
                opt.env.is_none() && opt.wanted != opt.running && matches!(opt.when(s.live), When::Start(_))
            }
            Item::Console => {
                !menu::console_fixed() && menu::series_s(s) != (crate::panels::f1::base::console::current() == crate::panels::f1::base::console::Console::SeriesS)
            }
            Item::Start(i) => super::extra::waits(s, i),
            Item::KeyboardDriving => mouse::keyboard_driving_wanted() != crate::panels::f1::base::vehicle::keyboard_driving(),
            Item::Mods(which) => super::mods::waits(s, which),
            _ => false,
        };
        if pending {
            rows.push(label_of(s, item));
        }
    }
    if rows.is_empty() {
        return None;
    }
    Some(dmenu::Waiting {
        title: upper(t("look.waiting.title"), chinese),
        rows,
        how: t("look.waiting.how").to_owned(),
    })
}

fn opt_of<'a>(s: &'a State, key: &str) -> Option<&'a super::Opt> {
    s.opts.iter().find(|o| o.def.key == key)
}

/// The value an option has in the file (the environment's first), if any.
fn value_of(opt: &super::Opt) -> Option<f64> {
    match &opt.env {
        Some((_, v)) => Some(*v),
        None => opt.wanted.map(|i| opt.def.choices[i].value),
    }
}

/// The output size chosen (at the next start), else the one that fills the screen, else the console's default.
pub(super) fn output_size(s: &State) -> (u32, u32) {
    match (opt_of(s, "resolution").and_then(value_of), crate::settings::output()) {
        (Some(v), _) => crate::panels::f1::base::game::settings::size_of(v),
        (None, Some(fills)) => fills,
        (None, None) if crate::panels::f1::base::console::current() == crate::panels::f1::base::console::Console::SeriesS => (1920, 1080),
        (None, None) => (3840, 2160),
    }
}

/// Whether DLSS or FSR upscales (the default is the layer's DLSS or FSR).
fn upscaler_on(s: &State) -> bool {
    opt_of(s, "upscaler").and_then(value_of).is_none_or(|v| v != 0.0)
}

/// Whether the simple view has the option.
pub(super) fn simple(key: &str) -> bool {
    matches!(
        key,
        "resolution" | "frame_rate" | "frame_generation" | "frame_generator" | "reflex"
            | "upscaler" | "upscaler_mode" | "upscaler_sharpening" | "texture_detail" | "motion_blur" | "exposure" | "color_temperature" | "gamma" | "reflection_quality" | "scaling_mode"
    )
}

/// Whether the option does nothing as the others stand.
fn unused(s: &State, opt: &super::Opt) -> bool {
    match opt.def.key {
        "scaling_mode" => upscaler_on(s),
        "upscaler_mode" | "upscaler_sharpening" => !upscaler_on(s),
        _ => false,
    }
}

/// The size the engine draws at this part of the width.
fn scale_size(s: &State, part: f64) -> [u32; 2] {
    let (w, h) = output_size(s);
    crate::render::upscaler::size_of_part([w, h], part)
}

/// The render size of a value of the render scale or of the upscaler's mode,
/// after its name: "2/3 · 1280 × 720".
fn with_size(s: &State, opt: &super::Opt, pick: Option<usize>, text: String) -> String {
    let (w, h) = output_size(s);
    let size = match opt.def.key {
        "scaling_mode" => {
            let i = match pick {
                Some(i) => Some(i),
                None => opt.title.map(|v| v as usize),
            };
            i.and_then(|i| opt.def.choices.get(i)).and_then(|c| {
                let (a, b) = c.text.split_once('/')?;
                let (a, b): (f64, f64) = (a.parse().ok()?, b.parse().ok()?);
                Some(((w as f64 * a / b).round() as u32, (h as f64 * a / b).round() as u32))
            })
        }
        "upscaler_mode" => {
            let [a, b] = scale_size(s, super::render_scale::part(opt, pick));
            Some((a, b))
        }
        _ => None,
    };
    match size {
        Some((a, b)) => format!("{text} · {a} × {b}"),
        None => text,
    }
}

/// The size [`show`] first paints the menu at, to learn whether it can be painted.
const PROBE: (u32, u32) = (1280, 720);

/// Opens the menu where it was (the pause menu's Xiaohu Native menu entry,
/// `crate::panels::f1::base::achievements::pause`).
pub(super) fn open_from_pause(s: &mut State) {
    menu::open_now(s);
    settle_top(s);
    show(s);
}

/// Shows the menu as it stands in the new look, from the next present on.
/// False if it cannot be (the caller shows the classic panel).
pub(super) fn show(s: &State) -> bool {
    /// The layout last tried and when: it is tried again when it changes, else once a second. Tried
    /// at every step it was a second painting, on the thread that reads the keys.
    static TRIED: std::sync::Mutex<Option<((bool, u32, u32), std::time::Instant)>> = std::sync::Mutex::new(None);
    if s.opts.is_empty() {
        return false;
    }
    let v = view(s);
    // A first painting here tells whether GDI paints at all: at 1280x720, the
    // smallest picture Xiaohu Native's box is laid out for (below 200 lines it is not
    // painted, so a smaller try would always fall back to the classic panel).
    // `fits`, not `paint`: the trial must not move where clicks land.
    let layout = (v.dock, v.scale, v.text.to_bits());
    let mut tried = TRIED.lock().unwrap_or_else(|e| e.into_inner());
    if !tried.is_some_and(|(was, at)| was == layout && at.elapsed() < std::time::Duration::from_secs(1)) {
        *tried = None;
        if !dmenu::fits(&xiaohu_native_view(&v), PROBE.0, PROBE.1) {
            return false;
        }
        *tried = Some((layout, std::time::Instant::now()));
    }
    drop(tried);
    crate::panels::f1::base::gpu::overlay::show_painted(Arc::new(move |w, h| paint(&v, w, h)));
    true
}

// ---------------------------------------------------------------- painting

/// The keys a foot word stands for: on the keyboard, and on a pad (the words' order:
/// reset all, reset to default, switch tab, select, back).
const KEYBOARD_KEYS: [&str; 5] = ["F", "SPACE", "Q/E", "ENTER", "ESC"];
const PAD_KEYS: [&str; 5] = ["Y", "X", "LB/RB", "A", "B"];
const PLAYSTATION_KEYS: [&str; 5] = ["TRIANGLE", "SQUARE", "L1/R1", "CROSS", "CIRCLE"];

/// The menu as Xiaohu Native draws it (`crate::panels::f1::base::gpu::overlay::dmenu`): the look's view in its terms.
fn xiaohu_native_view(v: &View) -> dmenu::MenuView {
    let off_words = [t("menu.choice.off"), t("menu.value.default"), t("menu.value.title")];
    let rows = v
        .lines
        .iter()
        .enumerate()
        .map(|(n, line)| match line {
            Line::Heading(name) => dmenu::MenuRow::Heading(name.clone()),
            Line::Row { label, value, values, control, dim, pending } => {
                // (A column has no room for the second line, so what belongs to the row above is set in as in every list.)
                let label = if v.dock && v.front.get(n).is_some_and(|front| front.under) { format!("      {label}") } else { label.clone() };
                let toggle = match control {
                    Control::Switch(on) => Some(*on),
                    Control::Choice | Control::Slider(_) => None,
                };
                let tone = match toggle {
                    Some(true) => dmenu::Tone::On,
                    Some(false) => dmenu::Tone::Off,
                    None if off_words.iter().any(|w| !w.is_empty() && value.starts_with(w)) => dmenu::Tone::Off,
                    None if values.len() >= 2 => dmenu::Tone::Choice,
                    None => dmenu::Tone::Plain,
                };
                let place = (v.expert && toggle.is_none() && values.len() >= 2)
                    .then(|| values.iter().position(|x| x == value).map(|i| (i + 1, values.len())))
                    .flatten();
                let value = value.clone();
                let tags = v.tags.get(n).cloned().unwrap_or_default();
                let kind = match control {
                    Control::Slider(knob) => dmenu::RowKind::Slider(*knob),
                    _ => v.kinds.get(n).copied().unwrap_or_default(),
                };
                let icon = v.icons.get(n).copied().unwrap_or(MenuIcon::StarGear);
                dmenu::MenuRow::Setting { label, value, tone, toggle, place, pending: *pending, dim: *dim, tags, kind, icon }
            }
        })
        .collect();
    let keys = if v.playstation {
        PLAYSTATION_KEYS
    } else if v.pad {
        PAD_KEYS
    } else {
        KEYBOARD_KEYS
    };
    // The keys in the boxes at either end of the tabs.
    let (prev_key, next_key) = match keys[2].split_once('/') {
        Some((a, b)) => (a.to_owned(), b.to_owned()),
        None => ("Q".to_owned(), "E".to_owned()),
    };
    // The tab keys are in the boxes at either end of the tabs: not repeated in the hint.
    let hint = v
        .words
        .buttons
        .iter()
        .zip(keys)
        .enumerate()
        .filter(|&(n, _)| n != 2)
        .rev()
        .map(|(_, ((word, _), key))| format!("{key} {word}"))
        .collect::<Vec<_>>()
        .join("   ");
    let hint=if v.pad && (v.presets.is_some() || !v.front.is_empty()) {format!("{} {}   {} {}   {} {}",keys[0],upper(t("look.tab.tools"),v.chinese),keys[3],v.words.buttons[3].0,keys[4],v.words.buttons[4].0)} else {hint};
    let notes = v.notes.clone();
    dmenu::MenuView {
        tools_key: if v.playstation { "Create" } else if v.pad { "View" } else { "T" },
        tools_label: if v.pad { t("look.simple.expert") } else { t("look.tab.tools") },
        autosave: upper(t("look.strip.autosave"), v.chinese),
        hold: upper(&crate::panels::f1::base::core::i18n::format("look.strip.hold", &[&if v.pad { "L3" } else { "V" }]), v.chinese),
        more: t("look.more.label").to_owned(),
        close: upper(t("look.close.label"), v.chinese),
        shortcut:v.shortcut,phase:v.phase,preview:v.preview,
        scale: if v.scale<80 {100}else{v.scale},graph:v.graph.clone(),compact:v.compact,dock:v.dock,dock_right:v.dock_right,
        expert: v.expert,
        expert_label: t("look.simple.expert").to_owned(),
        optimize_label: t("look.simple.optimize").to_owned(),
        presets: v.presets.clone(),
        title: v.title.clone(),
        close_key: if v.pad { keys[4].to_owned() } else { "F1 / ESC".to_owned() },
        tab_icons: v.tab_icons.clone(),
        hint,
        // The search's results are a tab of their own, not drawn in the strip.
        tabs: {
            // (The first page stands alone: "All settings" leads to the others, and so do the keys that turn the pages.)
            let names = if !v.front.is_empty() && v.search.is_none() { v.tabs[..1].to_vec() } else if v.search.is_some() { v.tabs[..v.tabs.len().saturating_sub(1)].to_vec() } else { v.tabs.clone() };
            // The column's tab titles in capitals, easier to read at a glance (anth_iv, 12-17).
            if v.dock { names.iter().map(|n| n.to_uppercase()).collect() } else { names }
        },
        tab: v.tab,
        hover_tab: v.hover_tab,
        top: v.top,
        rows,
        picked: v.picked,
        about_title: v.help_title.clone(),
        about: v.help_text.clone(),
        values: v.options.clone(),
        choosing: v.choosing,
        notes,
        note: v.foot_note.clone().unwrap_or_default(),
        build: crate::panels::f1::base::gpu::build_name().to_owned(),
        question: if v.ask_reset {
            Some(dmenu::Question {
                title: v.words.reset_title.clone(),
                text: v.words.reset_text.clone(),
                yes: format!("{}  {}", keys[3], v.words.yes),
                no: format!("{}  {}", keys[4], v.words.no),
            })
        } else {
            v.ask_stay.map(|(rr, fg)| dmenu::Question {
                title: v.words.stay_title.clone(),
                text: match (rr, fg) {
                    (true, true) => v.words.stay_both.clone(),
                    (true, false) => v.words.stay_rr.clone(),
                    (false, true) => v.words.stay_fg.clone(),
                    (false, false) => String::new(),
                },
                yes: format!("{}  {}", keys[3], v.words.stay_off),
                no: format!("{}  {}", keys[4], v.words.stay_keep),
            })
        },
        see: v.see,
        text: v.text,
        quick: v.quick,
        front: v.front.clone(),
        explain: v.explain.clone(),
        best: v.best.clone(),
        search: v.search.clone(),
        search_hint: t("look.search.hint").to_owned(),
        live: v.live.clone(),
        waiting: v.waiting.clone(),
        prev_key,
        next_key,
        editing: false,
        bar: v.bar.clone(),
    }
}

/// The menu's picture for an output `w` x `h`, as Xiaohu Native draws it.
fn paint(v: &View, w: u32, h: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    let fresh = dmenu::painted_output().is_none();
    let picture = dmenu::paint(&xiaohu_native_view(v), w, h)?;
    if fresh {
        // Drop clicks that arrived while the old picture was still on screen.
        mouse::clear_menu_clicks();
    }
    Some(picture)
}

#[cfg(test)]
mod step_tests {
    use super::{menu, stepped};

    #[test]
    fn a_step_from_the_default_goes_to_its_neighbours() {
        let choices = |key: &str| crate::panels::f1::base::game::settings::SETTINGS.iter().find(|s| s.key == key).unwrap().choices;
        let sharpening = choices("upscaler_sharpening");
        let picks: Vec<_> = (0..=sharpening.len()).map(menu::pick).collect();
        let place = |text: &str| sharpening.iter().position(|c| c.text == text).unwrap();
        let step = |now: usize, back| picks[stepped(&picks, now, Some(place("0.2")), back)].map(|i| sharpening[i].text);
        assert_eq!([false, true].map(|back| step(0, back)), [Some("0.3"), Some("0.1")]);
        // From a choice of the player's it goes as the list stands, and past its ends lies the default.
        assert_eq!([false, true].map(|back| step(menu::index(Some(place("off"))), back)), [Some("0.1"), None]);
        assert_eq!([false, true].map(|back| step(menu::index(Some(place("1"))), back)), [None, Some("0.9")]);
        // A default that is no choice there is stands before the first; one at an end goes round the others.
        let four = [None, Some(0), Some(1), Some(2)];
        assert_eq!([(None, false), (None, true), (Some(2), false), (Some(0), true)].map(|(usual, back)| stepped(&four, 0, usual, back)), [1, 3, 1, 3]);
        // Off and on, off by itself: one step turns it on.
        assert_eq!([false, true].map(|back| stepped(&[None, Some(0), Some(1)], 0, Some(0), back)), [2, 2]);
        assert_eq!(stepped(&[None, Some(0)], 0, Some(0), false), 1);
    }
}

#[cfg(test)]
mod memory_tests {
    use super::{memory_full, suggested_tier_with};

    #[test]
    fn a_card_of_6_gb_is_suggested_what_it_starts_with() {
        let of = |mib: u64, small_picks: bool| suggested_tier_with(1080, mib << 20, small_picks);
        assert_eq!([5_230, 5_380].map(|mib| of(mib, true)), ["low"; 2]);
        assert_eq!([5_230, 5_380].map(|mib| of(mib, false)), ["medium"; 2]);
        for mib in [3_300, 6_760, 7_075, 7_250, 11_000, 15_000] {
            assert_eq!(of(mib, true), of(mib, false), "{mib}");
        }
    }

    #[test]
    fn what_stays_for_later_does_not_fill_the_card() {
        assert!(memory_full(95, 100, 0) && !memory_full(95, 100, 10) && !memory_full(80, 100, 0));
        assert!(!memory_full(5, 0, 0) && !memory_full(5, 100, 10));
    }
}
