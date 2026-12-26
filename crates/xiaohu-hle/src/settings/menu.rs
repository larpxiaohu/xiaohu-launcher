//! Xiaohu Modern Glass Settings Menu (`XIAOHU // SETTINGS`).
//!
//! Toggled with F1 / F10 (or controller View+Menu / LB+RB+View), driven by
//! keyboard arrows / Enter / Escape / Tab / PageUp / PageDown or gamepad
//! D-pad / Left Stick / A / B / LB / RB. While open (and until keys are
//! released after closing), the title receives no pad or keyboard input.
//! Rendered by `xiaohu_gpu::overlay` as a translucent obsidian + warm amber
//! glass panel with glowing toggle switches and crisp GDI typography.

use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::time::{Duration, Instant};

use xiaohu_game::settings::{Page, Target, When};
use xiaohu_gpu::overlay::{self, MenuIcon, MenuRow, MenuView, PageTab, RowControl, SidebarTab, SliderHit};

use super::slider::{self, At, Bar, Moved};
use super::{
    Pick, QUEUED, State, apply_extra, clear_controller_bindings, file,
    save_controller_binding, save_share, state, sync_victory_for_opt,
};

/// The menu's actions, as bits of what is held.
pub const UP: u32 = 1;
pub const DOWN: u32 = 2;
pub const LEFT: u32 = 4;
pub const RIGHT: u32 = 8;
pub const CONFIRM: u32 = 0x10;
pub const BACK: u32 = 0x20;
pub const PREV_PAGE: u32 = 0x40;
pub const NEXT_PAGE: u32 = 0x80;
pub const TOGGLE: u32 = 0x100;
/// F7 switches the `first_person` option, menu open or not.
pub const FIRST_PERSON: u32 = 0x200;
/// Jumps selection to Save & Restart without restarting.
pub const JUMP_RESTART: u32 = 0x400;
/// F3 asks for an autosave while the `fresh_autosave` option is on, menu open or not.
pub const AUTOSAVE: u32 = 0x800;

/// Keyboard key (`R`) that jumps selection to Save & Restart while a main settings page is open.
const JUMP_RESTART_VK: u8 = b'R';
/// Gamepad button (`Y` on Xbox / `Triangle` on PlayStation; matches `gameinput::Y`) that jumps
/// selection to Save & Restart while a main settings page is open.
const JUMP_RESTART_PAD_BUTTON: u32 = 0x20;
/// Pad `B`/`Circle`: leaves the wait for a new key in the Controls editor.
const CANCEL_PAD_BUTTON: u32 = 0x8;
/// Pad `X`/`Square`: clears the selected binding, as Delete does on the keyboard.
const CLEAR_PAD_BUTTON: u32 = 0x10;

/// `XIAOHU_PAD_IN_EDITORS` (alias `VICTORY_PAD_IN_EDITORS`, default on): the two
/// buttons above work in the binding editors.
fn pad_in_editors() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_PAD_IN_EDITORS", "VICTORY_PAD_IN_EDITORS").unwrap_or(true)
    })
}

/// `XIAOHU_MENU_ROWS_CHECKED` (alias `VICTORY_MENU_ROWS_CHECKED`, default on):
/// - the frame generation rows say so where NVIDIA's Streamline makes the frames
///   and they do nothing;
/// - Left and Right turn an off/on row over, as Enter does;
/// - "Reset to Defaults" ends what runs by a value only the environment had, a
///   panel opened with F9 and "Even frames" chosen for every generator, and
///   leaves the language.
pub(super) fn rows_checked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_MENU_ROWS_CHECKED", "VICTORY_MENU_ROWS_CHECKED").unwrap_or(true)
    })
}

static OPEN_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Schedules an open on the input poll so the activating press is consumed
/// (the pause menu's settings row, [`super::pause`]).
pub(super) fn request_open() {
    OPEN_REQUESTED.store(true, Ordering::Release);
}

const DIRECTIONS: u32 = UP | DOWN | LEFT | RIGHT;
const REPEAT_AFTER: Duration = Duration::from_millis(350);
const REPEAT_EVERY: Duration = Duration::from_millis(90);
/// Most mouse-wheel notches applied in one poll ([`wheel`]): a fast spin moves
/// the selection at most this many rows a poll.
const WHEEL_MOST_A_POLL: u32 = 8;
static KEEP_WHEEL_TRAVEL: std::sync::LazyLock<bool> =
    std::sync::LazyLock::new(|| std::env::var("XIAOHU_MENU_KEEP_WHEEL_TRAVEL").as_deref() == Ok("1"));
/// Duration the non-interactive restart reminder notice remains on screen after closing the menu.
const RESTART_NOTICE_DURATION: Duration = Duration::from_secs(6);

/// Upper bound on post-close input swallowing: long enough for a slow
/// controller close chord (e.g. holding View+Menu for ~1 s so View does not
/// leak into the title and open the map), yet short enough that a genuinely
/// stuck key or button cannot permanently lock out input devices.
pub(crate) const SWALLOW_MAX: Duration = Duration::from_secs(2);

/// Gamepad buttons that the settings menu itself uses:
/// Menu (0x1), View (0x2), A (0x4), B (0x8), Y (0x20),
/// D-pad Up/Down/Left/Right (0x40..=0x200), LB (0x400), RB (0x800).
/// Non-menu buttons (X, L3, R3, ...) and analog sticks/triggers are never swallowed.
pub(crate) const MENU_PAD_BUTTONS: u32 =
    0x1 | 0x2 | 0x4 | 0x8 | 0x20 | 0x40 | 0x80 | 0x100 | 0x200 | 0x400 | 0x800;

/// Subset of still-held menu keys/buttons to strip from a single post-close
/// poll without blocking unrelated game input (movement, camera, mouse, or
/// other buttons/keys).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SwallowMask {
    pub(crate) pad_buttons: u32,
    pub(crate) vks: Vec<u8>,
}

impl SwallowMask {
    pub(crate) fn is_empty(&self) -> bool {
        self.pad_buttons == 0 && self.vks.is_empty()
    }

    pub(crate) fn swallows_vk(&self, vk: u8) -> bool {
        self.vks.contains(&vk)
    }
}

/// How a poll's host input should be filtered for the title after the settings
/// menu inspects it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InputTake {
    /// Menu is open (or closed on this poll): title receives no input.
    All,
    /// Menu is closed, and only these specific menu keys/buttons held at close
    /// are still held and must be stripped; all other input passes straight through.
    Swallow(SwallowMask),
    /// Menu is closed and nothing is swallowed: all input passes through unchanged.
    None,
}

/// Tracks only the menu's own digital keys and gamepad buttons held when closing
/// the F1/F10 menu so each captured key/button is swallowed individually until
/// it is released or [`SWALLOW_MAX`] elapses. Unrelated keys, non-menu buttons,
/// mouse input, and analog sticks/triggers are never blocked.
#[derive(Clone, Debug)]
pub(crate) struct Swallow {
    pad_buttons: u32,
    vks: Vec<u8>,
    deadline: Instant,
}

impl Swallow {
    pub(crate) fn start(_actions: u32, pad_buttons: u32, raw_vks: &[u8], now: Instant) -> Self {
        let mut vks = Vec::new();
        for &vk in raw_vks {
            if is_menu_vk(vk) && !vks.contains(&vk) {
                vks.push(vk);
            }
        }
        Self {
            pad_buttons: pad_buttons & MENU_PAD_BUTTONS,
            vks,
            deadline: now + SWALLOW_MAX,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.pad_buttons == 0 && self.vks.is_empty()
    }

    #[cfg(test)]
    fn any_held(&self, _held: u32, pad_buttons: u32, raw_vks: &[u8]) -> bool {
        (pad_buttons & self.pad_buttons) != 0
            || self.vks.iter().any(|vk| raw_vks.contains(vk))
    }

    #[cfg(test)]
    pub(crate) fn active(&self, held: u32, pad_buttons: u32, raw_vks: &[u8], now: Instant) -> bool {
        if now >= self.deadline {
            return false;
        }
        self.any_held(held, pad_buttons, raw_vks)
    }

    /// Drops any keys/buttons that have been released since the last poll so
    /// re-pressing a released key works immediately, and returns the remaining
    /// held mask and whether [`SWALLOW_MAX`] has elapsed.
    fn step(&mut self, pad_buttons: u32, raw_vks: &[u8], now: Instant) -> (SwallowMask, bool) {
        self.pad_buttons &= pad_buttons;
        self.vks.retain(|vk| raw_vks.contains(vk));
        let remaining = SwallowMask {
            pad_buttons: self.pad_buttons,
            vks: self.vks.clone(),
        };
        if remaining.is_empty() {
            return (remaining, false);
        }
        (remaining, now >= self.deadline)
    }
}

/// Advances the post-close swallow state when the menu is closed.
/// Drops released keys/buttons individually, returning `(mask_to_strip, expired_mask)`.
/// Clears `swallow` once every captured key/button releases or [`SWALLOW_MAX`] elapses.
fn post_close_step(
    swallow: &mut Option<Swallow>,
    pad_buttons: u32,
    raw_vks: &[u8],
    now: Instant,
) -> (SwallowMask, Option<SwallowMask>) {
    let Some(sw) = swallow.as_mut() else {
        return (SwallowMask::default(), None);
    };
    let (remaining, expired) = sw.step(pad_buttons, raw_vks, now);
    if remaining.is_empty() {
        *swallow = None;
        return (SwallowMask::default(), None);
    }
    if expired {
        *swallow = None;
        return (SwallowMask::default(), Some(remaining));
    }
    (remaining, None)
}

/// Rows shown at once in the scrollable settings pane.
const VISIBLE: usize = 19;
const PAGE_COUNT: usize = 4;
/// The controller's page.
const PAGE_PAD: usize = 3;
/// The pages as their tabs stand, from left to right.
const PAGE_ORDER: [usize; PAGE_COUNT] = [0, PAGE_PAD, 1, 2];

/// The page `steps` tabs to the right of `page`, round at both ends.
fn page_beside(page: usize, steps: isize) -> usize {
    let at = PAGE_ORDER.iter().position(|&p| p == page).unwrap_or(0);
    PAGE_ORDER[(at as isize + steps).rem_euclid(PAGE_COUNT as isize) as usize]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    RestoreLegacyPreset,
    ControlsEditor,
    PadBindingsEditor,
    SaveAndRestart,
    ExitGame,
    PreloadShaders,
    ResetDefaults,
    AutosaveNow,
    ExportSave,
    ImportSave,
    RecordReflections,
    Close,
}

/// Canonical layout of Page 0 (curated Xiaohu F1 menu), shared by both the
/// in-game F1 overlay and the `victory.exe settings-schema` JSON exporter so
/// the two can never drift apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Page0Item {
    Section(&'static str),
    Opt(&'static str),
    Extra(&'static str),
    Action(Action),
}

pub(super) const PAGE0_LAYOUT: &[Page0Item] = &[
    Page0Item::Section("menu.section.visual"),
    Page0Item::Opt("upscaler"),
    Page0Item::Opt("upscaler_mode"),
    Page0Item::Extra("dlss_preset"),
    Page0Item::Opt("upscaler_stabilise"),
    Page0Item::Opt("reflection_calm"),
    Page0Item::Opt("dlss_nr"),
    Page0Item::Opt("upscaler_sharpening"),
    Page0Item::Opt("resolution"),
    Page0Item::Extra("ray_tracing"),
    Page0Item::Extra("dlss_rr_shadows"),
    Page0Item::Extra("steady_shadows"),
    Page0Item::Extra("reflection_rays"),
    Page0Item::Extra("room_light"),
    Page0Item::Opt("exposure"),
    Page0Item::Opt("texture_detail"),
    Page0Item::Opt("aniso_16"),
    Page0Item::Extra("graphics_preset"),
    Page0Item::Extra("performance_preset"),
    Page0Item::Action(Action::RestoreLegacyPreset),
    Page0Item::Section("menu.section.framegen"),
    Page0Item::Opt("frame_generation"),
    Page0Item::Opt("mfg_unlocker"),
    Page0Item::Opt("frame_generator"),
    Page0Item::Extra("even_frames"),
    Page0Item::Extra("fg_by_load"),
    Page0Item::Opt("reflex"),
    Page0Item::Opt("antilag2"),
    Page0Item::Opt("frame_warp"),
    Page0Item::Opt("frame_rate"),
    Page0Item::Extra("adaptive_frame"),
    Page0Item::Extra("neural_forecast"),
    Page0Item::Extra("skip_hidden"),
    Page0Item::Extra("tune_pc"),
    Page0Item::Extra("steady_fps"),
    Page0Item::Extra("fast_detail"),
    Page0Item::Extra("road_ahead"),
    Page0Item::Extra("console_pace"),
    Page0Item::Extra("skip_intro"),
    Page0Item::Extra("load_tip"),
    Page0Item::Extra("fresh_autosave"),
    Page0Item::Extra("saved_place"),
    Page0Item::Section("menu.section.display"),
    Page0Item::Extra("display_mode"),
    Page0Item::Opt("vsync"),
    Page0Item::Extra("hdr"),
    Page0Item::Extra("hdr_peak"),
    Page0Item::Extra("hdr_paper_white"),
    Page0Item::Extra("fps_pill"),
    Page0Item::Extra("perf_panel"),
    Page0Item::Opt("first_person"),
    Page0Item::Opt("view_menu"),
    Page0Item::Opt("weather"),
    Page0Item::Extra("phone_photos"),
    Page0Item::Opt("language"),
    Page0Item::Section("menu.section.controls"),
    Page0Item::Extra("mnk_mode"),
    Page0Item::Extra("mnk_preset"),
    Page0Item::Action(Action::ControlsEditor),
    Page0Item::Section("menu.section.actions"),
    Page0Item::Action(Action::Close),
    Page0Item::Action(Action::SaveAndRestart),
    Page0Item::Action(Action::AutosaveNow),
    Page0Item::Action(Action::ExportSave),
    Page0Item::Action(Action::ImportSave),
    Page0Item::Action(Action::ResetDefaults),
    Page0Item::Action(Action::PreloadShaders),
    Page0Item::Action(Action::RecordReflections),
    Page0Item::Action(Action::ExitGame),
];

/// The controller's page, in the menu and the launcher alike. The launcher has
/// a row for each button under `menu.section.pad_buttons`, the menu its editor.
pub(super) const PAD_LAYOUT: &[Page0Item] = &[
    Page0Item::Section("menu.section.pad_sticks"),
    Page0Item::Extra("pad_left_sens"),
    Page0Item::Extra("pad_left_curve"),
    Page0Item::Extra("pad_left_dead"),
    Page0Item::Extra("pad_right_sens"),
    Page0Item::Extra("pad_right_curve"),
    Page0Item::Extra("pad_right_dead"),
    Page0Item::Extra("pad_trigger_dead"),
    Page0Item::Section("menu.section.pad_feel"),
    Page0Item::Extra("pad_vibration"),
    Page0Item::Extra("xbox_triggers"),
    Page0Item::Section("menu.section.playstation"),
    Page0Item::Extra("ps_input"),
    Page0Item::Extra("ds5_icons"),
    Page0Item::Extra("ds5_triggers"),
    Page0Item::Extra("ds_trigger_strength"),
    Page0Item::Extra("ds_light"),
    Page0Item::Section("menu.section.pad_buttons"),
    Page0Item::Action(Action::PadBindingsEditor),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Entry {
    Section(&'static str),
    Opt(usize),
    Extra(usize),
    Action(Action),
}

impl Entry {
    fn selectable(self) -> bool {
        !matches!(self, Entry::Section(_))
    }
}

/// Flat row shown in a main settings page: either the conditional top
/// "Save & Restart now (N changes)" banner row or a regular page [`Entry`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum DisplayEntry {
    PendingSaveAndRestart,
    Regular(Entry),
}

struct ImportPicker {
    items: Vec<String>,
    cursor: usize,
    top: usize,
    confirm: Option<usize>,
}

impl ImportPicker {
    fn slots(&self) -> usize {
        // The heading and, when present, the empty-list message take rows.
        VISIBLE - 1 - usize::from(self.items.is_empty())
    }
}

#[derive(Default)]
struct ControlsEditor {
    cursor: usize,
    top: usize,
    /// When `Some(ctrl_idx)`, waiting for next key/mouse press to rebind `CONTROLS[ctrl_idx]`.
    capturing: Option<usize>,
    /// VKs held when capture began (ignored until released so Enter doesn't immediately rebind).
    capture_ignore: Vec<u8>,
    confirm_reset: bool,
}

#[derive(Default)]
struct PadBindingsEditor {
    cursor: usize,
    top: usize,
    /// True while waiting for the player to press any controller button/trigger/paddle to jump to its row.
    finding: bool,
    /// Raw pad button bits held when Find mode began (ignored until released).
    find_ignore: u32,
    confirm_reset: bool,
}

/// Number of top-level option rows in [`ControlsEditor`] before `mouse::CONTROLS`.
const CTRL_OPT_ROWS: usize = 13;

/// Which input device most recently drove the settings menu.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum InputDevice {
    #[default]
    Pad,
    Keyboard,
}

/// Effective button-label style shown on the top tab bar and footer hints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuPromptStyle {
    Xbox,
    PlayStation,
    Keyboard,
}

fn menu_vk_bit(vk: u8) -> u16 {
    match vk {
        0x09 => 1 << 0,
        0x0D => 1 << 1,
        0x1B => 1 << 2,
        0x21 => 1 << 3,
        0x22 => 1 << 4,
        0x25 => 1 << 5,
        0x26 => 1 << 6,
        0x27 => 1 << 7,
        0x28 => 1 << 8,
        0x70 => 1 << 9,
        0x76 => 1 << 10,
        0x79 => 1 << 11,
        _ => 0,
    }
}

fn is_menu_vk(vk: u8) -> bool {
    menu_vk_bit(vk) != 0
}

fn swallow_vk_bits(vks: &[u8]) -> u16 {
    vks.iter().fold(0u16, |mask, &vk| mask | menu_vk_bit(vk))
}

fn detect_input_device(held: u32, pad_buttons: u32, raw_vks: &[u8]) -> Option<InputDevice> {
    let kb_active = raw_vks.iter().any(|&vk| is_menu_vk(vk));
    let pad_active = pad_buttons != 0 || (held != 0 && !kb_active);
    if pad_active {
        Some(InputDevice::Pad)
    } else if kb_active {
        Some(InputDevice::Keyboard)
    } else {
        None
    }
}

fn resolve_prompt_style(
    last_input: InputDevice,
    chosen: Option<Option<xiaohu_game::prompts::Style>>,
    playstation_pad: bool,
) -> MenuPromptStyle {
    if last_input == InputDevice::Keyboard {
        return MenuPromptStyle::Keyboard;
    }
    match chosen {
        Some(Some(xiaohu_game::prompts::Style::PlayStation)) => MenuPromptStyle::PlayStation,
        Some(None) => MenuPromptStyle::Xbox,
        Some(Some(xiaohu_game::prompts::Style::KeyCaps)) | None => {
            if playstation_pad {
                MenuPromptStyle::PlayStation
            } else {
                MenuPromptStyle::Xbox
            }
        }
    }
}

fn current_prompt_style(last_input: InputDevice) -> MenuPromptStyle {
    resolve_prompt_style(
        last_input,
        xiaohu_game::prompts::chosen_style(),
        crate::modules::gameinput::playstation_pad_present(),
    )
}

fn page_button_hints(style: MenuPromptStyle) -> (&'static str, &'static str, Option<&'static str>) {
    match style {
        MenuPromptStyle::Xbox => ("LB", "RB", None),
        MenuPromptStyle::PlayStation => ("L1", "R1", None),
        MenuPromptStyle::Keyboard => ("PgUp", "PgDn", Some("Tab")),
    }
}

#[derive(Default)]
pub(super) struct Menu {
    wheel_remaining: i32,
    pub(super) open: bool,
    /// Earliest instant a debounced `When::Reset` block change may be handed
    /// over while the settings menu remains open (`None` when idle or flushed on close).
    pub(super) reset_hold_until: Option<Instant>,
    /// When a step in the upscaler's rows is handed on ([`give_or_rest`]); `None` with none waiting.
    upscaler_hold_until: Option<Instant>,
    /// The session and total minutes shown last (the menu is shown again when
    /// they change while it is open).
    playtime: Option<crate::playtime::Minutes>,
    /// Whether Windows' HDR was on when it was last looked at (the menu is
    /// shown again when that changes under it: Win+Alt+B).
    windows_hdr: Option<bool>,
    /// 0 = Xiaohu curated F1 page, 1 = Picture (all Xiaohu Picture opts), 2 = Untested,
    /// [`PAGE_PAD`] = the controller's.
    page: usize,
    /// Per page: index of the currently selected selectable item (0-based among selectable items).
    cursor: [usize; PAGE_COUNT],
    /// Per page: whether the conditional top "Save & Restart now (N changes)" row is focused.
    on_pending_restart: [bool; PAGE_COUNT],
    /// Per page: first flat-row index shown in the viewport.
    top: [usize; PAGE_COUNT],
    /// Most recent input device used to open or navigate the menu.
    last_input: InputDevice,
    /// Pending two-press confirmation for destructive/exit actions (Exit Game, Preload Shaders, Reset).
    confirm_action: Option<Action>,
    /// Active Save Import picker sub-screen, if opened.
    import_picker: Option<ImportPicker>,
    /// Active live M&K Controls editor sub-screen, if opened.
    controls_editor: Option<ControlsEditor>,
    /// Active live Controller Bindings editor sub-screen, if opened.
    pad_bindings_editor: Option<PadBindingsEditor>,
    /// Raw virtual keys held on the previous poll (for edge detection in ControlsEditor).
    prev_vks: Vec<u8>,
    held: u32,
    /// Whether the jump-to-Save-&-Restart shortcut (`R` or pad `Y`/`Triangle`) was held on the previous poll.
    jump_restart_held: bool,
    /// Digital gamepad button bitmask from the current poll (for targeted close swallow).
    last_pad_buttons: u32,
    /// Raw keyboard virtual keys from the current poll (for targeted close swallow).
    last_vks: Vec<u8>,
    repeat: Option<(u32, Instant)>,
    /// How often the direction held now was repeated.
    repeats: u32,
    /// The slider that was moved and whose value waits, or that the mouse holds.
    slider: Option<Moved>,
    /// When a drag was last shown, and whether it went on since.
    slider_shown: Option<Instant>,
    slider_unshown: bool,
    /// Closed, and the title ignores everything held at close until released (bounded by `SWALLOW_MAX`).
    swallow: Option<Swallow>,
    note: Option<String>,
}

/// What the left mouse button did over the open menu since the last poll. Points
/// are parts of the window's client area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Pointer {
    /// Where it went down.
    pub(crate) pressed: Option<[f32; 2]>,
    /// Where it was last while down, once it moved.
    pub(crate) at: Option<[f32; 2]>,
    pub(crate) down: bool,
}

impl Pointer {
    pub(crate) const AWAY: Pointer = Pointer { pressed: None, at: None, down: false };
}

fn find_opt(s: &State, key: &str) -> Option<usize> {
    s.opts.iter().position(|o| o.def.key == key)
}

fn find_extra(s: &State, key: &str) -> Option<usize> {
    s.extras.iter().position(|e| e.def.key == key)
}

/// Whether the menu offers to record the reflections: a tool to find a
/// flicker with, of several GB, for who has set its folder.
fn recorder_offered() -> bool {
    cfg!(feature = "diagnostics") || std::env::var_os("XIAOHU_REFL_RECORD_DIR").is_some_and(|v| !v.is_empty())
}

/// Settings of the title's that nothing in it reads: no code that is given the
/// settings block touches them, but for the copies of the whole block, and no
/// listener compares them (build 1.0.2.1, read 24 Dec 2026). They have no row.
/// Their keys are still read, kept in the files, and cleared by a reset; the
/// draw distance scale still sets `grass_lod`.
pub(super) const UNREAD: [&str; 5] =
    ["grass_lod", "texture_quality", "desired_fps", "graphics_quality_preset", "sharpen_intensity"];

/// Whether the menu and the launcher show the setting `key`. Frame Warp is
/// out until it is repaired (`framewarp::offered`), and [`UNREAD`] for good.
pub(super) fn opt_offered(key: &str) -> bool {
    !UNREAD.contains(&key) && (key != "frame_warp" || cfg!(test) || xiaohu_gpu::framewarp::offered())
}

/// Why the row `key` does nothing as things stand (a message's key), if so:
/// ray tracing is the run's; frame generation the menu's, and `generated` what
/// runs: 3x chosen runs at 2x with FSR and on 8 GB cards. `maker`: Streamline
/// makes frames in its own way, whatever the rows of the layer's say.
/// Formats a live tuner status into a short translated sentence for the F1 info card.
fn format_tuner_status(status: xiaohu_gpu::tuner::Status) -> String {
    match status {
        xiaohu_gpu::tuner::Status::Trying { done, total, kept } => {
            let current = done.saturating_add(1).min(total.max(1));
            xiaohu_core::i18n::format("status.tune_trying", &[&current, &total.max(1), &kept])
        }
        xiaohu_gpu::tuner::Status::Paused { kept } => {
            xiaohu_core::i18n::format("status.tune_paused", &[&kept])
        }
        xiaohu_gpu::tuner::Status::Done { kept: 0 } => {
            xiaohu_core::i18n::text("status.tune_done_none").to_owned()
        }
        xiaohu_gpu::tuner::Status::Done { kept } => {
            xiaohu_core::i18n::format("status.tune_done", &[&kept])
        }
    }
}

fn idle_note(
    key: &str,
    ray_tracing: bool,
    frame_generation: Option<f64>,
    generated: u32,
    maker: super::FrameMaker,
) -> Option<&'static str> {
    use super::FrameMaker;
    match key {
        "even_frames" | "fg_by_load" if maker != FrameMaker::Ours => Some("status.streamline_makes_frames"),
        // (Where a start changes it, the row says that: `Opt::when`.)
        "frame_generator" if maker == FrameMaker::StreamlineAlways => Some("status.streamline_makes_frames"),
        "steady_shadows" | "reflection_rays" if !ray_tracing => Some("status.refl_calm_no_rt"),
        "room_light" if ray_tracing => Some("status.only_without_rt"),
        // One generated to each frame: 2x.
        "even_frames" if frame_generation != Some(1.0) && generated != 1 => Some("status.only_at_2x"),
        _ => None,
    }
}

/// The rows of a page laid out by hand.
fn entries_of(s: &State, layout: &[Page0Item]) -> Vec<Entry> {
    let mut out = Vec::with_capacity(layout.len());
    for &item in layout {
        match item {
            Page0Item::Section(key) => out.push(Entry::Section(key)),
            Page0Item::Opt(key) if !opt_offered(key) => {}
            Page0Item::Opt(key) => {
                if let Some(i) = find_opt(s, key) {
                    out.push(Entry::Opt(i));
                }
            }
            Page0Item::Extra(key) => {
                if let Some(i) = find_extra(s, key) {
                    out.push(Entry::Extra(i));
                }
            }
            Page0Item::Action(Action::RestoreLegacyPreset) if !performance_backup_available(s) => {}
            Page0Item::Action(Action::RecordReflections) if !recorder_offered() => {}
            Page0Item::Action(Action::AutosaveNow) if !crate::fresh_autosave::on() => {}
            Page0Item::Action(action) => out.push(Entry::Action(action)),
        }
    }
    out
}

/// Builds the flat display list (including section headers) for `page`.
pub(super) fn entries_for_page(s: &State, page: usize) -> Vec<Entry> {
    match page {
        0 => entries_of(s, PAGE0_LAYOUT),
        PAGE_PAD => entries_of(s, PAD_LAYOUT),
        1 => (0..s.opts.len())
            .filter(|&i| s.opts[i].def.page == Page::Picture && opt_offered(s.opts[i].def.key))
            .map(Entry::Opt)
            .collect(),
        _ => (0..s.opts.len())
            .filter(|&i| s.opts[i].def.page == Page::Untested && opt_offered(s.opts[i].def.key))
            .map(Entry::Opt)
            .collect(),
    }
}

/// Indices into `entries` that are selectable.
fn selectable_rows(entries: &[Entry]) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter_map(|(i, e)| e.selectable().then_some(i))
        .collect()
}

/// Builds the rendered flat display list for `page`, prepending the conditional
/// top `"Save & Restart now (N changes)"` row when `has_pending` is true.
fn display_entries_for_page(s: &State, page: usize, has_pending: bool) -> Vec<DisplayEntry> {
    let reg = entries_for_page(s, page);
    let mut out = Vec::with_capacity(reg.len() + usize::from(has_pending));
    if has_pending {
        out.push(DisplayEntry::PendingSaveAndRestart);
    }
    out.extend(reg.into_iter().map(DisplayEntry::Regular));
    out
}

fn has_ctrl_or_alt(raw_vks: &[u8]) -> bool {
    raw_vks
        .iter()
        .any(|&vk| matches!(vk, 0x11 | 0x12 | 0xA2 | 0xA3 | 0xA4 | 0xA5))
}

fn jump_restart_inputs(pad_buttons: u32, raw_vks: &[u8]) -> (bool, bool) {
    let pad = (pad_buttons & JUMP_RESTART_PAD_BUTTON) != 0;
    let kb = raw_vks.contains(&JUMP_RESTART_VK) && !has_ctrl_or_alt(raw_vks);
    (pad, kb)
}

fn index(pick: Pick) -> usize {
    pick.map_or(0, |i| i + 1)
}

fn pick(index: usize) -> Pick {
    index.checked_sub(1)
}

/// Lock-free mirror of `State.menu.open` so high-rate raw-input, window-proc,
/// `GetCurrentReading`, and camera-hook threads never contend on `STATE`.
static OPEN: AtomicBool = AtomicBool::new(false);
/// Lock-free bitmask (indexed by [`menu_vk_bit`]) of menu keyboard keys
/// currently swallowed after closing, so `GetCurrentReading` and `WndProc`
/// latches never leak a held closing key without locking `STATE`.
static SWALLOW_VKS: AtomicU16 = AtomicU16::new(0);
/// Whether a pad button is swallowed after closing ([`swallows_pad`]).
static SWALLOW_PAD: AtomicBool = AtomicBool::new(false);

/// Sets what [`is_swallowed_vk`] and [`swallows_pad`] say.
fn publish_swallow(pad_buttons: u32, vks: &[u8]) {
    SWALLOW_VKS.store(swallow_vk_bits(vks), Ordering::Release);
    SWALLOW_PAD.store(pad_buttons != 0, Ordering::Release);
}

/// Whether a pad button that was down when the menu closed is still held
/// back from the title. The menu knows it as the pad's own button, so until
/// it is let go the controller bindings leave the buttons as they are, as
/// they do while the menu is open: a B bound to A would else reach the title
/// as a press of A on the next poll.
pub(crate) fn swallows_pad() -> bool {
    SWALLOW_PAD.load(Ordering::Acquire)
}

/// The keys down at the close that may be held back: all but an arrow the
/// player walks with (`walks`), which has to walk at once, as W does.
fn keys_at_close(raw_vks: &[u8], walks: impl Fn(u8) -> bool) -> Vec<u8> {
    raw_vks
        .iter()
        .copied()
        .filter(|&vk| !((0x25..=0x28).contains(&vk) && walks(vk)))
        .collect()
}

/// Whether the menu is currently shown.
pub fn is_open() -> bool {
    OPEN.load(Ordering::Relaxed)
}

/// Whether `vk` is currently swallowed as a still-held menu key after close.
pub(crate) fn is_swallowed_vk(vk: u8) -> bool {
    let bit = menu_vk_bit(vk);
    bit != 0 && (SWALLOW_VKS.load(Ordering::Acquire) & bit) != 0
}

#[cfg(test)]
pub(super) fn set_open_for_test(open: bool) {
    OPEN.store(open, Ordering::Relaxed);
}

/// The menu itself, open: [`input_take`] then closes and opens it as in play.
/// For a test in a process of its own, as the menu is the process's.
#[cfg(test)]
pub(super) fn open_real_for_test() {
    *state() = Some(tests::sample_state());
    OPEN.store(true, Ordering::Release);
}

#[allow(dead_code)]
pub fn input(held: u32, anything: bool) -> bool {
    input_with_keys(held, anything, &[])
}

#[allow(dead_code)]
pub fn input_with_keys(held: u32, anything: bool, raw_vks: &[u8]) -> bool {
    let pad_buttons = if anything && raw_vks.is_empty() && held == 0 {
        u32::MAX
    } else {
        0
    };
    input_with_state(held, pad_buttons, raw_vks)
}

/// The menu's share of a poll of the input: `held` menu actions, `pad_buttons`
/// (OR of digital button bitmasks across connected pads, excluding analog
/// stick/trigger drift), and `raw_vks` (currently held keyboard virtual keys).
/// Returns true if the menu is open (or just closed on this poll) and takes all
/// input; post-close per-key swallowing is reported via [`input_take`].
pub fn input_with_state(held: u32, pad_buttons: u32, raw_vks: &[u8]) -> bool {
    matches!(input_take(held, pad_buttons, raw_vks), InputTake::All)
}

/// Like [`input_with_state`], returning whether the menu took all input
/// (`InputTake::All`), only a specific mask of still-held closing keys/buttons
/// (`InputTake::Swallow`), or nothing (`InputTake::None`).
pub(crate) fn input_take(held: u32, pad_buttons: u32, raw_vks: &[u8]) -> InputTake {
    match state().as_mut() {
        Some(s) => take_in(s, held, pad_buttons, raw_vks),
        None => InputTake::None,
    }
}

fn take_in(s: &mut State, held: u32, pad_buttons: u32, raw_vks: &[u8]) -> InputTake {
    let now = Instant::now();
    if s.menu.upscaler_hold_until.is_some_and(|due| now >= due) {
        give_rested(s);
        // The row says what the upscaler does now.
        show(s);
    }
    let rested = s.menu.slider.is_some_and(|moved| moved.due.is_some_and(|due| now >= due));
    if rested {
        give_slider(s);
    }
    if rested || (s.menu.slider_unshown && s.menu.slider_shown.is_none_or(|at| now >= at + slider::REDRAW)) {
        show_slider(s, now, true);
    }
    // The pad's fresh presses, for the binding editors alone.
    let pad_pressed = if pad_in_editors() { pad_buttons & !s.menu.last_pad_buttons } else { 0 };
    s.menu.last_pad_buttons = pad_buttons;
    s.menu.last_vks.clear();
    s.menu.last_vks.extend_from_slice(raw_vks);
    let prev_input = s.menu.last_input;
    let main_page_open = s.menu.open
        && s.menu.controls_editor.is_none()
        && s.menu.pad_bindings_editor.is_none()
        && s.menu.import_picker.is_none();
    let (jump_pad, jump_kb) = jump_restart_inputs(pad_buttons, raw_vks);
    let jump_held = jump_pad || jump_kb;
    let jump_pressed = jump_held && !s.menu.jump_restart_held;
    s.menu.jump_restart_held = jump_held;

    if let Some(dev) = detect_input_device(held, pad_buttons, raw_vks) {
        s.menu.last_input = dev;
    } else if main_page_open && jump_kb && pad_buttons == 0 {
        s.menu.last_input = InputDevice::Keyboard;
    }
    let input_changed = s.menu.last_input != prev_input;
    let pressed = held & !s.menu.held;
    s.menu.held = held;

    // By F7, or off after third person was picked in the title's own controls.
    let first_person = if crate::firstperson::left() {
        Some(false)
    } else if pressed & FIRST_PERSON != 0 {
        crate::firstperson::toggled()
    } else {
        None
    };
    if let Some(on) = first_person
        && let Some(o) = s.opts.iter().position(|o| o.def.target == Target::FirstPerson)
    {
        change_opt(s, o, Some(usize::from(on)));
        if s.menu.open {
            show(s);
        }
    }
    if pressed & AUTOSAVE != 0 && crate::fresh_autosave::on() {
        crate::fresh_autosave::press();
    }
    let open_requested = OPEN_REQUESTED.swap(false, Ordering::AcqRel);
    if open_requested || pressed & TOGGLE != 0 {
        if !s.menu.open {
            s.menu.open = true;
            OPEN.store(true, Ordering::Release);
            s.menu.swallow = None;
            publish_swallow(0, &[]);
            overlay::hide_notice();
            show(s);
        } else if !open_requested {
            close(s);
        }
        return InputTake::All;
    }
    if !s.menu.open {
        if !s.menu.prev_vks.is_empty() {
            s.menu.prev_vks.clear();
        }
        let (mask, expired) = post_close_step(&mut s.menu.swallow, pad_buttons, raw_vks, now);
        publish_swallow(mask.pad_buttons, &mask.vks);
        if let Some(still_held) = expired {
            tracing::warn!(
                pad_buttons = still_held.pad_buttons,
                vks = ?still_held.vks,
                "settings menu: post-close input swallow expired after {} ms with closing input still held",
                SWALLOW_MAX.as_millis()
            );
        }
        return if mask.is_empty() {
            InputTake::None
        } else {
            InputTake::Swallow(mask)
        };
    }

    let newly_pressed_vks: Vec<u8> =
        if s.menu.controls_editor.is_some() || s.menu.pad_bindings_editor.is_some() {
            let newly = raw_vks
                .iter()
                .copied()
                .filter(|vk| !s.menu.prev_vks.contains(vk))
                .collect();
            s.menu.prev_vks.clear();
            s.menu.prev_vks.extend_from_slice(raw_vks);
            newly
        } else {
            if !s.menu.prev_vks.is_empty() {
                s.menu.prev_vks.clear();
            }
            Vec::new()
        };

    // Handle live key/mouse rebind capture before normal navigation.
    if s.menu
        .controls_editor
        .as_ref()
        .is_some_and(|e| e.capturing.is_some())
    {
        if poll_controls_capture(s, raw_vks, &newly_pressed_vks, pad_pressed & CANCEL_PAD_BUTTON != 0) {
            show(s);
        }
        return InputTake::All;
    }

    // Handle live controller-button Find mode before normal navigation.
    if s.menu
        .pad_bindings_editor
        .as_ref()
        .is_some_and(|e| e.finding)
    {
        if poll_pad_bindings_find(
            s,
            crate::modules::gameinput::bindings::raw_held_bits(),
            &newly_pressed_vks,
        ) {
            show(s);
        }
        return InputTake::All;
    }

    let clear_pressed = pad_pressed & CLEAR_PAD_BUTTON != 0
        || newly_pressed_vks.iter().any(|&vk| vk == 0x2E /* Del */ || vk == 0x08 /* Backspace */);

    // Backspace/Delete, or the pad's X, on a binding row inside ControlsEditor clears that binding.
    if s.menu.controls_editor.is_some()
        && clear_pressed
        && try_clear_selected_control(s)
    {
        show(s);
        return InputTake::All;
    }

    // The same on a binding row inside PadBindingsEditor resets that button to Default.
    if s.menu.pad_bindings_editor.is_some()
        && clear_pressed
        && try_clear_selected_pad_binding(s)
    {
        show(s);
        return InputTake::All;
    }

    let now = Instant::now();
    let mut act = pressed;
    if main_page_open && jump_pressed {
        act |= JUMP_RESTART;
    }
    match s.menu.repeat {
        _ if pressed & DIRECTIONS != 0 => {
            let d = pressed & DIRECTIONS;
            s.menu.repeat = Some((d & d.wrapping_neg(), now + REPEAT_AFTER));
            s.menu.repeats = 0;
        }
        Some((d, _)) if held & d == 0 => s.menu.repeat = None,
        Some((d, at)) if now >= at => {
            act |= d;
            s.menu.repeat = Some((d, now + REPEAT_EVERY));
            s.menu.repeats = s.menu.repeats.saturating_add(1);
        }
        _ => {}
    }
    // The playtime line moves once a minute: shown again then, too.
    let minutes = crate::playtime::minutes(now);
    let minute_passed = s.menu.playtime != minutes;
    s.menu.playtime = minutes;
    // (The HDR row is on the first page. This asks Windows once a second at most.)
    let windows_hdr =
        if main_page_open && s.menu.page == 0 { xiaohu_gpu::hdr::windows_hdr_on() } else { s.menu.windows_hdr };
    let hdr_turned = std::mem::replace(&mut s.menu.windows_hdr, windows_hdr) != windows_hdr;
    if act != 0 {
        let list = |s: &State| {
            (
                s.menu.page,
                s.menu.controls_editor.is_some(),
                s.menu.pad_bindings_editor.is_some(),
                s.menu.import_picker.is_some(),
            )
        };
        let before = list(s);
        act_on(s, act);
        if before != list(s)
            || s.menu.controls_editor.as_ref().is_some_and(|ed| ed.capturing.is_some())
            || s.menu.pad_bindings_editor.as_ref().is_some_and(|ed| ed.finding)
        {
            s.menu.wheel_remaining = 0;
        }
        if s.menu.open {
            show(s);
        }
    } else if input_changed || hdr_turned || (minute_passed && s.menu.open) {
        show(s);
    }
    InputTake::All
}

/// The mouse wheel over the open menu: `steps` whole notches, up positive.
/// Each notch moves the selection one row, as Up / Down does (the list
/// scrolls with it), on the settings pages, in the Controls editor and in
/// the save import picker; it stops at the first and the last row instead
/// of wrapping round as the keys do, and never changes a value. Nothing
/// while the menu is closed or a key is being bound. Returns whether the
/// menu changed.
pub fn wheel(steps: i32) -> bool {
    if steps == 0 && (!is_open() || !*KEEP_WHEEL_TRAVEL) {
        return false;
    }
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return false;
    };
    wheel_in(s, steps, *KEEP_WHEEL_TRAVEL)
}

fn wheel_in(s: &mut State, steps: i32, keep: bool) -> bool {
    let binding = s.menu.controls_editor.as_ref().is_some_and(|e| e.capturing.is_some())
        || s.menu.pad_bindings_editor.as_ref().is_some_and(|e| e.finding);
    let steps = steps.saturating_add(std::mem::take(&mut s.menu.wheel_remaining));
    if steps == 0 || !s.menu.open || binding {
        return false;
    }
    let up = steps > 0;
    let mut moved = false;
    for _ in 0..steps.unsigned_abs().min(WHEEL_MOST_A_POLL) {
        if at_list_end(s, up) {
            break;
        }
        act_on(s, if up { UP } else { DOWN });
        moved = true;
    }
    if keep && steps.unsigned_abs() > WHEEL_MOST_A_POLL && !at_list_end(s, up) {
        s.menu.wheel_remaining = steps - steps.signum() * WHEEL_MOST_A_POLL as i32;
    }
    if moved {
        s.menu.last_input = InputDevice::Keyboard;
        show(s);
    }
    moved
}

/// The left mouse button over the open menu: it moves the sliders, and nothing
/// else.
pub(crate) fn pointer(did: Pointer) {
    if let Some(s) = state().as_mut() {
        pointer_in(s, did, overlay::menu_point, Instant::now());
    }
}

/// [`pointer`], where `point` gives the menu's point under one of the window.
fn pointer_in(s: &mut State, did: Pointer, point: impl Fn([f32; 2]) -> Option<[f32; 2]>, now: Instant) {
    if !s.menu.open {
        return;
    }
    if let Some(at) = did.pressed.and_then(&point)
        && press_slider(s, at, now)
    {
        show_slider(s, now, true);
    }
    let Some(held) = s.menu.slider.filter(|moved| moved.dragged) else {
        return;
    };
    if let Some([x, _]) = did.at.and_then(&point)
        && let Some(bar) = bar_of(s, held.opt)
    {
        let part = overlay::slider_part(x);
        if held.taken_at.is_none_or(|from| (part - from).abs() > slider::GRIP) {
            let to = bar.pick(bar.under(part));
            if to != held.to {
                s.menu.slider = Some(Moved { to, due: Some(now + slider::REST), taken_at: None, ..held });
                show_slider(s, now, false);
            }
        }
    }
    if !did.down {
        let_slider_go(s);
        show_slider(s, now, true);
    }
}

/// A press at the point `at` of the menu: on a slider it selects the row and
/// takes the knob there, or steps by one on the arrow at an end. Returns whether
/// it met one.
fn press_slider(s: &mut State, at: [f32; 2], now: Instant) -> bool {
    let sub_screen =
        s.menu.controls_editor.is_some() || s.menu.pad_bindings_editor.is_some() || s.menu.import_picker.is_some();
    if sub_screen {
        return false;
    }
    let view = build_menu_view(s);
    let Some((slot, hit)) = overlay::slider_hit(&view, at) else {
        return false;
    };
    let page = s.menu.page;
    let above = usize::from(!pending_restarts(s).is_empty());
    let Some(flat) = (view.scroll_top + slot).checked_sub(above) else {
        return false;
    };
    let entries = entries_for_page(s, page);
    let Some(&Entry::Opt(o)) = entries.get(flat) else {
        return false;
    };
    let Some(bar) = bar_of(s, o) else {
        return false;
    };
    if s.menu.slider.is_some_and(|moved| moved.opt != o) {
        let_slider_go(s);
    }
    if let Some(cursor) = selectable_rows(&entries).iter().position(|&row| row == flat) {
        s.menu.cursor[page] = cursor;
        s.menu.on_pending_restart[page] = false;
    }
    s.menu.confirm_action = None;
    s.menu.note = None;
    s.menu.last_input = InputDevice::Keyboard;
    match hit {
        SliderHit::Step { right } => {
            s.menu.repeats = 0;
            step_slider(s, o, &bar, right);
        }
        SliderHit::Bar(part) => {
            let stands = bar_pick(s, o);
            let on_knob = (part - bar.part(bar.at(stands))).abs() <= slider::GRIP;
            let to = if on_knob { stands } else { bar.pick(bar.under(part)) };
            let due = Some(now + slider::REST);
            s.menu.slider = Some(Moved { opt: o, to, due, dragged: true, taken_at: Some(part) });
        }
    }
    true
}

/// Shows the menu after a slider moved. While the mouse drags not each time:
/// the menu is drawn on the thread that presents.
fn show_slider(s: &mut State, now: Instant, at_once: bool) {
    if at_once || s.menu.slider_shown.is_none_or(|at| now >= at + slider::REDRAW) {
        s.menu.slider_shown = Some(now);
        s.menu.slider_unshown = false;
        show(s);
    } else {
        s.menu.slider_unshown = true;
    }
}

/// The rate of the screen the game is on, in Hz.
#[cfg(not(test))]
fn screen_hz() -> u32 {
    xiaohu_gpu::shown_screen_hz()
}

/// How many pictures are shown for each frame of the game's.
#[cfg(not(test))]
fn times_shown() -> u32 {
    xiaohu_gpu::dlssfg::times_shown()
}

#[cfg(test)]
thread_local! {
    /// The screen's rate and the pictures shown for each frame, for the tests.
    static SCREEN: std::cell::Cell<(u32, u32)> = const { std::cell::Cell::new((60, 1)) };
}

#[cfg(test)]
fn screen_hz() -> u32 {
    SCREEN.get().0
}

#[cfg(test)]
fn times_shown() -> u32 {
    SCREEN.get().1
}

/// The bar of the row `o`, if it is a slider.
fn bar_of(s: &State, o: usize) -> Option<Bar> {
    let def = s.opts[o].def;
    def.slider()?;
    Bar::of(def, screen_hz())
}

/// The choice the slider `o` stands at: not given yet while it is moved.
fn bar_pick(s: &State, o: usize) -> Pick {
    s.menu.slider.filter(|moved| moved.opt == o).map_or(s.opts[o].wanted, |moved| moved.to)
}

/// One step of a key, or of an arrow of the slider's: bigger while it is held or
/// with Shift. A held key pauses at the stops.
fn step_slider(s: &mut State, o: usize, bar: &Bar, right: bool) {
    let shift = s.menu.last_vks.iter().any(|vk| matches!(vk, 0x10 | 0xA0 | 0xA1));
    let by = slider::held_step(s.menu.repeats).max(if shift { bar.big_step() } else { 1 });
    let at = bar.step(bar.at(bar_pick(s, o)), right, by);
    let now = Instant::now();
    if s.menu.repeats > 0
        && bar.is_stop(at)
        && let Some((_, next)) = &mut s.menu.repeat
    {
        *next = now + slider::PAUSE;
    }
    let due = Some(now + slider::REST);
    s.menu.slider = Some(Moved { opt: o, to: bar.pick(at), due, dragged: false, taken_at: None });
}

/// Gives the value a moved slider stands at: saved, and in force at once. One
/// the mouse still holds stays in its hand.
fn give_slider(s: &mut State) {
    let Some(moved) = s.menu.slider else {
        return;
    };
    s.menu.slider = moved.dragged.then_some(Moved { due: None, ..moved });
    if moved.due.is_some() {
        change_opt(s, moved.opt, moved.to);
    }
}

/// [`give_slider`], out of the mouse's hand too.
fn let_slider_go(s: &mut State) {
    if let Some(moved) = &mut s.menu.slider {
        moved.dragged = false;
    }
    give_slider(s);
}

/// The number of a slider as the menu shows it. The cap is for the frames the game
/// draws itself; with frame generation what is then shown stands behind it.
fn slider_value(opt: &super::Opt, bar: &Bar, pick: Pick, times: u32) -> String {
    match bar.at(pick) {
        At::Number(n) if times > 1 => {
            xiaohu_core::i18n::format("menu.slider.shown", &[&n, &(n * times), &times])
        }
        _ => opt.display_text(pick),
    }
}

/// The selection is on the first (`up`) or the last row of the list shown,
/// where one more Up / Down would wrap round ([`act_on`]).
fn at_list_end(s: &State, up: bool) -> bool {
    let end = |cursor: usize, total: usize| if up { cursor == 0 } else { cursor + 1 >= total };
    if let Some(ed) = &s.menu.controls_editor {
        return end(ed.cursor, controls_editor_rows());
    }
    if let Some(ed) = &s.menu.pad_bindings_editor {
        return end(ed.cursor, pad_bindings_editor_rows());
    }
    if let Some(picker) = &s.menu.import_picker {
        return end(picker.cursor, picker.items.len() + 1);
    }
    let page = s.menu.page;
    let sel = selectable_rows(&entries_for_page(s, page));
    if sel.is_empty() {
        return true;
    }
    let at = s.menu.cursor[page].min(sel.len() - 1);
    if pending_restarts(s).is_empty() {
        return end(at, sel.len());
    }
    // The "Save & Restart now" row sits above the first setting.
    let on_top = s.menu.on_pending_restart[page];
    if up { on_top } else { !on_top && at + 1 == sel.len() }
}

/// `Session h:mm   Total h:mm` for the menu's header (the total `?` when
/// the saved total could not be read); `None` before the title runs.
fn playtime_line() -> Option<String> {
    let minutes = crate::playtime::minutes(Instant::now())?;
    let time = |minutes: u64| format!("{}:{:02}", minutes / 60, minutes % 60);
    let total = minutes.total.map_or_else(|| "?".to_owned(), time);
    let time = xiaohu_core::i18n::format("menu.playtime", &[&time(minutes.session), &total]);
    Some(match crate::playthroughs::played() {
        Some(name) => format!("{}   {time}", playthrough_shown(name)),
        None => time,
    })
}

/// The name of the playthrough, short enough for the header.
fn playthrough_shown(name: &str) -> String {
    const LETTERS: usize = 24;
    if name.chars().count() <= LETTERS {
        return name.to_owned();
    }
    let short: String = name.chars().take(LETTERS - 1).collect();
    format!("{}\u{2026}", short.trim_end())
}

fn close(s: &mut State) {
    s.menu.wheel_remaining = 0;
    let_slider_go(s);
    s.menu.slider_unshown = false;
    crate::modules::gameinput::mouse::set_capturing_rebind(false);
    s.menu.open = false;
    s.menu.reset_hold_until = None;
    if s.menu.upscaler_hold_until.is_some() {
        give_rested(s);
    }
    let sw = Swallow::start(
        s.menu.held,
        s.menu.last_pad_buttons,
        &keys_at_close(&s.menu.last_vks, crate::modules::gameinput::mouse::walks_with),
        Instant::now(),
    );
    // Publish swallowed VKs before clearing `OPEN` so concurrent `GetCurrentReading`
    // and `WndProc` callers never see an unswallowed closing key between polls.
    publish_swallow(sw.pad_buttons, &sw.vks);
    s.menu.swallow = (!sw.is_empty()).then_some(sw);
    OPEN.store(false, Ordering::Release);
    s.menu.on_pending_restart = [false; PAGE_COUNT];
    s.menu.confirm_action = None;
    s.menu.import_picker = None;
    s.menu.controls_editor = None;
    s.menu.pad_bindings_editor = None;
    s.menu.prev_vks.clear();
    s.menu.repeat = None;
    s.menu.note = None;
    overlay::hide();
    let pending = pending_restarts(s);
    if let Some(log_line) = format_pending_log_line(&pending) {
        tracing::info!("{log_line}");
    }
    if let Some(notice) = format_pending_notice(&pending) {
        overlay::show_notice(notice, RESTART_NOTICE_DURATION);
    }
}

#[cfg(test)]
fn keep_in_view(entries: &[Entry], flat_idx: usize, top: &mut usize) {
    // Include the section header directly above `flat_idx` when moving upward.
    let anchor = if flat_idx > 0 && matches!(entries[flat_idx - 1], Entry::Section(_)) {
        flat_idx - 1
    } else {
        flat_idx
    };
    if anchor < *top {
        *top = anchor;
    } else if flat_idx >= *top + VISIBLE {
        *top = flat_idx + 1 - VISIBLE;
    }
}

fn keep_in_view_display(entries: &[DisplayEntry], flat_idx: usize, top: &mut usize) {
    // Include the section header directly above `flat_idx` when moving upward.
    let mut anchor = if flat_idx > 0
        && matches!(entries[flat_idx - 1], DisplayEntry::Regular(Entry::Section(_)))
    {
        flat_idx - 1
    } else {
        flat_idx
    };
    // When returning to the first setting (or its section header) while the top
    // "Save & Restart now" row is present, reveal the top row directly above it.
    if anchor == 1 && matches!(entries.first(), Some(DisplayEntry::PendingSaveAndRestart)) {
        anchor = 0;
    }
    if anchor < *top {
        *top = anchor;
    } else if flat_idx >= *top + VISIBLE {
        *top = flat_idx + 1 - VISIBLE;
    }
}

fn control_bind_label(key: &str, fallback: &'static str) -> &'static str {
    let lookup_key = format!("controls.bind.{key}.label");
    xiaohu_core::i18n::lookup(&lookup_key).unwrap_or(fallback)
}

fn control_bind_about(key: &str, fallback: &'static str) -> &'static str {
    let lookup_key = format!("controls.bind.{key}.about");
    xiaohu_core::i18n::lookup(&lookup_key).unwrap_or(fallback)
}

fn control_profile_label(profile: crate::modules::gameinput::mouse::Profile) -> &'static str {
    use crate::modules::gameinput::mouse::Profile;
    let key = match profile {
        Profile::Suggested => "controls.profile.suggested",
        Profile::Modern => "controls.profile.modern",
        Profile::Classic => "controls.profile.classic",
        Profile::Custom => "controls.profile.custom",
    };
    xiaohu_core::i18n::lookup(key).unwrap_or_else(|| profile.label())
}

fn control_on_off_label(on: bool) -> &'static str {
    xiaohu_core::i18n::text(if on { "menu.choice.on" } else { "menu.choice.off" })
}

/// `pad_cancels`: the pad's `B` was pressed just now. No pad button can be bound
/// here, so for a player without a keyboard at hand it is the way back.
fn poll_controls_capture(
    s: &mut State,
    raw_vks: &[u8],
    newly_pressed_vks: &[u8],
    pad_cancels: bool,
) -> bool {
    use crate::modules::gameinput::mouse;
    let Some(ed) = s.menu.controls_editor.as_mut() else {
        return false;
    };
    let Some(ctrl_idx) = ed.capturing else {
        return false;
    };
    // Drop ignored keys once released.
    ed.capture_ignore.retain(|vk| raw_vks.contains(vk));

    if pad_cancels {
        mouse::set_capturing_rebind(false);
        ed.capturing = None;
        s.menu.note = Some(xiaohu_core::i18n::text("controls.note.rebind_cancelled").to_owned());
        return true;
    }

    if let Some(mouse_vk) = mouse::take_rebind_mouse_vk() {
        mouse::set_capturing_rebind(false);
        ed.capturing = None;
        let meta = &mouse::CONTROLS[ctrl_idx];
        let label = control_bind_label(meta.key, meta.label);
        match mouse::rebind_control(meta.key, mouse_vk) {
            Ok((name, path)) => {
                let _ = file::victory_txt::update("XIAOHU_MNK_PRESET", "");
                let file = path.file_name().and_then(|n| n.to_str()).unwrap_or("controls.ini");
                s.menu.note = Some(xiaohu_core::i18n::format(
                    "controls.note.bound",
                    &[&label, &mouse::shown_key(&name), &file],
                ));
            }
            Err(e) => {
                s.menu.note = Some(xiaohu_core::i18n::format(
                    "controls.note.bound_failed",
                    &[&label, &e],
                ));
            }
        }
        return true;
    }

    for &vk in newly_pressed_vks {
        if ed.capture_ignore.contains(&vk)
            || matches!(vk, 0x70 /* F1 */ | 0x76 /* F7 */ | 0x78 /* F9 */ | 0x79 /* F10 */)
        {
            continue;
        }
        mouse::set_capturing_rebind(false);
        ed.capturing = None;
        if vk == 0x1B /* Esc */ {
            s.menu.note = Some(xiaohu_core::i18n::text("controls.note.rebind_cancelled").to_owned());
            return true;
        }
        let meta = &mouse::CONTROLS[ctrl_idx];
        let label = control_bind_label(meta.key, meta.label);
        match mouse::rebind_control(meta.key, vk) {
            Ok((name, path)) => {
                let _ = file::victory_txt::update("XIAOHU_MNK_PRESET", "");
                let file = path.file_name().and_then(|n| n.to_str()).unwrap_or("controls.ini");
                s.menu.note = Some(xiaohu_core::i18n::format(
                    "controls.note.bound",
                    &[&label, &mouse::shown_key(&name), &file],
                ));
            }
            Err(e) => {
                s.menu.note = Some(xiaohu_core::i18n::format(
                    "controls.note.bound_failed",
                    &[&label, &e],
                ));
            }
        }
        return true;
    }
    false
}

fn try_clear_selected_control(s: &mut State) -> bool {
    use crate::modules::gameinput::mouse;
    let Some(ed) = s.menu.controls_editor.as_ref() else {
        return false;
    };
    let ctrl_start = CTRL_OPT_ROWS;
    let ctrl_end = ctrl_start + mouse::CONTROLS.len();
    if !(ctrl_start..ctrl_end).contains(&ed.cursor) {
        return false;
    }
    let meta = &mouse::CONTROLS[ed.cursor - ctrl_start];
    let label = control_bind_label(meta.key, meta.label);
    match mouse::clear_control(meta.key) {
        Ok(path) => {
            let _ = file::victory_txt::update("XIAOHU_MNK_PRESET", "");
            let file = path.file_name().and_then(|n| n.to_str()).unwrap_or("controls.ini");
            s.menu.note = Some(xiaohu_core::i18n::format(
                "controls.note.cleared",
                &[&label, &file],
            ));
        }
        Err(e) => {
            s.menu.note = Some(xiaohu_core::i18n::format(
                "controls.note.cleared_failed",
                &[&label, &e],
            ));
        }
    }
    true
}

/// Rows of the Controls editor: its option rows, one per control, Reset, Back.
fn controls_editor_rows() -> usize {
    CTRL_OPT_ROWS + crate::modules::gameinput::mouse::CONTROLS.len() + 2
}

fn act_on_controls_editor(s: &mut State, act: u32) {
    use crate::modules::gameinput::mouse::{
        self, AutoCenterMode, MouseLookMode, Profile, WheelMode,
    };
    let Some(ed) = s.menu.controls_editor.as_mut() else {
        return;
    };
    let ctrl_count = mouse::CONTROLS.len();
    let reset_row = CTRL_OPT_ROWS + ctrl_count;
    let back_row = reset_row + 1;
    let total = controls_editor_rows();
    let slots = VISIBLE.saturating_sub(1);

    if act & BACK != 0 {
        if ed.confirm_reset {
            ed.confirm_reset = false;
            s.menu.note = None;
            return;
        }
        mouse::set_capturing_rebind(false);
        s.menu.controls_editor = None;
        s.menu.note = None;
        return;
    }
    if act & UP != 0 {
        ed.confirm_reset = false;
        s.menu.note = None;
        ed.cursor = (ed.cursor + total - 1) % total;
    } else if act & DOWN != 0 {
        ed.confirm_reset = false;
        s.menu.note = None;
        ed.cursor = (ed.cursor + 1) % total;
    } else if act & (LEFT | RIGHT | CONFIRM) != 0 {
        let dir: isize = if act & LEFT != 0 { -1 } else { 1 };
        let row = ed.cursor;
        if row != reset_row {
            ed.confirm_reset = false;
        }
        match row {
            0 => {
                // Profile: Suggested (default) / Modern PC / Classic PC / Custom
                let cur = mouse::profile();
                let idx = Profile::ALL.iter().position(|&p| p == cur).unwrap_or(0);
                let next_idx = (idx as isize + dir).rem_euclid(Profile::ALL.len() as isize) as usize;
                let next = Profile::ALL[next_idx];
                match mouse::set_profile(next) {
                    Ok((_, backup)) => {
                        let preset_val = match next {
                            Profile::Suggested => "suggested",
                            Profile::Classic => "classic",
                            Profile::Modern => "modern",
                            Profile::Custom => "",
                        };
                        let _ = file::victory_txt::update("XIAOHU_MNK_PRESET", preset_val);
                        let suffix = if let Some(bak) = backup {
                            format!(
                                "live; custom backup saved to {}",
                                bak.file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("controls.custom.bak.ini")
                            )
                        } else if next == Profile::Custom {
                            "live; custom bindings restored".to_owned()
                        } else {
                            "live".to_owned()
                        };
                        s.menu.note = Some(format!("Profile -> {} ({suffix})", next.label()));
                    }
                    Err(e) => s.menu.note = Some(format!("Save failed: {e}")),
                }
            }
            1 => {
                // Mouse sensitivity (+/- 15% per step; Enter does +15%)
                let factor = if dir < 0 { 1.0 / 1.15 } else { 1.15 };
                let next = mouse::adjust_sensitivity(factor);
                s.menu.note = Some(format!("Sensitivity -> {next:.3} (live)"));
            }
            2 => {
                // Invert Y
                let next = !mouse::look_invert_y();
                match mouse::set_invert_y(next) {
                    Ok(_) => s.menu.note = Some(format!("Invert Y -> {} (live)", if next { "ON" } else { "OFF" })),
                    Err(e) => s.menu.note = Some(format!("Save failed: {e}")),
                }
            }
            3 => {
                // Invert wheel
                let next = !mouse::wheel_invert();
                match mouse::set_wheel_invert(next) {
                    Ok(_) => s.menu.note = Some(format!("Invert wheel -> {} (live)", if next { "ON" } else { "OFF" })),
                    Err(e) => s.menu.note = Some(format!("Save failed: {e}")),
                }
            }
            4 => {
                // Vehicle camera auto-center: On / Auto (1.5s) / Off
                let modes = [AutoCenterMode::On, AutoCenterMode::Auto, AutoCenterMode::Off];
                let cur = mouse::vehicle_auto_center_mode();
                let idx = modes.iter().position(|&m| m == cur).unwrap_or(0);
                let next = modes[(idx as isize + dir).rem_euclid(modes.len() as isize) as usize];
                match mouse::set_vehicle_auto_center_mode(next) {
                    Ok(_) => {
                        let _ = file::victory_txt::update("XIAOHU_MNK_PRESET", "");
                        s.menu.note = Some(format!("Vehicle auto-center -> {} (live; F8 cycles)", next.as_str()));
                    }
                    Err(e) => s.menu.note = Some(format!("Save failed: {e}")),
                }
            }
            5 => {
                // Keyboard driving (W/S throttle/brake)
                let next = !mouse::keyboard_driving_wanted();
                match mouse::set_keyboard_driving(next) {
                    Ok(_) => {
                        let _ = file::victory_txt::update("XIAOHU_MNK_PRESET", "");
                        s.menu.note = Some(format!(
                            "Keyboard driving -> {} (live)",
                            if next { "ON" } else { "OFF" }
                        ));
                    }
                    Err(e) => s.menu.note = Some(format!("Save failed: {e}")),
                }
            }
            6 => {
                // Unarmed LMB melee
                let next = !mouse::lmb_melee();
                match mouse::set_lmb_melee(next) {
                    Ok(_) => {
                        let suffix = if crate::vehicle::active() || !next {
                            "(live)"
                        } else {
                            "(applies at next start)"
                        };
                        s.menu.note = Some(format!(
                            "Unarmed LMB melee -> {} {suffix}",
                            if next { "ON" } else { "OFF" }
                        ));
                    }
                    Err(e) => s.menu.note = Some(format!("Save failed: {e}")),
                }
            }
            7 => {
                // ADS sensitivity (0.25 .. 1.50 in 0.05 steps)
                let cur = mouse::ads_sensitivity();
                let next = ((cur * 20.0).round() + dir as f32).clamp(5.0, 30.0) / 20.0;
                match mouse::set_ads_sensitivity(next) {
                    Ok(_) => {
                        let suffix = if crate::vehicle::active() || (next - 1.0).abs() < 1e-3 {
                            "(live)"
                        } else {
                            "(applies at next start)"
                        };
                        s.menu.note = Some(format!("ADS sensitivity -> {next:.2}x {suffix}"));
                    }
                    Err(e) => s.menu.note = Some(format!("Save failed: {e}")),
                }
            }
            8 => {
                // Driving RMB -> LB
                let next = !mouse::driving_rmb_lb();
                match mouse::set_driving_rmb_lb(next) {
                    Ok(_) => {
                        let _ = file::victory_txt::update("XIAOHU_MNK_PRESET", "");
                        s.menu.note = Some(format!(
                            "Driving RMB -> LB -> {} (live)",
                            if next { "ON" } else { "OFF" }
                        ));
                    }
                    Err(e) => s.menu.note = Some(format!("Save failed: {e}")),
                }
            }
            9 => {
                // Mouse stick look curve: Default (velocity) / Smooth EMA
                let next = match mouse::mouse_look_mode() {
                    MouseLookMode::Default => MouseLookMode::Ema,
                    MouseLookMode::Ema => MouseLookMode::Default,
                };
                match mouse::set_mouse_look_mode(next) {
                    Ok(_) => {
                        let _ = file::victory_txt::update("XIAOHU_MNK_PRESET", "");
                        s.menu.note = Some(format!("Mouse stick curve -> {} (live)", next.label()));
                    }
                    Err(e) => s.menu.note = Some(format!("Save failed: {e}")),
                }
            }
            10 => {
                // Radial wheel virtual cursor
                let next = !mouse::radial_wheel_cursor();
                match mouse::set_radial_wheel_cursor(next) {
                    Ok(_) => {
                        let _ = file::victory_txt::update("XIAOHU_MNK_PRESET", "");
                        s.menu.note = Some(format!(
                            "Radial wheel cursor -> {} (live)",
                            if next { "ON" } else { "OFF" }
                        ));
                    }
                    Err(e) => s.menu.note = Some(format!("Save failed: {e}")),
                }
            }
            11 => {
                // Mouse scroll wheel mode: D-pad Left/Right vs Radial wheel LT/RT
                let next = match mouse::wheel_mode() {
                    WheelMode::Dpad => WheelMode::Radial,
                    WheelMode::Radial => WheelMode::Dpad,
                };
                match mouse::set_wheel_mode(next) {
                    Ok(_) => {
                        let _ = file::victory_txt::update("XIAOHU_MNK_PRESET", "");
                        s.menu.note = Some(format!("Scroll wheel mode -> {} (live)", next.label()));
                    }
                    Err(e) => s.menu.note = Some(format!("Save failed: {e}")),
                }
            }
            12 => {
                // Map/menu keyboard stick speed (0.25 .. 1.00 in 0.05 steps)
                let cur = mouse::menu_stick_scale();
                let next = ((cur * 20.0).round() + dir as f32).clamp(5.0, 20.0) / 20.0;
                match mouse::set_menu_stick_scale(next) {
                    Ok(_) => {
                        let _ = file::victory_txt::update("XIAOHU_MNK_PRESET", "");
                        s.menu.note = Some(format!("Map/menu key speed -> {next:.2}x (live)"));
                    }
                    Err(e) => s.menu.note = Some(format!("Save failed: {e}")),
                }
            }
            r if r >= CTRL_OPT_ROWS && r < reset_row => {
                if act & CONFIRM != 0 {
                    let ctrl_idx = r - CTRL_OPT_ROWS;
                    ed.capturing = Some(ctrl_idx);
                    ed.capture_ignore = s.menu.prev_vks.clone();
                    mouse::set_capturing_rebind(true);
                    s.menu.note = Some(xiaohu_core::i18n::text("controls.note.press_key").to_owned());
                }
            }
            r if r == reset_row => {
                if act & CONFIRM != 0 {
                    if ed.confirm_reset {
                        ed.confirm_reset = false;
                        match mouse::reset_defaults() {
                            Ok(_) => {
                                let _ = file::victory_txt::update("XIAOHU_MNK_PRESET", "");
                                s.menu.note = Some("M&K controls reset to defaults (Suggested preset).".to_owned());
                            }
                            Err(e) => s.menu.note = Some(format!("Reset failed: {e}")),
                        }
                    } else {
                        ed.confirm_reset = true;
                        s.menu.note = Some("Press Enter again to reset all M&K bindings to defaults.".to_owned());
                    }
                }
            }
            r if r == back_row => {
                if act & CONFIRM != 0 {
                    mouse::set_capturing_rebind(false);
                    s.menu.controls_editor = None;
                    s.menu.note = None;
                    return;
                }
            }
            _ => {}
        }
    }

    if let Some(ed) = s.menu.controls_editor.as_mut() {
        if ed.cursor < ed.top {
            ed.top = ed.cursor;
        } else if ed.cursor >= ed.top + slots {
            ed.top = ed.cursor + 1 - slots;
        }
    }
}

/// Rows of the Controller Bindings editor: Find a button, single buttons/paddles,
/// PlayStation Create+button combinations, Reset, Back.
fn pad_bindings_editor_rows() -> usize {
    1 + crate::modules::gameinput::bindings::BUTTON_COUNT
        + crate::modules::gameinput::bindings::create_chord_buttons().len()
        + 2
}

fn pad_button_label(idx: usize) -> &'static str {
    let def = &crate::modules::gameinput::bindings::BUTTONS[idx];
    xiaohu_core::i18n::lookup(def.label_key).unwrap_or(def.fallback_label)
}

fn pad_chord_row_label(btn_idx: usize) -> String {
    let base = pad_button_label(btn_idx);
    xiaohu_core::i18n::format("pad_bind.menu.create_row", &[&base])
}

fn poll_pad_bindings_find(s: &mut State, raw_bits: u32, newly_pressed_vks: &[u8]) -> bool {
    use crate::modules::gameinput::bindings;
    let Some(ed) = s.menu.pad_bindings_editor.as_mut() else {
        return false;
    };
    if !ed.finding {
        return false;
    }
    if newly_pressed_vks.contains(&0x1B) {
        ed.finding = false;
        ed.find_ignore = 0;
        s.menu.note = None;
        return true;
    }
    // Stop ignoring bits once released.
    ed.find_ignore &= raw_bits;
    let fresh = raw_bits & !ed.find_ignore;
    if fresh == 0 {
        return false;
    }
    // Prefer specific extra/private bits (e.g. Touchpad/Create/Paddles) over generic VIEW when both are set.
    let picked = (bindings::TITLE_BUTTON_COUNT..bindings::BUTTON_COUNT)
        .chain(0..bindings::TITLE_BUTTON_COUNT)
        .find(|&i| (fresh & bindings::BUTTONS[i].bit) != 0);
    if let Some(btn_idx) = picked {
        let slots = VISIBLE.saturating_sub(1);
        ed.cursor = 1 + btn_idx;
        if ed.cursor < ed.top {
            ed.top = ed.cursor;
        } else if ed.cursor >= ed.top + slots {
            ed.top = ed.cursor + 1 - slots;
        }
        ed.finding = false;
        ed.find_ignore = 0;
        let label = pad_button_label(btn_idx);
        s.menu.note = Some(xiaohu_core::i18n::format("pad_bind.menu.find_found", &[&label]));
        return true;
    }
    false
}

fn try_clear_selected_pad_binding(s: &mut State) -> bool {
    use crate::modules::gameinput::bindings::{self, TargetAction};
    let Some(ed) = s.menu.pad_bindings_editor.as_ref() else {
        return false;
    };
    let single_end = 1 + bindings::BUTTON_COUNT;
    let chords = bindings::create_chord_buttons();
    let chord_end = single_end + chords.len();
    if ed.cursor >= 1 && ed.cursor < single_end {
        let btn_idx = ed.cursor - 1;
        bindings::set_action_for_button(btn_idx, TargetAction::Default);
        let key = bindings::setting_key_for_button(btn_idx);
        save_controller_binding(s, &key, None);
        let label = pad_button_label(btn_idx);
        s.menu.note = Some(xiaohu_core::i18n::format("pad_bind.menu.cleared", &[&label]));
        return true;
    }
    if ed.cursor >= single_end && ed.cursor < chord_end {
        let btn_idx = chords[ed.cursor - single_end];
        bindings::set_action_for_create_chord(btn_idx, TargetAction::Default);
        let key = bindings::setting_key_for_create_chord(btn_idx);
        save_controller_binding(s, &key, None);
        let label = pad_chord_row_label(btn_idx);
        s.menu.note = Some(xiaohu_core::i18n::format("pad_bind.menu.cleared", &[&label]));
        return true;
    }
    false
}

fn act_on_pad_bindings_editor(s: &mut State, act: u32) {
    use crate::modules::gameinput::bindings::{self, TargetAction};
    let Some(ed) = s.menu.pad_bindings_editor.as_mut() else {
        return;
    };
    let single_end = 1 + bindings::BUTTON_COUNT;
    let chords = bindings::create_chord_buttons();
    let reset_row = single_end + chords.len();
    let back_row = reset_row + 1;
    let total = pad_bindings_editor_rows();
    let slots = VISIBLE.saturating_sub(1);

    if act & BACK != 0 {
        if ed.confirm_reset {
            ed.confirm_reset = false;
            s.menu.note = None;
            return;
        }
        s.menu.pad_bindings_editor = None;
        s.menu.note = None;
        return;
    }
    if act & UP != 0 {
        ed.confirm_reset = false;
        s.menu.note = None;
        ed.cursor = (ed.cursor + total - 1) % total;
    } else if act & DOWN != 0 {
        ed.confirm_reset = false;
        s.menu.note = None;
        ed.cursor = (ed.cursor + 1) % total;
    } else if act & (LEFT | RIGHT | CONFIRM) != 0 {
        let dir: isize = if act & LEFT != 0 { -1 } else { 1 };
        let row = ed.cursor;
        if row != reset_row {
            ed.confirm_reset = false;
        }
        let step_action = |cur: TargetAction| -> TargetAction {
            let choices = bindings::menu_action_choices();
            match choices.iter().position(|&c| c == cur) {
                Some(idx) => {
                    let next_idx = (idx as isize + dir).rem_euclid(choices.len() as isize) as usize;
                    choices[next_idx]
                }
                None => {
                    if dir < 0 {
                        *choices.last().unwrap_or(&TargetAction::Default)
                    } else {
                        TargetAction::Default
                    }
                }
            }
        };
        if row == 0 {
            if act & CONFIRM != 0 {
                ed.finding = true;
                ed.find_ignore = bindings::raw_held_bits();
                s.menu.note = Some(xiaohu_core::i18n::text("pad_bind.menu.find_prompt").to_owned());
            }
        } else if row < single_end {
            let btn_idx = row - 1;
            let next = step_action(bindings::action_for_button(btn_idx));
            bindings::set_action_for_button(btn_idx, next);
            let key = bindings::setting_key_for_button(btn_idx);
            let val_opt = (next != TargetAction::Default).then(|| next.to_ini_value());
            save_controller_binding(s, &key, val_opt.as_deref());
            let btn_label = pad_button_label(btn_idx);
            let act_label = next.display_label();
            s.menu.note = Some(xiaohu_core::i18n::format(
                "pad_bind.menu.saved",
                &[&btn_label, &act_label],
            ));
        } else if row < reset_row {
            let btn_idx = chords[row - single_end];
            let next = step_action(bindings::action_for_create_chord(btn_idx));
            bindings::set_action_for_create_chord(btn_idx, next);
            let key = bindings::setting_key_for_create_chord(btn_idx);
            let val_opt = (next != TargetAction::Default).then(|| next.to_ini_value());
            save_controller_binding(s, &key, val_opt.as_deref());
            let chord_label = pad_chord_row_label(btn_idx);
            let act_label = next.display_label();
            s.menu.note = Some(xiaohu_core::i18n::format(
                "pad_bind.menu.saved",
                &[&chord_label, &act_label],
            ));
        } else if row == reset_row {
            if act & CONFIRM != 0 {
                if ed.confirm_reset {
                    ed.confirm_reset = false;
                    bindings::reset_all();
                    clear_controller_bindings(s);
                    s.menu.note =
                        Some(xiaohu_core::i18n::text("pad_bind.menu.reset_done").to_owned());
                } else {
                    ed.confirm_reset = true;
                    s.menu.note =
                        Some(xiaohu_core::i18n::text("pad_bind.menu.reset_confirm").to_owned());
                }
            }
        } else if row == back_row && act & CONFIRM != 0 {
            s.menu.pad_bindings_editor = None;
            s.menu.note = None;
            return;
        }
    }

    if let Some(ed) = s.menu.pad_bindings_editor.as_mut() {
        if ed.cursor < ed.top {
            ed.top = ed.cursor;
        } else if ed.cursor >= ed.top + slots {
            ed.top = ed.cursor + 1 - slots;
        }
    }
}

fn act_on_import_picker(s: &mut State, act: u32) {
    let Some(picker) = s.menu.import_picker.as_mut() else { return };
    // Rows: `items` + 1 "Back to settings" row.
    let total = picker.items.len() + 1;
    let back_row = picker.items.len();
    if act & BACK != 0 {
        if picker.confirm.take().is_some() {
            s.menu.note = None;
        } else {
            s.menu.import_picker = None;
            s.menu.note = None;
        }
        return;
    }
    if act & UP != 0 {
        picker.confirm = None;
        s.menu.note = None;
        picker.cursor = (picker.cursor + total - 1) % total;
    } else if act & DOWN != 0 {
        picker.confirm = None;
        s.menu.note = None;
        picker.cursor = (picker.cursor + 1) % total;
    } else if act & CONFIRM != 0 {
        if picker.cursor == back_row {
            s.menu.import_picker = None;
            s.menu.note = None;
            return;
        }
        if picker.confirm == Some(picker.cursor) {
            let chosen = picker.items[picker.cursor].clone();
            s.menu.import_picker = None;
            match save_share::stage_import(&chosen) {
                Ok(msg) => s.menu.note = Some(msg),
                Err(err) => s.menu.note = Some(format!("Import failed: {err}")),
            }
            return;
        }
        picker.confirm = Some(picker.cursor);
        let prompt = xiaohu_core::i18n::lookup("menu.import.confirm")
            .unwrap_or("Confirm import? Press Enter / A again (backs up current save first)");
        s.menu.note = Some(format!("{} — {prompt}", picker.items[picker.cursor]));
        return;
    }
    if picker.cursor < picker.top {
        picker.top = picker.cursor;
    } else if picker.cursor >= picker.top + picker.slots() {
        picker.top = picker.cursor + 1 - picker.slots();
    }
}

fn step_entry(s: &mut State, current: Entry, delta: isize) {
    match current {
        // Shown as off or on, so there is no third place to step to: "not chosen" looks like one of the two, and a
        // step onto it, or from it onto the one it looks like, changed nothing.
        Entry::Opt(o) if rows_checked() && s.opts[o].is_toggle() => {
            let to = usize::from(!s.opts[o].toggle_on());
            change_opt(s, o, Some(to));
        }
        Entry::Opt(o) if let Some(bar) = bar_of(s, o) => step_slider(s, o, &bar, delta > 0),
        Entry::Opt(o) => {
            let n = s.opts[o].def.choices.len() + 1;
            let cur = index(s.opts[o].wanted);
            let next = ((cur as isize + delta).rem_euclid(n as isize)) as usize;
            change_opt(s, o, pick(next));
        }
        Entry::Extra(ex) => {
            s.extras[ex].env_fixed = None;
            let n = s.extras[ex].def.choices.len();
            if n == 0 {
                return;
            }
            let cur = if s.extras[ex].def.live {
                s.extras[ex].current_live_idx()
            } else {
                s.extras[ex].wanted
            };
            let next = ((cur as isize + delta).rem_euclid(n as isize)) as usize;
            change_extra(s, ex, next);
        }
        _ => {}
    }
}

fn restart_marker_path() -> Option<std::path::PathBuf> {
    #[cfg(test)]
    {
        Some(xiaohu_core::test_home::require("menu-restarted.txt").join("menu-restarted.txt"))
    }
    #[cfg(not(test))]
    {
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(|b| std::path::PathBuf::from(b).join("victory").join("menu-restarted.txt"))
    }
}

fn write_restart_marker() {
    if let Some(marker) = restart_marker_path() {
        if let Some(parent) = marker.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(
            &marker,
            "the F1 menu restarted the game; PLAY_FRAMEGEN.cmd closes without pause\r\n",
        );
    }
}

/// Environment variables cleared before spawning the F1 "Save & Restart"
/// relaunch shell so saved `victory-settings.txt` changes take effect cleanly.
/// `XIAOHU_LAUNCHED_BY` is intentionally NOT cleared here so the relaunched
/// launcher/runtime keeps its launcher token.
const RESTART_CLEAR_ENV: &[&str] = &[
    "XIAOHU_FRAME_GENERATION",
    "XIAOHU_FRAME_GENERATOR",
    "XIAOHU_UPSCALER",
    "XIAOHU_UPSCALER_SCALE",
    "XIAOHU_RESOLUTION",
    "XIAOHU_FRAME_RATE",
    "XIAOHU_REFLEX",
    "XIAOHU_SHARPENING",
    "XIAOHU_CONTROLS",
    "XIAOHU_CONTROLS_INI",
    "XIAOHU_MNK_DEFAULTED",
    "XIAOHU_PROMPTS",
    "XIAOHU_CORES",
    "XIAOHU_DLSS_PRESET",
    "XIAOHU_DLSS_RR_SHADOWS",
    "VICTORY_DLSS_RR_SHADOWS",
    "XIAOHU_DS_TRIGGERS",
    "XIAOHU_PERF_OVERLAY",
    "XIAOHU_HW_RT",
    "VICTORY_HW_RT",
    "XIAOHU_MFG_UNLOCKER",
    "XIAOHU_PERFORMANCE_PRESET",
    "VICTORY_MFG_UNLOCKER",
    "XIAOHU_FRAME_WARP",
    "VICTORY_FRAME_WARP",
    "XIAOHU_DLSS_NR",
    "VICTORY_DLSS_NR",
    "XIAOHU_ANISO_16",
    "VICTORY_ANISO_16",
    "XIAOHU_SKIP_INTRO",
    "VICTORY_SKIP_INTRO",
    "XIAOHU_LOAD_TIP",
    "VICTORY_LOAD_TIP",
    "XIAOHU_SAVED_PLACE",
    "VICTORY_SAVED_PLACE",
    "XIAOHU_BRAIN",
    "VICTORY_BRAIN",
    "XIAOHU_BRAIN_NEURAL",
    "VICTORY_BRAIN_NEURAL",
    "XIAOHU_SKIP_HIDDEN",
    "VICTORY_SKIP_HIDDEN",
    "XIAOHU_PHONE_PHOTOS",
    "VICTORY_PHONE_PHOTOS",
    "XIAOHU_TUNE",
    "VICTORY_TUNE",
    "XIAOHU_FRESH_AUTOSAVE",
    "VICTORY_FRESH_AUTOSAVE",
];

/// The variables cleared before the F1 "Save & Restart" shell starts:
/// [`RESTART_CLEAR_ENV`], and the `XIAOHU_*` ones of each menu row that
/// `victory-settings.txt` named at the start (`startup`) or that was changed
/// in it since (`now`). The launcher puts the file's lines into this
/// process's environment, so without this a row set back to its default
/// (`KEY=`) came back with the old value.
///
/// A row the file does not name got its variable from outside: a line set by
/// hand before the start, or one of the launcher's own (the 6 GB profile's
/// `XIAOHU_TEXTURE_DETAIL`). Those stay, as does everything that is no row.
fn restart_env_keys_to_clear(startup: &[(String, String)], now: &[(String, String)]) -> Vec<String> {
    fn last<'a>(file: &'a [(String, String)], key: &str) -> Option<&'a str> {
        file.iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.trim())
    }
    let mut keys: std::collections::BTreeSet<String> =
        RESTART_CLEAR_ENV.iter().map(|&s| s.to_owned()).collect();
    for row in super::schema::row_keys() {
        let named = row.iter().any(|k| last(startup, k).is_some_and(|v| !v.is_empty()));
        let changed = row
            .iter()
            .any(|k| last(now, k).is_some_and(|v| last(startup, k) != Some(v)));
        if named || changed {
            keys.extend(row.into_iter().filter(|k| k.starts_with("XIAOHU_")));
        }
    }
    keys.into_iter().collect()
}

/// What this start gave itself ([`super::START_FILLED`]), to be cleared as well: the next start decides on it anew.
/// Only names of ours count, whatever the mark holds.
fn start_filled_keys(mark: Option<&str>) -> Vec<String> {
    mark.unwrap_or_default()
        .split_whitespace()
        .filter(|name| name.starts_with("XIAOHU_") || name.starts_with("VICTORY_"))
        .chain([super::START_FILLED])
        .map(str::to_owned)
        .collect()
}

const RESTART_WAIT_OLD_PRIMARY: &str = "XIAOHU_RESTART_WAIT_OLD";
const RESTART_WAIT_OLD_ALIAS: &str = "VICTORY_RESTART_WAIT_OLD";
const RESTART_WAIT_TIMEOUT_SECS: u32 = 30;

fn restart_wait_old_in(primary: Option<&std::ffi::OsStr>, alias: Option<&std::ffi::OsStr>) -> bool {
    xiaohu_core::switch::asked_either_in(
        RESTART_WAIT_OLD_PRIMARY,
        primary,
        RESTART_WAIT_OLD_ALIAS,
        alias,
    )
    .unwrap_or(true)
}

fn restart_wait_old() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = restart_wait_old_in(
            std::env::var_os(RESTART_WAIT_OLD_PRIMARY).as_deref(),
            std::env::var_os(RESTART_WAIT_OLD_ALIAS).as_deref(),
        );
        tracing::info!(
            enabled,
            "F1 menu restart wait for old process (XIAOHU_RESTART_WAIT_OLD)"
        );
        enabled
    })
}

fn restart_powershell_command_with_wait(
    play: &str,
    args: &str,
    preload: bool,
    wait_pid: Option<u32>,
) -> String {
    let esc = |s: &str| s.replace('\'', "''");
    let wait_prefix = match wait_pid {
        Some(pid) => format!(
            "try {{ Wait-Process -Id {pid} -Timeout {RESTART_WAIT_TIMEOUT_SECS} -ErrorAction SilentlyContinue }} catch {{}}; "
        ),
        None => "Start-Sleep -Milliseconds 1500; ".to_owned(),
    };
    let preload_env = if preload {
        "$env:VICTORY_PRELOAD='1'; "
    } else {
        "Remove-Item Env:VICTORY_PRELOAD -ErrorAction SilentlyContinue; "
    };
    format!(
        "{wait_prefix}$env:VICTORY_MENU_RESTART='{}'; $env:XIAOHU_LAUNCHED_BY='xiaohu-launcher'; {preload_env}& '{}' {args}",
        crate::modules::lifecycle::hand_over::restart_mark(),
        esc(play)
    )
}

#[cfg(test)]
fn restart_powershell_command(play: &str, args: &str, preload: bool) -> String {
    restart_powershell_command_with_wait(play, args, preload, None)
}

const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
const NORMAL_PRIORITY_CLASS: u32 = 0x0000_0020;

fn restart_creation_flags(priority_raised: bool) -> u32 {
    if priority_raised {
        CREATE_NEW_CONSOLE | NORMAL_PRIORITY_CLASS
    } else {
        CREATE_NEW_CONSOLE
    }
}

fn spawn_launcher_restart(play: String, args: String, preload: bool) {
    use std::os::windows::process::CommandExt;

    let flags = restart_creation_flags(xiaohu_core::threads::process_priority_raised());
    let wait_pid = restart_wait_old().then(std::process::id);
    let ps_cmd = restart_powershell_command_with_wait(&play, &args, preload, wait_pid);
    let mut clear_keys =
        restart_env_keys_to_clear(super::startup_victory(), &file::victory_txt::read_all());
    clear_keys.extend(start_filled_keys(std::env::var(super::START_FILLED).ok().as_deref()));
    let mut launched = false;
    for shell in ["pwsh.exe", "powershell.exe"] {
        let mut cmd = std::process::Command::new(shell);
        for var in &clear_keys {
            cmd.env_remove(var);
        }
        let res = cmd
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &ps_cmd])
            .creation_flags(flags)
            .spawn();
        if res.is_ok() {
            launched = true;
            break;
        }
    }
    if !launched {
        tracing::warn!("F1 menu: failed to spawn PowerShell for restart");
    }
}

fn trigger_restart(s: &mut State, preload: bool) {
    let Some(play) = std::env::var("VICTORY_MENU_PLAY").ok().filter(|v| !v.trim().is_empty()) else {
        s.menu.note = Some(if preload {
            "Saved. Close the game and click Preload Shaders in Xiaohu Launcher.".to_owned()
        } else {
            "Saved. Close and reopen Xiaohu to apply restart-only settings.".to_owned()
        });
        return;
    };
    let args = std::env::var("VICTORY_MENU_ARGS").unwrap_or_default();
    write_restart_marker();
    s.menu.note = Some(if preload {
        "Saving & launching Shader Preload...".to_owned()
    } else {
        "Saving & restarting Xiaohu...".to_owned()
    });
    show(s);
    crate::modules::lifecycle::end_title(
        if preload { "F1 menu preload" } else { "F1 menu restart" },
        Box::new(move || {
            spawn_launcher_restart(play, args, preload);
        }),
    );
}

/// Whether a row holds what the player made by hand and no choice between settings: the controller's sticks, dead zones
/// and vibration. As the buttons' actions, "Reset to Defaults" leaves them, and says so.
fn is_own_work(def: &super::ExtraDef) -> bool {
    file::victory_txt::is_controller_line(def.victory_var)
}

/// Whether the row or the line of the settings file is the language of the texts. It is no matter of how the game
/// runs, and a player who reads one language and has Windows in another would face a menu they cannot read.
fn is_language(name: &str) -> bool {
    name == "language" || file::victory_txt::is_language_line(name)
}

/// The lines of `victory-settings.txt` a reset takes away.
fn reset_lines(checked: bool) -> Vec<String> {
    let mut keys = super::schema::all_reset_keys();
    keys.retain(|key| !(checked && is_language(key)));
    keys
}

/// Sets every row's value in `settings.ini` to its default. A row can stand on its default over an older choice
/// there: the launcher empties the row's line in `victory-settings.txt`, and with that line gone the older choice
/// would be back at the next start. The caller saves the file.
fn forget_saved_choices(s: &mut State) {
    for o in s.opts.iter().filter(|o| !(rows_checked() && is_language(o.def.key))) {
        if s.file.get(o.def.key).is_some_and(|v| !v.eq_ignore_ascii_case("default")) {
            s.file.set(o.def.key, "default", o.def.page);
        }
    }
    for ex in s.extras.iter().filter(|ex| !is_own_work(ex.def)) {
        let default = ex.def.default_idx;
        if s.file.get(ex.def.key).is_some_and(|v| super::parse_extra(ex.def, v) != Some(default)) {
            s.file.set_in_section(ex.def.key, ex.def.choices[default].0, "xiaohu");
        }
    }
}

/// Whether a changed row is written to the files at once, or by a caller that changes many.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Files {
    Write,
    Leave,
}

/// Every row to its default. Each file is written once, at the end: one row's change writes both, each write waits for
/// the drive, and the title's main thread may wait for these settings meanwhile (`super::asking`).
/// What the player made by hand stays: the controller ([`is_own_work`], and the buttons' actions, which the controller
/// page resets), the keys in `controls.ini`, folders and other lines of `victory-settings.txt` that are no row's. So
/// does the language ([`is_language`]).
fn reset_all_settings(s: &mut State) {
    let checked = rows_checked();
    for i in 0..s.opts.len() {
        if checked && is_language(s.opts[i].def.key) {
            continue;
        }
        if !checked {
            s.opts[i].env = None;
        }
        // A value only the environment had (a size or a rate that is no choice of the row's) runs as well.
        if s.opts[i].wanted.is_some() || s.opts[i].env.is_some() {
            set_opt(s, i, None, Files::Leave);
        }
    }
    for i in 0..s.extras.len() {
        if is_own_work(s.extras[i].def) {
            continue;
        }
        s.extras[i].env_fixed = None;
        let def_idx = s.extras[i].def.default_idx;
        // A window an older version left in the files is no choice of the row's (`super::window_of_old`), but
        // it is not the default either.
        let old_window = s.extras[i].def.key == "display_mode"
            && (s.extras[i].current_live_idx() != def_idx || super::window_of_old(s.file.get("display_mode"), &[]));
        // A key of its own turned it on or off since (F9 and the panel): the row shows that, and it is no choice.
        let turned = checked && s.extras[i].def.live && s.extras[i].current_live_idx() != def_idx;
        if s.extras[i].wanted != def_idx || old_window || turned {
            set_extra(s, i, def_idx, Files::Leave);
        }
        // Its default is on with DLSS alone, and "on" once chosen is for every generator: the row shows both alike.
        if checked && s.extras[i].def.key == "even_frames" {
            xiaohu_gpu::dlssfg::leave_even_show();
            s.file.remove("even_frames");
            s.extras[i].source = super::Source::Default;
        }
    }
    forget_saved_choices(s);
    if !s.path.as_os_str().is_empty()
        && let Err(e) = super::save_file(&s.path, &mut s.file)
    {
        tracing::warn!("settings: reset: {} not saved ({e})", s.path.display());
    }
    // The rows' own lines and their aliases all go, whatever stood in them.
    let managed = reset_lines(checked);
    let managed_refs: Vec<&str> = managed.iter().map(String::as_str).collect();
    if let Err(e) = file::victory_txt::remove_keys(&managed_refs) {
        tracing::warn!("settings: reset: victory-settings.txt not saved ({e})");
    }
    s.menu.note = Some(xiaohu_core::i18n::text("menu.reset.done").to_owned());
}

fn act_on(s: &mut State, act: u32) {
    if s.menu.controls_editor.is_some() {
        act_on_controls_editor(s, act);
        return;
    }
    if s.menu.pad_bindings_editor.is_some() {
        act_on_pad_bindings_editor(s, act);
        return;
    }
    if s.menu.import_picker.is_some() {
        act_on_import_picker(s, act);
        return;
    }
    // Whatever is no step of it finds the slider's value given: a row left, a
    // restart, a reset.
    if act & (LEFT | RIGHT) == 0 {
        let_slider_go(s);
    }

    let page = s.menu.page;
    let has_pending = !pending_restarts(s).is_empty();
    if !has_pending {
        s.menu.on_pending_restart = [false; PAGE_COUNT];
    }
    let entries = entries_for_page(s, page);
    let sel = selectable_rows(&entries);
    if sel.is_empty() {
        return;
    }
    let at_sel = s.menu.cursor[page].min(sel.len() - 1);
    let on_top = has_pending && s.menu.on_pending_restart[page];
    let current = if on_top {
        Entry::Action(Action::SaveAndRestart)
    } else {
        entries[sel[at_sel]]
    };

    if act & JUMP_RESTART != 0 {
        s.menu.confirm_action = None;
        s.menu.note = None;
        if has_pending {
            s.menu.on_pending_restart[page] = true;
            s.menu.top[page] = 0;
        } else {
            s.menu.page = 0;
            let p0_entries = entries_for_page(s, 0);
            let p0_sel = selectable_rows(&p0_entries);
            if let Some(sr_sel) = p0_sel
                .iter()
                .position(|&flat| p0_entries[flat] == Entry::Action(Action::SaveAndRestart))
            {
                s.menu.on_pending_restart[0] = false;
                s.menu.cursor[0] = sr_sel;
            }
        }
    } else if act & UP != 0 {
        s.menu.confirm_action = None;
        s.menu.note = None;
        if has_pending {
            if on_top {
                s.menu.on_pending_restart[page] = false;
                s.menu.cursor[page] = sel.len() - 1;
            } else if at_sel == 0 {
                s.menu.on_pending_restart[page] = true;
            } else {
                s.menu.cursor[page] = at_sel - 1;
            }
        } else {
            s.menu.cursor[page] = (at_sel + sel.len() - 1) % sel.len();
        }
    } else if act & DOWN != 0 {
        s.menu.confirm_action = None;
        s.menu.note = None;
        if has_pending {
            if on_top {
                s.menu.on_pending_restart[page] = false;
                s.menu.cursor[page] = 0;
            } else if at_sel + 1 == sel.len() {
                s.menu.on_pending_restart[page] = true;
                s.menu.cursor[page] = 0;
            } else {
                s.menu.cursor[page] = at_sel + 1;
            }
        } else {
            s.menu.cursor[page] = (at_sel + 1) % sel.len();
        }
    } else if act & PREV_PAGE != 0 {
        s.menu.confirm_action = None;
        s.menu.note = None;
        s.menu.page = page_beside(page, -1);
    } else if act & NEXT_PAGE != 0 {
        s.menu.confirm_action = None;
        s.menu.note = None;
        s.menu.page = page_beside(page, 1);
    } else if act & LEFT != 0 {
        s.menu.confirm_action = None;
        s.menu.note = None;
        if !on_top && matches!(current, Entry::Opt(_) | Entry::Extra(_)) {
            step_entry(s, current, -1);
        } else {
            s.menu.page = page_beside(page, -1);
        }
    } else if act & RIGHT != 0 {
        s.menu.confirm_action = None;
        s.menu.note = None;
        if !on_top && matches!(current, Entry::Opt(_) | Entry::Extra(_)) {
            step_entry(s, current, 1);
        } else {
            s.menu.page = page_beside(page, 1);
        }
    } else if act & CONFIRM != 0 {
        match current {
            Entry::Opt(o) => {
                s.menu.confirm_action = None;
                s.menu.note = None;
                if bar_of(s, o).is_some() {
                    // "Apply" is all of it: the value was given above.
                } else if s.opts[o].is_toggle() {
                    let next_on = !s.opts[o].toggle_on();
                    change_opt(s, o, Some(usize::from(next_on)));
                } else {
                    step_entry(s, current, 1);
                }
            }
            Entry::Extra(ex) => {
                s.menu.confirm_action = None;
                s.menu.note = None;
                s.extras[ex].env_fixed = None;
                if s.extras[ex].def.is_toggle {
                    let cur = s.extras[ex].current_live_idx();
                    let next = usize::from(cur == 0);
                    change_extra(s, ex, next);
                } else {
                    step_entry(s, current, 1);
                }
            }
            Entry::Action(Action::RestoreLegacyPreset) => {
                s.menu.confirm_action = None;
                restore_performance_preset(s);
                return;
            }
            Entry::Action(Action::ControlsEditor) => {
                s.menu.confirm_action = None;
                s.menu.note = None;
                if crate::modules::gameinput::mouse::foxhound_active() {
                    let path = crate::modules::gameinput::foxhound::file()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|_| "controls.txt".to_owned());
                    s.menu.note = Some(format!(
                        "FoxHound mode hot-reloads {path} automatically every 500 ms."
                    ));
                    return;
                }
                s.menu.controls_editor = Some(ControlsEditor::default());
                return;
            }
            Entry::Action(Action::PadBindingsEditor) => {
                s.menu.confirm_action = None;
                s.menu.note = crate::modules::gameinput::bindings::switched_off()
                    .then(|| xiaohu_core::i18n::text("pad_bind.menu.inactive_note").to_owned());
                s.menu.pad_bindings_editor = Some(PadBindingsEditor::default());
                return;
            }
            Entry::Action(Action::SaveAndRestart) => {
                s.menu.confirm_action = None;
                trigger_restart(s, false);
                return;
            }
            Entry::Action(Action::ExitGame) => {
                if s.menu.confirm_action == Some(Action::ExitGame) {
                    s.menu.confirm_action = None;
                    s.menu.note = Some("Saving & exiting game cleanly...".to_owned());
                    show(s);
                    crate::modules::lifecycle::end_title("F1 menu exit", Box::new(|| {}));
                    return;
                }
                s.menu.confirm_action = Some(Action::ExitGame);
                s.menu.note = Some("Confirm EXIT GAME? Press Enter / A again (Esc / B cancels).".to_owned());
                return;
            }
            Entry::Action(Action::PreloadShaders) => {
                if s.menu.confirm_action == Some(Action::PreloadShaders) {
                    s.menu.confirm_action = None;
                    trigger_restart(s, true);
                    return;
                }
                s.menu.confirm_action = Some(Action::PreloadShaders);
                s.menu.note = Some("Confirm PRELOAD SHADERS? Press Enter / A again (restarts with preload).".to_owned());
                return;
            }
            Entry::Action(Action::ResetDefaults) => {
                if s.menu.confirm_action == Some(Action::ResetDefaults) {
                    s.menu.confirm_action = None;
                    reset_all_settings(s);
                    return;
                }
                s.menu.confirm_action = Some(Action::ResetDefaults);
                s.menu.note = Some(xiaohu_core::i18n::text("menu.reset.confirm").to_owned());
                return;
            }
            Entry::Action(Action::AutosaveNow) => {
                s.menu.confirm_action = None;
                // The title is asked once the menu is gone; a notice says what came of it.
                crate::fresh_autosave::press();
                close(s);
                return;
            }
            Entry::Action(Action::ExportSave) => {
                s.menu.confirm_action = None;
                match save_share::export_save() {
                    Ok(zip_name) => {
                        s.menu.note = Some(format!("Exported save -> Saves\\{zip_name}"));
                    }
                    Err(err) => {
                        s.menu.note = Some(format!("Save export failed: {err}"));
                    }
                }
            }
            Entry::Action(Action::RecordReflections) => {
                s.menu.confirm_action = None;
                // The camera has to move: the menu goes, notices on the
                // screen say what to do when.
                match xiaohu_gpu::refl_record::start() {
                    Ok(()) => {
                        close(s);
                        return;
                    }
                    Err(why) => s.menu.note = Some(why),
                }
            }
            Entry::Action(Action::ImportSave) => {
                s.menu.confirm_action = None;
                let items = save_share::list_imports();
                s.menu.import_picker = Some(ImportPicker {
                    items,
                    cursor: 0,
                    top: 0,
                    confirm: None,
                });
                return;
            }
            Entry::Action(Action::Close) => {
                close(s);
                return;
            }
            Entry::Section(_) => {}
        }
    } else if act & BACK != 0 {
        if s.menu.confirm_action.take().is_some() {
            s.menu.note = None;
            return;
        }
        close(s);
        return;
    }

    let page = s.menu.page;
    let has_pending_after = !pending_restarts(s).is_empty();
    if !has_pending_after {
        s.menu.on_pending_restart = [false; PAGE_COUNT];
    }
    let reg_entries = entries_for_page(s, page);
    let reg_sel = selectable_rows(&reg_entries);
    if !reg_sel.is_empty() {
        let idx = s.menu.cursor[page].min(reg_sel.len() - 1);
        s.menu.cursor[page] = idx;
        if has_pending && !has_pending_after {
            s.menu.top[page] = s.menu.top[page].saturating_sub(1);
        }
        let disp_entries = display_entries_for_page(s, page, has_pending_after);
        let selected_flat = if has_pending_after && s.menu.on_pending_restart[page] {
            0
        } else {
            reg_sel[idx] + usize::from(has_pending_after)
        };
        keep_in_view_display(&disp_entries, selected_flat, &mut s.menu.top[page]);
    }
}

const LEGACY_BACKUP_KEYS: &[&str] = &["upscaler_mode", "texture_detail"];
const PERFORMANCE_BACKUP_MARKER: &str = "performance_preset_backup";

fn performance_backup_key(key: &str) -> String {
    format!("{PERFORMANCE_BACKUP_MARKER}_{key}")
}

fn saved_performance_pick(s: &State, key: &str) -> Option<(usize, Pick)> {
    let value = s.file.get(&performance_backup_key(key))?.to_owned();
    let index = s.opts.iter().position(|o| o.def.key == key)?;
    Some((index, super::parse(s.opts[index].def, &value)?))
}

fn performance_backup_available(s: &State) -> bool {
    s.file.get(PERFORMANCE_BACKUP_MARKER) == Some("1")
        && LEGACY_BACKUP_KEYS
            .iter()
            .any(|&key| saved_performance_pick(s, key).is_some())
}

fn performance_save_failed(s: &mut State, error: std::io::Error) {
    s.menu.note = Some(xiaohu_core::i18n::format(
        "look.preset.performance.save_failed",
        &[&error.to_string()],
    ));
}

/// Restore the exact values captured before the first preset application.
/// Stages all restored values and backup-marker removals into a cloned INI
/// and writes it before publishing any in-memory changes, so a failed save
/// leaves the backup intact and retryable.
fn restore_performance_preset(s: &mut State) {
    if !performance_backup_available(s) {
        s.menu.note = Some(xiaohu_core::i18n::text("look.preset.performance.no_backup").to_owned());
        return;
    }

    let mut to_apply: Vec<(usize, Pick)> = LEGACY_BACKUP_KEYS
        .iter()
        .filter_map(|&key| saved_performance_pick(s, key))
        .collect();
    // Match `change_opt`: restoring an explicit `upscaler_mode` while
    // `upscaler = off` also restores `upscaler` to default in the same save.
    if to_apply
        .iter()
        .any(|&(index, value)| s.opts[index].def.key == "upscaler_mode" && value.is_some())
        && let Some(u_idx) = s.opts.iter().position(|x| x.def.key == "upscaler")
        && s.opts[u_idx]
            .wanted
            .is_some_and(|i| s.opts[u_idx].def.choices[i].text == "off")
    {
        to_apply.push((u_idx, None));
    }

    let mut staged = s.file.clone();
    for &(index, value) in &to_apply {
        let def = s.opts[index].def;
        let text = value.map_or("default", |i| def.choices[i].text);
        staged.set(def.key, text, def.page);
    }
    for &key in LEGACY_BACKUP_KEYS {
        staged.remove(&performance_backup_key(key));
    }
    staged.remove(PERFORMANCE_BACKUP_MARKER);

    if let Err(e) = super::save_as(&s.path, &staged.text(), s.file.can_replace()) {
        performance_save_failed(s, e);
        return;
    }

    staged.mark_saved();
    s.file = staged;
    for (index, value) in to_apply {
        let opt = &mut s.opts[index];
        opt.env = None;
        if opt.wanted == value {
            continue;
        }
        let def = opt.def;
        opt.wanted = value;
        opt.source = super::Source::F1Menu;
        let pick_text = value.map(|i| def.choices[i].text);
        sync_victory_for_opt(def.key, pick_text);
        if def.key == "upscaler" && pick_text != Some("off") {
            let mode_text = s
                .opts
                .iter()
                .find(|x| x.def.key == "upscaler_mode")
                .and_then(|x| x.wanted.map(|i| x.def.choices[i].text));
            sync_victory_for_opt("upscaler_mode", mode_text);
        }
        let menu_open = s.menu.open;
        match s.opts[index].when(s.live) {
            When::Now | When::Reset if !def.target.in_block() => {
                give_or_rest(s, index, super::upscaler_rest(), Instant::now());
            }
            w @ (When::Now | When::Reset) => {
                s.opts[index].queued = Some(value);
                if w == When::Reset && menu_open {
                    s.menu.reset_hold_until = Some(Instant::now() + super::RESET_DEBOUNCE);
                }
                QUEUED.store(true, std::sync::atomic::Ordering::Release);
            }
            When::Start(_) => {}
        }
    }
    s.menu.note = Some(xiaohu_core::i18n::text("look.preset.performance.restored").to_owned());
}

/// Returns an immediate F1 menu hint when the player's change leaves frame
/// generation requested while the layer's upscaler is off (all vendors).
fn fg_needs_upscaler_note(
    key: &str,
    pick_text: Option<&str>,
    upscaler_is_off: bool,
    fg_is_on: bool,
) -> Option<&'static str> {
    if key == "upscaler" && pick_text == Some("off") && fg_is_on {
        return Some(
            "Frame generation needs an upscaler (standing down while Upscaler is Off).",
        );
    }
    if key == "frame_generation" && pick_text.is_some_and(|t| t != "off") && upscaler_is_off {
        return Some(
            "Frame generation needs an upscaler (enable DLSS, FSR, or XeSS for it to run).",
        );
    }
    None
}

/// Returns an immediate F1/F10 menu hint when Native / DLAA is picked on
/// Series S, where Xiaohu clamps it to Quality (+0x2219650).
fn series_s_native_clamped_note(
    key: &str,
    pick_text: Option<&str>,
    series_s: bool,
) -> Option<&'static str> {
    if series_s && key == "upscaler_mode" && pick_text == Some("native") {
        Some(xiaohu_core::i18n::text("status.series_s_native_clamped"))
    } else {
        None
    }
}

/// Whether `opt` (`upscaler_mode`) currently asks for native/DLAA while running
/// under the Series S profile, where it is clamped to quality (2/3).
fn series_s_native_clamped_for_opt(opt: &super::Opt, series_s: bool) -> bool {
    if opt.def.target != Target::UpscalerScale || !series_s {
        return false;
    }
    let requested_scale = opt
        .env
        .as_ref()
        .map(|e| e.1)
        .or_else(|| opt.wanted.map(|i| opt.def.choices[i].value));
    requested_scale.is_some_and(|v| super::is_series_s_native_clamped(v, series_s))
}

fn follow_legacy_screen_gradient(s: &mut State) {
    let Some(to) = super::legacy_screen_gradient_pick(&s.file, &s.opts) else {
        return;
    };
    let Some(i) = s.opts.iter().position(|o| o.def.key == "screen_gradient") else {
        return;
    };
    if s.opts[i].wanted == to {
        return;
    }
    // Apply the inherited value without writing a new screen_gradient key.
    // Its absence (or `default`) is what keeps the setting linked to vignette.
    s.opts[i].wanted = to;
    s.opts[i].running = to;
    super::ours(
        s.opts[i].def.target,
        to.map(|idx| s.opts[i].def.choices[idx].value),
    );
}

/// The two rows whose value the title takes with a frame reset of its own that
/// [`xiaohu_gpu::dlss`] asks for: each makes its render targets anew.
fn is_upscaler_row(target: Target) -> bool {
    matches!(target, Target::Upscaler | Target::UpscalerScale)
}

/// Gives the layer the choice of a row of its own (`wanted`). A choice of the
/// upscaler's two rows in the open menu waits instead until `rest` has passed
/// without another step in either, or the menu closes ([`give_rested`]): the
/// steps in between are no choice, and each would cost a frame of up to 0.8 s
/// and half a gigabyte or more of new render targets beside the old ones.
/// Returns whether it waits.
fn give_or_rest(s: &mut State, o: usize, rest: Duration, now: Instant) -> bool {
    let opt = &mut s.opts[o];
    if s.menu.open && is_upscaler_row(opt.def.target) && !rest.is_zero() {
        s.menu.upscaler_hold_until = Some(now + rest);
        return true;
    }
    opt.running = opt.wanted;
    // Whatever the environment had at the start is in force no more.
    opt.running_env = None;
    super::ours(opt.def.target, opt.wanted.map(|i| opt.def.choices[i].value));
    false
}

/// Hands on what [`give_or_rest`] let wait; a row that is back at the value in
/// force gives nothing. Returns the rows given.
fn give_rested(s: &mut State) -> Vec<&'static str> {
    s.menu.upscaler_hold_until = None;
    let mut given = Vec::new();
    // A row still held by the environment (`env`) was not stepped.
    for opt in s.opts.iter_mut().filter(|o| is_upscaler_row(o.def.target) && o.env.is_none()) {
        let def = opt.def;
        let value = |pick: Pick| pick.map(|i| def.choices[i].value);
        let asked = value(opt.wanted);
        let in_force = opt.running_env.take().map(|(_, v)| v).or(value(opt.running));
        opt.running = opt.wanted;
        if asked != in_force {
            super::ours(def.target, asked);
            given.push(def.key);
        }
    }
    if !given.is_empty() {
        tracing::info!("settings: given after the last step: {}", given.join(", "));
    }
    given
}

fn change_opt(s: &mut State, o: usize, to: Pick) {
    set_opt(s, o, to, Files::Write);
}

fn set_opt(s: &mut State, o: usize, to: Pick, files: Files) {
    let same_inherited_gradient = s.opts[o].def.key == "screen_gradient"
        && super::legacy_screen_gradient_pick(&s.file, &s.opts).is_some();
    let opt = &mut s.opts[o];
    // What the environment held is in force, whatever the row's own choice is. Taken here alone: the log says what was.
    let held = opt.env.take();
    if opt.wanted == to && held.is_none() && !same_inherited_gradient {
        return;
    }
    let (was, def) = (held.map_or_else(|| opt.text(opt.wanted), |(text, _)| text), opt.def);
    opt.wanted = to;
    opt.source = super::Source::F1Menu;
    let pick_text = to.map(|i| def.choices[i].text);
    let text = pick_text.unwrap_or("default");
    s.file.set(def.key, text, def.page);
    let saved = match files {
        Files::Leave => "written with the other rows".to_owned(),
        Files::Write => match super::save_file(&s.path, &mut s.file) {
            Ok(()) => format!("written to {}", s.path.display()),
            Err(e) => format!("not written to {} ({e})", s.path.display()),
        },
    };
    if files == Files::Write {
        sync_victory_for_opt(def.key, pick_text);
    }
    if files == Files::Write && def.key == "upscaler" && pick_text != Some("off") {
        // Re-sync `upscaler_mode` so a stale `VICTORY_MENU_DLSS=off` left from an earlier
        // `upscaler = off` does not conflict with `VICTORY_UPSCALER=dlss|fsr` on next launch.
        let mode_text = s
            .opts
            .iter()
            .find(|x| x.def.key == "upscaler_mode")
            .and_then(|x| x.wanted.map(|i| x.def.choices[i].text));
        sync_victory_for_opt("upscaler_mode", mode_text);
    }
    if def.key == "frame_rate" {
        super::apply_frame_rate_pacing(to.map(|i| def.choices[i].value), true);
    }
    if def.key == "upscaler_mode"
        && to.is_some()
        && let Some(u_idx) = s.opts.iter().position(|x| x.def.key == "upscaler")
        && s.opts[u_idx].wanted.is_some_and(|i| s.opts[u_idx].def.choices[i].text == "off")
    {
        set_opt(s, u_idx, None, files);
    }
    let upscaler_is_off = s
        .opts
        .iter()
        .find(|x| x.def.key == "upscaler")
        .is_some_and(|x| x.wanted.is_some_and(|i| x.def.choices[i].text == "off"));
    let fg_is_on = s
        .opts
        .iter()
        .find(|x| x.def.key == "frame_generation")
        .is_some_and(|x| x.wanted.is_some_and(|i| x.def.choices[i].text != "off"));
    if let Some(note) = fg_needs_upscaler_note(def.key, pick_text, upscaler_is_off, fg_is_on) {
        s.menu.note = Some(note.to_owned());
    } else if let Some(note) = series_s_native_clamped_note(
        def.key,
        pick_text,
        crate::console::current() == crate::console::Console::SeriesS,
    ) {
        s.menu.note = Some(note.to_owned());
    }

    let menu_open = s.menu.open;
    let takes_effect = s.opts[o].when(s.live);
    let when = match takes_effect {
        w @ (When::Now | When::Reset) if !def.target.in_block() => {
            if give_or_rest(s, o, super::upscaler_rest(), Instant::now()) {
                "at the title's frame reset, which Xiaohu asks for once the row is left alone or the menu closed"
            } else if w == When::Now {
                "at once, by Xiaohu"
            } else {
                "at the title's frame reset, which Xiaohu asks for"
            }
            .to_owned()
        }
        w @ (When::Now | When::Reset) => {
            s.opts[o].queued = Some(to);
            if w == When::Reset && menu_open {
                s.menu.reset_hold_until = Some(Instant::now() + super::RESET_DEBOUNCE);
            }
            QUEUED.store(true, std::sync::atomic::Ordering::Release);
            if w == When::Now {
                "at once"
            } else {
                "at once, by the title's frame reset"
            }
            .to_owned()
        }
        When::Start(why) => format!("at the next start ({why})"),
    };
    let when_short = match takes_effect {
        When::Now | When::Reset => "now",
        When::Start(_) => "next start",
    };
    let now_text = s.opts[o].text(to);
    tracing::info!(
        "in effect: changed: key={}; was={}; now={}; source=F1 menu; when={}",
        def.key,
        was,
        now_text,
        when_short
    );
    println!(
        "settings       menu: {} {} -> {}, {when}; {saved}",
        def.key,
        was,
        now_text
    );
    if def.key == "vignette" || (def.key == "screen_gradient" && to.is_none()) {
        follow_legacy_screen_gradient(s);
    }
}

fn change_extra(s: &mut State, idx: usize, to: usize) {
    set_extra(s, idx, to, Files::Write);
}

fn set_extra(s: &mut State, idx: usize, to: usize, files: Files) {
    let ex = &mut s.extras[idx];
    let to = to.min(ex.def.choices.len() - 1);
    let def = ex.def;
    let was_val = def.choices.get(ex.wanted).map_or("default", |c| c.0);
    let (ini_val, victory_val, _) = def.choices[to];
    ex.wanted = to;
    ex.source = super::Source::F1Menu;
    if def.live {
        ex.running = to;
        apply_extra(def, to);
    }
    tracing::info!(
        "in effect: changed: key={}; was={}; now={}; source=F1 menu; when={}",
        def.key,
        was_val,
        ini_val,
        if def.live { "now" } else { "next start" }
    );
    s.file.set_in_section(def.key, ini_val, "xiaohu");
    if files == Files::Leave {
        println!("settings       menu: {}={ini_val}; written with the other rows", def.key);
        return;
    }
    let _ = super::save_file(&s.path, &mut s.file);
    match super::sync_victory_for_extra(def, victory_val) {
        Ok(p) => {
            println!(
                "settings       menu: {}={} -> {} (synced {})",
                def.key,
                ini_val,
                def.victory_var,
                p.display()
            );
        }
        Err(e) => {
            println!(
                "settings       menu: {}={} (settings.ini saved; victory-settings.txt: {e})",
                def.key, ini_val
            );
        }
    }
}

fn setting_label(def: &xiaohu_game::settings::Setting) -> &str {
    let key = format!("setting.{}.label", def.key);
    xiaohu_core::i18n::lookup(&key).unwrap_or(def.label)
}

fn setting_about(def: &xiaohu_game::settings::Setting) -> &str {
    let key = format!("setting.{}.about", def.key);
    xiaohu_core::i18n::lookup(&key).unwrap_or(def.about)
}

fn extra_label(def: &super::ExtraDef) -> &str {
    xiaohu_core::i18n::lookup(def.label_key).unwrap_or(def.label_fallback)
}

fn extra_about(def: &super::ExtraDef) -> &str {
    xiaohu_core::i18n::lookup(def.about_key).unwrap_or(def.about_fallback)
}

fn format_locale(key: &str, fallback: &str, args: &[&dyn std::fmt::Display]) -> String {
    if xiaohu_core::i18n::lookup(key).is_some() {
        return xiaohu_core::i18n::format(key, args);
    }
    let mut out = fallback.to_owned();
    for (idx, val) in args.iter().enumerate() {
        out = out.replace(&format!("{{{idx}}}"), &val.to_string());
    }
    out
}

fn restart_tag() -> String {
    xiaohu_core::i18n::lookup("menu.restart.tag")
        .unwrap_or("(restart to apply)")
        .to_owned()
}

fn restart_legend() -> String {
    xiaohu_core::i18n::lookup("menu.restart.legend")
        .unwrap_or("* takes effect after a restart")
        .to_owned()
}

fn pending_restart_top_label(count: usize) -> String {
    if count == 1 {
        xiaohu_core::i18n::lookup("menu.restart.top_one")
            .unwrap_or("Save & Restart now (1 change)")
            .to_owned()
    } else {
        format_locale(
            "menu.restart.top_many",
            "Save & Restart now ({0} changes)",
            &[&count],
        )
    }
}

fn format_pending_about(about: &str, in_effect: &str, saved: &str) -> String {
    let lead = format_locale(
        "menu.restart.now_after",
        "Now: {0}. After a restart: {1}.",
        &[&in_effect, &saved],
    );
    format!("{lead} {about}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingRestart {
    key: &'static str,
    label: String,
    in_effect_canonical: String,
    saved_canonical: String,
}

/// Collects every restart-only setting whose saved value currently differs from
/// the value in effect in this run, in deterministic menu order.
fn pending_restarts(s: &State) -> Vec<PendingRestart> {
    let mut out = Vec::new();
    let mut seen_opts = vec![false; s.opts.len()];
    let mut seen_extras = vec![false; s.extras.len()];

    let push_opt = |o: usize, out: &mut Vec<PendingRestart>| {
        let opt = &s.opts[o];
        if opt.pending_restart(s.live) {
            out.push(PendingRestart {
                key: opt.def.key,
                label: setting_label(opt.def).to_owned(),
                in_effect_canonical: opt.in_effect_canonical(),
                saved_canonical: opt.saved_canonical(),
            });
        }
    };
    let push_extra = |ex_i: usize, out: &mut Vec<PendingRestart>| {
        let ex = &s.extras[ex_i];
        if ex.pending_restart() {
            out.push(PendingRestart {
                key: ex.def.key,
                label: extra_label(ex.def).to_owned(),
                in_effect_canonical: ex.in_effect_canonical().to_owned(),
                saved_canonical: ex.saved_canonical().to_owned(),
            });
        }
    };

    for &item in PAGE0_LAYOUT.iter().chain(PAD_LAYOUT) {
        match item {
            Page0Item::Opt(key) => {
                if let Some(o) = find_opt(s, key)
                    && !seen_opts[o]
                {
                    seen_opts[o] = true;
                    push_opt(o, &mut out);
                }
            }
            Page0Item::Extra(key) => {
                if let Some(ex_i) = find_extra(s, key)
                    && !seen_extras[ex_i]
                {
                    seen_extras[ex_i] = true;
                    push_extra(ex_i, &mut out);
                }
            }
            Page0Item::Section(_) | Page0Item::Action(_) => {}
        }
    }
    for (o, seen) in seen_opts.into_iter().enumerate() {
        if !seen {
            push_opt(o, &mut out);
        }
    }
    for (ex_i, seen) in seen_extras.into_iter().enumerate() {
        if !seen {
            push_extra(ex_i, &mut out);
        }
    }
    out
}

/// Formats the structured log line emitted when closing the menu with pending
/// restart-only changes. Preserves the exact prefix `settings: pending until restart:`.
fn format_pending_log_line(pending: &[PendingRestart]) -> Option<String> {
    if pending.is_empty() {
        return None;
    }
    let items: Vec<String> = pending
        .iter()
        .map(|p| {
            format!(
                "{}={} (in effect: {})",
                p.key, p.saved_canonical, p.in_effect_canonical
            )
        })
        .collect();
    Some(format!("settings: pending until restart: {}", items.join(", ")))
}

/// Formats the short localized on-screen notice shown when closing the menu
/// with one or more pending restart-only changes.
fn format_pending_notice(pending: &[PendingRestart]) -> Option<String> {
    if pending.is_empty() {
        return None;
    }
    const MAX_NAMES: usize = 3;
    let list = if pending.len() <= MAX_NAMES {
        pending
            .iter()
            .map(|p| p.label.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        let head = pending[..MAX_NAMES]
            .iter()
            .map(|p| p.label.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let extra = pending.len() - MAX_NAMES;
        let more = format_locale("menu.restart.more", "+{0} more", &[&extra]);
        format!("{head} ({more})")
    };
    Some(format_locale(
        "menu.restart.notice",
        "Restart the game to apply: {0} (F1, then Save & Restart)",
        &[&list],
    ))
}

pub(super) fn section_fallback(key: &str) -> &str {
    match key {
        "menu.section.visual" => "VISUAL / UPSCALING",
        "menu.section.framegen" => "FRAME GEN / PERFORMANCE",
        "menu.section.display" => "DISPLAY / OVERLAYS",
        "menu.section.controls" => "CONTROLS / INPUT",
        "menu.section.actions" => "ACTIONS",
        "menu.section.pad_sticks" => "STICKS AND TRIGGERS",
        "menu.section.pad_feel" => "VIBRATION",
        "menu.section.playstation" => "PLAYSTATION CONTROLLER",
        "menu.section.pad_buttons" => "BUTTONS",
        _ => key,
    }
}

fn section_title(key: &str) -> &str {
    xiaohu_core::i18n::lookup(key).unwrap_or_else(|| section_fallback(key))
}

fn section_icon(key: &str) -> MenuIcon {
    match key {
        "menu.section.visual" => MenuIcon::Monitor,
        "menu.section.framegen" => MenuIcon::Bolt,
        "menu.section.display" => MenuIcon::Fullscreen,
        "menu.section.controls" => MenuIcon::Mouse,
        "menu.section.actions" => MenuIcon::StarGear,
        "menu.section.pad_sticks" | "menu.section.playstation" => MenuIcon::Gamepad,
        "menu.section.pad_feel" => MenuIcon::Wave,
        _ => MenuIcon::KeyList,
    }
}

fn opt_icon(key: &str, target: Target) -> MenuIcon {
    match key {
        "upscaler" => MenuIcon::Monitor,
        "upscaler_mode" => MenuIcon::Eye,
        "upscaler_stabilise" | "reflection_calm" | "dlss_nr" => MenuIcon::Spark,
        "upscaler_sharpening" => MenuIcon::Spark,
        "resolution" => MenuIcon::Monitor,
        "exposure" => MenuIcon::Spark,
        "texture_detail" => MenuIcon::Layers,
        "aniso_16" => MenuIcon::Layers,
        "frame_generation" => MenuIcon::Layers,
        "mfg_unlocker" => MenuIcon::Bolt,
        "frame_generator" => MenuIcon::StarGear,
        "reflex" => MenuIcon::Wave,
        "antilag2" => MenuIcon::Wave,
        "frame_warp" => MenuIcon::Wave,
        "frame_rate" => MenuIcon::Gauge,
        "first_person" | "view_menu" => MenuIcon::Eye,
        "weather" => MenuIcon::Sun,
        "language" => MenuIcon::Globe,
        "nvapi_cvv" => MenuIcon::Bolt,
        "vsync" => MenuIcon::Monitor,
        _ => match target {
            Target::OutputSize { .. } => MenuIcon::Monitor,
            Target::Upscaler | Target::UpscalerScale => MenuIcon::Eye,
            Target::FrameGeneration | Target::FrameGenerator => MenuIcon::Layers,
            Target::MfgUnlocker => MenuIcon::Bolt,
            Target::Reflex | Target::AntiLag2 | Target::FrameWarp => MenuIcon::Wave,
            Target::Language => MenuIcon::Globe,
            _ => MenuIcon::KeyList,
        },
    }
}

fn extra_icon(key: &str) -> MenuIcon {
    match key {
        "dlss_preset" => MenuIcon::Cube,
        "ray_tracing" | "dlss_rr_shadows" | "steady_shadows" | "room_light" => MenuIcon::Sun,
        "reflection_rays" => MenuIcon::Spark,
        "even_frames" | "fg_by_load" | "adaptive_frame" | "neural_forecast" => MenuIcon::Wave,
        "skip_hidden" | "phone_photos" => MenuIcon::Eye,
        "tune_pc" => MenuIcon::StarGear,
        "graphics_preset" | "steady_fps" | "fast_detail" | "road_ahead" | "console_pace" => MenuIcon::Gauge,
        "skip_intro" | "load_tip" | "saved_place" => MenuIcon::Bolt,
        "fresh_autosave" => MenuIcon::Export,
        "hdr" | "hdr_peak" | "hdr_paper_white" => MenuIcon::Spark,
        "display_mode" => MenuIcon::Fullscreen,
        "fps_pill" => MenuIcon::FpsBadge,
        "perf_panel" => MenuIcon::Bars,
        "mnk_mode" | "mnk_preset" => MenuIcon::Keyboard,
        "pad_vibration" | "xbox_triggers" => MenuIcon::Wave,
        "ds_light" => MenuIcon::Sun,
        "ds5_icons" | "ds5_triggers" | "ds_trigger_strength" | "ps_input" => MenuIcon::Gamepad,
        key if key.starts_with("pad_") => MenuIcon::Gamepad,
        _ => MenuIcon::KeyList,
    }
}

fn action_icon(a: Action) -> MenuIcon {
    match a {
        Action::RestoreLegacyPreset => MenuIcon::Gauge,
        Action::ControlsEditor => MenuIcon::Keyboard,
        Action::PadBindingsEditor => MenuIcon::Gamepad,
        Action::SaveAndRestart => MenuIcon::Restart,
        Action::ExitGame => MenuIcon::Power,
        Action::PreloadShaders => MenuIcon::Bolt,
        Action::ResetDefaults => MenuIcon::Reset,
        Action::AutosaveNow => MenuIcon::Export,
        Action::ExportSave => MenuIcon::Export,
        Action::ImportSave => MenuIcon::Import,
        Action::RecordReflections => MenuIcon::Eye,
        Action::Close => MenuIcon::Close,
    }
}

fn action_label(a: Action) -> &'static str {
    match a {
        Action::RestoreLegacyPreset => xiaohu_core::i18n::lookup("look.preset.performance.restore")
            .unwrap_or("Restore previous"),
        Action::ControlsEditor => "Keybinds & M&K Controls",
        Action::PadBindingsEditor => {
            xiaohu_core::i18n::lookup("pad_bind.menu.label").unwrap_or("Controller Bindings")
        }
        Action::SaveAndRestart => xiaohu_core::i18n::lookup("menu.action.save_restart")
            .unwrap_or("Save & Restart"),
        Action::ExitGame => "Exit Game",
        Action::PreloadShaders => "Preload Shaders",
        Action::ResetDefaults => "Reset to Defaults",
        Action::AutosaveNow => xiaohu_core::i18n::lookup("menu.action.autosave_now")
            .unwrap_or("Autosave Now (F3)"),
        Action::ExportSave => xiaohu_core::i18n::lookup("menu.action.export_save")
            .unwrap_or("Export Save"),
        Action::ImportSave => xiaohu_core::i18n::lookup("menu.action.import_save")
            .unwrap_or("Import Save"),
        Action::RecordReflections => xiaohu_core::i18n::lookup("menu.action.record_reflections")
            .unwrap_or("Record Reflections"),
        Action::Close => xiaohu_core::i18n::lookup("menu.action.close").unwrap_or("Close Menu"),
    }
}

fn action_badge(a: Action, confirming: bool) -> &'static str {
    if confirming {
        return "Press Again";
    }
    match a {
        Action::RestoreLegacyPreset => "Enter",
        Action::ControlsEditor => "Enter Opens",
        Action::PadBindingsEditor => {
            if !crate::modules::gameinput::bindings::switched_off() {
                xiaohu_core::i18n::lookup("pad_bind.menu.badge_on").unwrap_or("Enter Opens")
            } else {
                xiaohu_core::i18n::lookup("pad_bind.menu.badge_off").unwrap_or("Off (Enter)")
            }
        }
        Action::SaveAndRestart => "Enter Restarts",
        Action::ExitGame => "Enter Exits",
        Action::PreloadShaders => "Enter Runs",
        Action::ResetDefaults => "Enter Resets",
        Action::AutosaveNow => "Enter Saves",
        Action::ExportSave => "Enter Exports",
        Action::ImportSave => "Enter Opens",
        Action::RecordReflections => "Enter Records",
        Action::Close => "Enter Closes",
    }
}

fn action_about(a: Action) -> String {
    let brand = xiaohu_core::version::brand();
    match a {
        Action::RestoreLegacyPreset => "Restore the upscaling and texture detail choices saved by the older Performance preset.".to_owned(),
        Action::ControlsEditor => "Live M&K controls editor: profile (Modern/Classic/Custom), sensitivity, keyboard driving, vehicle auto-center, ADS sens, and press-a-key rebinding.".to_owned(),
        Action::PadBindingsEditor => xiaohu_core::i18n::text("pad_bind.menu.about").to_owned(),
        Action::SaveAndRestart => "Saves all changes, closes cleanly (flushing saves & shader blobs), and relaunches Xiaohu.".to_owned(),
        Action::ExitGame => "Closes the game cleanly to desktop without restarting (flushes saves & pipeline cache). Press Enter/A twice.".to_owned(),
        Action::PreloadShaders => format!(
            "Saves, closes cleanly, and runs {brand} shader/pipeline preload before restarting the game. Press Enter/A twice."
        ),
        Action::ResetDefaults => xiaohu_core::i18n::text("menu.reset.about").to_owned(),
        Action::AutosaveNow => xiaohu_core::i18n::text("autosave.now_about").to_owned(),
        Action::ExportSave => "Creates a timestamped .zip of your save in Saves beside the game exe (excludes local profile settings).".to_owned(),
        Action::RecordReflections => "Records what the reflections are made of, to find a flicker: closes the menu, 30 frames while you stand still, then 60 while you turn the camera slowly. Notices say when. Up to 3 GB, into the folder the last notice names.".to_owned(),
        Action::ImportSave => "Pick a save .zip or folder from Saves; backs up your current save first and stages the import for next start.".to_owned(),
        Action::Close => format!("Close the {brand} glass settings overlay and return to the game."),
    }
}

fn brand_header() -> String {
    format!("XIAOHU {}", xiaohu_core::version::vtag())
}

/// Splits a localized header title (e.g. `"XIAOHU // SETTINGS"`) into `(brand, title)`,
/// appending the current Xiaohu version to the `"XIAOHU"` brand label.
fn split_title(raw: &str, fallback_title: &str) -> (String, String) {
    if let Some((l, r)) = raw.split_once("//") {
        let left = l.trim();
        let brand = if left.eq_ignore_ascii_case("XIAOHU") {
            brand_header()
        } else {
            left.to_owned()
        };
        (brand, r.trim().to_owned())
    } else {
        (brand_header(), fallback_title.to_owned())
    }
}

/// Returns which of the 5 Page-0 sections (`0..=4`) owns `selected_flat`.
fn active_section_index_display(entries: &[DisplayEntry], selected_flat: usize) -> usize {
    let mut section = 0usize;
    let mut seen_any = false;
    for (i, entry) in entries.iter().enumerate() {
        if i > selected_flat {
            break;
        }
        if matches!(entry, DisplayEntry::Regular(Entry::Section(_))) {
            if seen_any {
                section += 1;
            }
            seen_any = true;
        }
    }
    section.min(4)
}

fn page_tabs_for_menu(page: usize) -> Vec<PageTab> {
    vec![
        PageTab {
            icon: MenuIcon::Monitor,
            label: xiaohu_core::i18n::lookup("menu.page.xiaohu")
                .unwrap_or("Xiaohu")
                .to_owned(),
            active: page == 0,
        },
        // In the order of `PAGE_ORDER`.
        PageTab {
            icon: MenuIcon::Gamepad,
            label: xiaohu_core::i18n::text("menu.page.controller").to_owned(),
            active: page == PAGE_PAD,
        },
        PageTab {
            icon: MenuIcon::Eye,
            label: xiaohu_core::i18n::text("menu.page.picture").to_owned(),
            active: page == 1,
        },
        PageTab {
            icon: MenuIcon::KeyList,
            label: xiaohu_core::i18n::text("menu.page.untested").to_owned(),
            active: page == 2,
        },
    ]
}

fn sidebar_tabs_for_page(page: usize, active_section: usize) -> Vec<SidebarTab> {
    if page != 0 {
        // The other pages need no way from section to section (the controller's
        // fit on the screen at once); their tabs are in the bar at the top, so
        // drop the sidebar and give its width to the setting rows.
        return Vec::new();
    }
    vec![
        SidebarTab {
            icon: MenuIcon::Monitor,
            line1: "Visual /".to_owned(),
            line2: Some("Upscaling".to_owned()),
            active: active_section == 0,
        },
        SidebarTab {
            icon: MenuIcon::Gauge,
            line1: "Frame Gen /".to_owned(),
            line2: Some("Performance".to_owned()),
            active: active_section == 1,
        },
        SidebarTab {
            icon: MenuIcon::Fullscreen,
            line1: "Display /".to_owned(),
            line2: Some("Overlays".to_owned()),
            active: active_section == 2,
        },
        SidebarTab {
            icon: MenuIcon::Mouse,
            line1: "Controls /".to_owned(),
            line2: Some("Input".to_owned()),
            active: active_section == 3,
        },
        SidebarTab {
            icon: MenuIcon::StarGear,
            line1: "Actions".to_owned(),
            line2: None,
            active: active_section == 4,
        },
    ]
}

fn build_import_picker_view(s: &State, picker: &ImportPicker) -> MenuView {
    let raw_title = xiaohu_core::i18n::lookup("menu.import.title").unwrap_or("XIAOHU // IMPORT SAVE");
    let (brand, title) = split_title(raw_title, "IMPORT SAVE");

    let back_row = picker.items.len();
    let total = back_row + 1;

    let mut rows = Vec::with_capacity(VISIBLE);
    rows.push(MenuRow::Section {
        icon: MenuIcon::Import,
        title: "SELECT SAVE ARCHIVE (NEWEST FIRST)".to_owned(),
    });
    if picker.items.is_empty() {
        rows.push(MenuRow::Item {
            icon: MenuIcon::KeyList,
            label: xiaohu_core::i18n::lookup("menu.import.empty")
                .unwrap_or("No save .zip found yet in Saves folder.")
                .to_owned(),
            restart_only: false,
            selected: false,
            control: RowControl::Choice {
                value: "Empty".to_owned(),
                live: false,
                amber_dot: false,
                pending_tag: None,
            },
        });
    }
    let slots = picker.slots();
    for slot in 0..slots {
        let idx = picker.top + slot;
        if idx >= total {
            break;
        }
        let selected = idx == picker.cursor;
        let is_back = idx == back_row;
        let label = if is_back {
            xiaohu_core::i18n::lookup("menu.import.back")
                .unwrap_or("Back to settings")
                .to_owned()
        } else {
            picker.items[idx].clone()
        };
        let confirming = !is_back && picker.confirm == Some(idx);
        let badge = if is_back {
            "Enter Returns"
        } else if confirming {
            "Press Again"
        } else {
            "Enter Imports"
        };
        rows.push(MenuRow::Item {
            icon: if is_back { MenuIcon::Close } else { MenuIcon::Import },
            label,
            restart_only: false,
            selected,
            control: RowControl::Action {
                badge: badge.to_owned(),
                confirming,
            },
        });
    }

    let info_text = s.menu.note.clone().unwrap_or_else(|| {
        "Select a save archive from Saves. Your current save is backed up before staging into import-pending for next start."
            .to_owned()
    });
    let info_amber = picker.confirm.is_some() || s.menu.note.is_some();

    MenuView {
        brand,
        title,
        close_keys: "ESC / B".to_owned(),
        close_label: "BACK".to_owned(),
        page_badge: Some("SAVES".to_owned()),
        playtime: playtime_line(),
        page_tabs: Vec::new(),
        prev_page_hint: None,
        next_page_hint: None,
        next_page_alt_hint: None,
        current_index: picker.cursor + 1,
        total_items: total,
        tabs: Vec::new(),
        rows,
        scroll_top: picker.top,
        visible_rows: slots.max(1),
        total_rows: total,
        info_text,
        info_amber,
        footer_move: ("UP/DOWN".to_owned(), "PICK".to_owned()),
        footer_change: ("ESC / B".to_owned(), "BACK".to_owned()),
        footer_page: None,
        footer_restart: None,
        footer_apply: ("Enter".to_owned(), "ENTER".to_owned(), "IMPORT".to_owned()),
        footer_close: ("F1".to_owned(), "CLOSE".to_owned()),
        restart_legend: None,
    }
}

fn build_controls_editor_view(s: &State, ed: &ControlsEditor) -> MenuView {
    use crate::modules::gameinput::mouse;

    let ctrl_count = mouse::CONTROLS.len();
    let reset_row = CTRL_OPT_ROWS + ctrl_count;
    let back_row = reset_row + 1;
    let total = back_row + 1;
    let slots = VISIBLE.saturating_sub(1);

    let mut rows = Vec::with_capacity(VISIBLE);
    let controls_file_label = mouse::controls_path()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "controls.ini".to_owned());
    rows.push(MenuRow::Section {
        icon: MenuIcon::Keyboard,
        title: format!("MOUSE & KEYBOARD CONTROLS ({controls_file_label})"),
    });

    for slot in 0..slots {
        let idx = ed.top + slot;
        if idx >= total {
            break;
        }
        let selected = idx == ed.cursor;
        let (icon, label, control) = match idx {
            0 => (
                MenuIcon::Keyboard,
                xiaohu_core::i18n::text("controls.profile.label").to_owned(),
                RowControl::Choice {
                    value: control_profile_label(mouse::profile()).to_owned(),
                    live: true,
                    amber_dot: false,
                    pending_tag: None,
                },
            ),
            1 => (
                MenuIcon::Mouse,
                xiaohu_core::i18n::text("controls.sensitivity.label").to_owned(),
                RowControl::Choice {
                    value: format!("{:.3}", mouse::saved_sensitivity()),
                    live: true,
                    amber_dot: false,
                    pending_tag: None,
                },
            ),
            2 => {
                let on = mouse::look_invert_y();
                (
                    MenuIcon::Mouse,
                    xiaohu_core::i18n::text("controls.invert_y.label").to_owned(),
                    RowControl::Toggle {
                        on,
                        state_label: control_on_off_label(on).to_owned(),
                        live: true,
                        amber_dot: false,
                        pending_tag: None,
                    },
                )
            }
            3 => {
                let on = mouse::wheel_invert();
                (
                    MenuIcon::Mouse,
                    xiaohu_core::i18n::text("controls.invert_wheel.label").to_owned(),
                    RowControl::Toggle {
                        on,
                        state_label: control_on_off_label(on).to_owned(),
                        live: true,
                        amber_dot: false,
                        pending_tag: None,
                    },
                )
            }
            4 => (
                MenuIcon::Eye,
                xiaohu_core::i18n::text("controls.vehicle_auto_center.label").to_owned(),
                RowControl::Choice {
                    value: match mouse::vehicle_auto_center_mode() {
                        mouse::AutoCenterMode::On => control_on_off_label(true).to_owned(),
                        mouse::AutoCenterMode::Auto => {
                            xiaohu_core::i18n::text("controls.auto_1_5s").to_owned()
                        }
                        mouse::AutoCenterMode::Off => control_on_off_label(false).to_owned(),
                    },
                    live: true,
                    amber_dot: false,
                    pending_tag: None,
                },
            ),
            5 => {
                let on = mouse::keyboard_driving_wanted();
                (
                    MenuIcon::Keyboard,
                    xiaohu_core::i18n::text("controls.keyboard_driving.label").to_owned(),
                    RowControl::Toggle {
                        on,
                        state_label: control_on_off_label(on).to_owned(),
                        // Never pending a restart: it applies at once, or this build does not have it.
                        live: true,
                        amber_dot: false,
                        pending_tag: None,
                    },
                )
            }
            6 => {
                let on = mouse::lmb_melee();
                (
                    MenuIcon::Mouse,
                    "Unarmed LMB melee".to_owned(),
                    RowControl::Toggle {
                        on,
                        state_label: if on { "On" } else { "Off" }.to_owned(),
                        live: true,
                        amber_dot: false,
                        pending_tag: None,
                    },
                )
            }
            7 => (
                MenuIcon::Mouse,
                "ADS sensitivity scale".to_owned(),
                RowControl::Choice {
                    value: format!("{:.2}x", mouse::ads_sensitivity()),
                    live: true,
                    amber_dot: false,
                    pending_tag: None,
                },
            ),
            8 => {
                let on = mouse::driving_rmb_lb();
                (
                    MenuIcon::Mouse,
                    "Driving RMB -> LB".to_owned(),
                    RowControl::Toggle {
                        on,
                        state_label: if on { "On" } else { "Off" }.to_owned(),
                        live: true,
                        amber_dot: false,
                        pending_tag: None,
                    },
                )
            }
            9 => (
                MenuIcon::Mouse,
                "Mouse stick curve".to_owned(),
                RowControl::Choice {
                    value: mouse::mouse_look_mode().label().to_owned(),
                    live: true,
                    amber_dot: false,
                    pending_tag: None,
                },
            ),
            10 => {
                let on = mouse::radial_wheel_cursor();
                (
                    MenuIcon::Mouse,
                    "Radial wheel cursor".to_owned(),
                    RowControl::Toggle {
                        on,
                        state_label: if on { "On" } else { "Off" }.to_owned(),
                        live: true,
                        amber_dot: false,
                        pending_tag: None,
                    },
                )
            }
            11 => (
                MenuIcon::Mouse,
                "Scroll wheel mode".to_owned(),
                RowControl::Choice {
                    value: mouse::wheel_mode().label().to_owned(),
                    live: true,
                    amber_dot: false,
                    pending_tag: None,
                },
            ),
            12 => (
                MenuIcon::Keyboard,
                "Map/menu key speed".to_owned(),
                RowControl::Choice {
                    value: format!("{:.2}x", mouse::menu_stick_scale()),
                    live: true,
                    amber_dot: false,
                    pending_tag: None,
                },
            ),
            r if r >= CTRL_OPT_ROWS && r < reset_row => {
                let ctrl_idx = r - CTRL_OPT_ROWS;
                let meta = &mouse::CONTROLS[ctrl_idx];
                let val = if ed.capturing == Some(ctrl_idx) {
                    xiaohu_core::i18n::text("controls.press_key").to_owned()
                } else {
                    let bound = mouse::format_binding(meta.key);
                    if bound == "(unbound)" {
                        xiaohu_core::i18n::text("controls.unbound").to_owned()
                    } else {
                        bound
                    }
                };
                (
                    MenuIcon::KeyList,
                    control_bind_label(meta.key, meta.label).to_owned(),
                    RowControl::Choice {
                        value: val,
                        live: true,
                        amber_dot: ed.capturing == Some(ctrl_idx),
                        pending_tag: None,
                    },
                )
            }
            r if r == reset_row => (
                MenuIcon::Reset,
                "Reset M&K Defaults".to_owned(),
                RowControl::Action {
                    badge: if ed.confirm_reset {
                        "Press Again".to_owned()
                    } else {
                        "Enter Resets".to_owned()
                    },
                    confirming: ed.confirm_reset,
                },
            ),
            _ => (
                MenuIcon::Close,
                "Back to Settings".to_owned(),
                RowControl::Action {
                    badge: "Enter Returns".to_owned(),
                    confirming: false,
                },
            ),
        };
        rows.push(MenuRow::Item {
            icon,
            label,
            restart_only: false,
            selected,
            control,
        });
    }

    let info_text = s.menu.note.clone().unwrap_or_else(|| match ed.cursor {
        0 => "Switch between Suggested (default; an alternative layout many players prefer), Modern PC, Classic PC, or Custom. Switching away from Custom backs it up to controls.custom.bak.ini.".to_owned(),
        1 => {
            let [less, more] = mouse::sensitivity_keys();
            format!("Adjust mouse look sensitivity live (also '{less}' / '{more}' in-game). Saved atomically.")
        }
        2 => "Invert vertical mouse look on both direct 1:1 camera and right-stick fallback.".to_owned(),
        3 => "Reverse scroll wheel direction for weapon / radio cycling.".to_owned(),
        4 => "Vehicle follow camera auto-center: On (stock), Auto (1.5 s hold after mouse move), or Off. F8 cycles live.".to_owned(),
        5 => format!(
            "Driver seat: {} / {} gas & brake, Shift/Ctrl lean, Space handbrake (yields to Auto Drive in cinematic cam), LMB car fire. F5 overrides.",
            mouse::format_binding("move_up"),
            mouse::format_binding("move_down")
        ),
        6 => "On foot and unarmed, Left Mouse Button also presses X (melee).".to_owned(),
        7 => "Sensitivity multiplier while aiming a weapon on foot (1.00x = unchanged).".to_owned(),
        8 => "While driving with Keyboard driving on (and radial wheel closed), Right Mouse Button presses LB (vehicle aim).".to_owned(),
        9 => "Emulated right-stick look curve (when direct camera is off or inactive): Default velocity filter or Smooth EMA with deadzone floor.".to_owned(),
        10 => "Hold mouse position on the weapon/radio radial wheel using a persistent virtual cursor instead of centering after idle.".to_owned(),
        11 => "Mouse wheel action: D-pad Left/Right on foot (Default), or LT/RT variant cycling inside the radial wheel (Suggested).".to_owned(),
        12 => "Scale the walk keys' left-stick speed on the world map and in menus (0.50x in Suggested, 1.00x full speed in Default).".to_owned(),
        r if r >= CTRL_OPT_ROWS && r < reset_row => {
            let meta = &mouse::CONTROLS[r - CTRL_OPT_ROWS];
            let about = control_bind_about(meta.key, meta.about);
            let hint = xiaohu_core::i18n::text("controls.effect.rebind");
            format!("{about} {hint}")
        }
        r if r == reset_row => "Reset all M&K keybinds and options back to the defaults (Suggested preset).".to_owned(),
        _ => "Return to main Xiaohu settings menu.".to_owned(),
    });
    let info_amber = ed.capturing.is_some() || ed.confirm_reset || s.menu.note.is_some();
    let keys = editor_keys(current_prompt_style(s.menu.last_input));

    MenuView {
        brand: brand_header(),
        title: "CONTROLS".to_owned(),
        close_keys: "ESC / B".to_owned(),
        close_label: "BACK".to_owned(),
        page_badge: Some("M&K".to_owned()),
        playtime: playtime_line(),
        page_tabs: Vec::new(),
        prev_page_hint: None,
        next_page_hint: None,
        next_page_alt_hint: None,
        current_index: ed.cursor + 1,
        total_items: total,
        tabs: Vec::new(),
        rows,
        scroll_top: ed.top,
        visible_rows: slots.max(1),
        total_rows: total,
        info_text,
        info_amber,
        footer_move: (keys.pick.to_owned(), "MOVE".to_owned()),
        footer_change: (keys.change.to_owned(), "CHANGE / CLEAR".to_owned()),
        footer_page: None,
        footer_restart: None,
        footer_apply: (keys.enter.0.to_owned(), keys.enter.1.to_owned(), "REBIND".to_owned()),
        footer_close: (keys.back.to_owned(), "BACK".to_owned()),
        restart_legend: None,
    }
}

/// The keys or buttons the binding editors' footer names.
struct EditorKeys {
    pick: &'static str,
    change: &'static str,
    enter: (&'static str, &'static str),
    back: &'static str,
}

/// Those of the device in use; without [`pad_in_editors`] the keyboard's, as
/// the pad's cannot clear then.
fn editor_keys(style: MenuPromptStyle) -> EditorKeys {
    match style {
        MenuPromptStyle::Xbox if pad_in_editors() => {
            EditorKeys { pick: "D-PAD", change: "L/R / X", enter: ("A", ""), back: "B" }
        }
        MenuPromptStyle::PlayStation if pad_in_editors() => {
            EditorKeys { pick: "D-PAD", change: "L/R / Square", enter: ("Cross", ""), back: "Circle" }
        }
        _ => EditorKeys { pick: "UP/DOWN", change: "L/R / DEL", enter: ("Enter", "ENTER"), back: "ESC" },
    }
}

fn build_pad_bindings_editor_view(s: &State, ed: &PadBindingsEditor) -> MenuView {
    use crate::modules::gameinput::bindings::{self, TargetAction};

    let single_end = 1 + bindings::BUTTON_COUNT;
    let chords = bindings::create_chord_buttons();
    let reset_row = single_end + chords.len();
    let total = pad_bindings_editor_rows();
    let slots = VISIBLE.saturating_sub(1);

    let mut rows = Vec::with_capacity(VISIBLE);
    rows.push(MenuRow::Section {
        icon: MenuIcon::Gamepad,
        title: xiaohu_core::i18n::text("pad_bind.menu.header").to_owned(),
    });

    for slot in 0..slots {
        let idx = ed.top + slot;
        if idx >= total {
            break;
        }
        let selected = idx == ed.cursor;
        let (icon, label, control) = if idx == 0 {
            (
                MenuIcon::Gamepad,
                xiaohu_core::i18n::text("pad_bind.menu.find_label").to_owned(),
                RowControl::Action {
                    badge: if ed.finding {
                        xiaohu_core::i18n::text("pad_bind.menu.find_listening").to_owned()
                    } else {
                        xiaohu_core::i18n::text("pad_bind.menu.find_badge").to_owned()
                    },
                    confirming: ed.finding,
                },
            )
        } else if idx < single_end {
            let btn_idx = idx - 1;
            let action = bindings::action_for_button(btn_idx);
            (
                MenuIcon::Gamepad,
                pad_button_label(btn_idx).to_owned(),
                RowControl::Choice {
                    value: action.display_label(),
                    live: !bindings::switched_off(),
                    amber_dot: action != TargetAction::Default,
                    pending_tag: None,
                },
            )
        } else if idx < reset_row {
            let btn_idx = chords[idx - single_end];
            let action = bindings::action_for_create_chord(btn_idx);
            (
                MenuIcon::Gamepad,
                pad_chord_row_label(btn_idx),
                RowControl::Choice {
                    value: action.display_label(),
                    live: !bindings::switched_off(),
                    amber_dot: action != TargetAction::Default,
                    pending_tag: None,
                },
            )
        } else if idx == reset_row {
            (
                MenuIcon::Reset,
                xiaohu_core::i18n::text("pad_bind.menu.reset_label").to_owned(),
                RowControl::Action {
                    badge: if ed.confirm_reset {
                        "Press Again".to_owned()
                    } else {
                        xiaohu_core::i18n::text("pad_bind.menu.reset_badge").to_owned()
                    },
                    confirming: ed.confirm_reset,
                },
            )
        } else {
            (
                MenuIcon::Close,
                xiaohu_core::i18n::text("pad_bind.menu.back").to_owned(),
                RowControl::Action {
                    badge: xiaohu_core::i18n::text("pad_bind.menu.back_badge").to_owned(),
                    confirming: false,
                },
            )
        };
        rows.push(MenuRow::Item {
            icon,
            label,
            restart_only: false,
            selected,
            control,
        });
    }

    let info_text = s.menu.note.clone().unwrap_or_else(|| {
        if ed.cursor == 0 {
            xiaohu_core::i18n::text("pad_bind.menu.find_about").to_owned()
        } else if ed.cursor < single_end {
            let label = pad_button_label(ed.cursor - 1);
            let mut text = xiaohu_core::i18n::format("pad_bind.menu.row_about", &[&label]);
            if bindings::BUTTONS[ed.cursor - 1].bit & bindings::EXTRA_BITS != 0 {
                text.push(' ');
                text.push_str(xiaohu_core::i18n::text("pad_bind.menu.not_xbox"));
            }
            if bindings::switched_off() {
                text.push(' ');
                text.push_str(xiaohu_core::i18n::text("pad_bind.menu.inactive_note"));
            }
            text
        } else if ed.cursor < reset_row {
            let label = pad_button_label(chords[ed.cursor - single_end]);
            let mut text = xiaohu_core::i18n::format("pad_bind.menu.create_about", &[&label]);
            if bindings::switched_off() {
                text.push(' ');
                text.push_str(xiaohu_core::i18n::text("pad_bind.menu.inactive_note"));
            }
            text
        } else if ed.cursor == reset_row {
            xiaohu_core::i18n::text("pad_bind.menu.reset_about").to_owned()
        } else {
            xiaohu_core::i18n::text("pad_bind.menu.back_about").to_owned()
        }
    });
    let info_amber = ed.finding || ed.confirm_reset || s.menu.note.is_some();
    let keys = editor_keys(current_prompt_style(s.menu.last_input));

    MenuView {
        brand: brand_header(),
        title: xiaohu_core::i18n::text("pad_bind.menu.title").to_owned(),
        close_keys: "ESC / B".to_owned(),
        close_label: "BACK".to_owned(),
        page_badge: Some(xiaohu_core::i18n::text("pad_bind.menu.page_badge").to_owned()),
        playtime: playtime_line(),
        page_tabs: Vec::new(),
        prev_page_hint: None,
        next_page_hint: None,
        next_page_alt_hint: None,
        current_index: ed.cursor + 1,
        total_items: total,
        tabs: Vec::new(),
        rows,
        scroll_top: ed.top,
        visible_rows: slots.max(1),
        total_rows: total,
        info_text,
        info_amber,
        footer_move: (keys.pick.to_owned(), "MOVE".to_owned()),
        footer_change: (
            keys.change.to_owned(),
            xiaohu_core::i18n::text("pad_bind.menu.footer_change").to_owned(),
        ),
        footer_page: None,
        footer_restart: None,
        footer_apply: (
            keys.enter.0.to_owned(),
            keys.enter.1.to_owned(),
            xiaohu_core::i18n::text("pad_bind.menu.footer_find").to_owned(),
        ),
        footer_close: (keys.back.to_owned(), "BACK".to_owned()),
        restart_legend: None,
    }
}

fn build_menu_view(s: &State) -> MenuView {
    build_menu_view_for_console(
        s,
        crate::console::current() == crate::console::Console::SeriesS,
    )
}

fn build_menu_view_for_console(s: &State, is_series_s: bool) -> MenuView {
    if let Some(ed) = s.menu.controls_editor.as_ref() {
        return build_controls_editor_view(s, ed);
    }
    if let Some(ed) = s.menu.pad_bindings_editor.as_ref() {
        return build_pad_bindings_editor_view(s, ed);
    }
    if let Some(picker) = s.menu.import_picker.as_ref() {
        return build_import_picker_view(s, picker);
    }

    let page = s.menu.page;
    let pending = pending_restarts(s);
    let pending_count = pending.len();
    let restart_pending = pending_count > 0;
    let reg_entries = entries_for_page(s, page);
    let sel = selectable_rows(&reg_entries);
    let disp_entries = display_entries_for_page(s, page, restart_pending);
    let at_sel = s.menu.cursor[page].min(sel.len().saturating_sub(1));
    let on_top = restart_pending && s.menu.on_pending_restart[page];
    let selected_flat = if on_top {
        0
    } else {
        sel.get(at_sel).copied().unwrap_or(0) + usize::from(restart_pending)
    };
    let top = s.menu.top[page].min(disp_entries.len().saturating_sub(1));

    let (brand, title) = split_title(xiaohu_core::i18n::text("menu.title"), "SETTINGS");
    let active_sec = active_section_index_display(&disp_entries, selected_flat);
    let tabs = sidebar_tabs_for_page(page, active_sec);

    let page_badge = match page {
        0 => None,
        1 => Some(xiaohu_core::i18n::text("menu.page.picture").to_uppercase()),
        PAGE_PAD => Some(xiaohu_core::i18n::text("menu.page.controller").to_uppercase()),
        _ => Some(xiaohu_core::i18n::text("menu.page.untested").to_uppercase()),
    };

    let mut rows = Vec::with_capacity(VISIBLE);
    for slot in 0..VISIBLE {
        let flat = top + slot;
        let Some(&disp_entry) = disp_entries.get(flat) else {
            break;
        };
        let selected = flat == selected_flat;
        let entry = match disp_entry {
            DisplayEntry::PendingSaveAndRestart => {
                rows.push(MenuRow::Item {
                    icon: MenuIcon::Restart,
                    label: pending_restart_top_label(pending_count),
                    restart_only: false,
                    selected,
                    control: RowControl::Action {
                        badge: action_badge(Action::SaveAndRestart, false).to_owned(),
                        confirming: false,
                    },
                });
                continue;
            }
            DisplayEntry::Regular(entry) => entry,
        };
        match entry {
            Entry::Section(sec_key) => {
                rows.push(MenuRow::Section {
                    icon: section_icon(sec_key),
                    title: section_title(sec_key).to_owned(),
                });
            }
            Entry::Opt(o) => {
                let opt = &s.opts[o];
                let restart_only = opt.is_restart_only(s.live);
                let live = !restart_only;
                let pending_restart = opt.pending_restart(s.live);
                let pending_tag = pending_restart.then(restart_tag);
                let icon = opt_icon(opt.def.key, opt.def.target);
                let label = setting_label(opt.def).to_owned();

                let control = if opt.is_toggle() {
                    let on = opt.toggle_on();
                    let raw_state = if on {
                        xiaohu_core::i18n::text("menu.choice.on")
                    } else {
                        xiaohu_core::i18n::text("menu.choice.off")
                    };
                    RowControl::Toggle {
                        on,
                        state_label: super::title_case_choice(raw_state),
                        live,
                        amber_dot: pending_restart,
                        pending_tag,
                    }
                } else if let Some(bar) = bar_of(s, o) {
                    let pick = bar_pick(s, o);
                    let place = |part: f32| (part * f32::from(u16::MAX)).round() as u16;
                    RowControl::Slider {
                        value: slider_value(opt, &bar, pick, times_shown()),
                        live,
                        amber_dot: pending_restart || opt.env.is_some(),
                        at: place(bar.part(bar.at(pick))),
                        marks: bar.marks().into_iter().map(place).collect(),
                    }
                } else {
                    let native_clamped = series_s_native_clamped_for_opt(opt, is_series_s);
                    let base_value = if let Some((text, _)) = &opt.env {
                        super::title_case_choice(text)
                    } else {
                        opt.display_text(opt.wanted)
                    };
                    let value = if native_clamped {
                        format!(
                            "{base_value} -> {}",
                            super::display_choice(Target::UpscalerScale, "quality")
                        )
                    } else {
                        base_value
                    };
                    RowControl::Choice {
                        value,
                        live,
                        amber_dot: pending_restart || opt.env.is_some() || native_clamped,
                        pending_tag,
                    }
                };

                rows.push(MenuRow::Item {
                    icon,
                    label,
                    restart_only,
                    selected,
                    control,
                });
            }
            Entry::Extra(ex_i) => {
                let ex = &s.extras[ex_i];
                let restart_only = ex.is_restart_only();
                let live = !restart_only;
                let pending_restart = ex.pending_restart();
                let pending_tag = pending_restart.then(restart_tag);
                let icon = extra_icon(ex.def.key);
                let label = extra_label(ex.def).to_owned();

                let control = if ex.def.is_toggle {
                    let cur = ex.current_live_idx();
                    let on = cur != 0;
                    RowControl::Toggle {
                        on,
                        state_label: ex.display_idx(cur),
                        live,
                        amber_dot: pending_restart,
                        pending_tag,
                    }
                } else {
                    RowControl::Choice {
                        value: ex.display_idx(if live { ex.current_live_idx() } else { ex.wanted }),
                        live,
                        amber_dot: pending_restart || ex.env_fixed.is_some(),
                        pending_tag,
                    }
                };

                rows.push(MenuRow::Item {
                    icon,
                    label,
                    restart_only,
                    selected,
                    control,
                });
            }
            Entry::Action(action) => {
                let confirming = s.menu.confirm_action == Some(action);
                let badge = action_badge(action, confirming).to_owned();
                rows.push(MenuRow::Item {
                    icon: action_icon(action),
                    label: action_label(action).to_owned(),
                    restart_only: false,
                    selected,
                    control: RowControl::Action {
                        badge,
                        confirming,
                    },
                });
            }
        }
    }

    let page_has_restart_only = reg_entries.iter().any(|entry| match *entry {
        Entry::Opt(o) => s.opts[o].is_restart_only(s.live),
        Entry::Extra(ex_i) => s.extras[ex_i].is_restart_only(),
        Entry::Section(_) | Entry::Action(_) => false,
    });
    let restart_legend = page_has_restart_only.then(restart_legend);

    // Bottom info card text & amber highlight state.
    let selected_entry = match disp_entries.get(selected_flat).copied() {
        Some(DisplayEntry::PendingSaveAndRestart) => Some(Entry::Action(Action::SaveAndRestart)),
        Some(DisplayEntry::Regular(e)) => Some(e),
        None => None,
    };

    let (info_text, info_amber) = if let Some(note) = &s.menu.note {
        (note.clone(), true)
    } else {
        match selected_entry {
            Some(Entry::Opt(o)) => {
                let opt = &s.opts[o];
                let no_hooks = s.manager.is_none() && opt.def.target.in_block();
                let when = opt.when(s.live);
                let pending = opt.pending_restart(s.live);
                let native_clamped = series_s_native_clamped_for_opt(opt, is_series_s);
                if no_hooks {
                    (
                        format!(
                            "{} {}",
                            setting_about(opt.def),
                            xiaohu_core::i18n::text("menu.status.no_hooks")
                        ),
                        true,
                    )
                } else if let (Some((text, _)), Some(var)) = (&opt.env, opt.def.env) {
                    let mut msg = format!(
                        "{} {}",
                        setting_about(opt.def),
                        xiaohu_core::i18n::format("menu.effect.env", &[&var, text])
                    );
                    if native_clamped {
                        msg.push(' ');
                        msg.push_str(xiaohu_core::i18n::text("status.series_s_native_clamped"));
                    }
                    (msg, true)
                } else if pending {
                    let mut msg = format_pending_about(
                        setting_about(opt.def),
                        &opt.in_effect_display(),
                        &opt.saved_display(),
                    );
                    if native_clamped {
                        msg.push(' ');
                        msg.push_str(xiaohu_core::i18n::text("status.series_s_native_clamped"));
                    }
                    (msg, true)
                } else {
                    let fg_needs_upscaler = opt.def.key == "frame_generation"
                        && opt.wanted.is_some_and(|i| opt.def.choices[i].text != "off")
                        && (xiaohu_gpu::dlssfg::needs_upscaler()
                            || s.opts.iter().find(|x| x.def.key == "upscaler").is_some_and(|x| {
                                x.wanted.is_some_and(|i| x.def.choices[i].text == "off")
                            }));
                    let maker = super::frame_maker();
                    let status = if let Some(idle) = idle_note(opt.def.key, false, None, 0, maker) {
                        xiaohu_core::i18n::text(idle).to_owned()
                    } else if opt.def.target == Target::FrameGenerator && maker != super::FrameMaker::Ours {
                        // When a choice counts, and why; what runs is said by the row of the count.
                        String::new()
                    } else if fg_needs_upscaler {
                        xiaohu_core::i18n::text("status.fg_needs_upscaler").to_owned()
                    } else if native_clamped {
                        let base_status = super::ours_status(opt.def.target);
                        let clamp_msg = xiaohu_core::i18n::text("status.series_s_native_clamped");
                        if base_status.is_empty() {
                            clamp_msg.to_owned()
                        } else {
                            format!("{clamp_msg} {base_status}")
                        }
                    } else {
                        super::ours_status(opt.def.target)
                    };
                    let suffix = if !status.is_empty() {
                        status
                    } else {
                        file::when_localized(when)
                    };
                    let hint = if opt.def.slider().is_some() {
                        format!("{} ", xiaohu_core::i18n::text("menu.slider.hint"))
                    } else {
                        String::new()
                    };
                    (
                        format!("{} {hint}{suffix}", setting_about(opt.def)),
                        fg_needs_upscaler || native_clamped,
                    )
                }
            }
            Some(Entry::Extra(ex_i)) => {
                let ex = &s.extras[ex_i];
                let pending = ex.pending_restart();
                if let Some(val) = &ex.env_fixed {
                    (
                        format!(
                            "{} {}",
                            extra_about(ex.def),
                            xiaohu_core::i18n::format("menu.effect.env", &[&ex.def.victory_var, val])
                        ),
                        true,
                    )
                } else if pending {
                    (
                        format_pending_about(
                            extra_about(ex.def),
                            &ex.in_effect_display(),
                            &ex.saved_display(),
                        ),
                        true,
                    )
                } else if ex.def.key == "ray_tracing" {
                    let rt = xiaohu_gpu::hwrt_policy::decision();
                    let active = if rt.enabled { "on" } else { "off" };
                    (
                        format!(
                            "{} Active this run: {active} ({}).",
                            extra_about(ex.def),
                            rt.reason_short()
                        ),
                        false,
                    )
                } else {
                    let frame_generation = find_opt(s, "frame_generation").and_then(|i| s.opts[i].written());
                    let ray_tracing = xiaohu_gpu::hwrt_policy::decision().enabled;
                    let about = extra_about(ex.def);
                    let generated = xiaohu_gpu::dlssfg::generated_each();
                    let idle = idle_note(ex.def.key, ray_tracing, frame_generation, generated, super::frame_maker())
                        .or_else(|| {
                            (ex.def.key == "fg_by_load" && !xiaohu_gpu::dlssfg::auto_possible())
                                .then_some("status.fg_by_load_idle")
                        });
                    let live_status = (ex.def.key == "tune_pc")
                        .then(xiaohu_gpu::tuner::status)
                        .flatten()
                        .map(format_tuner_status);
                    match (idle, live_status) {
                        (Some(note), _) => (format!("{about} {}", xiaohu_core::i18n::text(note)), false),
                        (None, Some(status)) => (format!("{about} {status}"), false),
                        (None, None) => (about.to_owned(), false),
                    }
                }
            }
            Some(Entry::Action(a)) => (
                action_about(a),
                s.menu.confirm_action.is_some() || (a == Action::SaveAndRestart && restart_pending),
            ),
            _ => (
                "Changes auto-save to victory-settings.txt and settings.ini. Options tagged (Live) apply immediately."
                    .to_owned(),
                false,
            ),
        }
    };

    let prompt_style = current_prompt_style(s.menu.last_input);
    let (prev_hint, next_hint, next_alt) = page_button_hints(prompt_style);
    let page_tabs = page_tabs_for_menu(page);
    let (close_keys, footer_move, footer_change, footer_page, footer_apply, footer_close) =
        match prompt_style {
            MenuPromptStyle::Xbox => (
                "B / F1".to_owned(),
                ("D-PAD".to_owned(), "MOVE".to_owned()),
                ("L/R".to_owned(), "CHANGE".to_owned()),
                Some(("LB / RB".to_owned(), "PAGE".to_owned())),
                ("A".to_owned(), String::new(), "APPLY".to_owned()),
                ("B".to_owned(), "CLOSE".to_owned()),
            ),
            MenuPromptStyle::PlayStation => (
                "Circle / F1".to_owned(),
                ("D-PAD".to_owned(), "MOVE".to_owned()),
                ("L/R".to_owned(), "CHANGE".to_owned()),
                Some(("L1 / R1".to_owned(), "PAGE".to_owned())),
                ("Cross".to_owned(), String::new(), "APPLY".to_owned()),
                ("Circle".to_owned(), "CLOSE".to_owned()),
            ),
            MenuPromptStyle::Keyboard => (
                "F1 / ESC".to_owned(),
                ("UP/DOWN".to_owned(), "MOVE".to_owned()),
                ("L/R".to_owned(), "CHANGE".to_owned()),
                Some(("PgUp/PgDn/Tab".to_owned(), "PAGE".to_owned())),
                ("Enter".to_owned(), String::new(), "APPLY".to_owned()),
                ("F1 / Esc".to_owned(), "CLOSE".to_owned()),
            ),
        };

    let restart_hint_key = match prompt_style {
        MenuPromptStyle::Xbox => "Y",
        MenuPromptStyle::PlayStation => "Triangle",
        MenuPromptStyle::Keyboard => "R",
    };
    let restart_hint_label = xiaohu_core::i18n::lookup("menu.restart.shortcut")
        .unwrap_or("SAVE & RESTART")
        .to_owned();
    let footer_restart = Some((restart_hint_key.to_owned(), restart_hint_label, restart_pending));

    let total_items = (sel.len() + usize::from(restart_pending)).max(1);
    let current_index = if on_top {
        1
    } else {
        at_sel + 1 + usize::from(restart_pending)
    };

    MenuView {
        brand,
        title,
        close_keys,
        close_label: "CLOSE".to_owned(),
        page_badge,
        playtime: playtime_line(),
        page_tabs,
        prev_page_hint: Some(prev_hint.to_owned()),
        next_page_hint: Some(next_hint.to_owned()),
        next_page_alt_hint: next_alt.map(str::to_owned),
        current_index,
        total_items,
        tabs,
        rows,
        scroll_top: top,
        visible_rows: VISIBLE,
        total_rows: disp_entries.len().max(1),
        info_text,
        info_amber,
        footer_move,
        footer_change,
        footer_page,
        footer_restart,
        footer_apply,
        footer_close,
        restart_legend,
    }
}

#[cfg(test)]
thread_local! {
    /// How often the menu was shown, for the tests.
    pub(super) static SHOW_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Shows an open menu again after something else than its own input changed
/// what is in it: it is painted only when told to.
pub(super) fn refresh(s: &State) {
    if s.menu.open {
        show(s);
    }
}

fn show(s: &State) {
    #[cfg(test)]
    SHOW_COUNT.set(SHOW_COUNT.get() + 1);
    overlay::show_menu(build_menu_view(s));
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::I18N_TEST_LOCK;
    use std::path::PathBuf;
    use xiaohu_game::settings::SETTINGS;

    pub(super) fn sample_state() -> State {
        let mut opts: Vec<super::super::Opt> = SETTINGS
            .iter()
            .map(|def| super::super::Opt {
                def,
                wanted: None,
                running: None,
                running_env: None,
                queued: None,
                title: None,
                env: None,
                source: super::super::Source::Default,
            })
            .collect();
        let set_opt = |opts: &mut [super::super::Opt], key: &str, choice: &str| {
            if let Some(o) = opts.iter_mut().find(|o| o.def.key == key)
                && let Some(idx) = o.def.choices.iter().position(|c| c.text.eq_ignore_ascii_case(choice))
            {
                o.wanted = Some(idx);
                o.running = Some(idx);
            }
        };
        set_opt(&mut opts, "upscaler", "dlss");
        set_opt(&mut opts, "upscaler_mode", "balanced");
        set_opt(&mut opts, "resolution", "2560x1440");
        set_opt(&mut opts, "frame_generation", "2x");
        set_opt(&mut opts, "frame_generator", "dlss");
        set_opt(&mut opts, "reflex", "on");
        set_opt(&mut opts, "frame_rate", "60");
        set_opt(&mut opts, "language", "en");

        let mut extras: Vec<super::super::ExtraOpt> = super::super::EXTRAS
            .iter()
            .map(|def| super::super::ExtraOpt {
                def,
                wanted: def.default_idx,
                running: def.default_idx,
                env_fixed: None,
                source: super::super::Source::Default,
            })
            .collect();
        let set_extra = |extras: &mut [super::super::ExtraOpt], key: &str, idx: usize| {
            if let Some(e) = extras.iter_mut().find(|e| e.def.key == key) {
                e.wanted = idx;
                e.running = idx;
            }
        };
        set_extra(&mut extras, "ray_tracing", 2); // ON (chosen)
        set_extra(&mut extras, "fps_pill", 1);    // ON (Live)
        set_extra(&mut extras, "perf_panel", 0);  // OFF (Live)
        set_extra(&mut extras, "mnk_mode", 2);    // FoxHound

        let mut menu = Menu::default();
        menu.open = true;
        // Focus "Upscaler mode" (item 2) or "Upscaler" (item 1).
        menu.cursor[0] = 1;

        State {
            path: xiaohu_core::test_home::current()
                .map_or_else(PathBuf::new, |h| h.join("settings.ini")),
            file: file::File::parse(""),
            opts,
            extras,
            unknown_keys: Vec::new(),
            menu,
            manager: None,
            live: true,
            applied: false,
        }
    }

    fn write_png_rgba(path: &std::path::Path, width: u32, height: u32, rgba: &[u8]) -> std::io::Result<()> {
        let mut raw = Vec::with_capacity((width as usize * 4 + 1) * height as usize);
        for y in 0..height as usize {
            raw.push(0u8); // filter type None
            let start = y * width as usize * 4;
            raw.extend_from_slice(&rgba[start..start + width as usize * 4]);
        }

        // Stored-block zlib stream (zero compression complexity, 100% standard PNG).
        let mut zlib = Vec::with_capacity(raw.len() + (raw.len() / 65535 + 1) * 5 + 6);
        zlib.push(0x78);
        zlib.push(0x01);
        let mut off = 0usize;
        while off < raw.len() {
            let chunk = (raw.len() - off).min(65535);
            let is_last = off + chunk == raw.len();
            zlib.push(u8::from(is_last));
            let len = chunk as u16;
            zlib.extend_from_slice(&len.to_le_bytes());
            zlib.extend_from_slice(&(!len).to_le_bytes());
            zlib.extend_from_slice(&raw[off..off + chunk]);
            off += chunk;
        }
        let mut s1 = 1u32;
        let mut s2 = 0u32;
        for &b in &raw {
            s1 = (s1 + u32::from(b)) % 65521;
            s2 = (s2 + s1) % 65521;
        }
        zlib.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());

        fn crc32_ieee(bytes: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &b in bytes {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0xEDB8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            !crc
        }

        fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let start = out.len();
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            let crc = crc32_ieee(&out[start..]);
            out.extend_from_slice(&crc.to_be_bytes());
        }

        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        push_chunk(&mut png, b"IHDR", &ihdr);
        push_chunk(&mut png, b"IDAT", &zlib);
        push_chunk(&mut png, b"IEND", &[]);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, png)
    }

    #[test]
    fn render_menu_preview_smoke() {
        let _lang_guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        xiaohu_core::i18n::set_language(Some("en"));
        let s = sample_state();
        let view = build_menu_view(&s);
        assert_eq!(view.tabs.len(), 5);
        assert!(view.tabs[0].active);
        assert_eq!(view.rows.len(), VISIBLE);
        assert_eq!(view.current_index, 2);
        assert!(view.total_items >= 23);

        let (mw, mh, rgba) = overlay::render_menu_rgba(&view, 1920, 1080);
        assert!(mw > 900 && mh > 600);
        assert_eq!(rgba.len(), (mw * mh * 4) as usize);

        if let Ok(out_path) = std::env::var("XIAOHU_MENU_PREVIEW_OUT")
            && !out_path.trim().is_empty()
        {
            write_composited_preview(std::path::Path::new(out_path.trim()), mw, mh, &rgba);
        }

        if let Ok(out_bottom) = std::env::var("XIAOHU_MENU_PREVIEW_BOTTOM_OUT")
            && !out_bottom.trim().is_empty()
        {
            let mut sb = sample_state();
            let entries = entries_for_page(&sb, 0);
            let sel = selectable_rows(&entries);
            // Focus "Save & Restart" in the Actions section at the bottom.
            let target_sel = sel
                .iter()
                .position(|&flat| entries[flat] == Entry::Action(Action::SaveAndRestart))
                .expect("Save & Restart in ACTIONS");
            sb.menu.cursor[0] = target_sel;
            sb.menu.top[0] = entries.len().saturating_sub(VISIBLE);
            let bottom_view = build_menu_view(&sb);
            let (bw, bh, brgba) = overlay::render_menu_rgba(&bottom_view, 1920, 1080);
            write_composited_preview(std::path::Path::new(out_bottom.trim()), bw, bh, &brgba);
        }
    }

    pub(super) fn write_composited_preview(path: &std::path::Path, mw: u32, mh: u32, rgba: &[u8]) {
        // Composite the translucent glass menu onto a subtle dark game-like dusk backdrop.
        let pad = 28u32;
        let cw = mw + pad * 2;
        let ch = mh + pad * 2;
        let mut canvas = vec![0u8; (cw * ch * 4) as usize];
        for y in 0..ch {
            let ny = y as f32 / ch as f32;
            for x in 0..cw {
                let nx = x as f32 / cw as f32;
                let sun = (1.0 - ((nx - 0.16).hypot((ny - 0.14) * 1.4) * 1.8).min(1.0)).powi(2);
                let dusk = (1.0 - ny).powf(1.5);
                let r = (18.0 + dusk * 26.0 + sun * 58.0).clamp(0.0, 255.0) as u8;
                let g = (20.0 + dusk * 20.0 + sun * 38.0).clamp(0.0, 255.0) as u8;
                let b = (30.0 + dusk * 28.0 + sun * 18.0).clamp(0.0, 255.0) as u8;
                let i = ((y * cw + x) * 4) as usize;
                canvas[i..i + 4].copy_from_slice(&[r, g, b, 255]);
            }
        }
        for y in 0..mh {
            for x in 0..mw {
                let si = ((y * mw + x) * 4) as usize;
                let di = (((y + pad) * cw + (x + pad)) * 4) as usize;
                let sa = u32::from(rgba[si + 3]);
                let inv = 255 - sa;
                for c in 0..3 {
                    canvas[di + c] =
                        ((u32::from(rgba[si + c]) * sa + u32::from(canvas[di + c]) * inv + 127) / 255) as u8;
                }
                canvas[di + 3] = 255;
            }
        }
        write_png_rgba(path, cw, ch, &canvas).expect("write menu preview png");
    }

    #[test]
    fn every_import_selection_and_confirmation_is_visible() {
        let _lang_guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _home = xiaohu_core::test_home::TestHome::new("import-scroll");
        let mut s = sample_state();
        for count in [18, 19, 25] {
            s.menu.import_picker = Some(ImportPicker {
                items: (0..count).map(|i| format!("save-{i}.zip")).collect(),
                cursor: 0,
                top: 0,
                confirm: None,
            });
            for i in 0..=count {
                if i < count {
                    act_on_import_picker(&mut s, CONFIRM);
                }
                let view = build_menu_view(&s);
                let mut selected = view.rows.iter().filter_map(|row| match row {
                    MenuRow::Item { selected: true, label, .. } => Some(label),
                    _ => None,
                });
                let label = selected.next().unwrap();
                assert!(selected.next().is_none());
                if i < count {
                    assert_eq!(label, &format!("save-{i}.zip"));
                    assert!(view.info_text.starts_with(label.as_str()));
                    act_on_import_picker(&mut s, BACK);
                    assert!(wheel_in(&mut s, -1, false));
                }
            }
            act_on_import_picker(&mut s, DOWN);
            assert_eq!(s.menu.import_picker.as_ref().unwrap().cursor, 0);
            act_on_import_picker(&mut s, UP);
            act_on_import_picker(&mut s, CONFIRM);
            assert!(s.menu.import_picker.is_none());
        }
    }

    #[test]
    fn sidebar_tracks_all_five_sections_and_import_picker_renders() {
        let _lang_guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        xiaohu_core::i18n::set_language(Some("en"));
        let mut s = sample_state();
        let entries = entries_for_page(&s, 0);
        let sel = selectable_rows(&entries);

        // Verify each of the 5 sections activates its corresponding sidebar tab.
        let mut seen = [false; 5];
        for (idx, &flat) in sel.iter().enumerate() {
            s.menu.cursor[0] = idx;
            keep_in_view(&entries, flat, &mut s.menu.top[0]);
            let view = build_menu_view(&s);
            let active_tabs: Vec<usize> = view
                .tabs
                .iter()
                .enumerate()
                .filter_map(|(ti, t)| t.active.then_some(ti))
                .collect();
            assert_eq!(active_tabs.len(), 1);
            seen[active_tabs[0]] = true;
        }
        assert!(seen.iter().all(|&b| b), "all 5 sidebar tabs must activate: {seen:?}");

        // Verify secondary pages and import picker build & raster cleanly.
        s.menu.page = 1;
        let p1 = build_menu_view(&s);
        assert_eq!(p1.page_badge.as_deref(), Some("PICTURE"));
        assert!(overlay::render_menu_rgba(&p1, 1920, 1080).0 > 0);

        s.menu.import_picker = Some(ImportPicker {
            items: vec!["Xiaohu Save 2026-12-05.zip".to_owned()],
            cursor: 0,
            top: 0,
            confirm: Some(0),
        });
        let imp = build_menu_view(&s);
        assert_eq!(imp.title, "IMPORT SAVE");
        assert!(imp.info_amber);
        assert!(overlay::render_menu_rgba(&imp, 1920, 1080).0 > 0);

        // Verify live Controls editor sub-screen builds & rasterizes cleanly.
        s.menu.import_picker = None;
        s.menu.controls_editor = Some(ControlsEditor::default());
        let ctrl_view = build_menu_view(&s);
        assert_eq!(ctrl_view.title, "CONTROLS");
        assert!(ctrl_view.total_items > 30);
        assert!(overlay::render_menu_rgba(&ctrl_view, 1920, 1080).0 > 0);
        s.menu.controls_editor = None;

        // Verify CJK locale fallback rasterizes cleanly without panics.
        s.menu.import_picker = None;
        s.menu.page = 0;
        xiaohu_core::i18n::set_language(Some("zh-CN"));
        let zh = build_menu_view(&s);
        assert!(overlay::render_menu_rgba(&zh, 1920, 1080).0 > 0);
        xiaohu_core::i18n::set_language(Some("en"));
    }

    #[test]
    fn performance_caps_only_lower_selected_title_values() {
        use super::super::performance_cap;
        assert_eq!(performance_cap("object_detail_distance", 1.0), Some(0.75));
        assert_eq!(performance_cap("object_detail_distance", 0.75), None);
        assert_eq!(performance_cap("object_detail_distance", 0.5), None);
        // The sun's map is larger at low (0) than at medium (1), which Series S has.
        for (title, cap) in [(3.0, Some(1.0)), (2.0, Some(1.0)), (1.0, None), (0.0, None)] {
            assert_eq!(performance_cap("directional_shadow_quality", title), cap, "{title}");
        }
        for key in ["local_shadow_quality", "water_simulation_quality"] {
            assert_eq!(performance_cap(key, 2.0), Some(0.0));
            assert_eq!(performance_cap(key, 0.0), None);
        }
        for key in ["grass_lod", "texture_detail", "texture_quality", "upscaler_mode", "bvh_quality"] {
            assert_eq!(performance_cap(key, 3.0), None);
        }
    }

    #[test]
    fn page_navigation_wraps_at_both_ends_and_left_right_rules_agree() {
        let _lang_guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = xiaohu_core::test_home::TestHome::new("menu-page-nav");
        xiaohu_core::i18n::set_language(Some("en"));
        let mut s = sample_state();
        assert_eq!(s.menu.page, 0);

        // Forward wrap: 0 -> controller -> 1 -> 2 -> 0.
        act_on(&mut s, NEXT_PAGE);
        assert_eq!(s.menu.page, PAGE_PAD);
        act_on(&mut s, NEXT_PAGE);
        assert_eq!(s.menu.page, 1);
        act_on(&mut s, NEXT_PAGE);
        assert_eq!(s.menu.page, 2);
        act_on(&mut s, NEXT_PAGE);
        assert_eq!(s.menu.page, 0);

        // Backward wrap: 0 -> 2 -> 1 -> controller -> 0.
        act_on(&mut s, PREV_PAGE);
        assert_eq!(s.menu.page, 2);
        act_on(&mut s, PREV_PAGE);
        assert_eq!(s.menu.page, 1);
        act_on(&mut s, PREV_PAGE);
        assert_eq!(s.menu.page, PAGE_PAD);
        act_on(&mut s, PREV_PAGE);
        assert_eq!(s.menu.page, 0);

        // On an option row, Left/Right edits the option and stays on page 0.
        // All resulting settings writes must land strictly inside `TestHome`.
        s.menu.cursor[0] = 0;
        act_on(&mut s, RIGHT);
        assert_eq!(s.menu.page, 0);
        assert!(home.victory_settings().is_file(), "victory-settings.txt must be written inside TestHome");
        assert!(home.settings_ini().is_file(), "settings.ini must be written inside TestHome");

        // On an action row (e.g., Close Menu at the end of Page 0), Left/Right wraps pages.
        let entries = entries_for_page(&s, 0);
        let sel = selectable_rows(&entries);
        s.menu.cursor[0] = sel.len() - 1;
        assert!(matches!(entries[sel[s.menu.cursor[0]]], Entry::Action(_)));
        act_on(&mut s, LEFT);
        assert_eq!(s.menu.page, 2);
        s.menu.page = 0;
        s.menu.cursor[0] = sel.len() - 1;
        act_on(&mut s, RIGHT);
        assert_eq!(s.menu.page, PAGE_PAD);
    }

    #[test]
    fn the_controllers_page_has_every_row_of_it_on_one_screen() {
        let _lang_guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        xiaohu_core::i18n::set_language(Some("en"));
        let mut s = sample_state();
        let entries = entries_for_page(&s, PAGE_PAD);
        assert_eq!(entries.len(), PAD_LAYOUT.len(), "a row of the page is no row of the table");
        assert!(entries.len() <= VISIBLE, "{} rows", entries.len());
        s.menu.page = PAGE_PAD;
        let view = build_menu_view(&s);
        assert_eq!(view.page_badge.as_deref(), Some("CONTROLLER"));
        assert_eq!(view.rows.len(), entries.len());
        // The mouse and keyboard rows stay on the first page, the pad's are not there twice.
        let first = entries_for_page(&s, 0);
        assert!(entries.iter().all(|e| matches!(e, Entry::Section(_)) || !first.contains(e)));
    }

    #[test]
    fn a_controller_row_is_in_effect_at_once_and_saved() {
        use crate::modules::gameinput::feel;
        let _lang_guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Held by the tests that read a pad through the poll.
        let _bind_lock = crate::modules::gameinput::bindings::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = xiaohu_core::test_home::TestHome::new("menu-pad-rows");
        let mut s = sample_state();
        let row = find_extra(&s, "pad_left_sens").unwrap();
        s.menu.page = PAGE_PAD;
        s.menu.cursor[PAGE_PAD] = 0;
        act_on(&mut s, RIGHT);
        assert_eq!(s.extras[row].def.choices[s.extras[row].wanted].0, "110");
        assert!(!s.extras[row].pending_restart());
        assert_eq!(s.file.get("pad_left_sens"), Some("110"));
        let saved = std::fs::read_to_string(home.victory_settings()).unwrap();
        assert!(saved.contains("XIAOHU_PAD_LEFT_SENS=110\r\n"), "{saved:?}");
        // Back to the default: no value in the file, nothing changed for the pad.
        act_on(&mut s, LEFT);
        let saved = std::fs::read_to_string(home.victory_settings()).unwrap();
        assert!(saved.contains("XIAOHU_PAD_LEFT_SENS=\r\n"), "{saved:?}");
        assert!(feel::ask("pad_left_sens", "100"));
    }

    #[test]
    fn button_labels_follow_xbox_playstation_and_keyboard_prompt_styles() {
        use xiaohu_game::prompts::Style;

        assert_eq!(
            resolve_prompt_style(InputDevice::Pad, Some(None), false),
            MenuPromptStyle::Xbox
        );
        assert_eq!(
            resolve_prompt_style(InputDevice::Pad, Some(Some(Style::PlayStation)), false),
            MenuPromptStyle::PlayStation
        );
        assert_eq!(
            resolve_prompt_style(InputDevice::Pad, None, true),
            MenuPromptStyle::PlayStation
        );
        assert_eq!(
            resolve_prompt_style(InputDevice::Keyboard, Some(Some(Style::PlayStation)), true),
            MenuPromptStyle::Keyboard
        );

        assert_eq!(page_button_hints(MenuPromptStyle::Xbox), ("LB", "RB", None));
        assert_eq!(page_button_hints(MenuPromptStyle::PlayStation), ("L1", "R1", None));
        assert_eq!(
            page_button_hints(MenuPromptStyle::Keyboard),
            ("PgUp", "PgDn", Some("Tab"))
        );

        // Detect device from poll inputs.
        assert_eq!(detect_input_device(NEXT_PAGE, 0, &[0x09]), Some(InputDevice::Keyboard));
        assert_eq!(detect_input_device(TOGGLE, 0, &[0x70]), Some(InputDevice::Keyboard));
        assert_eq!(detect_input_device(NEXT_PAGE, 0x200, &[]), Some(InputDevice::Pad));
        assert_eq!(detect_input_device(RIGHT, 0, &[]), Some(InputDevice::Pad));
        assert_eq!(detect_input_device(0, 0, &[]), None);
    }

    #[test]
    fn secondary_pages_drop_redundant_sidebar_and_show_top_page_tabs() {
        let _lang_guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        xiaohu_core::i18n::set_language(Some("en"));
        let mut s = sample_state();

        let p0 = build_menu_view(&s);
        let active = |view: &MenuView| view.page_tabs.iter().map(|t| t.active).collect::<Vec<_>>();
        assert_eq!(active(&p0), [true, false, false, false]);
        assert_eq!(p0.tabs.len(), 5, "Page 0 keeps its 5-section sidebar");

        s.menu.page = 1;
        let p1 = build_menu_view(&s);
        assert_eq!(active(&p1), [false, false, true, false]);
        assert!(p1.tabs.is_empty(), "Page 1 removes the page-repeating sidebar");

        s.menu.page = 2;
        let p2 = build_menu_view(&s);
        assert_eq!(active(&p2), [false, false, false, true]);
        assert!(p2.tabs.is_empty(), "Page 2 removes the page-repeating sidebar");

        s.menu.page = PAGE_PAD;
        let pad = build_menu_view(&s);
        assert_eq!(active(&pad), [false, true, false, false]);
        assert_eq!(pad.page_tabs[1].label, "Controller");
        assert!(pad.tabs.is_empty());

        // All 10 locales render every page cleanly at 1920x1080 and 2560x1440.
        let langs: Vec<&'static str> = xiaohu_core::i18n::languages().map(|(t, _)| t).collect();
        for &lang in &langs {
            xiaohu_core::i18n::set_language(Some(lang));
            for page in 0..PAGE_COUNT {
                s.menu.page = page;
                let v = build_menu_view(&s);
                for (w, h) in [(1920u32, 1080u32), (2560u32, 1440u32)] {
                    let (rw, rh, rgba) = overlay::render_menu_rgba(&v, w, h);
                    assert!(rw > 0 && rh > 0 && rw <= w && rh <= h);
                    assert_eq!(rgba.len(), (rw * rh * 4) as usize);
                }
            }
        }
        if let Ok(dir) = std::env::var("XIAOHU_MENU_PREVIEW_DIR")
            && !dir.trim().is_empty()
        {
            let dir = std::path::Path::new(dir.trim());
            xiaohu_core::i18n::set_language(Some("en"));
            for page in 0..PAGE_COUNT {
                s.menu.page = page;
                s.menu.last_input = InputDevice::Pad;
                let v = build_menu_view(&s);
                let (w, h, rgba) = overlay::render_menu_rgba(&v, 1920, 1080);
                write_composited_preview(&dir.join(format!("after-en-pad-p{page}.png")), w, h, &rgba);
            }
            s.menu.page = 0;
            s.menu.last_input = InputDevice::Keyboard;
            let vk = build_menu_view(&s);
            let (w, h, rgba) = overlay::render_menu_rgba(&vk, 1920, 1080);
            write_composited_preview(&dir.join("after-en-kb-p0.png"), w, h, &rgba);

            xiaohu_core::i18n::set_language(Some("tr"));
            s.menu.page = 2;
            s.menu.last_input = InputDevice::Pad;
            let vt = build_menu_view(&s);
            let (w, h, rgba) = overlay::render_menu_rgba(&vt, 1920, 1080);
            write_composited_preview(&dir.join("after-tr-pad-p2.png"), w, h, &rgba);
        }
        xiaohu_core::i18n::set_language(Some("en"));
    }

    #[test]
    fn antilag2_menu_row_sits_beside_reflex_defaults_off_and_round_trips() {
        let _lang_guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        xiaohu_core::i18n::set_language(Some("en"));
        let mut s = sample_state();

        // Page 0 and Page 1 both place `antilag2` immediately after `reflex`.
        for page in [0usize, 1usize] {
            let entries = entries_for_page(&s, page);
            let keys: Vec<&str> = entries
                .iter()
                .filter_map(|e| match *e {
                    Entry::Opt(i) => Some(s.opts[i].def.key),
                    _ => None,
                })
                .collect();
            let reflex_pos = keys.iter().position(|&k| k == "reflex").expect("reflex row");
            assert_eq!(
                keys.get(reflex_pos + 1).copied(),
                Some("antilag2"),
                "antilag2 must appear right after reflex on page {page}"
            );
        }

        // Default state renders as a live Off toggle labelled "Radeon Anti-Lag 2".
        let al2_idx = s.opts.iter().position(|o| o.def.key == "antilag2").unwrap();
        assert!(s.opts[al2_idx].is_toggle());
        assert!(!s.opts[al2_idx].toggle_on());

        s.menu.page = 0;
        let entries = entries_for_page(&s, 0);
        let sel = selectable_rows(&entries);
        let al2_flat = entries
            .iter()
            .position(|&e| e == Entry::Opt(al2_idx))
            .expect("antilag2 on page 0");
        s.menu.cursor[0] = sel.iter().position(|&r| r == al2_flat).unwrap();
        s.menu.top[0] = al2_flat.saturating_sub(2);

        let view_off = build_menu_view(&s);
        let row_off = view_off
            .rows
            .iter()
            .find_map(|r| match r {
                MenuRow::Item { label, control, .. } if label == "Radeon Anti-Lag 2" => Some(control),
                _ => None,
            })
            .expect("Radeon Anti-Lag 2 row rendered");
        assert!(matches!(
            row_off,
            RowControl::Toggle {
                on: false,
                live: true,
                amber_dot: false,
                ..
            }
        ));

        // Simulate toggling to On, persisting to settings.ini, and reloading.
        s.opts[al2_idx].wanted = Some(1);
        s.opts[al2_idx].running = Some(1);
        s.file.set("antilag2", "on", s.opts[al2_idx].def.page);
        let saved = s.file.text();
        let reloaded = file::File::parse(&saved);
        assert_eq!(reloaded.get("antilag2"), Some("on"));

        let view_on = build_menu_view(&s);
        let row_on = view_on
            .rows
            .iter()
            .find_map(|r| match r {
                MenuRow::Item { label, control, .. } if label == "Radeon Anti-Lag 2" => Some(control),
                _ => None,
            })
            .expect("Radeon Anti-Lag 2 row rendered when on");
        assert!(matches!(
            row_on,
            RowControl::Toggle {
                on: true,
                live: true,
                amber_dot: false,
                ..
            }
        ));
    }

    #[test]
    fn restart_only_in_effect_vs_saved_comparison_tracks_pending_changes() {
        let _lang_guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        xiaohu_core::i18n::set_language(Some("en"));
        let mut s = sample_state();
        // Ray Tracing (3-choice: 0=default, 1=off, 2=on).
        // Start with explicit off (1) in effect and saved.
        let rt = find_extra(&s, "ray_tracing").unwrap();
        s.extras[rt].running = 1;
        s.extras[rt].wanted = 1;
        assert!(s.extras[rt].is_restart_only());
        assert!(!s.extras[rt].pending_restart());
        assert!(pending_restarts(&s).is_empty());

        // Switching ray_tracing On (2) makes it pending; switching back Off (1) clears pending.
        s.extras[rt].wanted = 2;
        assert!(s.extras[rt].pending_restart());
        let pending = pending_restarts(&s);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].key, "ray_tracing");
        assert_eq!(pending[0].in_effect_canonical, "off");
        assert_eq!(pending[0].saved_canonical, "on");

        s.extras[rt].wanted = 1;
        assert!(!s.extras[rt].pending_restart());
        assert!(pending_restarts(&s).is_empty());

        // Default choice (0) respects the card default on both non-RTX 50 and RTX 50 GPUs.
        s.extras[rt].running = 0; // default
        s.extras[rt].wanted = 1; // off
        assert!(!s.extras[rt].pending_restart_with_rt_default(false));
        assert!(s.extras[rt].pending_restart_with_rt_default(true));
        s.extras[rt].wanted = 2; // on
        assert!(s.extras[rt].pending_restart_with_rt_default(false));
        assert!(!s.extras[rt].pending_restart_with_rt_default(true));
        assert_eq!(super::super::ray_tracing_state_display(0, false), "Off (default)");
        assert_eq!(super::super::ray_tracing_state_display(0, true), "On (default)");
        assert_eq!(super::super::ray_tracing_state_display(1, false), "Off");
        assert_eq!(super::super::ray_tracing_state_display(2, false), "On");
        assert_eq!(super::super::ray_tracing_canonical(0, false), "off (default)");
        assert_eq!(super::super::ray_tracing_canonical(0, true), "on (default)");
        assert_eq!(super::super::ray_tracing_canonical(1, false), "off");
        assert_eq!(super::super::ray_tracing_canonical(2, true), "on");
        s.extras[rt].running = 1;
        s.extras[rt].wanted = 1;

        // M&K controls preset (live: false in v304) also tracks pending changes.
        let mnk_preset = find_extra(&s, "mnk_preset").unwrap();
        assert!(s.extras[mnk_preset].is_restart_only());
        assert!(!s.extras[mnk_preset].pending_restart());
        s.extras[mnk_preset].wanted = 1; // modern
        assert!(s.extras[mnk_preset].pending_restart());
        s.extras[mnk_preset].wanted = 0;
        assert!(!s.extras[mnk_preset].pending_restart());

        // Resolution (When::Start Opt): changing away from running marks pending; matching clears it.
        let res = find_opt(&s, "resolution").unwrap();
        assert!(s.opts[res].is_restart_only(s.live));
        assert!(!s.opts[res].pending_restart(s.live));
        let idx_1080 = s.opts[res]
            .def
            .choices
            .iter()
            .position(|c| c.text == "1920x1080")
            .unwrap();
        s.opts[res].wanted = Some(idx_1080);
        assert!(s.opts[res].pending_restart(s.live));
        s.opts[res].wanted = s.opts[res].running;
        assert!(!s.opts[res].pending_restart(s.live));

        // nvapi_cvv (When::Start Opt with layer_default = "off"): explicit Off equals Default (Off).
        let cvv = find_opt(&s, "nvapi_cvv").unwrap();
        assert!(s.opts[cvv].is_restart_only(s.live));
        s.opts[cvv].running = None;
        s.opts[cvv].wanted = Some(0); // explicit off == default off
        assert!(!s.opts[cvv].pending_restart(s.live));
        s.opts[cvv].wanted = Some(1); // on != off
        assert!(s.opts[cvv].pending_restart(s.live));
        assert_eq!(s.opts[cvv].in_effect_canonical(), "off");
        assert_eq!(s.opts[cvv].saved_canonical(), "on");
    }

    #[test]
    fn restart_only_row_tag_about_text_marker_and_legend() {
        let _lang_guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        xiaohu_core::i18n::set_language(Some("en"));
        let mut s = sample_state();
        let rt = find_extra(&s, "ray_tracing").unwrap();
        s.extras[rt].running = 1; // explicit off
        s.extras[rt].wanted = 1;

        // Focus ray_tracing row on Page 0.
        let entries = entries_for_page(&s, 0);
        let sel = selectable_rows(&entries);
        let rt_sel = sel
            .iter()
            .position(|&flat| entries[flat] == Entry::Extra(rt))
            .expect("ray_tracing on page 0");
        s.menu.cursor[0] = rt_sel;

        // When saved == in effect: steady marker & legend present, no pending tag, no Now/After prefix.
        let view_eq = build_menu_view(&s);
        assert_eq!(
            view_eq.restart_legend.as_deref(),
            Some("* takes effect after a restart")
        );
        let rt_row_eq = view_eq
            .rows
            .iter()
            .find_map(|r| match r {
                MenuRow::Item {
                    label,
                    restart_only,
                    control,
                    ..
                } if label.contains("Ray Tracing") => Some((*restart_only, control)),
                _ => None,
            })
            .expect("ray_tracing row visible");
        assert!(rt_row_eq.0, "restart-only row carries steady marker");
        match rt_row_eq.1 {
            RowControl::Choice {
                value,
                pending_tag,
                ..
            } => {
                assert_eq!(value, "Off (chosen)");
                assert_eq!(*pending_tag, None);
            }
            other => panic!("expected Choice for ray_tracing, got {other:?}"),
        }
        assert!(!view_eq.info_text.contains("Now:"));
        assert!(!view_eq.info_amber);

        // When saved != in effect: highlighted tag + "Now: Off. After a restart: On." about-text.
        s.extras[rt].wanted = 2; // explicit on
        let view_diff = build_menu_view(&s);
        let rt_row_diff = view_diff
            .rows
            .iter()
            .find_map(|r| match r {
                MenuRow::Item {
                    label,
                    restart_only,
                    control,
                    ..
                } if label.contains("Ray Tracing") => Some((*restart_only, control)),
                _ => None,
            })
            .expect("ray_tracing row visible");
        assert!(rt_row_diff.0);
        match rt_row_diff.1 {
            RowControl::Choice {
                value,
                pending_tag,
                ..
            } => {
                assert_eq!(value, "On (chosen)");
                assert_eq!(pending_tag.as_deref(), Some("(restart to apply)"));
            }
            other => panic!("expected Choice for ray_tracing, got {other:?}"),
        }
        assert!(
            view_diff.info_text.starts_with("Now: Off. After a restart: On."),
            "unexpected about-text: {:?}",
            view_diff.info_text
        );
        assert!(view_diff.info_amber);

        // Default choice in effect: about-text clearly states whether default is On or Off.
        assert!(
            format_pending_about(
                extra_about(s.extras[rt].def),
                &super::super::ray_tracing_state_display(0, false),
                &super::super::ray_tracing_state_display(2, false),
            )
            .starts_with("Now: Off (default). After a restart: On.")
        );
        assert!(
            format_pending_about(
                extra_about(s.extras[rt].def),
                &super::super::ray_tracing_state_display(0, true),
                &super::super::ray_tracing_state_display(1, true),
            )
            .starts_with("Now: On (default). After a restart: Off.")
        );

        // Choice restart-only row (Resolution): also shows tag & Now/After when changed.
        let res = find_opt(&s, "resolution").unwrap();
        let res_sel = sel
            .iter()
            .position(|&flat| entries[flat] == Entry::Opt(res))
            .expect("resolution on page 0");
        let idx_1080 = s.opts[res]
            .def
            .choices
            .iter()
            .position(|c| c.text == "1920x1080")
            .unwrap();
        s.opts[res].wanted = Some(idx_1080);
        s.menu.cursor[0] = res_sel;
        // Provide a dummy non-None manager so `no_hooks` doesn't override the pending about-text.
        s.manager = Some(Box::leak(Box::new(xiaohu_game::hooks::SettingsManager {
            apply: xiaohu_game::hooks::Function { rva: 0, entry: &[], rip_relative: &[] },
            needs_update: xiaohu_game::hooks::Function { rva: 0, entry: &[], rip_relative: &[] },
            update: xiaohu_game::hooks::Function { rva: 0, entry: &[], rip_relative: &[] },
            current_at: 0,
            pending_flag_at: 0,
            restart_flag_at: 0,
            set_slot: 0,
        })));
        let view_res = build_menu_view(&s);
        assert!(
            view_res
                .info_text
                .starts_with("Now: 2560x1440. After a restart: 1920x1080."),
            "unexpected resolution about-text: {:?}",
            view_res.info_text
        );
        let res_tag = view_res.rows.iter().find_map(|r| match r {
            MenuRow::Item {
                label,
                control: RowControl::Choice { value, pending_tag, .. },
                ..
            } if label == "Resolution" => Some((value.clone(), pending_tag.clone())),
            _ => None,
        });
        assert_eq!(
            res_tag,
            Some(("1920x1080".to_owned(), Some("(restart to apply)".to_owned())))
        );

        // Optional local preview export for visual inspection across smallest & largest scales.
        if let Ok(dir) = std::env::var("XIAOHU_RESTART_PREVIEW_DIR")
            && !dir.trim().is_empty()
        {
            let dir = std::path::Path::new(dir.trim());
            s.menu.cursor[0] = rt_sel;
            let v = build_menu_view(&s);
            for (w, h, tag) in [(1280u32, 720u32, "720p"), (1920, 1080, "1080p"), (3840, 2160, "4k")] {
                let (rw, rh, rgba) = overlay::render_menu_rgba(&v, w, h);
                write_composited_preview(&dir.join(format!("menu-pending-{tag}.png")), rw, rh, &rgba);
            }
            let notice = format_pending_notice(&pending_restarts(&s)).unwrap();
            let (nw, nh, nrgba) = overlay::render_notice_rgba(&notice, 1920, 1080);
            write_composited_preview(&dir.join("notice-1080p.png"), nw, nh, &nrgba);
        }
    }

    #[test]
    fn restart_pending_notice_and_log_line_handle_none_one_and_several() {
        let _lang_guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        xiaohu_core::i18n::set_language(Some("en"));
        let mut s = sample_state();
        let rt = find_extra(&s, "ray_tracing").unwrap();
        let dlss = find_extra(&s, "dlss_preset").unwrap();
        let mnk = find_extra(&s, "mnk_mode").unwrap();
        let ds_icons = find_extra(&s, "ds5_icons").unwrap();
        let res = find_opt(&s, "resolution").unwrap();

        // None pending -> no notice, no log line.
        s.extras[rt].running = 1; // explicit off
        s.extras[rt].wanted = 1;
        let none = pending_restarts(&s);
        assert!(none.is_empty());
        assert_eq!(format_pending_notice(&none), None);
        assert_eq!(format_pending_log_line(&none), None);

        // One pending row (ray_tracing off -> on).
        s.extras[rt].wanted = 2; // explicit on
        let one = pending_restarts(&s);
        assert_eq!(
            format_pending_log_line(&one).as_deref(),
            Some("settings: pending until restart: ray_tracing=on (in effect: off)")
        );
        assert_eq!(
            format_pending_notice(&one).as_deref(),
            Some("Restart the game to apply: Ray Tracing (HW DXR) (F1, then Save & Restart)")
        );

        // Two pending rows (resolution + ray_tracing).
        let idx_1080 = s.opts[res]
            .def
            .choices
            .iter()
            .position(|c| c.text == "1920x1080")
            .unwrap();
        s.opts[res].wanted = Some(idx_1080);
        let two = pending_restarts(&s);
        assert_eq!(
            format_pending_log_line(&two).as_deref(),
            Some("settings: pending until restart: resolution=1920x1080 (in effect: 2560x1440), ray_tracing=on (in effect: off)")
        );
        assert_eq!(
            format_pending_notice(&two).as_deref(),
            Some("Restart the game to apply: Resolution, Ray Tracing (HW DXR) (F1, then Save & Restart)")
        );

        // Five pending rows -> notice summarizes overflow with "(+2 more)", log lists every row.
        s.extras[dlss].running = 0;
        s.extras[dlss].wanted = 2; // k
        s.extras[mnk].running = 0;
        s.extras[mnk].wanted = 2; // foxhound
        s.extras[ds_icons].running = 0;
        s.extras[ds_icons].wanted = 1; // on
        let five = pending_restarts(&s);
        assert_eq!(five.len(), 5);
        let log_five = format_pending_log_line(&five).unwrap();
        assert!(log_five.starts_with("settings: pending until restart: "));
        assert!(log_five.contains("dlss_preset=k (in effect: auto)"));
        assert!(log_five.contains("resolution=1920x1080 (in effect: 2560x1440)"));
        assert!(log_five.contains("ray_tracing=on (in effect: off)"));
        assert!(log_five.contains("mnk_mode=foxhound (in effect: off)"));
        assert!(log_five.contains("ds5_icons=on (in effect: off)"));
        let notice_five = format_pending_notice(&five).unwrap();
        assert_eq!(
            notice_five,
            "Restart the game to apply: DLSS Preset, Resolution, Ray Tracing (HW DXR) (+2 more) (F1, then Save & Restart)"
        );

        // Localized notices in German and Spanish also tell the player how to restart.
        xiaohu_core::i18n::set_language(Some("de"));
        let notice_de = format_pending_notice(&two).unwrap();
        assert!(
            notice_de.contains("F1") && notice_de.contains("Speichern & neu starten"),
            "de notice missing restart instruction: {notice_de:?}"
        );
        xiaohu_core::i18n::set_language(Some("es"));
        let notice_es = format_pending_notice(&two).unwrap();
        assert!(
            notice_es.contains("F1") && notice_es.contains("Guardar y reiniciar"),
            "es notice missing restart instruction: {notice_es:?}"
        );
        xiaohu_core::i18n::set_language(Some("en"));
    }

    #[test]
    fn vsync_f1_menu_round_trip_persists_settings_ini_and_victory_txt() {
        let _lang_guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = xiaohu_core::test_home::TestHome::new("vsync-f1-menu-rt");
        xiaohu_core::i18n::set_language(Some("en"));

        let ini_path = home.settings_ini();
        let vic_path = home.victory_settings();

        let mut s = State {
            path: ini_path.clone(),
            file: file::File::parse(&file::default_text()),
            opts: xiaohu_game::settings::SETTINGS
                .iter()
                .map(|def| super::super::Opt {
                    def,
                    wanted: None,
                    running: None,
                    running_env: None,
                    queued: None,
                    title: None,
                    env: None,
                    source: super::super::Source::Default,
                })
                .collect(),
            extras: super::super::EXTRAS
                .iter()
                .map(|def| super::super::ExtraOpt {
                    def,
                    wanted: def.default_idx,
                    running: def.default_idx,
                    env_fixed: None,
                    source: super::super::Source::Default,
                })
                .collect(),
            unknown_keys: Vec::new(),
            menu: Menu::default(),
            manager: None,
            live: true,
            applied: false,
        };

        let vsync_opt_idx = find_opt(&s, "vsync").expect("vsync opt exists");
        assert!(s.opts[vsync_opt_idx].is_toggle());
        assert!(!s.opts[vsync_opt_idx].toggle_on());

        // Present on Page 0 (Display section) and Page 1 (Picture).
        let p0 = entries_for_page(&s, 0);
        let p0_pos = p0
            .iter()
            .position(|e| *e == Entry::Opt(vsync_opt_idx))
            .expect("vsync on Page 0");
        let p0_sel = selectable_rows(&p0);
        let p0_cursor = p0_sel.iter().position(|&r| r == p0_pos).unwrap();
        let p1 = entries_for_page(&s, 1);
        assert!(p1.contains(&Entry::Opt(vsync_opt_idx)), "vsync on Page 1 (Picture)");

        // Focus vsync on Page 0 and verify initial view (Off, not live, no pending restart).
        s.menu.open = true;
        s.menu.page = 0;
        s.menu.cursor[0] = p0_cursor;
        s.menu.top[0] = p0_pos.saturating_sub(2);
        let view0 = build_menu_view(&s);
        let row0 = view0
            .rows
            .iter()
            .find_map(|r| match r {
                MenuRow::Item { label, control, .. } if label == "V-Sync (no tearing)" => Some(control),
                _ => None,
            })
            .expect("V-Sync (no tearing) row visible");
        assert!(
            matches!(row0, RowControl::Toggle { on: false, live: false, amber_dot: false, pending_tag: None, .. }),
            "unexpected initial control: {row0:?}"
        );

        // Toggle On via F1 CONFIRM: saves `vsync = on` to settings.ini and `XIAOHU_VSYNC=1` to victory-settings.txt.
        act_on(&mut s, CONFIRM);
        let ini_on = std::fs::read_to_string(&ini_path).unwrap_or_default();
        let vic_on = std::fs::read_to_string(&vic_path).unwrap_or_default();
        let view1 = build_menu_view(&s);
        let row1 = view1
            .rows
            .iter()
            .find_map(|r| match r {
                MenuRow::Item { label, control, .. } if label == "V-Sync (no tearing)" => Some(control),
                _ => None,
            })
            .expect("V-Sync (no tearing) row visible after toggle");

        // Reload settings.ini text and confirm `vsync = on` parses back to Some(1).
        let reparsed_on = file::File::parse(&ini_on)
            .get("vsync")
            .and_then(|v| super::super::parse(s.opts[vsync_opt_idx].def, v));

        // Toggle back Off via F1 CONFIRM.
        act_on(&mut s, CONFIRM);
        let ini_off = std::fs::read_to_string(&ini_path).unwrap_or_default();
        let vic_off = std::fs::read_to_string(&vic_path).unwrap_or_default();
        let reparsed_off = file::File::parse(&ini_off)
            .get("vsync")
            .and_then(|v| super::super::parse(s.opts[vsync_opt_idx].def, v));

        assert!(
            matches!(
                row1,
                RowControl::Toggle {
                    on: true,
                    live: false,
                    amber_dot: true,
                    pending_tag: Some(_),
                    ..
                }
            ),
            "unexpected toggled control: {row1:?}"
        );
        assert!(ini_on.contains("vsync = on"), "{ini_on}");
        assert!(vic_on.contains("XIAOHU_VSYNC=1"), "{vic_on}");
        assert_eq!(reparsed_on, Some(Some(1)));
        assert!(ini_off.contains("vsync = off"), "{ini_off}");
        assert!(vic_off.contains("XIAOHU_VSYNC=0"), "{vic_off}");
        assert_eq!(reparsed_off, Some(Some(0)));
    }

    #[test]
    fn wheel_moves_the_selection_stops_at_both_ends_and_changes_no_value() {
        let _lang_guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _home = xiaohu_core::test_home::TestHome::new("menu-wheel");
        xiaohu_core::i18n::set_language(Some("en"));
        let mut s = sample_state();
        assert!(pending_restarts(&s).is_empty());
        let values = |s: &State| {
            (
                s.opts.iter().map(|o| o.wanted).collect::<Vec<_>>(),
                s.extras.iter().map(|e| e.wanted).collect::<Vec<_>>(),
            )
        };
        let before = values(&s);
        let rows = selectable_rows(&entries_for_page(&s, 0)).len();
        assert!(rows > WHEEL_MOST_A_POLL as usize + 4, "{rows}");
        s.menu.page = 0;
        s.menu.cursor[0] = 0;

        // Up on the first row: nothing (the keys wrap round to the last row; the wheel does not).
        assert!(!wheel_in(&mut s, 1, false));
        assert_eq!(s.menu.cursor[0], 0);
        // Down three notches: three rows.
        assert!(wheel_in(&mut s, -3, false));
        assert_eq!(s.menu.cursor[0], 3);
        assert_eq!(s.menu.last_input, InputDevice::Keyboard);
        // A fast spin moves at most WHEEL_MOST_A_POLL rows a poll.
        assert!(wheel_in(&mut s, -1000, false));
        assert_eq!(s.menu.cursor[0], 3 + WHEEL_MOST_A_POLL as usize);
        // Down to the last row, and no further (no wrap to the first).
        while wheel_in(&mut s, -1, false) {}
        assert_eq!(s.menu.cursor[0], rows - 1);
        assert!(!wheel_in(&mut s, -5, false));
        assert_eq!(s.menu.cursor[0], rows - 1);
        assert!(wheel_in(&mut s, 2, false));
        assert_eq!(s.menu.cursor[0], rows - 3);
        assert_eq!(values(&s), before, "the wheel changed a value");

        // Closed: nothing.
        s.menu.open = false;
        assert!(!wheel_in(&mut s, -1, false));
        assert_eq!(s.menu.cursor[0], rows - 3);
        s.menu.open = true;

        // Controls editor: same rule; nothing while a key is being bound.
        s.menu.controls_editor = Some(ControlsEditor::default());
        assert!(!wheel_in(&mut s, 1, false));
        assert!(wheel_in(&mut s, -2, false));
        assert_eq!(s.menu.controls_editor.as_ref().map(|e| e.cursor), Some(2));
        for _ in 0..controls_editor_rows() {
            wheel_in(&mut s, -1, false);
        }
        assert_eq!(s.menu.controls_editor.as_ref().map(|e| e.cursor), Some(controls_editor_rows() - 1));
        if let Some(ed) = s.menu.controls_editor.as_mut() {
            ed.cursor = 1;
            ed.capturing = Some(0);
        }
        assert!(!wheel_in(&mut s, -1, false));
        assert_eq!(s.menu.controls_editor.as_ref().map(|e| e.cursor), Some(1));
        s.menu.controls_editor = None;

        // Save import picker: its items and the Back row.
        s.menu.import_picker =
            Some(ImportPicker { items: vec!["a".into(), "b".into()], cursor: 0, top: 0, confirm: None });
        assert!(!wheel_in(&mut s, 1, false));
        assert!(wheel_in(&mut s, -5, false));
        assert_eq!(s.menu.import_picker.as_ref().map(|p| p.cursor), Some(2));
        s.menu.import_picker = None;
        assert_eq!(values(&s), before, "the wheel changed a value");
    }

    #[test]
    fn input_exact_menu_wheel_preserves_travel_and_drops_at_boundary() {
        let _guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _home = xiaohu_core::test_home::TestHome::new("menu-wheel-travel");
        let mut s = sample_state();
        s.menu.cursor[0] = 0;
        for (steps, expected) in [(-12, 8), (0, 12)] {
            assert!(wheel_in(&mut s, steps, true));
            assert_eq!(s.menu.cursor[0], expected);
        }
        s.menu.cursor[0] = 0;
        for expected in [6, 12] {
            assert!(wheel_in(&mut s, -6, true));
            assert_eq!(s.menu.cursor[0], expected);
        }
        assert!(wheel_in(&mut s, i32::MAX, true));
        assert!(wheel_in(&mut s, 0, true));
        assert_eq!((s.menu.cursor[0], s.menu.wheel_remaining), (0, 0));
        assert!(!wheel_in(&mut s, 0, true));
    }

    #[test]
    fn wheel_reaches_the_pending_restart_row_at_the_top_and_stops_there() {
        let _lang_guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _home = xiaohu_core::test_home::TestHome::new("menu-wheel-pending");
        xiaohu_core::i18n::set_language(Some("en"));
        let mut s = sample_state();
        let rt = find_extra(&s, "ray_tracing").unwrap();
        s.extras[rt].wanted = 1;
        assert!(!pending_restarts(&s).is_empty());
        let rows = selectable_rows(&entries_for_page(&s, 0)).len();
        s.menu.page = 0;
        s.menu.cursor[0] = 1;
        s.menu.on_pending_restart[0] = false;
        // Two notches up: the first setting, then the "Save & Restart now" row; then no further.
        assert!(wheel_in(&mut s, 2, false));
        assert!(s.menu.on_pending_restart[0]);
        assert!(!wheel_in(&mut s, 1, false));
        assert!(s.menu.on_pending_restart[0]);
        // Down from it: the first setting; at the last row it stops (the keys go round to the top row).
        assert!(wheel_in(&mut s, -1, false));
        assert!(!s.menu.on_pending_restart[0]);
        assert_eq!(s.menu.cursor[0], 0);
        s.menu.cursor[0] = rows - 1;
        assert!(!wheel_in(&mut s, -1, false));
        assert!(!s.menu.on_pending_restart[0]);
        assert_eq!(s.menu.cursor[0], rows - 1);
    }

    #[test]
    fn pending_save_and_restart_top_row_appears_only_with_pending_and_up_reaches_it() {
        let _lang_guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _home = xiaohu_core::test_home::TestHome::new("menu-top-restart-row");
        xiaohu_core::i18n::set_language(Some("en"));
        let mut s = sample_state();
        let rt = find_extra(&s, "ray_tracing").unwrap();
        let res = find_opt(&s, "resolution").unwrap();
        s.extras[rt].running = 1;
        s.extras[rt].wanted = 1;
        s.menu.cursor = [0; PAGE_COUNT];
        s.menu.top = [0; PAGE_COUNT];

        // 1. With nothing pending, no top Save & Restart row exists; first row is the section header.
        let view_none = build_menu_view(&s);
        assert!(matches!(view_none.rows.first(), Some(MenuRow::Section { .. })));
        assert!(!view_none.rows.iter().any(|r| matches!(
            r,
            MenuRow::Item { label, .. } if label.starts_with("Save & Restart now")
        )));
        let base_total = view_none.total_items;

        // 2. Make one restart-only change (ray_tracing off -> on): top row appears with "(1 change)".
        s.extras[rt].wanted = 2;
        let view_one = build_menu_view(&s);
        assert_eq!(view_one.total_items, base_total + 1);
        assert!(matches!(
            view_one.rows.first(),
            Some(MenuRow::Item {
                label,
                selected: false,
                control: RowControl::Action { badge, confirming: false },
                ..
            }) if label == "Save & Restart now (1 change)" && badge == "Enter Restarts"
        ));

        // 3. Make a second restart-only change (resolution 2560x1440 -> 1920x1080): "(2 changes)".
        let idx_1080 = s.opts[res]
            .def
            .choices
            .iter()
            .position(|c| c.text == "1920x1080")
            .unwrap();
        s.opts[res].wanted = Some(idx_1080);
        let view_two = build_menu_view(&s);
        assert!(matches!(
            view_two.rows.first(),
            Some(MenuRow::Item { label, selected: false, .. }) if label == "Save & Restart now (2 changes)"
        ));

        // 4. One Up from the first setting on Page 0 selects the top row; Down returns to the first setting.
        s.menu.page = 0;
        s.menu.cursor[0] = 0;
        s.menu.on_pending_restart[0] = false;
        act_on(&mut s, UP);
        assert!(s.menu.on_pending_restart[0]);
        let view_top_sel = build_menu_view(&s);
        assert_eq!(view_top_sel.current_index, 1);
        assert!(view_top_sel.info_amber);
        assert!(matches!(
            view_top_sel.rows.first(),
            Some(MenuRow::Item { label, selected: true, .. }) if label == "Save & Restart now (2 changes)"
        ));
        act_on(&mut s, DOWN);
        assert!(!s.menu.on_pending_restart[0]);
        assert_eq!(s.menu.cursor[0], 0);

        // 5. Same on Page 1 (Picture): top row appears above the first setting and one Up reaches it.
        s.menu.page = 1;
        s.menu.cursor[1] = 0;
        s.menu.on_pending_restart[1] = false;
        act_on(&mut s, UP);
        assert!(s.menu.on_pending_restart[1]);
        let view_p1 = build_menu_view(&s);
        assert!(matches!(
            view_p1.rows.first(),
            Some(MenuRow::Item { label, selected: true, .. }) if label == "Save & Restart now (2 changes)"
        ));

        // 6. Undoing all pending changes removes the top row completely and clears top-row focus.
        s.extras[rt].wanted = 1;
        s.opts[res].wanted = s.opts[res].running;
        let view_p1_undone = build_menu_view(&s);
        assert!(!view_p1_undone.rows.iter().any(|r| matches!(
            r,
            MenuRow::Item { label, .. } if label.starts_with("Save & Restart now")
        )));
        s.menu.page = 0;
        let view_p0_undone = build_menu_view(&s);
        assert_eq!(view_p0_undone.total_items, base_total);
        assert!(matches!(view_p0_undone.rows.first(), Some(MenuRow::Section { .. })));
    }

    #[test]
    fn jump_restart_shortcut_only_moves_selection_and_never_restarts() {
        let _lang_guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _home = xiaohu_core::test_home::TestHome::new("menu-jump-restart");
        xiaohu_core::i18n::set_language(Some("en"));

        // Verify input matcher: keyboard R (without Ctrl/Alt) and pad Y (0x20).
        assert_eq!(jump_restart_inputs(0, &[b'R']), (false, true));
        assert_eq!(jump_restart_inputs(0, &[0x11, b'R']), (false, false));
        assert_eq!(jump_restart_inputs(0, &[0x12, b'R']), (false, false));
        assert_eq!(jump_restart_inputs(JUMP_RESTART_PAD_BUTTON, &[]), (true, false));
        assert_eq!(jump_restart_inputs(0x4, &[]), (false, false));

        // 1. With nothing pending, jumping from Page 1 moves to Page 0 -> ACTIONS -> Save & Restart
        //    and does NOT trigger a restart, set a restart note, or close the menu.
        let mut s = sample_state();
        let rt = find_extra(&s, "ray_tracing").unwrap();
        s.extras[rt].running = 1;
        s.extras[rt].wanted = 1;
        s.menu.page = 1;
        s.menu.cursor[1] = 3;
        act_on(&mut s, JUMP_RESTART);
        assert!(s.menu.open);
        assert_eq!(s.menu.page, 0);
        assert!(!s.menu.on_pending_restart[0]);
        assert_eq!(s.menu.note, None);
        assert_eq!(s.menu.confirm_action, None);
        let entries = entries_for_page(&s, 0);
        let sel = selectable_rows(&entries);
        assert_eq!(
            entries[sel[s.menu.cursor[0]]],
            Entry::Action(Action::SaveAndRestart)
        );
        // Pressing the shortcut a second time still only keeps selection there and never restarts.
        act_on(&mut s, JUMP_RESTART);
        assert!(s.menu.open);
        assert_eq!(s.menu.note, None);
        assert_eq!(
            entries[sel[s.menu.cursor[0]]],
            Entry::Action(Action::SaveAndRestart)
        );

        // 2. With a pending change, jumping from anywhere on Page 1 selects the top row on Page 1
        //    and still does NOT trigger a restart.
        s.extras[rt].wanted = 2;
        s.menu.page = 1;
        s.menu.cursor[1] = 5;
        s.menu.top[1] = 4;
        act_on(&mut s, JUMP_RESTART);
        assert!(s.menu.open);
        assert_eq!(s.menu.page, 1);
        assert!(s.menu.on_pending_restart[1]);
        assert_eq!(s.menu.top[1], 0);
        assert_eq!(s.menu.note, None);
        // Pressing again does not restart.
        act_on(&mut s, JUMP_RESTART);
        assert!(s.menu.open);
        assert_eq!(s.menu.note, None);

        // 3. Footer hint shows the localized label and active key for Keyboard / Xbox / PlayStation.
        s.menu.last_input = InputDevice::Keyboard;
        let vk = build_menu_view(&s);
        assert_eq!(
            vk.footer_restart,
            Some(("R".to_owned(), "SAVE & RESTART".to_owned(), true))
        );
        xiaohu_core::i18n::set_language(Some("de"));
        let vde = build_menu_view(&s);
        assert_eq!(
            vde.footer_restart,
            Some(("R".to_owned(), "SPEICHERN & NEUSTART".to_owned(), true))
        );
        xiaohu_core::i18n::set_language(Some("es"));
        let ves = build_menu_view(&s);
        assert_eq!(
            ves.footer_restart,
            Some(("R".to_owned(), "GUARDAR Y REINICIAR".to_owned(), true))
        );
        xiaohu_core::i18n::set_language(Some("en"));
    }

    #[test]
    fn actions_order_puts_close_and_save_restart_first_and_exit_game_last_with_confirmations_intact() {
        let _lang_guard = I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _home = xiaohu_core::test_home::TestHome::new("menu-actions-order");
        xiaohu_core::i18n::set_language(Some("en"));
        let mut s = sample_state();
        let rt = find_extra(&s, "ray_tracing").unwrap();
        s.extras[rt].running = 1;
        s.extras[rt].wanted = 1;

        let entries = entries_for_page(&s, 0);
        let actions_hdr = entries
            .iter()
            .position(|&e| e == Entry::Section("menu.section.actions"))
            .expect("ACTIONS section on Page 0");
        let actions: Vec<Action> = entries[actions_hdr + 1..]
            .iter()
            .map(|&e| match e {
                Entry::Action(a) => a,
                _ => panic!("expected only Action entries after ACTIONS header"),
            })
            .collect();
        assert_eq!(
            actions,
            vec![
                Action::Close,
                Action::SaveAndRestart,
                Action::ExportSave,
                Action::ImportSave,
                Action::ResetDefaults,
                Action::PreloadShaders,
                Action::ExitGame,
            ]
        );
        assert_eq!(actions.last().copied(), Some(Action::ExitGame));

        // Verify two-press confirmations remain unchanged for ResetDefaults, PreloadShaders, and ExitGame.
        let sel = selectable_rows(&entries);
        for destructive in [Action::ResetDefaults, Action::PreloadShaders, Action::ExitGame] {
            let idx = sel
                .iter()
                .position(|&flat| entries[flat] == Entry::Action(destructive))
                .unwrap();
            s.menu.cursor[0] = idx;
            s.menu.confirm_action = None;
            s.menu.note = None;
            act_on(&mut s, CONFIRM);
            assert_eq!(
                s.menu.confirm_action,
                Some(destructive),
                "first press on destructive action must arm two-press confirmation"
            );
            assert!(s.menu.open, "first press must not close or execute");
            // BACK cancels confirmation without closing the menu.
            act_on(&mut s, BACK);
            assert_eq!(s.menu.confirm_action, None);
            assert!(s.menu.open);
        }

        // Save & Restart (both in ACTIONS and via the top pending row) keeps its existing 1-press rule
        // (with no VICTORY_MENU_PLAY in test env, trigger_restart writes the saved note without arming confirm_action).
        if std::env::var("VICTORY_MENU_PLAY").ok().filter(|v| !v.trim().is_empty()).is_none() {
            let sr_idx = sel
                .iter()
                .position(|&flat| entries[flat] == Entry::Action(Action::SaveAndRestart))
                .unwrap();
            s.menu.cursor[0] = sr_idx;
            s.menu.note = None;
            act_on(&mut s, CONFIRM);
            assert_eq!(s.menu.confirm_action, None);
            assert!(
                s.menu.note.as_deref().is_some_and(|n| n.contains("Saved.")),
                "expected Save & Restart to run on first press, got {:?}",
                s.menu.note
            );

            // Top pending row runs the exact same Save & Restart path.
            s.extras[rt].wanted = 2;
            s.menu.on_pending_restart[0] = true;
            s.menu.note = None;
            act_on(&mut s, CONFIRM);
            assert_eq!(s.menu.confirm_action, None);
            assert!(
                s.menu.note.as_deref().is_some_and(|n| n.contains("Saved.")),
                "expected top Save & Restart row to run on first press, got {:?}",
                s.menu.note
            );
        }

        // Optional preview export for visual review of after-*.png across 720p & 1080p.
        if let Ok(dir) = std::env::var("XIAOHU_MENU_RESTART_PREVIEW_DIR")
            && !dir.trim().is_empty()
        {
            let dir = std::path::Path::new(dir.trim());

            // 1. Nothing pending (Page 0 top, keyboard style).
            let mut s_none = sample_state();
            let rt_i = find_extra(&s_none, "ray_tracing").unwrap();
            s_none.extras[rt_i].running = 1;
            s_none.extras[rt_i].wanted = 1;
            s_none.menu.cursor[0] = 0;
            s_none.menu.top[0] = 0;
            s_none.menu.last_input = InputDevice::Keyboard;
            let v_none = build_menu_view(&s_none);
            for (w, h, tag) in [(1280u32, 720u32, "720p"), (1920, 1080, "1080p")] {
                let (rw, rh, rgba) = overlay::render_menu_rgba(&v_none, w, h);
                write_composited_preview(&dir.join(format!("after-none-{tag}.png")), rw, rh, &rgba);
            }

            // 2. Two restart-only changes pending (Resolution + Ray Tracing), top row selected.
            let mut s_pend = sample_state();
            let rt_i = find_extra(&s_pend, "ray_tracing").unwrap();
            s_pend.extras[rt_i].running = 1;
            s_pend.extras[rt_i].wanted = 2;
            let res_i = find_opt(&s_pend, "resolution").unwrap();
            let idx_1080 = s_pend.opts[res_i]
                .def
                .choices
                .iter()
                .position(|c| c.text == "1920x1080")
                .unwrap();
            s_pend.opts[res_i].wanted = Some(idx_1080);
            s_pend.menu.cursor[0] = 0;
            s_pend.menu.on_pending_restart[0] = true;
            s_pend.menu.top[0] = 0;
            s_pend.menu.last_input = InputDevice::Keyboard;
            let v_pend = build_menu_view(&s_pend);
            for (w, h, tag) in [(1280u32, 720u32, "720p"), (1920, 1080, "1080p")] {
                let (rw, rh, rgba) = overlay::render_menu_rgba(&v_pend, w, h);
                write_composited_preview(&dir.join(format!("after-pending-{tag}.png")), rw, rh, &rgba);
            }

            // 3. Bottom ACTIONS section (1080p) and post-close notice (1080p).
            let entries = entries_for_page(&s_none, 0);
            let sel = selectable_rows(&entries);
            let sr_sel = sel
                .iter()
                .position(|&flat| entries[flat] == Entry::Action(Action::SaveAndRestart))
                .unwrap();
            s_none.menu.cursor[0] = sr_sel;
            s_none.menu.top[0] = entries.len().saturating_sub(VISIBLE);
            let v_act = build_menu_view(&s_none);
            let (aw, ah, argba) = overlay::render_menu_rgba(&v_act, 1920, 1080);
            write_composited_preview(&dir.join("after-actions-1080p.png"), aw, ah, &argba);

            let notice = format_pending_notice(&pending_restarts(&s_pend)).unwrap();
            let (nw, nh, nrgba) = overlay::render_notice_rgba(&notice, 1920, 1080);
            write_composited_preview(&dir.join("after-notice-1080p.png"), nw, nh, &nrgba);

            // 4. German 720p with 2 pending changes to verify longest European strings fit cleanly.
            xiaohu_core::i18n::set_language(Some("de"));
            let v_de = build_menu_view(&s_pend);
            let (dw, dh, drgba) = overlay::render_menu_rgba(&v_de, 1280, 720);
            write_composited_preview(&dir.join("after-pending-de-720p.png"), dw, dh, &drgba);
            xiaohu_core::i18n::set_language(Some("en"));
        }
    }

    #[test]
    fn a_pad_alone_leaves_the_wait_for_a_key_and_clears_a_binding() {
        use crate::modules::gameinput::bindings::{self, TargetAction};
        const A_BUTTON: u32 = 0x4;

        let _i18n_lock = crate::settings::I18N_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _mouse_lock = crate::modules::gameinput::mouse::test_lock();
        let _bind_lock = bindings::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        xiaohu_core::i18n::set_language(Some("en"));
        let _home = xiaohu_core::test_home::TestHome::new("pad-alone");
        bindings::reset_all();

        // A on a key's row waits for a key; B, pressed anew, leaves the wait and
        // not the editor.
        let mut s = sample_state();
        s.menu.open = true;
        s.menu.controls_editor = Some(ControlsEditor { cursor: CTRL_OPT_ROWS, ..Default::default() });
        let waits = |s: &State| s.menu.controls_editor.as_ref().expect("the editor is open").capturing.is_some();
        take_in(&mut s, CONFIRM, A_BUTTON, &[]);
        assert!(waits(&s));
        take_in(&mut s, 0, 0, &[]);
        assert!(waits(&s));
        take_in(&mut s, BACK, CANCEL_PAD_BUTTON, &[]);
        assert!(!waits(&s));
        take_in(&mut s, BACK, CANCEL_PAD_BUTTON, &[]);
        take_in(&mut s, 0, 0, &[]);
        assert!(s.menu.controls_editor.is_some());
        // The next B goes back from the editor.
        take_in(&mut s, BACK, CANCEL_PAD_BUTTON, &[]);
        assert!(s.menu.controls_editor.is_none());

        // X on a button's row takes its action away.
        s.menu.pad_bindings_editor = Some(PadBindingsEditor { cursor: 1, ..Default::default() });
        take_in(&mut s, RIGHT, 0, &[]);
        assert_eq!(bindings::action_for_button(0), TargetAction::Disabled);
        take_in(&mut s, 0, 0, &[]);
        take_in(&mut s, 0, CLEAR_PAD_BUTTON, &[]);
        assert_eq!(bindings::action_for_button(0), TargetAction::Default);
        assert_eq!(editor_keys(MenuPromptStyle::Xbox).change, "L/R / X");
        assert_eq!(editor_keys(MenuPromptStyle::Keyboard).back, "ESC");
        bindings::reset_all();
        overlay::hide();
    }

    #[test]
    fn pad_bindings_editor_cycles_clears_finds_and_resets() {
        use crate::modules::gameinput::bindings::{self, PADDLE_R1_BIT, TargetAction};

        let _i18n_lock = crate::settings::I18N_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _bind_lock = bindings::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        xiaohu_core::i18n::set_language(Some("en"));
        let home = xiaohu_core::test_home::TestHome::new("pad-bind-editor");
        let saved = || std::fs::read_to_string(home.victory_settings()).unwrap_or_default();
        bindings::reset_all();

        let mut s = sample_state();
        s.menu.open = true;
        s.menu.pad_bindings_editor = Some(PadBindingsEditor::default());

        // Row 0 is "Find a button": CONFIRM enters listening mode, pressing Paddle R1 jumps to its row.
        act_on(&mut s, CONFIRM);
        assert!(s.menu.pad_bindings_editor.as_ref().unwrap().finding);
        assert!(poll_pad_bindings_find(&mut s, PADDLE_R1_BIT, &[]));
        let paddle_idx = bindings::button_index("paddle_r1").unwrap();
        let ed = s.menu.pad_bindings_editor.as_ref().unwrap();
        assert!(!ed.finding);
        assert_eq!(ed.cursor, 1 + paddle_idx);

        // RIGHT cycles Default -> Disabled (`none`), and writes `bind_paddle_r1 = none` to settings file.
        act_on(&mut s, RIGHT);
        assert_eq!(
            bindings::action_for_button(paddle_idx),
            TargetAction::Disabled
        );
        assert_eq!(s.file.get("bind_paddle_r1"), Some("none"));

        // Second RIGHT moves Disabled -> Menu (`menu`).
        act_on(&mut s, RIGHT);
        assert_eq!(bindings::action_for_button(paddle_idx), TargetAction::Menu);
        assert_eq!(s.file.get("bind_paddle_r1"), Some("menu"));
        // The launcher reads the same choice.
        assert!(saved().contains("XIAOHU_PAD_BIND_PADDLE_R1=menu\r\n"), "{:?}", saved());

        // Clear selected row returns it to Default and removes the key from settings file.
        assert!(try_clear_selected_pad_binding(&mut s));
        assert_eq!(
            bindings::action_for_button(paddle_idx),
            TargetAction::Default
        );
        assert_eq!(s.file.get("bind_paddle_r1"), None);
        assert!(saved().contains("XIAOHU_PAD_BIND_PADDLE_R1=\r\n"), "{:?}", saved());

        // Set a binding again, move to Reset row, verify two-press confirmation clears it.
        act_on(&mut s, RIGHT);
        assert_eq!(
            bindings::action_for_button(paddle_idx),
            TargetAction::Disabled
        );
        // Set a Create+button chord too, then verify Reset All clears both.
        let chord_start = 1 + bindings::BUTTON_COUNT;
        let first_chord_btn = bindings::create_chord_buttons()[0];
        s.menu.pad_bindings_editor.as_mut().unwrap().cursor = chord_start;
        act_on(&mut s, RIGHT);
        assert_eq!(
            bindings::action_for_create_chord(first_chord_btn),
            TargetAction::Disabled
        );
        let chord_key = bindings::setting_key_for_create_chord(first_chord_btn);
        assert_eq!(s.file.get(&chord_key), Some("none"));

        let reset_row = chord_start + bindings::create_chord_buttons().len();
        s.menu.pad_bindings_editor.as_mut().unwrap().cursor = reset_row;
        act_on(&mut s, CONFIRM);
        assert!(s.menu.pad_bindings_editor.as_ref().unwrap().confirm_reset);
        assert_eq!(
            bindings::action_for_button(paddle_idx),
            TargetAction::Disabled
        );
        act_on(&mut s, CONFIRM);
        assert!(!s.menu.pad_bindings_editor.as_ref().unwrap().confirm_reset);
        assert_eq!(
            bindings::action_for_button(paddle_idx),
            TargetAction::Default
        );
        assert_eq!(
            bindings::action_for_create_chord(first_chord_btn),
            TargetAction::Default
        );
        assert_eq!(s.file.get("bind_paddle_r1"), None);
        assert_eq!(s.file.get(&chord_key), None);

        // View renders cleanly and BACK exits the sub-screen.
        let view = build_menu_view(&s);
        assert_eq!(view.page_badge.as_deref(), Some("PAD"));
        assert!(!view.rows.is_empty());
        act_on(&mut s, BACK);
        assert!(s.menu.pad_bindings_editor.is_none());
    }
}

#[cfg(test)]
mod swallow_tests {
    use super::*;
    use super::tests::sample_state;

    #[test]
    fn post_close_step_clears_swallow_on_release_and_reports_expiry_when_stuck() {
        let t0 = Instant::now();
        let mut sw = Some(Swallow::start(TOGGLE, 0x3, &[0x79], t0));
        // Held immediately after close: returns only the held menu mask and keeps swallow armed.
        assert_eq!(
            post_close_step(&mut sw, 0x3, &[0x79], t0 + Duration::from_millis(50)),
            (SwallowMask { pad_buttons: 0x3, vks: vec![0x79] }, None)
        );
        assert!(sw.is_some());
        // Released cleanly: empty mask, clears swallow, no expiry warning.
        assert_eq!(
            post_close_step(&mut sw, 0, &[], t0 + Duration::from_millis(80)),
            (SwallowMask::default(), None)
        );
        assert!(sw.is_none());
        // Subsequent polls with no swallow stay unblocked.
        assert_eq!(
            post_close_step(&mut sw, 0, &[b'W'], t0 + Duration::from_millis(100)),
            (SwallowMask::default(), None)
        );

        // Stuck menu key hitting SWALLOW_MAX: clears swallow and reports the stuck mask.
        let mut stuck = Some(Swallow::start(TOGGLE, 0, &[0x79], t0));
        assert_eq!(
            post_close_step(&mut stuck, 0, &[0x79], t0 + SWALLOW_MAX),
            (
                SwallowMask::default(),
                Some(SwallowMask { pad_buttons: 0, vks: vec![0x79] }),
            )
        );
        assert!(stuck.is_none());
    }

    #[test]
    fn swallow_ignores_non_menu_keys_mouse_and_non_menu_pad_buttons_held_at_close() {
        const X_BTN: u32 = 0x10;
        const L3_BTN: u32 = 0x1000;
        const R3_BTN: u32 = 0x2000;
        const B_BTN: u32 = 0x8;
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(20);

        // Walking (W), mouse button (0x01), Shift (0xA0), phantom OEM VK (0xFF),
        // and non-menu pad buttons (X, L3, R3) held alongside Esc + B at close:
        // only Esc and B are captured.
        let mut sw = Some(Swallow::start(
            BACK,
            B_BTN | X_BTN | L3_BTN | R3_BTN,
            &[b'W', 0x01, 0xA0, 0xFF, 0x1B],
            t0,
        ));
        let (mask, expired) = post_close_step(
            &mut sw,
            B_BTN | X_BTN | L3_BTN | R3_BTN,
            &[b'W', 0x01, 0xA0, 0xFF, 0x1B],
            t1,
        );
        assert_eq!(expired, None);
        assert_eq!(mask, SwallowMask { pad_buttons: B_BTN, vks: vec![0x1B] });

        // Once Esc and B release, held W / mouse / phantom VK / non-menu pad buttons
        // do NOT keep swallow armed.
        let (mask_after, expired_after) = post_close_step(
            &mut sw,
            X_BTN | L3_BTN | R3_BTN,
            &[b'W', 0x01, 0xA0, 0xFF],
            t1 + Duration::from_millis(20),
        );
        assert_eq!(expired_after, None);
        assert!(mask_after.is_empty());
        assert!(sw.is_none());

        // Closing while only non-menu inputs are held creates an empty swallow.
        let non_menu_only = Swallow::start(0, X_BTN | L3_BTN, &[b'W', 0x01, 0xFF], t0);
        assert!(non_menu_only.is_empty());
        assert!(!non_menu_only.active(0, X_BTN | L3_BTN, &[b'W', 0x01, 0xFF], t1));
    }

    #[test]
    fn an_arrow_the_player_walks_with_is_not_held_back_at_the_close() {
        // Up walks, Left is the D-pad's: only Up goes to the title at once.
        let down = [0x1B, 0x26, 0x25, b'W'];
        let at_close = keys_at_close(&down, |vk| vk == 0x26);
        let sw = Swallow::start(BACK | UP, 0, &at_close, Instant::now());
        assert_eq!(sw.vks, [0x1B, 0x25]);
        // The key that closes the menu is held back whatever it is bound to.
        assert_eq!(keys_at_close(&[0x0D, 0x1B, 0x70], |_| true), [0x0D, 0x1B, 0x70]);
    }

    #[test]
    fn swallow_releases_each_menu_key_and_button_individually() {
        const MENU_BTN: u32 = 0x1;
        const VIEW_BTN: u32 = 0x2;
        let t0 = Instant::now();

        // Controller chord: View + Menu held at close.
        let mut pad_sw = Some(Swallow::start(TOGGLE, VIEW_BTN | MENU_BTN, &[], t0));
        // Release View while Menu stays held: only Menu remains swallowed.
        let (m1, _) = post_close_step(&mut pad_sw, MENU_BTN, &[], t0 + Duration::from_millis(20));
        assert_eq!(m1, SwallowMask { pad_buttons: MENU_BTN, vks: vec![] });
        // Re-pressing View while Menu is still held must NOT swallow View again.
        let (m2, _) = post_close_step(&mut pad_sw, VIEW_BTN | MENU_BTN, &[], t0 + Duration::from_millis(40));
        assert_eq!(m2, SwallowMask { pad_buttons: MENU_BTN, vks: vec![] });
        // Releasing Menu clears swallow completely.
        let (m3, _) = post_close_step(&mut pad_sw, VIEW_BTN, &[], t0 + Duration::from_millis(60));
        assert!(m3.is_empty());
        assert!(pad_sw.is_none());

        // Keyboard: Enter (0x0D) + Down (0x28) held at close.
        let mut kb_sw = Some(Swallow::start(CONFIRM | DOWN, 0, &[0x0D, 0x28], t0));
        // Release Enter while Down stays held: only Down stays swallowed.
        let (k1, _) = post_close_step(&mut kb_sw, 0, &[0x28, b'W'], t0 + Duration::from_millis(20));
        assert_eq!(k1, SwallowMask { pad_buttons: 0, vks: vec![0x28] });
        // Re-pressing Enter while Down is still held passes Enter through immediately.
        let (k2, _) = post_close_step(&mut kb_sw, 0, &[0x0D, 0x28, b'W'], t0 + Duration::from_millis(40));
        assert_eq!(k2, SwallowMask { pad_buttons: 0, vks: vec![0x28] });
        // Releasing Down clears swallow completely.
        let (k3, _) = post_close_step(&mut kb_sw, 0, &[0x0D, b'W'], t0 + Duration::from_millis(60));
        assert!(k3.is_empty());
        assert!(kb_sw.is_none());
    }

    #[test]
    fn closing_swallow_ignores_unrelated_keys_and_analog_drift() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(20);
        // Closed via Esc (0x1B) or gamepad B (bit 0x8):
        let sw = Swallow::start(BACK, 0x8, &[0x1B], t0);
        assert!(sw.active(BACK, 0x8, &[0x1B], t1));
        assert!(sw.active(0, 0x8, &[], t1));
        assert!(sw.active(0, 0, &[0x1B], t1));
        // Once closing inputs are released, unrelated movement keys, other
        // buttons, or analog stick drift (which does not set pad_buttons)
        // must not keep input blocked.
        assert!(!sw.active(0, 0, &[b'W'], t1));
        assert!(!sw.active(0, 0x4, &[], t1));
        assert!(!sw.active(0, 0, &[], t1));
    }

    #[test]
    fn closing_swallow_holds_controller_chord_until_both_buttons_release() {
        const VIEW: u32 = 0x2;
        const MENU: u32 = 0x1;
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(20);
        let sw = Swallow::start(TOGGLE, VIEW | MENU, &[], t0);
        // Releasing View while Menu is still held keeps swallowing Menu so Pause does not leak.
        assert!(sw.active(0, MENU, &[], t1));
        // Once both buttons release, input resumes immediately.
        assert!(!sw.active(0, 0, &[], t1));
    }

    #[test]
    fn closing_swallow_keeps_slow_one_second_chord_swallowed_until_release_or_cap() {
        const VIEW: u32 = 0x2;
        const MENU: u32 = 0x1;
        let t0 = Instant::now();
        let sw = Swallow::start(TOGGLE, VIEW | MENU, &[], t0);
        let at_1s = t0 + Duration::from_secs(1);
        // Holding View+Menu for ~1 s (or releasing Menu first while View is
        // still held) must remain swallowed so View does not leak and open the
        // world map right after closing F1/F10.
        assert!(sw.active(TOGGLE, VIEW | MENU, &[], at_1s));
        assert!(sw.active(0, VIEW, &[], at_1s));
        // Releasing the chord resumes title input immediately.
        assert!(!sw.active(0, 0, &[], at_1s + Duration::from_millis(50)));
        // If the chord stays held through the 2 s safety cap, input resumes at the cap.
        assert!(!sw.active(TOGGLE, VIEW | MENU, &[], t0 + SWALLOW_MAX));
    }

    #[test]
    fn closing_swallow_expires_at_deadline_even_if_key_stays_stuck() {
        let t0 = Instant::now();
        let sw = Swallow::start(TOGGLE, 0, &[0x79], t0);
        assert!(sw.active(TOGGLE, 0, &[0x79], t0 + Duration::from_secs(1)));
        assert!(!sw.active(TOGGLE, 0, &[0x79], t0 + SWALLOW_MAX));
    }

    #[test]
    fn menu_header_and_about_texts_use_core_version() {
        let expected_brand = format!("XIAOHU v{}", xiaohu_core::VERSION);
        assert_eq!(split_title("XIAOHU // SETTINGS", "SETTINGS"), (expected_brand.clone(), "SETTINGS".to_owned()));
        assert_eq!(split_title("Settings", "SETTINGS"), (expected_brand, "SETTINGS".to_owned()));
        let brand = format!("Xiaohu v{}", xiaohu_core::VERSION);
        assert!(action_about(Action::PreloadShaders).contains(&brand));
        assert!(action_about(Action::Close).contains(&brand));
    }

    #[test]
    fn launch_gate_restart_relaunch_preserves_and_sets_launch_token() {
        assert!(
            !RESTART_CLEAR_ENV.contains(&"XIAOHU_LAUNCHED_BY"),
            "RESTART_CLEAR_ENV must not clear XIAOHU_LAUNCHED_BY"
        );
        let cmd = restart_powershell_command("scripts\\play-foxhound.ps1", "-SeriesS", false);
        assert!(cmd.contains("$env:XIAOHU_LAUNCHED_BY='xiaohu-launcher'"));
    }

    #[test]
    fn fg_needs_upscaler_note_fires_when_fg_is_on_and_upscaler_is_off() {
        let note_up = fg_needs_upscaler_note("upscaler", Some("off"), true, true);
        assert!(note_up.is_some_and(|s| s.to_ascii_lowercase().contains("frame generation needs an upscaler")));

        let note_fg = fg_needs_upscaler_note("frame_generation", Some("2x"), true, true);
        assert!(note_fg.is_some_and(|s| s.to_ascii_lowercase().contains("frame generation needs an upscaler")));

        // No hint when FG is off or upscaler is active.
        assert_eq!(fg_needs_upscaler_note("upscaler", Some("off"), true, false), None);
        assert_eq!(fg_needs_upscaler_note("upscaler", Some("dlss"), false, true), None);
        assert_eq!(fg_needs_upscaler_note("frame_generation", Some("off"), true, false), None);
        assert_eq!(fg_needs_upscaler_note("frame_generation", Some("2x"), false, true), None);
        assert_eq!(fg_needs_upscaler_note("resolution", Some("1920x1080"), true, true), None);
    }

    #[test]
    fn mfg_unlocker_sits_next_to_frame_generation_and_triggers_pending_restart() {
        let fg_pos = PAGE0_LAYOUT
            .iter()
            .position(|item| *item == Page0Item::Opt("frame_generation"))
            .expect("frame_generation in PAGE0_LAYOUT");
        assert_eq!(
            PAGE0_LAYOUT.get(fg_pos + 1),
            Some(&Page0Item::Opt("mfg_unlocker")),
            "mfg_unlocker must sit right after frame_generation in Frame Gen / Performance"
        );
        assert!(RESTART_CLEAR_ENV.contains(&"XIAOHU_MFG_UNLOCKER"));
        assert!(RESTART_CLEAR_ENV.contains(&"VICTORY_MFG_UNLOCKER"));

        let mut s = State {
            path: std::path::PathBuf::new(),
            file: file::File::parse(""),
            opts: xiaohu_game::settings::SETTINGS
                .iter()
                .map(|def| crate::settings::Opt {
                    def,
                    wanted: None,
                    running: None,
                    running_env: None,
                    queued: None,
                    title: None,
                    env: None,
                    source: crate::settings::Source::Default,
                })
                .collect(),
            extras: crate::settings::EXTRAS
                .iter()
                .map(|def| crate::settings::ExtraOpt {
                    def,
                    wanted: def.default_idx,
                    running: def.default_idx,
                    env_fixed: None,
                    source: crate::settings::Source::Default,
                })
                .collect(),
            unknown_keys: Vec::new(),
            menu: Menu::default(),
            manager: None,
            live: true,
            applied: false,
        };
        let idx = find_opt(&s, "mfg_unlocker").expect("mfg_unlocker opt");
        assert!(s.opts[idx].is_toggle());
        assert!(!s.opts[idx].toggle_on());
        assert!(s.opts[idx].is_restart_only(true));
        assert!(pending_restarts(&s).is_empty());

        // Switching wanted to on (index 1) marks a pending restart change while running stays off.
        s.opts[idx].wanted = Some(1);
        let pending = pending_restarts(&s);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].key, "mfg_unlocker");
        assert_eq!(pending[0].in_effect_canonical, "off");
        assert_eq!(pending[0].saved_canonical, "on");
    }

    #[test]
    fn controls_bindings_are_covered_by_compiled_i18n_catalog() {
        let _lang_guard = crate::settings::I18N_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let langs: Vec<&'static str> = xiaohu_core::i18n::languages().map(|(t, _)| t).collect();
        for &lang in &langs {
            xiaohu_core::i18n::set_language(Some(lang));
            for meta in crate::modules::gameinput::mouse::CONTROLS {
                let label_key = format!("controls.bind.{}.label", meta.key);
                let about_key = format!("controls.bind.{}.about", meta.key);
                assert!(
                    xiaohu_core::i18n::lookup(&label_key).is_some_and(|s| !s.is_empty()),
                    "{lang}: missing i18n key {label_key}"
                );
                assert!(
                    xiaohu_core::i18n::lookup(&about_key).is_some_and(|s| !s.is_empty()),
                    "{lang}: missing i18n key {about_key}"
                );
            }
        }
        xiaohu_core::i18n::set_language(Some("en"));
    }

    #[test]
    fn controls_editor_localizes_rows_and_bindings_in_non_english_locale() {
        let _lang_guard = crate::settings::I18N_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut s = State {
            path: std::path::PathBuf::new(),
            file: file::File::parse(""),
            opts: xiaohu_game::settings::SETTINGS
                .iter()
                .map(|def| crate::settings::Opt {
                    def,
                    wanted: None,
                    running: None,
                    running_env: None,
                    queued: None,
                    title: None,
                    env: None,
                    source: crate::settings::Source::Default,
                })
                .collect(),
            extras: crate::settings::EXTRAS
                .iter()
                .map(|def| crate::settings::ExtraOpt {
                    def,
                    wanted: def.default_idx,
                    running: def.default_idx,
                    env_fixed: None,
                    source: crate::settings::Source::Default,
                })
                .collect(),
            unknown_keys: Vec::new(),
            menu: Menu::default(),
            manager: None,
            live: true,
            applied: false,
        };
        s.menu.controls_editor = Some(ControlsEditor {
            cursor: CTRL_OPT_ROWS,
            top: 0,
            capturing: None,
            capture_ignore: Vec::new(),
            confirm_reset: false,
        });
        xiaohu_core::i18n::set_language(Some("de"));
        let view_top = build_menu_view(&s);
        assert!(view_top.rows.iter().any(|r| matches!(
            r,
            MenuRow::Item { label, .. } if label == xiaohu_core::i18n::text("controls.profile.label")
        )));
        assert!(view_top.rows.iter().any(|r| matches!(
            r,
            MenuRow::Item { label, .. } if label == xiaohu_core::i18n::text("controls.sensitivity.label")
        )));
        s.menu.controls_editor.as_mut().unwrap().top = CTRL_OPT_ROWS;
        let view_binds = build_menu_view(&s);
        let first_key = crate::modules::gameinput::mouse::CONTROLS[0].key;
        let expected_label = control_bind_label(first_key, "");
        assert!(view_binds.rows.iter().any(|r| matches!(
            r,
            MenuRow::Item { label, .. } if label == expected_label
        )));
        assert!(view_binds
            .info_text
            .contains(control_bind_about(first_key, "")));
        xiaohu_core::i18n::set_language(Some("en"));
    }

    #[test]
    fn f10_upscaler_mode_lists_native_and_ultra_quality_and_shows_series_s_clamp() {
        let _lang_lock = super::super::I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        xiaohu_core::i18n::set_language(Some("en"));
        let mut s = State {
            path: std::path::PathBuf::new(),
            file: super::file::File::parse(""),
            opts: crate::settings::SETTINGS
                .iter()
                .map(|def| crate::settings::Opt {
                    def,
                    title: None,
                    wanted: None,
                    running: None,
                    running_env: None,
                    queued: None,
                    env: None,
                    source: crate::settings::Source::Default,
                })
                .collect(),
            extras: Vec::new(),
            unknown_keys: Vec::new(),
            manager: None,
            live: true,
            menu: Menu::default(),
            applied: false,
        };
        let up_idx = s
            .opts
            .iter()
            .position(|o| o.def.key == "upscaler_mode")
            .expect("upscaler_mode option exists");
        let native_choice = s.opts[up_idx]
            .def
            .choices
            .iter()
            .position(|c| c.text == "native")
            .expect("native selectable in F10");
        let uq_choice = s.opts[up_idx]
            .def
            .choices
            .iter()
            .position(|c| c.text == "ultra quality")
            .expect("ultra quality selectable in F10");

        // Locate upscaler_mode's selectable row index on page 0.
        let entries = entries_for_page(&s, 0);
        let sel = selectable_rows(&entries);
        let row_cursor = sel
            .iter()
            .position(|&idx| entries[idx] == Entry::Opt(up_idx))
            .expect("upscaler_mode on page 0");
        s.menu.page = 0;
        s.menu.cursor[0] = row_cursor;

        // Ultra Quality is NOT clamped on Series S.
        s.opts[up_idx].wanted = Some(uq_choice);
        s.opts[up_idx].running = Some(uq_choice);
        let v_uq = build_menu_view_for_console(&s, true);
        assert!(!v_uq.info_amber, "ultra quality should not show Series S clamp warning: {}", v_uq.info_text);
        assert!(v_uq.rows.iter().any(|r| matches!(
            r,
            MenuRow::Item {
                control: RowControl::Choice { value, amber_dot, .. },
                ..
            } if value == "Ultra Quality" && !amber_dot
        )));

        // Native on Series S shows the clamp in both the row value and amber footer with Series X hint.
        s.opts[up_idx].wanted = Some(native_choice);
        s.opts[up_idx].running = Some(native_choice);
        let v_ss = build_menu_view_for_console(&s, true);
        assert!(v_ss.info_amber, "native on Series S must highlight info amber");
        assert!(
            v_ss.info_text.contains("Quality") && v_ss.info_text.contains("Series X"),
            "unexpected Series S clamp text: {}",
            v_ss.info_text
        );
        assert!(v_ss.rows.iter().any(|r| matches!(
            r,
            MenuRow::Item {
                control: RowControl::Choice { value, amber_dot, .. },
                ..
            } if value.contains("Native / DLAA") && value.contains("Quality") && *amber_dot
        )));

        // Native set via env on Series S still shows the clamp notice.
        s.opts[up_idx].env = Some(("dlaa".to_owned(), 1.0));
        let v_ss_env = build_menu_view_for_console(&s, true);
        assert!(v_ss_env.info_amber);
        assert!(
            v_ss_env.info_text.contains("Quality") && v_ss_env.info_text.contains("Series X"),
            "unexpected Series S env clamp text: {}",
            v_ss_env.info_text
        );
        s.opts[up_idx].env = None;

        // Native on Series X is NOT clamped.
        let v_sx = build_menu_view_for_console(&s, false);
        assert!(!v_sx.info_amber, "native on Series X must not warn about clamp: {}", v_sx.info_text);
        assert!(v_sx.rows.iter().any(|r| matches!(
            r,
            MenuRow::Item {
                control: RowControl::Choice { value, amber_dot, .. },
                ..
            } if value == "Native / DLAA" && !amber_dot
        )));
    }

    #[test]
    fn restart_creation_flags_only_adds_normal_priority_when_raised() {
        assert_eq!(restart_creation_flags(false), CREATE_NEW_CONSOLE);
        assert_eq!(
            restart_creation_flags(true),
            CREATE_NEW_CONSOLE | NORMAL_PRIORITY_CLASS
        );
    }

    #[test]
    fn restart_wait_old_defaults_on_and_primary_beats_alias() {
        use std::ffi::OsStr;
        assert!(restart_wait_old_in(None, None));
        assert!(!restart_wait_old_in(Some(OsStr::new("0")), None));
        assert!(!restart_wait_old_in(None, Some(OsStr::new("0"))));
        assert!(restart_wait_old_in(Some(OsStr::new("1")), Some(OsStr::new("0"))));
        assert!(!restart_wait_old_in(Some(OsStr::new("0")), Some(OsStr::new("1"))));
        assert!(!restart_wait_old_in(Some(OsStr::new("")), Some(OsStr::new("0"))));
    }

    #[test]
    fn restart_powershell_command_waits_for_old_pid_when_enabled_and_sleeps_when_disabled() {
        let waiting = restart_powershell_command_with_wait(
            "scripts\\play-foxhound.ps1",
            "-SeriesX",
            false,
            Some(4242),
        );
        assert!(waiting.contains("Wait-Process -Id 4242 -Timeout 30 -ErrorAction SilentlyContinue"));
        assert!(!waiting.contains("Start-Sleep"));
        assert!(waiting.contains("$env:XIAOHU_LAUNCHED_BY='xiaohu-launcher'"));

        let legacy = restart_powershell_command_with_wait(
            "scripts\\play-foxhound.ps1",
            "-SeriesX",
            true,
            None,
        );
        assert!(legacy.starts_with("Start-Sleep -Milliseconds 1500; "));
        assert!(!legacy.contains("Wait-Process"));
        assert!(legacy.contains("$env:VICTORY_PRELOAD='1'; "));
    }

    #[test]
    fn restore_performance_preset_keeps_backup_on_save_failure_and_retries_cleanly() {
        let home = xiaohu_core::test_home::TestHome::new("preset-restore-fail");
        let ini_path = home.victory_settings().with_file_name("settings.ini");
        let mut s = State {
            path: ini_path,
            file: super::file::File::parse(""),
            opts: crate::settings::SETTINGS
                .iter()
                .map(|def| crate::settings::Opt {
                    def,
                    wanted: None,
                    running: None,
                    running_env: None,
                    queued: None,
                    title: None,
                    env: None,
                    source: crate::settings::Source::Default,
                })
                .collect(),
            extras: crate::settings::EXTRAS
                .iter()
                .map(|def| crate::settings::ExtraOpt {
                    def,
                    wanted: def.default_idx,
                    running: def.default_idx,
                    env_fixed: None,
                    source: crate::settings::Source::Default,
                })
                .collect(),
            unknown_keys: Vec::new(),
            menu: Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        let mode_idx = s.opts.iter().position(|o| o.def.key == "upscaler_mode").unwrap();
        let perf_pick = crate::settings::parse(s.opts[mode_idx].def, "performance").unwrap();
        let qual_pick = crate::settings::parse(s.opts[mode_idx].def, "quality").unwrap();
        s.opts[mode_idx].wanted = perf_pick;
        s.file.set("upscaler_mode", "performance", s.opts[mode_idx].def.page);
        s.file.set(PERFORMANCE_BACKUP_MARKER, "1", Page::Picture);
        s.file.set(&performance_backup_key("upscaler_mode"), "quality", Page::Picture);
        let initial_text = s.file.text();
        std::fs::write(&s.path, &initial_text).unwrap();
        assert!(performance_backup_available(&s));

        // Replace settings.ini with a directory so save fails deterministically.
        let saved_copy = s.path.with_extension("saved");
        std::fs::rename(&s.path, &saved_copy).unwrap();
        std::fs::create_dir(&s.path).unwrap();

        let success = xiaohu_core::i18n::text("look.preset.performance.restored").to_owned();
        restore_performance_preset(&mut s);
        assert!(performance_backup_available(&s), "backup stays available after save failure");
        assert_eq!(s.opts[mode_idx].wanted, perf_pick, "option unchanged after save failure");
        assert_eq!(s.file.get(PERFORMANCE_BACKUP_MARKER), Some("1"));
        assert!(s.menu.note.as_deref().is_some_and(|n| n != success));

        // Restore the regular file and retry: restore now succeeds and clears the backup.
        std::fs::remove_dir(&s.path).unwrap();
        std::fs::rename(&saved_copy, &s.path).unwrap();
        restore_performance_preset(&mut s);
        assert!(!performance_backup_available(&s), "backup cleared once save succeeds");
        assert_eq!(s.opts[mode_idx].wanted, qual_pick);
        assert_eq!(s.menu.note.as_deref(), Some(success.as_str()));
        let on_disk = std::fs::read_to_string(&s.path).unwrap();
        assert!(on_disk.contains("upscaler_mode = quality"));
        assert!(!on_disk.contains(PERFORMANCE_BACKUP_MARKER));
    }

    #[test]
    fn skip_intro_f1_row_round_trips_and_marks_pending_restart() {
        let _guard = crate::settings::test_globals();
        let home = xiaohu_core::test_home::TestHome::new("skip-intro-f1-menu");
        let ini_path = home.path().join("settings.ini");
        std::fs::write(&ini_path, "[xiaohu]\n").unwrap();
        let mut s = State {
            path: ini_path.clone(),
            file: crate::settings::file::File::parse("[xiaohu]\n"),
            opts: xiaohu_game::settings::SETTINGS
                .iter()
                .map(|def| crate::settings::Opt {
                    def,
                    wanted: None,
                    running: None,
                    running_env: None,
                    queued: None,
                    title: None,
                    env: None,
                    source: crate::settings::Source::Default,
                })
                .collect(),
            extras: crate::settings::EXTRAS
                .iter()
                .map(|def| crate::settings::ExtraOpt {
                    def,
                    wanted: def.default_idx,
                    running: def.default_idx,
                    env_fixed: None,
                    source: crate::settings::Source::Default,
                })
                .collect(),
            unknown_keys: Vec::new(),
            menu: Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        let ex_idx = s
            .extras
            .iter()
            .position(|ex| ex.def.key == "skip_intro")
            .expect("skip_intro extra exists");
        assert_eq!(s.extras[ex_idx].wanted, 0);
        assert!(s.extras[ex_idx].is_restart_only());
        assert!(!s.extras[ex_idx].pending_restart());
        assert!(entries_for_page(&s, 0).contains(&Entry::Extra(ex_idx)));
        assert!(RESTART_CLEAR_ENV.contains(&"XIAOHU_SKIP_INTRO"));
        assert!(RESTART_CLEAR_ENV.contains(&"VICTORY_SKIP_INTRO"));

        // Switch auto -> on -> off -> auto and verify settings.ini + victory-settings.txt.
        change_extra(&mut s, ex_idx, 1);
        assert!(s.extras[ex_idx].pending_restart());
        let ini_on = std::fs::read_to_string(&ini_path).unwrap();
        let vic_on = std::fs::read_to_string(home.victory_settings()).unwrap();
        assert!(ini_on.contains("skip_intro = on"), "{ini_on}");
        assert!(vic_on.contains("XIAOHU_SKIP_INTRO=on"), "{vic_on}");

        change_extra(&mut s, ex_idx, 2);
        let ini_off = std::fs::read_to_string(&ini_path).unwrap();
        let vic_off = std::fs::read_to_string(home.victory_settings()).unwrap();
        assert!(ini_off.contains("skip_intro = off"), "{ini_off}");
        assert!(vic_off.contains("XIAOHU_SKIP_INTRO=off"), "{vic_off}");

        change_extra(&mut s, ex_idx, 0);
        assert!(!s.extras[ex_idx].pending_restart());
        let ini_auto = std::fs::read_to_string(&ini_path).unwrap();
        let vic_auto = std::fs::read_to_string(home.victory_settings()).unwrap();
        assert!(ini_auto.contains("skip_intro = auto"), "{ini_auto}");
        assert!(vic_auto.contains("XIAOHU_SKIP_INTRO=\r\n"), "{vic_auto:?}");
    }

    #[test]
    fn a_row_says_when_it_does_nothing() {
        use super::super::FrameMaker;
        let idle_note = |key: &str, ray_tracing: bool, frame_generation: Option<f64>, generated: u32| {
            super::idle_note(key, ray_tracing, frame_generation, generated, FrameMaker::Ours)
        };
        for key in ["steady_shadows", "reflection_rays"] {
            assert_eq!(idle_note(key, false, None, 0), Some("status.refl_calm_no_rt"));
            assert_eq!(idle_note(key, true, None, 0), None);
        }
        assert_eq!(idle_note("room_light", true, None, 0), Some("status.only_without_rt"));
        assert_eq!(idle_note("room_light", false, None, 0), None);
        for (frame_generation, idle) in [(None, true), (Some(0.0), true), (Some(1.0), false), (Some(2.0), true)] {
            assert_eq!(idle_note("even_frames", true, frame_generation, 0).is_some(), idle, "{frame_generation:?}");
        }
        // 3x chosen: FSR makes 2x of it, DLSS does not.
        assert_eq!(idle_note("even_frames", true, Some(2.0), 1), None);
        assert!(idle_note("even_frames", true, Some(2.0), 2).is_some());
        assert_eq!(idle_note("skip_intro", false, None, 0), None);
        assert_eq!(idle_note("frame_generator", true, Some(1.0), 1), None);

        // Streamline makes the frames: at 2x too, the rows of our own do nothing.
        let note = "status.streamline_makes_frames";
        assert!(xiaohu_core::i18n::lookup(note).is_some());
        for maker in [FrameMaker::Streamline, FrameMaker::StreamlineAlways] {
            for key in ["even_frames", "fg_by_load"] {
                assert_eq!(super::idle_note(key, true, Some(1.0), 0, maker), Some(note), "{key} {maker:?}");
            }
            // The count, the cap and the rest go on working.
            for key in ["frame_generation", "frame_rate", "reflex", "fast_detail"] {
                assert_eq!(super::idle_note(key, true, Some(1.0), 0, maker), None, "{key} {maker:?}");
            }
        }
        // The generator's row waits for a start where that helps, and does nothing where it does not.
        assert_eq!(super::idle_note("frame_generator", true, Some(1.0), 0, FrameMaker::Streamline), None);
        assert_eq!(super::idle_note("frame_generator", true, Some(1.0), 0, FrameMaker::StreamlineAlways), Some(note));
    }

    #[test]
    fn tuner_status_formats_every_variant_with_translated_keys() {
        use xiaohu_gpu::tuner::Status;
        for key in ["status.tune_trying", "status.tune_paused", "status.tune_done", "status.tune_done_none"] {
            assert!(xiaohu_core::i18n::lookup(key).is_some(), "missing {key}");
        }
        let trying = super::format_tuner_status(Status::Trying { done: 1, total: 5, kept: 1 });
        assert!(trying.contains('2') && trying.contains('5') && trying.contains('1'), "{trying}");
        let paused = super::format_tuner_status(Status::Paused { kept: 2 });
        assert!(paused.contains('2'), "{paused}");
        let done_some = super::format_tuner_status(Status::Done { kept: 3 });
        assert!(done_some.contains('3'), "{done_some}");
        let done_none = super::format_tuner_status(Status::Done { kept: 0 });
        assert!(!done_none.is_empty() && done_none != done_some, "{done_none}");
    }

    /// The selection on a row of the first page, or of its own page.
    fn select(s: &mut State, o: usize) {
        for page in 0..PAGE_COUNT {
            let entries = entries_for_page(s, page);
            if let Some(row) = selectable_rows(&entries).iter().position(|&r| entries[r] == Entry::Opt(o)) {
                (s.menu.page, s.menu.cursor[page]) = (page, row);
                s.menu.on_pending_restart = [false; PAGE_COUNT];
                return;
            }
        }
        panic!("no row for {}", s.opts[o].def.key);
    }

    #[test]
    fn one_press_to_either_side_turns_an_off_on_row_over() {
        let _guard = crate::settings::test_globals();
        let _lang_guard = super::super::I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _home = xiaohu_core::test_home::TestHome::new("menu-toggle-sides");
        let queued = QUEUED.load(std::sync::atomic::Ordering::Relaxed);
        let mut s = sample_state();
        let rows: Vec<usize> =
            (0..s.opts.len()).filter(|&o| s.opts[o].is_toggle() && opt_offered(s.opts[o].def.key)).collect();
        assert!(rows.len() > 10, "{}", rows.len());
        for o in rows {
            let def = s.opts[o].def;
            // The title's switches hold either value while nobody has chosen.
            let titles: &[Option<f64>] = if def.target.in_block() { &[Some(0.0), Some(1.0)] } else { &[None] };
            for &title in titles {
                for side in [LEFT, RIGHT] {
                    (s.opts[o].wanted, s.opts[o].running, s.opts[o].title) = (None, None, title);
                    select(&mut s, o);
                    let mut on = s.opts[o].toggle_on();
                    for press in 1..=2 {
                        act_on(&mut s, side);
                        on = !on;
                        assert_eq!(s.opts[o].toggle_on(), on, "{} title {title:?} side {side:#x} press {press}", def.key);
                    }
                }
            }
            // As the process had it.
            if !def.target.in_block() {
                super::super::ours(def.target, None);
            }
        }
        QUEUED.store(queued, std::sync::atomic::Ordering::Relaxed);
    }

    /// The lines of the log one thread writes.
    struct Lines(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

    impl tracing::Subscriber for Lines {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::INFO
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            struct Message(String);
            impl tracing::field::Visit for Message {
                fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                    if field.name() == "message" {
                        self.0 = format!("{value:?}");
                    }
                }
            }
            let mut message = Message(String::new());
            event.record(&mut message);
            self.0.lock().unwrap().push(message.0);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// `XIAOHU_SHARPENING=0.35` is no choice of the row's: every way out of it names it as what was.
    #[test]
    fn a_press_on_a_value_of_the_environment_says_what_it_was() {
        let _guard = crate::settings::test_globals();
        let _lang_guard = super::super::I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _home = xiaohu_core::test_home::TestHome::new("menu-from-env");
        let queued = QUEUED.load(std::sync::atomic::Ordering::Relaxed);
        let mut s = sample_state();
        let toggle = (0..s.opts.len())
            .find(|&o| s.opts[o].is_toggle() && s.opts[o].def.target.in_block() && opt_offered(s.opts[o].def.key))
            .expect("an off/on row of the title");
        let sharpening = find_opt(&s, "upscaler_sharpening").unwrap();
        for o in [sharpening, toggle] {
            for press in [LEFT, RIGHT, CONFIRM] {
                (s.opts[o].wanted, s.opts[o].running) = (None, None);
                s.opts[o].env = Some(("0.35".to_owned(), 0.35));
                select(&mut s, o);
                let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
                tracing::subscriber::with_default(Lines(lines.clone()), || act_on(&mut s, press));
                let (key, lines) = (s.opts[o].def.key, lines.lock().unwrap());
                let said = lines.iter().find(|l| l.contains(&format!("changed: key={key};")));
                assert!(said.is_some_and(|l| l.contains("was=0.35;")), "{key} press {press:#x}: {lines:?}");
                assert!(s.opts[o].env.is_none() && s.opts[o].wanted.is_some(), "{key} press {press:#x}");
            }
        }
        QUEUED.store(queued, std::sync::atomic::Ordering::Relaxed);
        super::super::ours(Target::Sharpening, None);
    }

    #[test]
    fn a_reset_ends_what_the_environment_and_f9_turned_on() {
        let _guard = crate::settings::test_globals();
        let _bind_lock = crate::modules::gameinput::bindings::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _home = xiaohu_core::test_home::TestHome::new("reset-env-and-f9");
        let queued = QUEUED.load(std::sync::atomic::Ordering::Relaxed);
        let mut s = sample_state();
        for o in &mut s.opts {
            (o.wanted, o.running) = (None, None);
        }
        // `XIAOHU_SHARPENING=0.35`: no choice of the row's, so it stays the environment's, and runs.
        let row = find_opt(&s, "upscaler_sharpening").unwrap();
        s.opts[row].env = Some(("0.35".to_owned(), 0.35));
        s.opts[row].running_env = s.opts[row].env.clone();
        super::super::ours(Target::Sharpening, Some(0.35));
        super::super::ours(Target::Sharpening, Some(0.35));
        assert!((xiaohu_gpu::sharpen::strength() - 0.35).abs() < 1e-6);
        // F9 opened the panel: no choice of the row's either.
        let panel = find_extra(&s, "perf_panel").unwrap();
        xiaohu_gpu::overlay::perf::set_stats_open(true);
        assert_eq!((s.extras[panel].wanted, s.extras[panel].current_live_idx()), (0, 1));
        // "Even frames" turned off and on again: for every generator, until the reset.
        let even = find_extra(&s, "even_frames").unwrap();
        s.file.set_in_section("even_frames", "on", "xiaohu");
        s.extras[even].source = super::super::Source::F1Menu;

        reset_all_settings(&mut s);
        QUEUED.store(queued, std::sync::atomic::Ordering::Relaxed);

        assert_eq!(xiaohu_gpu::sharpen::strength(), xiaohu_gpu::sharpen::DEFAULT as f32);
        assert!(s.opts[row].env.is_none() && s.opts[row].wanted.is_none());
        assert!(s.opts[row].running_env.is_none(), "{} is in effect no more", s.opts[row].in_effect_canonical());
        assert!(!xiaohu_gpu::overlay::perf::stats_open());
        assert_eq!(s.file.get("even_frames"), None, "\"on\" there would be a choice at the next start");
        assert_eq!(s.extras[even].source, super::super::Source::Default);
        assert!(!super::super::applied_at_start(s.extras[even].def, s.extras[even].source));
    }

    #[test]
    fn a_reset_in_a_new_folder_takes_the_language_over_from_the_older_file() {
        let older = "# old\r\nXIAOHU_LANGUAGE=pl\r\nvictory_language=pl\r\nXIAOHU_EXPOSURE=0.5\r\nXIAOHU_PAD_BIND_A=pad:b\r\n";
        let lines = |checked: bool| {
            let keys = reset_lines(checked);
            let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
            let text = file::victory_txt::own_text(older, &keys);
            text.lines().skip(1).map(str::to_owned).collect::<Vec<_>>()
        };
        assert_eq!(lines(true), ["XIAOHU_LANGUAGE=pl", "victory_language=pl", "XIAOHU_PAD_BIND_A=pad:b"]);
        // `XIAOHU_MENU_ROWS_CHECKED=0`: the language is a row like the others.
        assert_eq!(lines(false), ["XIAOHU_PAD_BIND_A=pad:b"]);
    }

    #[test]
    fn a_reset_leaves_the_language() {
        let _guard = crate::settings::test_globals();
        let _lang_guard = super::super::I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _bind_lock = crate::modules::gameinput::bindings::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = xiaohu_core::test_home::TestHome::new("reset-language");
        let queued = QUEUED.load(std::sync::atomic::Ordering::Relaxed);
        xiaohu_core::i18n::set_language(Some("pl"));
        std::fs::write(home.victory_settings(), "XIAOHU_LANGUAGE=pl\r\nXIAOHU_EXPOSURE=0.5\r\n").unwrap();
        let mut s = sample_state();
        s.path = home.path().join("settings.ini");
        s.file = crate::settings::file::File::parse("[picture]\nlanguage = pl\nexposure = 0.5\n");
        let language = find_opt(&s, "language").unwrap();
        let polish = s.opts[language].def.choices.iter().position(|c| c.text == "pl");
        (s.opts[language].wanted, s.opts[language].running) = (polish, polish);

        reset_all_settings(&mut s);
        QUEUED.store(queued, std::sync::atomic::Ordering::Relaxed);
        let speaks = xiaohu_core::i18n::text("menu.choice.off") == {
            xiaohu_core::i18n::set_language(Some("pl"));
            xiaohu_core::i18n::text("menu.choice.off")
        };
        xiaohu_core::i18n::set_language(Some("en"));

        assert!(speaks, "the texts are Polish still");
        assert_eq!(s.opts[language].wanted, polish);
        let ini = std::fs::read_to_string(&s.path).unwrap();
        assert!(ini.lines().any(|l| l == "language = pl") && !ini.contains("exposure = 0.5"), "{ini:?}");
        let lines = std::fs::read_to_string(home.victory_settings()).unwrap();
        assert!(lines.contains("XIAOHU_LANGUAGE=pl") && !lines.contains("EXPOSURE"), "{lines:?}");
    }

    #[test]
    fn steps_in_the_upscalers_rows_are_given_once_when_they_rest() {
        let _guard = crate::settings::test_globals();
        let mut s = sample_state();
        let row = |s: &State, key: &str| s.opts.iter().position(|o| o.def.key == key).unwrap();
        let (upscaler, mode, sharpening) =
            (row(&s, "upscaler"), row(&s, "upscaler_mode"), row(&s, "upscaler_sharpening"));
        let before = (s.opts[upscaler].running, s.opts[mode].running);
        let rest = Duration::from_millis(1500);
        let t0 = Instant::now();
        let step = |s: &mut State, o: usize, to: Pick, at: Instant| {
            s.opts[o].env = None;
            s.opts[o].wanted = to;
            give_or_rest(s, o, rest, at)
        };

        // Five steps half a second apart in both rows: each puts the hand-over off, none is one.
        for (n, (o, to)) in [(upscaler, 0), (upscaler, 1), (upscaler, 2), (mode, 0), (mode, 1)].into_iter().enumerate() {
            let at = t0 + Duration::from_millis(500) * n as u32;
            assert!(step(&mut s, o, Some(to), at));
            assert_eq!(s.menu.upscaler_hold_until, Some(at + rest));
            assert_eq!((s.opts[upscaler].running, s.opts[mode].running), before);
        }
        assert_eq!(give_rested(&mut s), ["upscaler", "upscaler_mode"]);
        assert_eq!((s.opts[upscaler].running, s.opts[mode].running), (Some(2), Some(1)));
        assert_eq!(s.menu.upscaler_hold_until, None);
        assert!(give_rested(&mut s).is_empty(), "given once");

        // Round the list and back: nothing.
        for to in [Some(3), None, Some(0), Some(1), Some(2)] {
            assert!(step(&mut s, upscaler, to, t0));
        }
        assert!(give_rested(&mut s).is_empty());

        // A size from the environment that is no choice of the row's: back at "default" is a change from it, and a
        // row nobody stepped keeps it.
        s.opts[mode].env = Some(("0.58".to_owned(), 0.58));
        s.opts[mode].running_env = s.opts[mode].env.clone();
        (s.opts[mode].wanted, s.opts[mode].running) = (None, None);
        assert!(step(&mut s, upscaler, Some(1), t0));
        assert_eq!(give_rested(&mut s), ["upscaler"]);
        assert!(step(&mut s, mode, Some(1), t0) && step(&mut s, mode, None, t0));
        assert_eq!(give_rested(&mut s), ["upscaler_mode"]);

        // Closing the menu does not wait.
        assert!(step(&mut s, upscaler, Some(2), t0));
        close(&mut s);
        assert_eq!(s.opts[upscaler].running, Some(2));
        assert_eq!(s.menu.upscaler_hold_until, None);

        // At once: with the menu closed, for the other rows, and with the wait switched off.
        assert!(!step(&mut s, upscaler, Some(1), t0));
        s.menu.open = true;
        assert!(!step(&mut s, sharpening, Some(1), t0));
        assert!(!give_or_rest(&mut s, upscaler, Duration::ZERO, t0));
        assert_eq!(s.menu.upscaler_hold_until, None);

        super::super::ours(Target::Upscaler, None);
        super::super::ours(Target::UpscalerScale, None);
        super::super::ours(Target::Sharpening, None);
    }

    /// The slider's row in the menu as it is shown.
    fn shown_slider(s: &State) -> (String, u16, Vec<u16>) {
        let mut sliders = build_menu_view(s).rows.into_iter().filter_map(|row| match row {
            MenuRow::Item { control: RowControl::Slider { value, at, marks, .. }, .. } => Some((value, at, marks)),
            _ => None,
        });
        let slider = sliders.next().expect("the slider's row is in view");
        assert!(sliders.next().is_none());
        slider
    }

    /// The menu with the frame-rate cap (60) selected and in view; the row.
    fn at_the_slider() -> (State, usize) {
        let mut s = sample_state();
        let o = find_opt(&s, "frame_rate").unwrap();
        select(&mut s, o);
        s.menu.top[0] = entries_for_page(&s, 0).iter().position(|&e| e == Entry::Opt(o)).unwrap() - 4;
        (s, o)
    }

    #[test]
    fn keys_move_the_slider_and_its_value_is_given_once_it_rests() {
        let _guard = crate::settings::test_globals();
        let _lang_guard = super::super::I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        xiaohu_core::i18n::set_language(Some("en"));
        let home = xiaohu_core::test_home::TestHome::new("menu-slider-keys");
        let queued = QUEUED.load(Ordering::Relaxed);
        let (mut s, o) = at_the_slider();
        let text = |s: &State| s.opts[o].wanted.map(|i| s.opts[o].def.choices[i].text);

        // Three steps: shown at once, given to nobody yet.
        for _ in 0..3 {
            act_on(&mut s, LEFT);
        }
        assert_eq!(shown_slider(&s).0, "57");
        assert_eq!((text(&s), s.file.get("frame_rate")), (Some("60"), None));
        // The poll after the rest gives the last one, once.
        s.menu.slider.as_mut().unwrap().due = Some(Instant::now());
        assert_eq!(take_in(&mut s, 0, 0, &[]), InputTake::All);
        assert_eq!((text(&s), s.file.get("frame_rate")), (Some("57"), Some("57")));
        assert!(s.menu.slider.is_none());
        let saved = std::fs::read_to_string(home.victory_settings()).unwrap();
        assert!(saved.contains("VICTORY_MENU_FPS=57\r\n"), "{saved:?}");

        // Shift goes by tens and stops at a stop.
        s.menu.last_vks = vec![0x10];
        act_on(&mut s, RIGHT);
        assert_eq!(shown_slider(&s).0, "60");
        act_on(&mut s, RIGHT);
        assert_eq!(shown_slider(&s).0, "70");
        s.menu.last_vks.clear();
        // Enter applies and moves nothing; so does going to another row.
        act_on(&mut s, CONFIRM);
        assert_eq!((text(&s), shown_slider(&s).0.as_str()), (Some("70"), "70"));
        act_on(&mut s, LEFT);
        act_on(&mut s, DOWN);
        assert_eq!(text(&s), Some("69"));
        act_on(&mut s, UP);

        // Both ends: no going round.
        let far = Bar::of(s.opts[o].def, 60).unwrap();
        s.opts[o].wanted = far.pick(At::Number(240));
        act_on(&mut s, RIGHT);
        act_on(&mut s, RIGHT);
        assert_eq!(shown_slider(&s).0, "Unlimited");
        assert_eq!(shown_slider(&s).1, u16::MAX);
        act_on(&mut s, CONFIRM);
        assert_eq!(text(&s), Some("uncapped"));
        let saved = std::fs::read_to_string(home.victory_settings()).unwrap();
        assert!(saved.contains("VICTORY_MENU_FPS=1000\r\n"), "{saved:?}");
        s.opts[o].wanted = far.pick(At::Number(30));
        act_on(&mut s, LEFT);
        act_on(&mut s, LEFT);
        assert_eq!((shown_slider(&s).0.as_str(), shown_slider(&s).1), ("Title", 0));

        // Closing the menu does not wait.
        close(&mut s);
        assert_eq!((text(&s), s.file.get("frame_rate")), (None, Some("default")));
        super::super::apply_frame_rate_pacing(None, false);
        QUEUED.store(queued, Ordering::Relaxed);
    }

    #[test]
    fn a_held_key_goes_faster_and_pauses_at_a_stop() {
        let _guard = crate::settings::test_globals();
        let _home = xiaohu_core::test_home::TestHome::new("menu-slider-held");
        let (mut s, o) = at_the_slider();
        s.opts[o].wanted = Bar::of(s.opts[o].def, 60).unwrap().pick(At::Number(61));
        s.menu.held = RIGHT;
        let mut polls = 0;
        // Each poll here finds the next repeat due.
        while shown_slider(&s).0 != "120" {
            s.menu.repeat = Some((RIGHT, Instant::now()));
            if let Some(moved) = &mut s.menu.slider {
                moved.due = None;
            }
            take_in(&mut s, RIGHT, 0, &[]);
            polls += 1;
            assert!(polls < 30, "{}", shown_slider(&s).0);
        }
        assert!((10..20).contains(&polls), "{polls}");
        let (_, next) = s.menu.repeat.unwrap();
        assert!(next > Instant::now() + REPEAT_EVERY, "a pause at 120");
        // A fresh press begins with one again.
        s.menu.held = 0;
        take_in(&mut s, RIGHT, 0, &[]);
        assert_eq!(shown_slider(&s).0, "121");
    }

    #[test]
    fn the_mouse_drags_the_slider_and_gives_the_value_when_it_lets_go() {
        let _guard = crate::settings::test_globals();
        let _lang_guard = super::super::I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        xiaohu_core::i18n::set_language(Some("en"));
        let _home = xiaohu_core::test_home::TestHome::new("menu-slider-mouse");
        let queued = QUEUED.load(Ordering::Relaxed);
        let (mut s, o) = at_the_slider();
        let text = |s: &State| s.opts[o].wanted.map(|i| s.opts[o].def.choices[i].text);
        // The points here are the menu's own already.
        let y = (0..826).map(|y| y as f32).find(|&y| {
            matches!(overlay::slider_hit(&build_menu_view(&s), [900.0, y]), Some((_, SliderHit::Bar(_))))
        });
        let y = y.expect("the slider's row") + 6.0;
        let (x0, x1) = {
            let at = |part: f32| (700..1100).find(|&x| overlay::slider_part(x as f32) >= part).unwrap() as f32;
            (at(0.0), at(1.0))
        };
        let bar = Bar::of(s.opts[o].def, 60).unwrap();
        let x_of = |n: u32| x0 + (x1 - x0) * bar.part(At::Number(n));
        let now = Instant::now();
        let press = |x: f32| Pointer { pressed: Some([x, y]), at: None, down: true };
        let drag = |x: f32, down: bool| Pointer { pressed: None, at: Some([x, y]), down };

        // Another row is selected: the press selects the slider's.
        act_on(&mut s, UP);
        pointer_in(&mut s, press(x_of(100)), Some, now);
        assert_eq!(shown_slider(&s).0, "100");
        assert_eq!(text(&s), Some("60"), "not given while the button is down");
        let entries = entries_for_page(&s, 0);
        assert_eq!(entries[selectable_rows(&entries)[s.menu.cursor[0]]], Entry::Opt(o));
        // Along the bar: shown at most every 40 ms, the last place in any case.
        SHOW_COUNT.set(0);
        for n in 101..=160 {
            pointer_in(&mut s, drag(x_of(n), true), Some, now + Duration::from_millis(u64::from(n - 100)));
        }
        assert!((1..=3).contains(&SHOW_COUNT.get()), "{}", SHOW_COUNT.get());
        // Caught by a stop close by, and past the end no number.
        pointer_in(&mut s, drag(x_of(121), true), Some, now);
        assert_eq!(shown_slider(&s).0, "120");
        pointer_in(&mut s, drag(x1 + 300.0, true), Some, now);
        assert_eq!(shown_slider(&s).0, "Unlimited");
        assert_eq!(text(&s), Some("60"));
        pointer_in(&mut s, drag(x_of(150), false), Some, now);
        assert!(s.menu.slider.is_none());
        let given: u32 = text(&s).unwrap().parse().unwrap();
        assert!((149..=151).contains(&given), "{given}");

        // A click on the knob changes nothing, not by a hand that trembles either.
        pointer_in(&mut s, press(x_of(given) + 1.0), Some, now);
        pointer_in(&mut s, drag(x_of(given) + 2.0, false), Some, now);
        assert_eq!(text(&s), Some(given.to_string().as_str()));
        // The arrows at the ends go by one.
        pointer_in(&mut s, Pointer { down: false, ..press(1074.0) }, Some, now);
        assert_eq!(shown_slider(&s).0, (given + 1).to_string());
        // Held still, it is given after the rest and stays in the hand.
        pointer_in(&mut s, press(x_of(200)), Some, now);
        s.menu.slider.as_mut().unwrap().due = Some(Instant::now());
        take_in(&mut s, 0, 0, &[]);
        let given: u32 = text(&s).unwrap().parse().unwrap();
        assert!((199..=201).contains(&given), "{given}");
        assert!(s.menu.slider.is_some_and(|moved| moved.dragged && moved.due.is_none()));
        // The menu closes under it: nothing is left in the hand.
        close(&mut s);
        pointer_in(&mut s, drag(x_of(50), true), Some, now);
        assert!(s.menu.slider.is_none());
        assert_eq!(text(&s), Some(given.to_string().as_str()));
        super::super::apply_frame_rate_pacing(None, false);
        QUEUED.store(queued, Ordering::Relaxed);
    }

    #[test]
    fn a_press_beside_the_slider_moves_nothing() {
        let _guard = crate::settings::test_globals();
        let (mut s, _) = at_the_slider();
        let cursor = s.menu.cursor;
        for at in [[300.0, 400.0], [900.0, 20.0], [900.0, 2000.0], [-5.0, -5.0]] {
            pointer_in(&mut s, Pointer { pressed: Some(at), at: Some(at), down: false }, Some, Instant::now());
            assert!(s.menu.slider.is_none(), "{at:?}");
        }
        assert_eq!(s.menu.cursor, cursor);
        // Before the menu was in a picture there is no point of it.
        pointer_in(&mut s, Pointer { pressed: Some([0.5, 0.5]), at: None, down: true }, |_| None, Instant::now());
        assert!(s.menu.slider.is_none());
    }

    #[test]
    fn the_slider_says_what_is_shown_with_frame_generation() {
        let _guard = crate::settings::test_globals();
        let _lang_guard = super::super::I18N_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        xiaohu_core::i18n::set_language(Some("en"));
        let (mut s, o) = at_the_slider();
        assert_eq!(shown_slider(&s).0, "60");
        SCREEN.set((165, 2));
        let (value, _, marks) = shown_slider(&s);
        assert_eq!((value.as_str(), marks.len()), ("60 (120 shown with 2x)", 5));
        SCREEN.set((60, 3));
        s.opts[o].wanted = s.opts[o].def.choices.iter().position(|c| c.text == "47");
        assert_eq!(shown_slider(&s).0, "47 (141 shown with 3x)");
        // No cap, and the title's own: no number to multiply.
        s.opts[o].wanted = Some(s.opts[o].def.choices.len() - 1);
        assert_eq!(shown_slider(&s).0, "Unlimited");
        s.opts[o].wanted = None;
        s.opts[o].title = Some(30.0);
        assert_eq!(shown_slider(&s).0, "Title (30)");

        // In every language it fits beside its label, and the picture is drawn.
        SCREEN.set((165, 2));
        s.opts[o].wanted = s.opts[o].def.choices.iter().position(|c| c.text == "60");
        let tags: Vec<&'static str> = xiaohu_core::i18n::languages().map(|(tag, _)| tag).collect();
        let out = std::env::var("XIAOHU_MENU_PREVIEW_SLIDER_OUT").ok().filter(|v| !v.trim().is_empty());
        for tag in tags {
            xiaohu_core::i18n::set_language(Some(tag));
            let value = shown_slider(&s).0;
            assert!(value.contains("60") && value.contains("120") && value.contains("2x"), "{tag}: {value}");
            let (w, h, rgba) = overlay::render_menu_rgba(&build_menu_view(&s), 1920, 1080);
            if let Some(out) = &out {
                super::tests::write_composited_preview(&std::path::Path::new(out.trim()).join(format!("slider-{tag}.png")), w, h, &rgba);
            }
        }
        xiaohu_core::i18n::set_language(Some("en"));
        SCREEN.set((60, 1));
    }

    #[test]
    fn a_setting_nothing_reads_has_no_row_but_is_still_reset_and_cleared() {
        for key in UNREAD {
            assert!(!opt_offered(key), "{key}");
            assert!(xiaohu_game::settings::SETTINGS.iter().any(|s| s.key == key), "{key} is still read from the files");
            let var = super::super::victory_key_for_opt(key);
            assert!(super::super::schema::all_reset_keys().contains(&var), "{var}");
            // The file named it at the start, so its line's copy in the environment goes too.
            let startup = [(var.clone(), "1".to_owned())];
            assert!(restart_env_keys_to_clear(&startup, &startup).contains(&var), "{var}");
        }
    }

    #[test]
    fn restart_clears_the_rows_the_file_names_and_keeps_hand_set_variables() {
        let file = |lines: &[(&str, &str)]| -> Vec<(String, String)> {
            lines
                .iter()
                .map(|&(k, v)| (k.to_owned(), v.to_owned()))
                .collect()
        };
        let cleared = |startup: &[(&str, &str)], now: &[(&str, &str)], key: &str| {
            restart_env_keys_to_clear(&file(startup), &file(now))
                .iter()
                .any(|k| k == key)
        };

        // Named by the file at the start, back to its default or removed since: the old value must not come along.
        for (was, now) in [
            (("XIAOHU_DISPLAY_MODE", "borderless"), ("XIAOHU_DISPLAY_MODE", "")),
            (("XIAOHU_MNK_PRESET", "modern"), ("XIAOHU_MNK_PRESET", "")),
            (("XIAOHU_SETTING_WATER_QUALITY", "high"), ("XIAOHU_SETTING_WATER_QUALITY", "")),
        ] {
            assert!(cleared(&[was], &[now], was.0), "{} back to default", was.0);
            assert!(cleared(&[was], &[], was.0), "{} removed by a reset", was.0);
        }
        // An alias in the file filled the XIAOHU_ name of its row.
        assert!(cleared(&[("VICTORY_HDR", "1")], &[], "XIAOHU_HDR"));
        assert!(cleared(&[("XIAOHU_TEARING", "0")], &[("XIAOHU_TEARING", "")], "XIAOHU_TEARING"));
        // Changed in the menu: the player's choice goes over a variable set before the start.
        assert!(cleared(&[], &[("XIAOHU_EXPOSURE", "")], "XIAOHU_EXPOSURE"));

        // Rows the file does not name, or names blank and unchanged, and variables that are no row.
        for key in [
            "XIAOHU_TEXTURE_DETAIL",
            "XIAOHU_DISPLAY_MODE",
            "XIAOHU_HDR",
            "XIAOHU_SETTING_WATER_QUALITY",
        ] {
            assert!(!cleared(&[], &[], key), "{key} was set by hand");
            assert!(!cleared(&[(key, "")], &[(key, "")], key), "{key} blank and untouched");
        }
        for key in ["XIAOHU_CARD_TIMES", "XIAOHU_GAME_DIR", "XIAOHU_LAUNCHED_BY"] {
            assert!(!cleared(&[(key, "full")], &[(key, "")], key), "{key} is no menu row");
        }
    }

    #[test]
    fn restart_leaves_out_what_the_start_gave_itself() {
        let mark = "XIAOHU_COMMON_PIPELINES VICTORY_COMMON_PIPELINES";
        let mark = super::super::start_filled_with(Some(mark), "XIAOHU_LOG_FILE");
        assert_eq!(mark, "XIAOHU_COMMON_PIPELINES VICTORY_COMMON_PIPELINES XIAOHU_LOG_FILE");
        assert_eq!(super::super::start_filled_with(Some(&mark), "XIAOHU_LOG_FILE"), mark, "named once");
        assert_eq!(super::super::start_filled_with(None, "XIAOHU_LOG_FILE"), "XIAOHU_LOG_FILE");
        assert_eq!(
            start_filled_keys(Some(&mark)),
            ["XIAOHU_COMMON_PIPELINES", "VICTORY_COMMON_PIPELINES", "XIAOHU_LOG_FILE", "XIAOHU_START_FILLED"]
        );
        // Set by the player, so not in the mark: they come along. Nothing but our own names is ever taken out.
        assert_eq!(start_filled_keys(None), ["XIAOHU_START_FILLED"]);
        assert_eq!(start_filled_keys(Some("PATH  LOCALAPPDATA ")), ["XIAOHU_START_FILLED"]);
        for key in ["XIAOHU_COMMON_PIPELINES", "XIAOHU_LOG_FILE", "XIAOHU_TWO_TIER"] {
            assert!(!restart_env_keys_to_clear(&[], &[]).iter().any(|k| k == key), "{key} was set by hand");
        }
    }

    #[test]
    fn a_reset_writes_each_file_once() {
        let _guard = crate::settings::test_globals();
        let _bind_lock = crate::modules::gameinput::bindings::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = xiaohu_core::test_home::TestHome::new("reset-one-write");
        let queued = QUEUED.load(std::sync::atomic::Ordering::Relaxed);
        std::fs::write(
            home.victory_settings(),
            "XIAOHU_SETTING_WATER_QUALITY=high\r\nXIAOHU_LOAD_TIP=short\r\nXIAOHU_PAD_LEFT_DEADZONE=10\r\n\
             VICTORY_CUSTOM_KEEP=42\r\n",
        )
        .unwrap();
        let mut s = sample_state();
        s.menu.open = false;
        s.path = home.path().join("settings.ini");
        // The text's language is the whole process's.
        for o in s.opts.iter_mut().filter(|o| o.def.key == "language") {
            (o.wanted, o.running) = (None, None);
        }
        s.file = crate::settings::file::File::parse("[xiaohu]\npad_left_dead = 10\n[controller]\nbind_a = pad:b\n");
        let dead = s.extras.iter().position(|e| e.def.key == "pad_left_dead").unwrap();
        let ten = s.extras[dead].def.choices.iter().position(|c| c.0 == "10").unwrap();
        s.extras[dead].wanted = ten;
        let mut changed = 0;
        for i in 0..s.extras.len() {
            let def = s.extras[i].def;
            // Rows that only take effect at the next start: nothing of this process is touched.
            if !def.live && def.choices.len() > 1 && !is_own_work(def) {
                s.extras[i].wanted = (def.default_idx + 1) % def.choices.len();
                s.file.set_in_section(def.key, def.choices[s.extras[i].wanted].0, "xiaohu");
                changed += 1;
            }
        }
        changed += s.opts.iter().filter(|o| o.wanted.is_some()).count();
        assert!(changed > 10, "{changed}");

        crate::settings::INI_SAVES.with(|n| n.set(0));
        reset_all_settings(&mut s);
        assert_eq!(crate::settings::INI_SAVES.with(std::cell::Cell::get), 2, "settings.ini and victory-settings.txt");
        QUEUED.store(queued, std::sync::atomic::Ordering::Relaxed);

        assert!(s.opts.iter().all(|o| o.wanted.is_none()));
        assert!(s.extras.iter().filter(|e| !is_own_work(e.def)).all(|e| e.wanted == e.def.default_idx));
        assert_eq!(s.extras[dead].wanted, ten, "the dead zone is the player's own work");
        let ini = std::fs::read_to_string(&s.path).unwrap();
        assert!(ini.lines().any(|l| l == "upscaler = default"), "{ini:?}");
        assert!(ini.contains("bind_a = pad:b") && ini.contains("pad_left_dead = 10"), "{ini:?}");
        let lines = std::fs::read_to_string(home.victory_settings()).unwrap();
        assert!(lines.contains("VICTORY_CUSTOM_KEEP=42") && lines.contains("XIAOHU_PAD_LEFT_DEADZONE=10"), "{lines:?}");
        assert!(!lines.contains("WATER_QUALITY") && !lines.contains("LOAD_TIP"), "{lines:?}");

        // One row alone is written at once, as before.
        crate::settings::INI_SAVES.with(|n| n.set(0));
        let load_tip = s.extras.iter().position(|e| e.def.key == "load_tip").unwrap();
        let other = (s.extras[load_tip].def.default_idx + 1) % s.extras[load_tip].def.choices.len();
        change_extra(&mut s, load_tip, other);
        assert_eq!(crate::settings::INI_SAVES.with(std::cell::Cell::get), 2);
    }

    #[test]
    fn reset_all_settings_removes_shadowing_alias_keys_from_victory_settings() {
        let _guard = crate::settings::test_globals();
        let _bind_lock = crate::modules::gameinput::bindings::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = xiaohu_core::test_home::TestHome::new("reset-all-alias-clear");
        let ini_path = home.path().join("settings.ini");
        std::fs::write(&ini_path, "[xiaohu]\n").unwrap();
        std::fs::write(
            home.victory_settings(),
            concat!(
                "XIAOHU_SHARPENING=0.5\r\n",
                "VICTORY_HDR=1\r\n",
                "VICTORY_HDR_MAX_NITS=1000\r\n",
                "XIAOHU_UPSCALER=fsr\r\n",
                "VICTORY_CUSTOM_KEEP=42\r\n",
                "XIAOHU_PAD_BIND_A=pad:b\r\n",
                "XIAOHU_PAD_RIGHT_CURVE=quadratic\r\n",
                "XIAOHU_DATA_DIR=D:\\my saves\r\n",
                "XIAOHU_CONTROLS_INI=D:\\my keys.ini\r\n",
                "XIAOHU_DISPLAY_MODE=\r\n",
            ),
        )
        .unwrap();
        let mut s = State {
            path: ini_path,
            // "Window" as an older version left it, with the empty line above.
            file: crate::settings::file::File::parse(
                "[xiaohu]\ndisplay_mode = windowed\nhdr = on\nreflex = off\nsteady_fps = on\nload_tip = short\n\
                 [controller]\nbind_a = pad:b\n",
            ),
            opts: xiaohu_game::settings::SETTINGS
                .iter()
                .map(|def| crate::settings::Opt {
                    def,
                    wanted: None,
                    running: None,
                    running_env: None,
                    queued: None,
                    title: None,
                    env: None,
                    source: crate::settings::Source::Default,
                })
                .collect(),
            extras: crate::settings::EXTRAS
                .iter()
                .map(|def| crate::settings::ExtraOpt {
                    def,
                    wanted: def.default_idx,
                    running: def.default_idx,
                    env_fixed: None,
                    source: crate::settings::Source::Default,
                })
                .collect(),
            unknown_keys: Vec::new(),
            menu: Menu::default(),
            manager: None,
            live: false,
            applied: false,
        };
        reset_all_settings(&mut s);
        let out = std::fs::read_to_string(home.victory_settings()).unwrap();
        assert!(!out.contains("XIAOHU_SHARPENING"), "{out:?}");
        assert!(!out.contains("VICTORY_HDR"), "{out:?}");
        assert!(!out.contains("VICTORY_HDR_MAX_NITS"), "{out:?}");
        assert!(!out.contains("XIAOHU_UPSCALER"), "{out:?}");
        assert!(out.contains("VICTORY_CUSTOM_KEEP=42"), "{out:?}");
        assert!(!out.contains("DISPLAY_MODE"), "{out:?}");
        // What the player made by hand: the controller, the folder of the saves, the keys.
        for own in [
            "XIAOHU_PAD_BIND_A=pad:b",
            "XIAOHU_PAD_RIGHT_CURVE=quadratic",
            "XIAOHU_DATA_DIR=D:\\my saves",
            "XIAOHU_CONTROLS_INI=D:\\my keys.ini",
        ] {
            assert!(out.lines().any(|l| l == own), "{own}: {out:?}");
        }
        assert_eq!(s.file.get("bind_a"), Some("pad:b"));
        assert_eq!(s.file.get("display_mode"), Some("automatic"), "the old window does not come back");
        // Rows that stood on their default over an older choice of settings.ini.
        let ini = std::fs::read_to_string(&s.path).unwrap();
        for line in ["hdr = off", "reflex = default", "steady_fps = off", "load_tip = short"] {
            assert!(ini.lines().any(|l| l == line), "{line}: {ini:?}");
        }
    }
}
