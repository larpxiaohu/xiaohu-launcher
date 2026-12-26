//! Full Mouse & Keyboard support for Xiaohu (`VICTORY_MNK=off|1|foxhound|mapper`,
//! `VICTORY_MNK_BINDINGS`, `XIAOHU_CONTROLS=mnk|foxhound|mapper|pad`).
//!
//! Backends ([`MnkBackend`]):
//! - [`MnkBackend::Off`]: unset / `""` / `"0"` / `"off"` / `"pad"` (unless
//!   `XIAOHU_CONTROLS` explicitly enables M&K). Zero mouse capture, zero
//!   virtual pad override, zero `mapmouse`/`mousehook`/`vehicle` interference.
//! - [`MnkBackend::FoxHound`]: `VICTORY_MNK=foxhound` — runs FoxHound
//!   `controls.txt` (`fox_input::sample`), ignoring `bindings.ini` completely.
//! - [`MnkBackend::Mapper`]: `VICTORY_MNK=mapper` — routes to FoxHound
//!   `controls.txt`.
//! - [`MnkBackend::Standard`]: `VICTORY_MNK=1` / `on` / `mnk` — loads
//!   `bindings.ini` (auto-seeded at `%LOCALAPPDATA%\victory\bindings.ini` when
//!   unset) or `controls.ini`, supporting live F1 -> Controls editing, profiles
//!   (`Suggested` (default) / `Modern PC` / `Classic PC` / `Custom`), keyboard driving, vehicle camera
//!   auto-center (`on` / `auto` 1.5 s / `off`), opt-in walk/unarmed melee/ADS
//!   sensitivity, 1-button focus (`LS+RS`), and `Alt` right-stick mouse mode.
//!
//! Shared window capture & raw input:
//! - Dedicated `victory-rawinput` `HWND_MESSAGE` thread (`RIDEV_INPUTSINK` +
//!   foreground check) with fallback to top-level window registration
//! - 1x1 centre-locked cursor (`ClipCursor` at client centre) while captured so
//!   relative Raw Input deltas never stall at window edges
//! - Auto-capture on start, `WM_ACTIVATE`, `WM_SETFOCUS`, `WM_MOVE`, `WM_SIZE`,
//!   `Alt+Enter`, and a 250 ms refresh timer; auto-release on focus loss,
//!   F1/F10 settings menu open, world map open (`crate::mapmouse`), or `F6` toggle
//! - Live mouse buttons (`GetAsyncKeyState` ORed with WndProc latches, including
//!   `WM_*BUTTONDBLCLK` so rapid clicks never drop)
//! - WndProc key-down latches (`WM_KEYDOWN` / `WM_SYSKEYDOWN`, non-repeat) drained
//!   once per poll and ORed with `host::keys()`, so taps shorter than a poll still
//!   register once even if already released
//! - `F11`: analog trigger keys for minigames that want a trigger held part of the
//!   way (such as the safe drill): the move right / left keys raise and lower the
//!   left trigger, the D-pad up / down keys the right one, and each stays where it
//!   is left

use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering,
};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use super::{
    A, B, DOWN, KeyState, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y, key_places,
};
use crate::vehicle::Seat;

/// Default `bindings.ini` seeded into `%LOCALAPPDATA%\victory\bindings.ini`
/// (or `%VICTORY_HOME%\bindings.ini`) when `VICTORY_MNK=1` and
/// `VICTORY_MNK_BINDINGS` is unset.
const DEFAULT_BINDINGS_INI: &str = "\
# Xiaohu Mouse & Keyboard bindings
# Edit while the game is closed, or live via F1 -> Controls.
# Multiple keys for one button are separated by commas. Mouse1 = left, Mouse2 = right.
# A-Z, 0-9, named keys below, or Windows virtual key codes such as 0xA2.
# Sensitivity is stick deflection per cursor pixel over an 8 ms polling interval.
Sensitivity = 0.135
MoveUp = W
MoveDown = S
MoveLeft = A
MoveRight = D
RT = Mouse1
LT = Mouse2
A = Shift, Enter
B = R, Backspace
X = Space
Y = F
LB = Tab
RB = Q
LS = Ctrl
RS = Mouse3
Menu = Esc
View = V
DpadUp = Up
DpadDown = Down
DpadLeft = Left
DpadRight = Right
";

/// Conversion factor between `bindings.ini`'s 8 ms per-pixel deflection scale
/// (`0.008 / dt`) and the normalized `1.0` scale (`0.00125 / dt`), used when
/// translating `bindings.ini` sensitivity for the direct camera hook.
const BINDINGS_TO_CAMERA_SCALE: f32 = 0.008 / 0.00125;

const VK_LBUTTON: u8 = 0x01;
const VK_RBUTTON: u8 = 0x02;
const VK_MBUTTON: u8 = 0x04;
const VK_XBUTTON1: u8 = 0x05;
const VK_XBUTTON2: u8 = 0x06;

const MIN_SENS: f32 = 0.05;
const MIN_BINDINGS_SENS: f32 = 0.005;
const MAX_SENS: f32 = 10.0;
static SOFT_TRIGGER_SCALE_BITS: AtomicU32 = AtomicU32::new(DEFAULT_SOFT_TRIGGER_SCALE.to_bits());
const DEFAULT_SOFT_TRIGGER_SCALE: f32 = 0.45;
const DEFAULT_WALK_SCALE: f32 = 0.4;

/// Refresh timer ID for M&K mouse capture and centre-lock maintenance.
#[cfg(windows)]
const KBM_CAPTURE_TIMER: usize = 0x464F_584D;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MnkBackend {
    Off,
    Standard,
    FoxHound,
    Mapper,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlsMode {
    Auto,
    Mnk,
    Pad,
}

/// Vehicle camera auto-center mode (`vehicle_auto_center` / `XIAOHU_VEHICLE_AUTO_CENTER`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum AutoCenterMode {
    /// Stock title behavior: auto-center vehicle camera normally.
    #[default]
    On = 0,
    /// Hold camera free for 1.5 s after mouse motion, then auto-center smoothly.
    Auto = 1,
    /// Never auto-center vehicle camera while in a vehicle.
    Off = 2,
}

impl AutoCenterMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Auto => "auto",
            Self::Off => "off",
        }
    }

    pub fn ini_value(self) -> &'static str {
        match self {
            Self::On => "1",
            Self::Auto => "auto",
            Self::Off => "0",
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Auto,
            2 => Self::Off,
            _ => Self::On,
        }
    }

    pub fn parse(v: &str) -> Option<Self> {
        match v.trim().to_ascii_lowercase().as_str() {
            "auto" | "delay" | "pc" => Some(Self::Auto),
            "0" | "off" | "false" | "no" => Some(Self::Off),
            "1" | "on" | "true" | "yes" => Some(Self::On),
            _ => None,
        }
    }
}

/// Emulated right-stick mouse-look curve (`mouse_look_mode` / `XIAOHU_MOUSE_LOOK_MODE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum MouseLookMode {
    /// Stock Xiaohu velocity-filtered radial deadzone-clear curve (`20 ms` tau, `40 ms` cutoff).
    #[default]
    Default = 0,
    /// Per-poll exponential smoothing with per-axis deadzone floor (`Suggested` preset).
    Ema = 1,
}

impl MouseLookMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Ema => "ema",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default (velocity)",
            Self::Ema => "Smooth EMA",
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Ema,
            _ => Self::Default,
        }
    }

    pub fn parse(v: &str) -> Option<Self> {
        match v.trim().to_ascii_lowercase().as_str() {
            "default" | "velocity" | "stock" | "0" => Some(Self::Default),
            "ema" | "smooth" | "smooth_ema" | "suggested" | "1" => Some(Self::Ema),
            _ => None,
        }
    }
}

/// Mouse scroll wheel handling (`wheel_mode` / `XIAOHU_WHEEL_MODE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum WheelMode {
    /// Default: scroll wheel taps D-pad Left / Right on foot.
    #[default]
    Dpad = 0,
    /// Suggested: unbound on foot; cycles LT / RT variants while the radial wheel is open.
    Radial = 1,
}

impl WheelMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dpad => "dpad",
            Self::Radial => "radial",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Dpad => "D-pad Left/Right",
            Self::Radial => "Radial wheel LT/RT",
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Radial,
            _ => Self::Dpad,
        }
    }

    pub fn parse(v: &str) -> Option<Self> {
        match v.trim().to_ascii_lowercase().as_str() {
            "dpad" | "default" | "0" => Some(Self::Dpad),
            "radial" | "wheel" | "suggested" | "1" => Some(Self::Radial),
            _ => None,
        }
    }
}

const DEFAULT_EMA_STICK_SENS: f32 = 0.06;
const DEFAULT_EMA_STICK_FLOOR: f32 = 0.25;
const DEFAULT_EMA_STICK_ALPHA: f32 = 0.40;
const DEFAULT_WHEEL_SENS: f32 = 0.008;
const DEFAULT_MENU_STICK_SCALE: f32 = 1.0;

/// How [`lifecycle`](crate::modules::lifecycle) should finish handling a window message.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowAction {
    /// Forward to the title's original window procedure.
    PassThrough,
    /// Return this `LRESULT` immediately without forwarding.
    Handled(isize),
    /// Return `DefWindowProcW` without forwarding to the title's window procedure.
    DefProc,
}

fn is_standard_mnk(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "1" | "on" | "true" | "mnk" | "kbm" | "kb" | "mouse" | "keyboard" | "direct"
    )
}

fn is_mnk_falsy(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "0" | "off" | "false" | "pad" | "controller" | "gamepad"
    )
}

#[cfg(test)]
fn resolve_mnk_backend(
    victory_mnk: Option<&str>,
    controls: Option<&str>,
    victory_bindings: Option<&OsStr>,
) -> MnkBackend {
    resolve_mnk_backend_with_preset(victory_mnk, controls, victory_bindings, None)
}

fn resolve_mnk_backend_with_preset(
    victory_mnk: Option<&str>,
    controls: Option<&str>,
    victory_bindings: Option<&OsStr>,
    mnk_preset: Option<&str>,
) -> MnkBackend {
    if let Some(v) = victory_mnk.map(str::trim).filter(|s| !s.is_empty()) {
        match v.to_ascii_lowercase().as_str() {
            "foxhound" => return MnkBackend::FoxHound,
            "mapper" => return MnkBackend::Mapper,
            s if is_standard_mnk(s) => return MnkBackend::Standard,
            s if is_mnk_falsy(s) => return MnkBackend::Off,
            _ => {}
        }
    }
    if let Some(v) = controls.map(str::trim).filter(|s| !s.is_empty()) {
        match v.to_ascii_lowercase().as_str() {
            "foxhound" => return MnkBackend::FoxHound,
            "mapper" => return MnkBackend::Mapper,
            s if is_standard_mnk(s) => return MnkBackend::Standard,
            // `auto` = the default, which is mouse & keyboard ON since 3.1.12 (owner, 10 Dec 2026).
            s if s == "auto" => return MnkBackend::Standard,
            s if is_mnk_falsy(s) => return MnkBackend::Off,
            _ => {}
        }
    }
    if victory_bindings.is_some_and(|p| !p.is_empty()) {
        return MnkBackend::Standard;
    }
    if mnk_preset.is_some_and(|s| {
        parse_preset_override(Some(s)).is_some() || is_default_alias(s)
    }) {
        return MnkBackend::Standard;
    }
    // Default ON since 3.1.12 (owner, 10 Dec 2026): mouse & keyboard work out of the box with the Suggested layout;
    // `VICTORY_MNK=0` / `XIAOHU_CONTROLS=pad` (F1 / launcher "Off") turns them off.
    MnkBackend::Standard
}

/// True when nothing chose the mouse & keyboard backend (no `VICTORY_MNK`, controls `auto` or unset, no bindings
/// file, no preset): mouse & keyboard are then on only by the 3.1.12 default, and the button prompts follow the
/// connected pad instead of showing key caps.
fn mnk_chosen_by_default(
    victory_mnk: Option<&str>,
    controls: Option<&str>,
    victory_bindings: Option<&OsStr>,
    mnk_preset: Option<&str>,
) -> bool {
    let blank = |v: Option<&str>| v.map(str::trim).is_none_or(str::is_empty);
    blank(victory_mnk)
        && (blank(controls) || controls.is_some_and(|c| c.trim().eq_ignore_ascii_case("auto")))
        && victory_bindings.is_none_or(OsStr::is_empty)
        && blank(mnk_preset)
}

/// Mouse & keyboard are on only because of the default (see [`mnk_chosen_by_default`]).
pub fn mnk_on_by_default() -> bool {
    static DEFAULTED: OnceLock<bool> = OnceLock::new();
    *DEFAULTED.get_or_init(|| {
        let victory_mnk = std::env::var("VICTORY_MNK").ok();
        let controls = std::env::var("XIAOHU_CONTROLS").or_else(|_| std::env::var("VICTORY_CONTROLS")).ok();
        let bindings = std::env::var_os("VICTORY_MNK_BINDINGS");
        let preset = std::env::var("XIAOHU_MNK_PRESET").or_else(|_| std::env::var("VICTORY_MNK_PRESET")).ok();
        // The launcher wires bindings.ini when it applied the default itself and says so.
        std::env::var("XIAOHU_MNK_DEFAULTED").is_ok_and(|v| v.trim() == "1")
            || mnk_chosen_by_default(victory_mnk.as_deref(), controls.as_deref(), bindings.as_deref(), preset.as_deref())
    })
}

pub fn mnk_backend() -> MnkBackend {
    static BACKEND: OnceLock<MnkBackend> = OnceLock::new();
    *BACKEND.get_or_init(|| {
        let victory_mnk = std::env::var("VICTORY_MNK").ok();
        let controls = std::env::var("XIAOHU_CONTROLS")
            .or_else(|_| std::env::var("VICTORY_CONTROLS"))
            .ok();
        let bindings = std::env::var_os("VICTORY_MNK_BINDINGS");
        let preset = std::env::var("XIAOHU_MNK_PRESET")
            .or_else(|_| std::env::var("VICTORY_MNK_PRESET"))
            .ok();
        let backend = resolve_mnk_backend_with_preset(
            victory_mnk.as_deref(),
            controls.as_deref(),
            bindings.as_deref(),
            preset.as_deref(),
        );
        if backend == MnkBackend::Mapper {
            tracing::info!("mapper mode routed to FoxHound controls.txt backend");
        }
        backend
    })
}

pub fn foxhound_active() -> bool {
    matches!(mnk_backend(), MnkBackend::FoxHound | MnkBackend::Mapper)
}

fn parse_follow_device(xiaohu: Option<&OsStr>, victory: Option<&OsStr>) -> bool {
    let raw = xiaohu
        .filter(|v| !v.to_string_lossy().trim().is_empty())
        .or(victory);
    let Some(text) = raw.and_then(OsStr::to_str) else {
        return false;
    };
    let trimmed = text.trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map_or(trimmed, str::trim);
    xiaohu_core::switch::explicit_on(Some(OsStr::new(unquoted)))
}

#[cfg(test)]
static CONTROLS_FOLLOW_DEVICE_TEST_OVERRIDE: AtomicU8 = AtomicU8::new(0);

/// `XIAOHU_CONTROLS_FOLLOW_DEVICE` (alias `VICTORY_CONTROLS_FOLLOW_DEVICE`, default OFF):
/// when enabled and M&K is on only by the 3.1.12 default, `controls_mode()` returns
/// [`ControlsMode::Auto`] so pad activity tracks map cursor and capture ownership.
pub fn controls_follow_device() -> bool {
    #[cfg(test)]
    match CONTROLS_FOLLOW_DEVICE_TEST_OVERRIDE.load(Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let on = parse_follow_device(
            std::env::var_os("XIAOHU_CONTROLS_FOLLOW_DEVICE").as_deref(),
            std::env::var_os("VICTORY_CONTROLS_FOLLOW_DEVICE").as_deref(),
        );
        tracing::info!(
            enabled = on,
            "XIAOHU_CONTROLS_FOLLOW_DEVICE: {}",
            if on { "on" } else { "off (default)" }
        );
        on
    })
}

fn resolve_controls_mode(
    mnk_enabled: bool,
    defaulted: bool,
    follow_device: bool,
) -> ControlsMode {
    if !mnk_enabled {
        ControlsMode::Pad
    } else if defaulted && follow_device {
        ControlsMode::Auto
    } else {
        ControlsMode::Mnk
    }
}

pub fn controls_mode() -> ControlsMode {
    resolve_controls_mode(mnk_enabled(), mnk_on_by_default(), controls_follow_device())
}

#[cfg(test)]
static MNK_TEST_OVERRIDE: AtomicU8 = AtomicU8::new(0);

pub fn mnk_enabled() -> bool {
    #[cfg(test)]
    match MNK_TEST_OVERRIDE.load(Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    mnk_backend() != MnkBackend::Off
}

fn user_config_dir(
    victory_home: Option<&OsStr>,
    local_appdata: Option<&OsStr>,
) -> Option<PathBuf> {
    victory_home
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            local_appdata
                .filter(|v| !v.is_empty())
                .map(|d| PathBuf::from(d).join("victory"))
        })
}

fn resolve_victory_bindings_path(
    explicit: Option<&OsStr>,
    mnk: Option<&str>,
    victory_home: Option<&OsStr>,
    local_appdata: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(v) = mnk.map(str::trim).filter(|s| !s.is_empty()) {
        let lc = v.to_ascii_lowercase();
        if lc == "foxhound" || lc == "mapper" || is_mnk_falsy(&lc) {
            return None;
        }
    }
    if let Some(file) = explicit.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(file));
    }
    if !mnk.is_some_and(is_standard_mnk) {
        return None;
    }
    let home = user_config_dir(victory_home, local_appdata)?;
    let file = home.join("bindings.ini");
    if !file.is_file() {
        let _ = save_atomic_as(&file, DEFAULT_BINDINGS_INI, false);
    }
    Some(file)
}

fn existing_victory_bindings_path(
    victory_home: Option<&OsStr>,
    local_appdata: Option<&OsStr>,
) -> Option<PathBuf> {
    let home = user_config_dir(victory_home, local_appdata)?;
    let file = home.join("bindings.ini");
    file.is_file().then_some(file)
}

fn default_controls_save_path_for(
    explicit_bindings: Option<&OsStr>,
    explicit_controls: Option<&str>,
    victory_home: Option<&OsStr>,
    local_appdata: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(explicit) = explicit_bindings.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(explicit));
    }
    if let Some(explicit) = explicit_controls.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(explicit));
    }
    user_config_dir(victory_home, local_appdata).map(|dir| dir.join("controls.ini"))
}

fn default_controls_save_path() -> Option<PathBuf> {
    #[cfg(test)]
    {
        xiaohu_core::test_home::current().map(|h| h.join("controls.ini"))
    }
    #[cfg(not(test))]
    {
        let explicit_bindings = std::env::var_os("VICTORY_MNK_BINDINGS");
        let explicit_controls = std::env::var("XIAOHU_CONTROLS_INI").ok();
        let victory_home = std::env::var_os("VICTORY_HOME");
        let local_appdata = std::env::var_os("LOCALAPPDATA");
        default_controls_save_path_for(
            explicit_bindings.as_deref(),
            explicit_controls.as_deref(),
            victory_home.as_deref(),
            local_appdata.as_deref(),
        )
    }
}

/// Raw mouse motion pending one poll: dx in the low half, dy in the high
/// half, one word so a packet's axes are added and taken together -- a
/// poll between the two updates cannot split one diagonal packet across
/// two samples. Same one-word pattern as `MOUSE_BUTTONS` below.
static RAW_MOTION: AtomicU64 = AtomicU64::new(0);

/// Packs one packet's axes: dx low, dy high (two's complement each).
fn pack_motion(dx: i32, dy: i32) -> u64 {
    (u64::from(dy as u32) << 32) | u64::from(dx as u32)
}

fn unpack_motion(v: u64) -> (i32, i32) {
    (v as u32 as i32, (v >> 32) as u32 as i32)
}

/// Adds one raw packet's axes to the pending motion. The CAS loop
/// recomputes both lanes per retry, so a carry out of the low half can
/// never leak into dy, as a plain packed `fetch_add` could.
fn add_raw_motion(dx: i32, dy: i32) {
    loop {
        let cur = RAW_MOTION.load(Ordering::Relaxed);
        let (x, y) = unpack_motion(cur);
        let next = pack_motion(x.wrapping_add(dx), y.wrapping_add(dy));
        if RAW_MOTION
            .compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            break;
        }
    }
}

/// Takes the pending motion, both axes in one swap.
fn take_raw_motion() -> (i32, i32) {
    unpack_motion(RAW_MOTION.swap(0, Ordering::Relaxed))
}

/// The pending motion, without taking it.
#[cfg(test)]
fn pending_motion() -> (i32, i32) {
    unpack_motion(RAW_MOTION.load(Ordering::Relaxed))
}
static WHEEL_ACCUM: AtomicI32 = AtomicI32::new(0);
static ZOOM_PULSE: Mutex<ZoomPulse> = Mutex::new(ZoomPulse { axis: 0.0, until: 0 });
/// Wheel turn over the open F1/F10 menu (`WM_MOUSEWHEEL` units, up positive,
/// as the mouse sends it: [`WHEEL_INVERT`] is the title's setting): taken in
/// whole notches by the menu's poll ([`take_menu_wheel_steps`]). While the
/// menu is open the wheel goes here only, never to [`WHEEL_ACCUM`].
static MENU_WHEEL: AtomicI32 = AtomicI32::new(0);
/// One notch of a mouse wheel (`WHEEL_DELTA`).
const WHEEL_NOTCH: i32 = 120;

/// Splits a wheel turn into whole notches and the rest of one (smooth wheels
/// send parts of a notch): `(notches, rest)`, both with the turn's sign.
fn wheel_notches(turn: i32) -> (i32, i32) {
    (turn / WHEEL_NOTCH, turn % WHEEL_NOTCH)
}

/// A `WM_MOUSEWHEEL` while the settings menu is open: its turn is the menu's.
fn menu_wheel_message(wparam: usize) {
    let turn = i32::from(((wparam >> 16) as u16) as i16);
    let _ = MENU_WHEEL.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |was| {
        Some(was.saturating_add(turn).clamp(-WHEEL_NOTCH * 64, WHEEL_NOTCH * 64))
    });
}

/// The whole notches the wheel turned over the open settings menu since the
/// last call (up positive), keeping the rest of a notch; none, and what was
/// turned is dropped, while the menu is closed.
pub(crate) fn take_menu_wheel_steps() -> i32 {
    if !crate::settings::is_open() {
        MENU_WHEEL.store(0, Ordering::Relaxed);
        return 0;
    }
    let mut steps = 0;
    let _ = MENU_WHEEL.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |turn| {
        let (notches, rest) = wheel_notches(turn);
        steps = notches;
        (notches != 0).then_some(rest)
    });
    steps
}

/// The left button over the open F1/F10 menu since its last poll
/// ([`take_menu_pointer`]).
static MENU_POINTER: Mutex<crate::settings::Pointer> = Mutex::new(crate::settings::Pointer::AWAY);
static MENU_POINTER_NEWS: AtomicBool = AtomicBool::new(false);

/// A mouse message while the settings menu is open. Moves count only with the
/// button down; one without it ends a press whose end another window got. The
/// title's window goes on getting them all, as before.
#[cfg(windows)]
fn menu_pointer_message(hwnd: windows_sys::Win32::Foundation::HWND, message: u32, wparam: usize, lparam: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    /// `MK_LBUTTON`.
    const LEFT_DOWN: usize = 1;
    if !matches!(message, wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK | wm::WM_MOUSEMOVE | wm::WM_LBUTTONUP) {
        return;
    }
    let mut p = MENU_POINTER.lock().unwrap_or_else(|e| e.into_inner());
    match message {
        wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK => {
            p.pressed = client_part(hwnd, lparam);
            p.at = None;
            p.down = p.pressed.is_some();
        }
        _ if !p.down => return,
        wm::WM_MOUSEMOVE if wparam & LEFT_DOWN == 0 => p.down = false,
        _ => {
            p.at = client_part(hwnd, lparam).or(p.at);
            p.down = message == wm::WM_MOUSEMOVE;
        }
    }
    MENU_POINTER_NEWS.store(true, Ordering::Release);
}

/// A mouse message's point as parts of the window's client area (under 0 or
/// over 1 outside it); `None` without such an area.
#[cfg(windows)]
fn client_part(hwnd: windows_sys::Win32::Foundation::HWND, lparam: isize) -> Option<[f32; 2]> {
    let mut area = windows_sys::Win32::Foundation::RECT::default();
    // SAFETY: a plain query with a local out value.
    let known = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut area) } != 0;
    if !known || area.right <= 0 || area.bottom <= 0 {
        return None;
    }
    let (x, y) = (lparam as u16 as i16, (lparam >> 16) as u16 as i16);
    Some([f32::from(x) / area.right as f32, f32::from(y) / area.bottom as f32])
}

/// What the left button did over the open settings menu since the last call;
/// `None`: nothing, or the menu is closed.
pub(crate) fn take_menu_pointer() -> Option<crate::settings::Pointer> {
    if !MENU_POINTER_NEWS.swap(false, Ordering::Acquire) {
        return None;
    }
    let mut p = MENU_POINTER.lock().unwrap_or_else(|e| e.into_inner());
    if !crate::settings::is_open() {
        *p = crate::settings::Pointer::AWAY;
        return None;
    }
    let did = *p;
    (p.pressed, p.at) = (None, None);
    Some(did)
}

static MOUSE_BUTTONS: AtomicU32 = AtomicU32::new(0);
/// WndProc key-down latch (256 bits, one per Windows virtual key `0..=255`).
///
/// Set on non-repeat `WM_KEYDOWN` / `WM_SYSKEYDOWN` so a key tap shorter than
/// an input poll counts as held for exactly one poll even if already released.
/// Drained atomically on each M&K poll (`poll_keys_with_latch`) and cleared on
/// focus loss, F1/F10 settings menu open, and capture release.
static KEY_LATCH: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Bitmask of keys seen held on the previous `poll_keys_with_latch` call, used
/// to detect live `host::keys()` rising edges without locking.
static PREV_POLLED_KEYS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Per-VK Win32 tick (`SEEN_TICK_VALID | GetTickCount()`) recorded when a live
/// poll observed that key transition from up to down, so a delayed queued
/// `WM_KEYDOWN` from the same press cannot re-latch a second press.
static KEY_SEEN_DOWN_TICK: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];
const SEEN_TICK_VALID: u64 = 1 << 32;
const SEEN_TICK_WINDOW_MS: i32 = 5_000;
static CAPTURED: AtomicBool = AtomicBool::new(false);
static RAW_INPUT_HWND: Mutex<usize> = Mutex::new(0);
static CAPTURE_HWND: AtomicUsize = AtomicUsize::new(0);
#[cfg(windows)]
static CAPTURE_STATE_LOCK: Mutex<()> = Mutex::new(());
static MANUAL_UNCAPTURED: AtomicBool = AtomicBool::new(false);
static STORE_INIT: AtomicBool = AtomicBool::new(false);
static CONFIG_REV: AtomicU64 = AtomicU64::new(0);
static REBIND_CAPTURING: AtomicBool = AtomicBool::new(false);
static REBIND_MOUSE_VK: AtomicU8 = AtomicU8::new(0);
static SENS_BITS: AtomicU32 = AtomicU32::new(0);
static USE_BINDINGS_SCALE: AtomicBool = AtomicBool::new(false);
static INVERT_Y: AtomicBool = AtomicBool::new(false);
static WHEEL_INVERT: AtomicBool = AtomicBool::new(false);
static VEHICLE_AUTO_CENTER_MODE: AtomicU8 = AtomicU8::new(AutoCenterMode::On as u8);
static KEYBOARD_DRIVING: AtomicBool = AtomicBool::new(false);
/// `smooth_steering` / `XIAOHU_SMOOTH_STEERING` (alias `VICTORY_SMOOTH_STEERING`; off by default): progressive
/// exponential steering ramp on `left_x` while driving (`Seat::Driver`),
/// lifted past the title's stick dead zone (`DRAG_DEAD_ZONE`).
/// Stores `0` when disabled, or `f32::to_bits(ramp_ms)` when enabled.
static SMOOTH_STEERING_MS_BITS: AtomicU32 = AtomicU32::new(0);
const DEFAULT_STEERING_RAMP_MS: f32 = 120.0;
const MIN_STEERING_RAMP_MS: f32 = 30.0;
const MAX_STEERING_RAMP_MS: f32 = 500.0;
/// Faster release factor relative to attack tau so releasing A/D centers crisply.
const STEER_RELEASE_SCALE: f32 = 0.55;
const STEER_REST: f32 = 0.01;
const STEER_GAP_RESET_US: u64 = 250_000;
const STEER_FIRST_TICK_S: f32 = 1.0 / 60.0;
/// `driving_rmb_lb` / `XIAOHU_DRIVING_RMB_LB` (off by default, on in Suggested):
/// in the driver's seat with radial wheel closed, RMB presses LB.
static DRIVING_RMB_LB: AtomicBool = AtomicBool::new(false);
/// `mouse_look_mode` / `XIAOHU_MOUSE_LOOK_MODE`: stick-look curve (`default` vs `ema`).
static MOUSE_LOOK_MODE: AtomicU8 = AtomicU8::new(MouseLookMode::Default as u8);
static MOUSE_STICK_SENS_BITS: AtomicU32 = AtomicU32::new(0);
static MOUSE_STICK_FLOOR_BITS: AtomicU32 = AtomicU32::new(DEFAULT_EMA_STICK_FLOOR.to_bits());
static MOUSE_STICK_EMA_BITS: AtomicU32 = AtomicU32::new(0);
/// `radial_wheel_cursor` / `XIAOHU_RADIAL_WHEEL_CURSOR` (off by default, on in Suggested):
/// persistent unit-circle virtual cursor while the weapon/radio wheel is open.
static RADIAL_WHEEL_CURSOR: AtomicBool = AtomicBool::new(false);
static WHEEL_SENS_BITS: AtomicU32 = AtomicU32::new(0);
/// `wheel_mode` / `XIAOHU_WHEEL_MODE`: `dpad` (default) vs `radial` (Suggested).
static WHEEL_MODE: AtomicU8 = AtomicU8::new(WheelMode::Dpad as u8);
/// `menu_stick_scale` / `XIAOHU_MENU_STICK_SCALE` (`1.0` default, `0.5` Suggested):
/// scales keyboard left-stick deflection on the world map and in menus.
static MENU_STICK_SCALE_BITS: AtomicU32 = AtomicU32::new(0);
/// `lmb_melee` / `XIAOHU_LMB_MELEE` (off by default): on foot and unarmed, LMB also presses X.
static LMB_MELEE: AtomicBool = AtomicBool::new(false);
/// `ads_sensitivity` / `XIAOHU_ADS_SENS` (1.0 by default): look sens multiplier while aiming.
static ADS_SENS_BITS: AtomicU32 = AtomicU32::new(0);
/// Aiming a weapon on foot now (set by `mnk_pad`, cleared by `clear_motion`).
static ARMED_AIMING: AtomicBool = AtomicBool::new(false);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum RadioLatchState {
    Idle = 0,
    TabFirst = 1,
    Radio = 2,
}

impl RadioLatchState {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::TabFirst,
            2 => Self::Radio,
            _ => Self::Idle,
        }
    }
}

/// Tracks how the current hold of the vehicle radio key (`Q`) began so `Q`-first
/// keeps D-pad Left latched across `Tab` (`LB`), while a `Tab`-first chord cannot
/// be hijacked if `Tab` is momentarily lifted while `Q` stays held.
static RADIO_WHEEL_LATCH: AtomicU8 = AtomicU8::new(RadioLatchState::Idle as u8);
/// `walk_scale` / `XIAOHU_WALK_SCALE`: left stick length while walk key is held.
static WALK_SCALE_BITS: AtomicU32 = AtomicU32::new(0);
/// The capture was let go because the world map opened; taken back when it closes.
static MAP_RELEASED: AtomicBool = AtomicBool::new(false);
/// The capture was let go because the window lost focus; taken back once it is
/// in front again (instead of waiting for a click, which a pad player never makes).
static FOCUS_RELEASED: AtomicBool = AtomicBool::new(false);
/// Minimum interval between repeated retake `WM_NULL` nudges when `set_capture`
/// keeps rejecting (bounds retries instead of posting on every 8 ms poll).
#[cfg(windows)]
const RETAKE_BACKOFF_US: u64 = 250_000;
/// Maximum consecutive retake nudges before waiting for a real window event
/// (mouse move, focus change, or menu/map cycle) to re-arm retries.
#[cfg(windows)]
const RETAKE_MAX_ATTEMPTS: u32 = 4;
#[cfg(windows)]
static RETAKE_ATTEMPTS: AtomicU32 = AtomicU32::new(0);
#[cfg(windows)]
static RETAKE_LAST_US: AtomicU64 = AtomicU64::new(0);
/// Remembers the last active device so a resting gamepad keeps map ownership.
static PAD_LAST_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Last uncaptured client position used to ignore stationary `WM_MOUSEMOVE` messages.
static UNCAPTURED_MOUSE_XY: AtomicU32 = AtomicU32::new(0);
static UNCAPTURED_MOUSE_XY_VALID: AtomicBool = AtomicBool::new(false);

fn uncaptured_mouse_moved(lparam: isize) -> bool {
    let x = (lparam as u16) as i16;
    let y = ((lparam >> 16) as u16) as i16;
    let packed = u32::from(x as u16) | (u32::from(y as u16) << 16);
    if !UNCAPTURED_MOUSE_XY_VALID.swap(true, Ordering::Relaxed) {
        UNCAPTURED_MOUSE_XY.store(packed, Ordering::Relaxed);
        return false;
    }
    let previous = UNCAPTURED_MOUSE_XY.load(Ordering::Relaxed);
    let previous_x = (previous as u16) as i16;
    let previous_y = ((previous >> 16) as u16) as i16;
    let dx = i32::from(x) - i32::from(previous_x);
    let dy = i32::from(y) - i32::from(previous_y);
    if dx.unsigned_abs().saturating_add(dy.unsigned_abs()) >= 4 {
        UNCAPTURED_MOUSE_XY.store(packed, Ordering::Relaxed);
        true
    } else {
        false
    }
}

pub(super) fn pad_last_active() -> bool {
    controls_mode() != ControlsMode::Mnk && PAD_LAST_ACTIVE.load(Ordering::Relaxed)
}

pub(super) fn note_kbm_activity() {
    super::note_input(super::LastInput::KeyboardMouse);
    PAD_LAST_ACTIVE.store(false, Ordering::Relaxed);
    xiaohu_game::prompts::note_kbm_input();
}

pub(super) fn note_pad_activity() {
    if controls_mode() != ControlsMode::Mnk {
        PAD_LAST_ACTIVE.store(true, Ordering::Relaxed);
        crate::mapmouse::on_pad_activity();
    }
}
/// Capture handoff across the F1/F10 settings menu open/close lifecycle (matching
/// `MAP_RELEASED`): 0 = idle, 1 = F1/F10 released capture before the 8 ms poll
/// thread opened the menu, 2 = menu observed open (re-capture once it closes).
const MENU_CAP_IDLE: u8 = 0;
const MENU_CAP_F10_PENDING: u8 = 1;
const MENU_CAP_OPEN: u8 = 2;
static MENU_CAPTURE: AtomicU8 = AtomicU8::new(MENU_CAP_IDLE);
/// When `MENU_CAPTURE` last became [`MENU_CAP_F10_PENDING`] (us, `super::now`).
#[cfg(windows)]
static MENU_PENDING_AT: AtomicU64 = AtomicU64::new(0);
/// The poll thread opens the menu within a few polls of the key. No menu
/// after this long: none is coming.
#[cfg(windows)]
const MENU_PENDING_US: u64 = 100_000;

/// `XIAOHU_MENU_KEY_LATE` (alias `VICTORY_MENU_KEY_LATE`, default on). The
/// poll thread closes the menu when F1 / F10 goes down and the window takes
/// the mouse back at once; the message of that same key press can reach the
/// window after that, and let the mouse go again for a menu that never
/// opened. Nothing but another window in front ended that.
#[cfg(windows)]
fn late_menu_key() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::asked_either("XIAOHU_MENU_KEY_LATE", "VICTORY_MENU_KEY_LATE").unwrap_or(true);
        tracing::info!(on, "mouse: a late F1 / F10 message does not keep the mouse from the game (XIAOHU_MENU_KEY_LATE)");
        on
    })
}

/// Ends the wait for a menu after F1 / F10: from here on it counts as closed,
/// so the mouse may be taken back.
#[cfg(windows)]
fn stop_waiting_for_menu() {
    if late_menu_key() {
        let _ = MENU_CAPTURE.compare_exchange(
            MENU_CAP_F10_PENDING,
            MENU_CAP_OPEN,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }
}
/// True while holding `right_stick_mouse` (default Alt) under direct camera.
static RIGHT_STICK_MOUSE_ACTIVE: AtomicBool = AtomicBool::new(false);
/// `F5` temporarily overrides `keyboard_driving` back to on-foot bindings.
static FORCE_ON_FOOT_MODE: AtomicBool = AtomicBool::new(false);
/// Cached map-open flag updated on the input poll to keep high-rate `WM_INPUT` cheap.
static MAP_OPEN_HINT: AtomicBool = AtomicBool::new(false);
static LAST_MAP_POLL_US: AtomicU64 = AtomicU64::new(0);
const MAP_HINT_MAX_AGE_US: u64 = 50_000;

pub fn right_stick_mouse_active() -> bool {
    RIGHT_STICK_MOUSE_ACTIVE.load(Ordering::Relaxed)
}

/// Analog trigger keys, `F11` (off at each start), for minigames that want
/// a trigger held part of the way, such as the safe drill, which wants both
/// triggers held at different pressures. While on, each trigger is a level
/// that stays where it is left: the move right / move left keys (every key or
/// mouse button bound to them) raise and lower the left trigger, the D-pad
/// up / down keys the right one. Those keys then move no stick and press no
/// D-pad, and the mouse buttons press no trigger. `F11` again: off, both
/// levels back to zero.
static ANALOG_TRIGGERS: AtomicBool = AtomicBool::new(false);
/// How long a held key takes to move a trigger all the way, from released to
/// fully pressed or back.
const ANALOG_TRIGGER_SWING_MS: f32 = 800.0;

/// The two levels of the analog trigger keys, and when they were last moved.
struct TriggerLevels {
    left: f32,
    right: f32,
    last: Option<Instant>,
}

const TRIGGERS_RELEASED: TriggerLevels = TriggerLevels {
    left: 0.0,
    right: 0.0,
    last: None,
};
static TRIGGER_LEVELS: Mutex<TriggerLevels> = Mutex::new(TRIGGERS_RELEASED);

/// `level` moved for `dt` seconds towards fully pressed (`dir` 1) or released
/// (-1), a whole way taking `swing_ms`; `dir` 0 leaves it where it is.
fn move_trigger_level(level: f32, dir: i32, dt: f32, swing_ms: f32) -> f32 {
    (level + dir.signum() as f32 * dt * 1000.0 / swing_ms).clamp(0.0, 1.0)
}

/// Which way the held keys move the (left, right) trigger levels: 1 up,
/// -1 down, 0 neither (no key, or both of a pair).
fn analog_trigger_dirs(cfg: &Bindings, keys: &[KeyState], mb: u32) -> (i32, i32) {
    let dpad = |bit: u32| {
        cfg.buttons
            .iter()
            .any(|&(vk, b)| b == bit && input_held(keys, mb, vk))
    };
    let pair = |up: bool, down: bool| i32::from(up) - i32::from(down);
    let left = pair(
        any_input_held(keys, mb, &cfg.move_right),
        any_input_held(keys, mb, &cfg.move_left),
    );
    (left, pair(dpad(UP), dpad(DOWN)))
}

/// The (left, right) levels after a poll at `now` whose keys move them
/// `dirs` ([`analog_trigger_dirs`]).
fn step_trigger_levels(
    s: &mut TriggerLevels,
    dirs: (i32, i32),
    now: Instant,
    swing_ms: f32,
) -> (f32, f32) {
    // After a long gap (focus lost, a stall) a level moves at most 0.1 s worth.
    let dt = s
        .last
        .map_or(0.0, |t| now.saturating_duration_since(t).as_secs_f32())
        .min(0.1);
    s.last = Some(now);
    s.left = move_trigger_level(s.left, dirs.0, dt, swing_ms);
    s.right = move_trigger_level(s.right, dirs.1, dt, swing_ms);
    (s.left, s.right)
}

/// Clear both levels and the poll clock without changing whether F11 is on.
#[cfg(any(windows, test))]
fn reset_trigger_levels(s: &mut TriggerLevels) {
    s.left = 0.0;
    s.right = 0.0;
    s.last = None;
}

/// Reset levels after focus loss, deactivation or window destruction.
#[cfg(windows)]
fn reset_analog_trigger_levels() {
    let mut s = TRIGGER_LEVELS.lock().unwrap_or_else(|e| e.into_inner());
    reset_trigger_levels(&mut s);
}

/// Toggle F11 and reset both levels. Production callers hold `TRIGGER_LEVELS`
/// so the mode change and a poll's output override are serialized together.
#[cfg(any(windows, test))]
fn toggle_analog_trigger_state(s: &mut TriggerLevels, enabled: &AtomicBool) -> bool {
    let on = !enabled.load(Ordering::Relaxed);
    enabled.store(on, Ordering::Relaxed);
    reset_trigger_levels(s);
    on
}

/// Apply one analog-trigger poll after rechecking whether F11 is enabled.
///
/// Production callers hold `TRIGGER_LEVELS` across the check and this call,
/// so a poll that waited behind a disable cannot override normal input.
#[allow(clippy::too_many_arguments)]
fn apply_analog_trigger_override(
    s: &mut TriggerLevels,
    enabled: bool,
    dirs: (i32, i32),
    now: Instant,
    buttons: &mut u32,
    left_x: &mut f32,
    left_trigger: &mut f32,
    right_trigger: &mut f32,
) {
    if !enabled {
        return;
    }
    let (left, right) = step_trigger_levels(s, dirs, now, ANALOG_TRIGGER_SWING_MS);
    *buttons &= !(UP | DOWN);
    *left_x = 0.0;
    *left_trigger = left;
    *right_trigger = right;
}

/// `F11`: the analog trigger keys on or off; both levels start again from zero.
#[cfg(windows)]
fn toggle_analog_triggers() -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::MessageBeep;
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONASTERISK, MB_OK};
    let on = {
        let mut s = TRIGGER_LEVELS.lock().unwrap_or_else(|e| e.into_inner());
        toggle_analog_trigger_state(&mut s, &ANALOG_TRIGGERS)
    };
    // A sound tells on from off: nothing on screen does.
    // SAFETY: plays a system sound asynchronously; no pointers.
    unsafe {
        MessageBeep(if on { MB_ICONASTERISK } else { MB_OK });
    }
    tracing::info!(on, "mouse: analog trigger keys toggled (F11)");
    on
}

const MB_LEFT: u32 = 1 << 0;
const MB_RIGHT: u32 = 1 << 1;
const MB_MIDDLE: u32 = 1 << 2;
const MB_X1: u32 = 1 << 3;
const MB_X2: u32 = 1 << 4;

#[derive(Clone, Copy, Debug)]
pub(crate) struct ControlMeta {
    pub(crate) key: &'static str,
    pub(crate) aliases: &'static [&'static str],
    pub(crate) label: &'static str,
    pub(crate) about: &'static str,
    pub(crate) default_text: &'static str,
}

/// Ordered list of controls editable live in `F1 -> Controls`.
pub(crate) const CONTROLS: &[ControlMeta] = &[
    ControlMeta {
        key: "move_up",
        aliases: &["moveup"],
        label: "Move forward / Gas",
        about: "Move forward on foot. Gas in a vehicle only with Keyboard driving on (Controls menu); otherwise LMB.",
        default_text: "W",
    },
    ControlMeta {
        key: "move_down",
        aliases: &["movedown"],
        label: "Move backward / Brake",
        about: "Move backward on foot. Brake/reverse in a vehicle only with Keyboard driving on (Controls menu); otherwise RMB.",
        default_text: "S",
    },
    ControlMeta {
        key: "move_left",
        aliases: &["moveleft"],
        label: "Move left / Steer left",
        about: "Strafe left on foot, or steer left in a vehicle.",
        default_text: "A",
    },
    ControlMeta {
        key: "move_right",
        aliases: &["moveright"],
        label: "Move right / Steer right",
        about: "Strafe right on foot, or steer right in a vehicle.",
        default_text: "D",
    },
    ControlMeta {
        key: "sprint",
        aliases: &["a"],
        label: "Sprint / Handbrake (A)",
        about: "Xbox A: sprint/jump depending on pad layout, handbrake in vehicles, confirm in menus.",
        default_text: "Shift",
    },
    ControlMeta {
        key: "jump",
        aliases: &["x", "melee"],
        label: "Jump / Melee (X)",
        about: "Xbox X: jump/climb/melee on foot, switch weapon in vehicles.",
        default_text: "Space",
    },
    ControlMeta {
        key: "reload",
        aliases: &["b"],
        label: "Reload / Cancel (B)",
        about: "Xbox B: reload weapon, melee/cancel/crouch, back in menus.",
        default_text: "R",
    },
    ControlMeta {
        key: "enter_vehicle",
        aliases: &["y"],
        label: "Enter / Hijack (Y)",
        about: "Xbox Y: enter, hijack, or exit vehicles.",
        default_text: "F",
    },
    ControlMeta {
        key: "interact",
        aliases: &[],
        label: "Interact (D-pad Right)",
        about: "Context interact action (also drives D-pad Right).",
        default_text: "E",
    },
    ControlMeta {
        key: "weapon_wheel",
        aliases: &["lb"],
        label: "Weapon wheel (LB)",
        about: "Left bumper: hold to open the weapon/item wheel.",
        default_text: "Tab",
    },
    ControlMeta {
        key: "cover",
        aliases: &["rb"],
        label: "Cover / Car fire (RB)",
        about: "Right bumper: take cover on foot, fire weapon from vehicle.",
        default_text: "Q",
    },
    ControlMeta {
        key: "crouch",
        aliases: &["ls"],
        label: "Crouch / Horn (LS)",
        about: "Left stick click: crouch/stealth/run on foot, horn in vehicles.",
        default_text: "Ctrl",
    },
    ControlMeta {
        key: "look_behind",
        aliases: &["rs"],
        label: "Look behind (RS)",
        about: "Right stick click: look behind you (MMB also triggers RS unless bound elsewhere).",
        default_text: "C",
    },
    ControlMeta {
        key: "focus",
        aliases: &[],
        label: "Focus / Special (LS+RS)",
        about: "Presses LS + RS together in one button (CapsLock, Mouse4, Mouse5, or any key).",
        default_text: "CapsLock",
    },
    ControlMeta {
        key: "menu",
        aliases: &["start"],
        label: "Pause / Menu (Start)",
        about: "Open the pause menu.",
        default_text: "Esc",
    },
    ControlMeta {
        key: "view",
        aliases: &["back", "select"],
        label: "Camera / View (Back)",
        about: "Cycle camera distance or view mode.",
        default_text: "V",
    },
    ControlMeta {
        key: "dpad_up",
        aliases: &["dpadup"],
        label: "D-pad Up (Phone)",
        about: "D-pad Up: phone / menu up.",
        default_text: "Up",
    },
    ControlMeta {
        key: "dpad_down",
        aliases: &["dpaddown"],
        label: "D-pad Down",
        about: "D-pad Down: character switch / menu down.",
        default_text: "Down",
    },
    ControlMeta {
        key: "dpad_left",
        aliases: &["dpadleft"],
        label: "D-pad Left",
        about: "D-pad Left: context action / menu left.",
        default_text: "Left",
    },
    ControlMeta {
        key: "dpad_right",
        aliases: &["dpadright"],
        label: "D-pad Right",
        about: "D-pad Right: interact / menu right.",
        default_text: "Right",
    },
    ControlMeta {
        key: "shoot_key",
        aliases: &["rt"],
        label: "Shoot / Trigger (RT)",
        about: "Right Trigger key or mouse button (binding a mouse button frees LMB).",
        default_text: "X",
    },
    ControlMeta {
        key: "aim_key",
        aliases: &["lt"],
        label: "Aim / Trigger (LT)",
        about: "Left Trigger key or mouse button (binding a mouse button frees RMB).",
        default_text: "Z",
    },
    ControlMeta {
        key: "handbrake",
        aliases: &[],
        label: "Driving handbrake (A)",
        about: "Land-vehicle handbrake when keyboard driving is on (boats keep Space=X to jump; Cinematic Camera yields to X for Auto Drive).",
        default_text: "Space",
    },
    ControlMeta {
        key: "right_stick_mouse",
        aliases: &["rightstickmouse"],
        label: "Mouse -> Right stick",
        about: "Hold under direct mouse camera to steer the 360-degree Right Stick with mouse (minigames).",
        default_text: "Alt",
    },
    ControlMeta {
        key: "right_stick_up",
        aliases: &["rightstickup"],
        label: "Right Stick Up",
        about: "Right stick up while the mouse is idle (camera, minigames). Mouse & keyboard mode only.",
        default_text: "I",
    },
    ControlMeta {
        key: "right_stick_down",
        aliases: &["rightstickdown"],
        label: "Right Stick Down",
        about: "Right stick down while the mouse is idle (camera, minigames). Mouse & keyboard mode only.",
        default_text: "K",
    },
    ControlMeta {
        key: "right_stick_left",
        aliases: &["rightstickleft"],
        label: "Right Stick Left",
        about: "Right stick left while the mouse is idle (camera, minigames). Mouse & keyboard mode only.",
        default_text: "J",
    },
    ControlMeta {
        key: "right_stick_right",
        aliases: &["rightstickright"],
        label: "Right Stick Right",
        about: "Right stick right while the mouse is idle (camera, minigames). Mouse & keyboard mode only.",
        default_text: "L",
    },
    ControlMeta {
        key: "walk",
        aliases: &[],
        label: "Walk (hold)",
        about: "Hold to walk slowly (shortens left stick to walk_scale / XIAOHU_WALK_SCALE, default 0.4).",
        default_text: "none",
    },
    ControlMeta {
        key: "soft_trigger",
        aliases: &["softtrigger"],
        label: "Soft Trigger (hold)",
        about: "Hold to scale LT/RT to soft_trigger_scale (0.45 by default) for partial-trigger minigames. Unbound unless set here or in controls.ini.",
        default_text: "none",
    },
    ControlMeta {
        key: "horn",
        aliases: &[],
        label: "Horn (in vehicle)",
        about: "Hold to sound the horn while driving (presses LS; requires keyboard driving).",
        default_text: "none",
    },
    ControlMeta {
        key: "radio_wheel",
        aliases: &[],
        label: "Radio / vehicle menu",
        about: "While driving (keyboard driving): presses D-pad Left (radio / vehicle menu).",
        default_text: "none",
    },
    ControlMeta {
        key: "headlights",
        aliases: &[],
        label: "Headlights (in vehicle)",
        about: "While driving (keyboard driving): toggles headlights (presses B on Classic PC / Default game layout, or X on Modern PC / Classic game layout; hold to duck).",
        default_text: "none",
    },
    ControlMeta {
        key: "left_stick_drag",
        aliases: &[],
        label: "Puzzle drag: left stick (hold)",
        about: "Hold and move the mouse: the left stick follows the mouse and stays where you leave it (slide / drag / turn puzzles). Released: centered. The camera pauses meanwhile. Unbound by default (Classic PC profile: Mouse4).",
        default_text: "none",
    },
    ControlMeta {
        key: "right_stick_drag",
        aliases: &[],
        label: "Puzzle drag: right stick (hold)",
        about: "Hold and move the mouse: the right stick follows the mouse and stays where you leave it (dials, lock picks, rotate puzzles). Released: centered. The camera pauses meanwhile. Unbound by default (Classic PC profile: Mouse5).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_throttle_up",
        aliases: &["flightthrottleup"],
        label: "Aircraft: throttle up / climb",
        about: "Pilot seat only: plane throttle, helicopter climb (Right Trigger). Replaces the key's normal action while flying. Unbound by default (Classic PC profile: W, Num+).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_throttle_down",
        aliases: &["flightthrottledown"],
        label: "Aircraft: throttle down / descend",
        about: "Pilot seat only: plane brake / reverse, helicopter descend (Left Trigger). Replaces the key's normal action while flying. Unbound by default (Classic PC profile: S, Num-).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_yaw_left",
        aliases: &["flightyawleft"],
        label: "Aircraft: yaw left (X)",
        about: "Pilot seat only: yaw / rudder left (sends X, the game's aircraft scheme). Unbound by default (Classic PC profile: A, Num7).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_yaw_right",
        aliases: &["flightyawright"],
        label: "Aircraft: yaw right (B)",
        about: "Pilot seat only: yaw / rudder right (sends B, the game's aircraft scheme). Unbound by default (Classic PC profile: D, Num9).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_pitch_down",
        aliases: &["flightpitchdown"],
        label: "Aircraft: pitch forward (nose down)",
        about: "Pilot seat only: left stick forward. Unbound by default (Classic PC profile: Num8, I).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_pitch_up",
        aliases: &["flightpitchup"],
        label: "Aircraft: pitch back (nose up)",
        about: "Pilot seat only: left stick back (lift off / climb). Unbound by default (Classic PC profile: Num5, K).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_roll_left",
        aliases: &["flightrollleft"],
        label: "Aircraft: roll left",
        about: "Pilot seat only: left stick left. Unbound by default (Classic PC profile: Num4, J).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_roll_right",
        aliases: &["flightrollright"],
        label: "Aircraft: roll right",
        about: "Pilot seat only: left stick right. Unbound by default (Classic PC profile: Num6, L).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_fire",
        aliases: &["flightfire"],
        label: "Aircraft: fire (RB)",
        about: "Pilot seat only: fire the aircraft's weapons (sends RB, the game's aircraft scheme). Unbound by default (Classic PC profile: Space, Num0).",
        default_text: "none",
    },
    ControlMeta {
        key: "flight_gear",
        aliases: &["flightgear"],
        label: "Aircraft: landing gear (L3)",
        about: "Pilot seat only: landing gear (sends Left Stick click). Unbound by default (Classic PC profile: G).",
        default_text: "none",
    },
];

/// The keys that fly an aircraft from the pilot's seat (`flight_*`,
/// `flight_gear` in `controls.ini`). All unbound by default (the Modern PC
/// profile): mouse & keyboard then flies as before, through the on-foot keys.
#[derive(Clone, Debug, Default, PartialEq)]
struct FlightBinds {
    throttle_up: Vec<u8>,
    throttle_down: Vec<u8>,
    yaw_left: Vec<u8>,
    yaw_right: Vec<u8>,
    pitch_down: Vec<u8>,
    pitch_up: Vec<u8>,
    roll_left: Vec<u8>,
    roll_right: Vec<u8>,
    fire: Vec<u8>,
    gear: Vec<u8>,
}

impl FlightBinds {
    fn all(&self) -> impl Iterator<Item = u8> + '_ {
        [
            &self.throttle_up,
            &self.throttle_down,
            &self.yaw_left,
            &self.yaw_right,
            &self.pitch_down,
            &self.pitch_up,
            &self.roll_left,
            &self.roll_right,
            &self.fire,
            &self.gear,
        ]
        .into_iter()
        .flatten()
        .copied()
    }

    /// Any flight key is bound: only then is the pilot's seat read and flown.
    fn any(&self) -> bool {
        self.all().next().is_some()
    }

    fn claims(&self, vk: u8) -> bool {
        self.all().any(|k| k == vk)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum ZoomInput {
    #[default]
    None,
    WheelUp,
    WheelDown,
    Key(u8),
}

impl ZoomInput {
    fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "wheel_up" => Self::WheelUp,
            "wheel_down" => Self::WheelDown,
            name => parse_vk(name).map_or(Self::None, Self::Key),
        }
    }

    fn pressed(self, wheel: i32, keys: &[KeyState], mb: u32) -> bool {
        match self {
            Self::None => false,
            Self::WheelUp => wheel > 0,
            Self::WheelDown => wheel < 0,
            Self::Key(vk) => input_held(keys, mb, vk),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Bindings {
    binocular_zoom: [ZoomInput; 2],
    // Map of virtual key code (keyboard or mouse button 0x01..=0x06) -> button bit
    buttons: Vec<(u8, u32)>,
    /// Keys or mouse buttons that press LS + RS simultaneously (Focus / Special).
    focus_vks: Vec<u8>,
    left_trigger_vks: Vec<u8>,
    right_trigger_vks: Vec<u8>,
    move_up: Vec<u8>,
    move_down: Vec<u8>,
    move_left: Vec<u8>,
    move_right: Vec<u8>,
    /// Land-vehicle handbrake key when `keyboard_driving` is on (default Space -> A,
    /// yielding back to its on-foot binding on boats for boat-to-boat jump and in
    /// Cinematic Camera for Auto Drive).
    handbrake_vk: u8,
    /// Modifier held under direct mouse camera to steer the analog Right Stick
    /// with the mouse (default Alt).
    right_stick_mouse_vk: u8,
    /// Keyboard fallback for the right stick (default I/K/J/L).
    right_stick_up: Vec<u8>,
    right_stick_down: Vec<u8>,
    right_stick_left: Vec<u8>,
    right_stick_right: Vec<u8>,
    /// Held: walk (left stick shortened to `walk_scale`). Unbound unless configured.
    walk_vks: Vec<u8>,
    soft_trigger_vks: Vec<u8>,
    /// Held while driving (`keyboard_driving`): horn (LS). Unbound by default.
    horn_vks: Vec<u8>,
    /// Held while driving: radio / vehicle menu (D-pad Left). Unbound by default.
    radio_vks: Vec<u8>,
    /// Held while driving: headlights / duck (`pad_layout.headlights_button()`:
    /// `B` on Classic PC / Default game layout, `X` on Modern PC / Classic game layout).
    /// Unbound by default.
    headlights_vks: Vec<u8>,
    /// Title controller layout targeted by the active bindings (`Default` -> `B`,
    /// `Classic` -> `X` for `headlights_vks` while driving).
    pad_layout: PadLayout,
    /// Held: the mouse places the left / right stick (puzzle drag). None by default.
    left_drag_vks: Vec<u8>,
    right_drag_vks: Vec<u8>,
    /// Pilot-seat keys. None by default.
    flight: FlightBinds,
    /// True when loaded as an explicit `bindings.ini` (no implicit secondary binds).
    explicit_mouse_binds: bool,
}

impl Bindings {
    /// Turns every key into the one `to` gives for it; the walk keys only with
    /// `walk` (they may come from `XIAOHU_WALK_KEY`, which is the player's own).
    fn turn_keys(&mut self, walk: bool, to: impl Fn(u8) -> u8) {
        for (vk, _) in &mut self.buttons {
            *vk = to(*vk);
        }
        for zoom in &mut self.binocular_zoom {
            if let ZoomInput::Key(vk) = zoom {
                *vk = to(*vk);
            }
        }
        let flight = &mut self.flight;
        for vks in [
            &mut self.focus_vks,
            &mut self.left_trigger_vks,
            &mut self.right_trigger_vks,
            &mut self.move_up,
            &mut self.move_down,
            &mut self.move_left,
            &mut self.move_right,
            &mut self.right_stick_up,
            &mut self.right_stick_down,
            &mut self.right_stick_left,
            &mut self.right_stick_right,
            &mut self.soft_trigger_vks,
            &mut self.horn_vks,
            &mut self.radio_vks,
            &mut self.headlights_vks,
            &mut self.left_drag_vks,
            &mut self.right_drag_vks,
            &mut flight.throttle_up,
            &mut flight.throttle_down,
            &mut flight.yaw_left,
            &mut flight.yaw_right,
            &mut flight.pitch_down,
            &mut flight.pitch_up,
            &mut flight.roll_left,
            &mut flight.roll_right,
            &mut flight.fire,
            &mut flight.gear,
        ] {
            for vk in vks {
                *vk = to(*vk);
            }
        }
        self.handbrake_vk = to(self.handbrake_vk);
        self.right_stick_mouse_vk = to(self.right_stick_mouse_vk);
        if walk {
            for vk in &mut self.walk_vks {
                *vk = to(*vk);
            }
        }
    }
}

/// [`build_bindings`] as they are played with: a preset's letters by their
/// place on the keyboard in use ([`key_places`]).
fn live_bindings(
    entries: &HashMap<String, String>,
    is_victory_bindings: bool,
    base_sens: f32,
    victory_sens_override: Option<f32>,
) -> (Bindings, f32, bool) {
    let mut built = build_bindings(entries, is_victory_bindings, base_sens, victory_sens_override);
    if key_places::by_place(entries) {
        built.0.turn_keys(entries.contains_key("walk"), key_places::here);
    }
    built
}

/// Before the player's first own key goes into controls whose letters are read
/// by their place: writes the letters out as the keyboard in use prints them,
/// and takes the line that said so away. Keys the controls leave to the
/// built-in defaults are written where their letter is another one here.
fn write_letters_out(raw_text: &mut String, entries: &mut HashMap<String, String>) {
    if !key_places::marked(entries) {
        return;
    }
    if key_places::by_place(entries) {
        // `None`: the same keys as before.
        let turned = |value: &str| {
            let mut other = false;
            let keys: Vec<String> = value
                .split(',')
                .map(|name| match parse_vk(name) {
                    Some(vk) if key_places::here(vk) != vk => {
                        other = true;
                        vk_name(key_places::here(vk))
                    }
                    _ => name.trim().to_owned(),
                })
                .collect();
            other.then(|| keys.join(", "))
        };
        let names = binding_key_names();
        let mut changed: Vec<(String, String)> = entries
            .iter()
            .filter(|(key, _)| names.contains(&key.as_str()))
            .filter_map(|(key, value)| Some((key.clone(), turned(value)?)))
            .collect();
        changed.extend(
            CONTROLS
                .iter()
                .filter(|meta| !has_binding(entries, meta.key))
                .filter_map(|meta| Some((meta.key.to_owned(), turned(meta.default_text)?))),
        );
        changed.sort();
        for (key, value) in changed {
            *raw_text = upsert_ini_key(raw_text, &key, &[], &value);
            entries.insert(key, value);
        }
    }
    entries.remove(key_places::KEY);
    *raw_text = remove_ini_keys(raw_text, &[key_places::KEY]);
}

/// The keyboard layout may be another one now (the window came to the front, or
/// the player switched it): the keys read by their place follow it, and the
/// button prompts with them.
#[cfg(windows)]
fn follow_layout() {
    if key_places::look_up() && STORE_INIT.load(Ordering::Acquire) {
        drop(mutate(|_| {}));
    }
}

fn is_mouse_vk(vk: u8) -> bool {
    matches!(
        vk,
        VK_LBUTTON | VK_RBUTTON | VK_MBUTTON | VK_XBUTTON1 | VK_XBUTTON2
    )
}

fn detect_bindings_ini(path: &Path, custom: &HashMap<String, String>) -> bool {
    let has_controls_only = [
        "sprint",
        "jump",
        "reload",
        "enter_vehicle",
        "weapon_wheel",
        "cover",
        "crouch",
        "look_behind",
        "aim_key",
        "shoot_key",
        "mouse_sensitivity",
        "profile",
        "explicit_binds",
        "mouse_look_mode",
        "radial_wheel_cursor",
        "wheel_mode",
        "menu_stick_scale",
        "driving_rmb_lb",
    ]
    .iter()
    .any(|k| custom.contains_key(*k));
    if has_controls_only {
        return false;
    }
    let has_bindings_keys = [
        "moveup",
        "movedown",
        "moveleft",
        "moveright",
        "rt",
        "lt",
        "dpadup",
        "dpaddown",
        "dpadleft",
        "dpadright",
        "lb",
        "rb",
        "ls",
        "rs",
    ]
    .iter()
    .any(|k| custom.contains_key(*k));
    if has_bindings_keys {
        return true;
    }
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("bindings.ini"))
}

fn parse_vk(name: &str) -> Option<u8> {
    let s = name.trim().to_ascii_uppercase();
    if s.len() == 1 {
        let b = s.as_bytes()[0];
        if b.is_ascii_alphanumeric() {
            return Some(b);
        }
    }
    if let Some(hex) = s.strip_prefix("0X")
        && let Ok(v) = u8::from_str_radix(hex, 16)
    {
        return Some(v);
    }
    match s.as_str() {
        "MOUSE1" | "LMB" | "LBUTTON" | "LEFTMOUSE" => Some(VK_LBUTTON),
        "MOUSE2" | "RMB" | "RBUTTON" | "RIGHTMOUSE" => Some(VK_RBUTTON),
        "MOUSE3" | "MMB" | "MBUTTON" => Some(VK_MBUTTON),
        "MOUSE4" | "XBUTTON1" | "MB4" => Some(VK_XBUTTON1),
        "MOUSE5" | "XBUTTON2" | "MB5" => Some(VK_XBUTTON2),
        "SPACE" | "SPACEBAR" => Some(0x20),
        "SHIFT" => Some(0x10),
        "LSHIFT" | "LEFT_SHIFT" | "LEFTSHIFT" => Some(0xA0),
        "RSHIFT" | "RIGHT_SHIFT" | "RIGHTSHIFT" => Some(0xA1),
        "CTRL" | "CNTRL" | "CONTROL" => Some(0x11),
        "LCTRL" | "LCONTROL" | "LEFT_CTRL" | "LEFTCTRL" => Some(0xA2),
        "RCTRL" | "RCONTROL" | "RIGHT_CTRL" | "RIGHTCTRL" => Some(0xA3),
        "ALT" | "MENU" => Some(0x12),
        "LALT" | "LMENU" | "LEFT_ALT" | "LEFTALT" => Some(0xA4),
        "RALT" | "RMENU" | "RIGHT_ALT" | "RIGHTALT" => Some(0xA5),
        "TAB" => Some(0x09),
        "ENTER" | "RETURN" => Some(0x0D),
        "ESC" | "ESCAPE" => Some(0x1B),
        "BACKSPACE" | "BACK" => Some(0x08),
        "UP" | "ARROW_UP" => Some(0x26),
        "DOWN" | "ARROW_DOWN" => Some(0x28),
        "LEFT" | "ARROW_LEFT" => Some(0x25),
        "RIGHT" | "ARROW_RIGHT" => Some(0x27),
        "CAPSLOCK" | "CAPS" => Some(0x14),
        "INSERT" | "INS" => Some(0x2D),
        "DELETE" | "DEL" => Some(0x2E),
        "HOME" => Some(0x24),
        "END" => Some(0x23),
        "PAGEUP" | "PGUP" => Some(0x21),
        "PAGEDOWN" | "PGDN" => Some(0x22),
        "F1" => Some(0x70),
        "F2" => Some(0x71),
        "F3" => Some(0x72),
        "F4" => Some(0x73),
        "F5" => Some(0x74),
        "F6" => Some(0x75),
        "F7" => Some(0x76),
        "F8" => Some(0x77),
        "F9" => Some(0x78),
        "F10" => Some(0x79),
        "F11" => Some(0x7A),
        "F12" => Some(0x7B),
        "NUM0" | "NUMPAD0" => Some(0x60),
        "NUM1" | "NUMPAD1" => Some(0x61),
        "NUM2" | "NUMPAD2" => Some(0x62),
        "NUM3" | "NUMPAD3" => Some(0x63),
        "NUM4" | "NUMPAD4" => Some(0x64),
        "NUM5" | "NUMPAD5" => Some(0x65),
        "NUM6" | "NUMPAD6" => Some(0x66),
        "NUM7" | "NUMPAD7" => Some(0x67),
        "NUM8" | "NUMPAD8" => Some(0x68),
        "NUM9" | "NUMPAD9" => Some(0x69),
        "NUMMULTIPLY" | "NUMPADMULTIPLY" | "NUM*" => Some(0x6A),
        "NUMADD" | "NUMPADADD" | "NUMPLUS" | "NUM+" => Some(0x6B),
        "NUMSUBTRACT" | "NUMPADSUBTRACT" | "NUMMINUS" | "NUM-" => Some(0x6D),
        "NUMDECIMAL" | "NUMPADDECIMAL" | "NUM." => Some(0x6E),
        "NUMDIVIDE" | "NUMPADDIVIDE" | "NUM/" => Some(0x6F),
        "MINUS" | "-" => Some(0xBD),
        "EQUALS" | "PLUS" | "=" => Some(0xBB),
        "COMMA" | "," => Some(0xBC),
        "PERIOD" | "DOT" | "." => Some(0xBE),
        "SLASH" | "/" => Some(0xBF),
        "SEMICOLON" | ";" => Some(0xBA),
        "LBRACKET" | "[" => Some(0xDB),
        "RBRACKET" | "]" => Some(0xDD),
        "BACKSLASH" | "\\" => Some(0xDC),
        "GRAVE" | "TILDE" | "`" => Some(0xC0),
        "QUOTE" | "'" => Some(0xDE),
        _ => None,
    }
}

pub(crate) fn vk_name(vk: u8) -> String {
    if vk.is_ascii_uppercase() || vk.is_ascii_digit() {
        return (vk as char).to_string();
    }
    match vk {
        0x01 => "Mouse1".to_owned(),
        0x02 => "Mouse2".to_owned(),
        0x04 => "Mouse3".to_owned(),
        0x05 => "Mouse4".to_owned(),
        0x06 => "Mouse5".to_owned(),
        0x20 => "Space".to_owned(),
        0x10 => "Shift".to_owned(),
        0xA0 => "LShift".to_owned(),
        0xA1 => "RShift".to_owned(),
        0x11 => "Ctrl".to_owned(),
        0xA2 => "LCtrl".to_owned(),
        0xA3 => "RCtrl".to_owned(),
        0x12 => "Alt".to_owned(),
        0xA4 => "LAlt".to_owned(),
        0xA5 => "RAlt".to_owned(),
        0x09 => "Tab".to_owned(),
        0x0D => "Enter".to_owned(),
        0x1B => "Esc".to_owned(),
        0x08 => "Backspace".to_owned(),
        0x26 => "Up".to_owned(),
        0x28 => "Down".to_owned(),
        0x25 => "Left".to_owned(),
        0x27 => "Right".to_owned(),
        0x14 => "CapsLock".to_owned(),
        0x2D => "Insert".to_owned(),
        0x2E => "Delete".to_owned(),
        0x24 => "Home".to_owned(),
        0x23 => "End".to_owned(),
        0x21 => "PageUp".to_owned(),
        0x22 => "PageDown".to_owned(),
        0x70..=0x7B => format!("F{}", vk - 0x70 + 1),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
        0x6A => "NumMultiply".to_owned(),
        0x6B => "NumAdd".to_owned(),
        0x6D => "NumSubtract".to_owned(),
        0x6E => "NumDecimal".to_owned(),
        0x6F => "NumDivide".to_owned(),
        0xBD => "Minus".to_owned(),
        0xBB => "Equals".to_owned(),
        0xBC => "Comma".to_owned(),
        0xBE => "Period".to_owned(),
        0xBF => "Slash".to_owned(),
        0xBA => "Semicolon".to_owned(),
        0xDB => "LBracket".to_owned(),
        0xDD => "RBracket".to_owned(),
        0xDC => "Backslash".to_owned(),
        0xC0 => "Grave".to_owned(),
        0xDE => "Quote".to_owned(),
        other => format!("0x{other:02X}"),
    }
}

/// The character a US layout prints on each punctuation key [`vk_name`]
/// names: its names describe these characters.
const US_KEY_CHARS: &[(u8, char)] = &[
    (0xBA, ';'),
    (0xBB, '='),
    (0xBC, ','),
    (0xBD, '-'),
    (0xBE, '.'),
    (0xBF, '/'),
    (0xC0, '`'),
    (0xDB, '['),
    (0xDC, '\\'),
    (0xDD, ']'),
    (0xDE, '\''),
];

/// The extra key beside left Shift on ISO keyboards (`<` on a German one).
const VK_OEM_102: u8 = 0xE2;

/// A key's name as the F10 menu shows it: [`vk_name`], except for a
/// punctuation key whose character on the active layout (`layout_char`) is
/// not the one the name describes (`ö` for `Grave` on a German layout).
/// The files keep [`vk_name`]'s name, whatever the layout.
fn key_label(vk: u8, layout_char: Option<char>) -> String {
    let us_char = US_KEY_CHARS
        .iter()
        .find(|&&(k, _)| k == vk)
        .map(|&(_, c)| c);
    match layout_char {
        Some(c)
            if (us_char.is_some() || vk == VK_OEM_102)
                && Some(c) != us_char
                && !c.is_whitespace()
                && !c.is_control() =>
        {
            // As key caps print letters (`Ö`); `ß` has no one-letter capital.
            let mut upper = c.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(u), None) => u.to_string(),
                _ => c.to_string(),
            }
        }
        _ => vk_name(vk),
    }
}

/// The character the foreground window's keyboard layout puts on a
/// punctuation key, if it has one. Layouts are per thread, and the one the
/// player switches is the game window's, not this thread's.
#[cfg(windows)]
fn layout_char(vk: u8) -> Option<char> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardLayout, MAPVK_VK_TO_CHAR, MapVirtualKeyExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };
    if vk != VK_OEM_102 && !US_KEY_CHARS.iter().any(|&(k, _)| k == vk) {
        return None;
    }
    // SAFETY: plain queries. No foreground window gives thread 0, which
    // GetKeyboardLayout reads as this thread. The top bit of the result
    // marks a dead key (`´`, `^`); the character is in the low word.
    let mapped = unsafe {
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), std::ptr::null_mut());
        MapVirtualKeyExW(u32::from(vk), MAPVK_VK_TO_CHAR, GetKeyboardLayout(thread))
    };
    char::from_u32(mapped & 0xFFFF).filter(|&c| c != '\0')
}

#[cfg(not(windows))]
fn layout_char(_vk: u8) -> Option<char> {
    None
}

/// [`key_label`] on this machine's layout.
fn shown_name(vk: u8) -> String {
    key_label(vk, layout_char(vk))
}

/// A key name from `controls.ini` (`Grave`) as the F10 menu shows it on
/// this machine's layout (`Ö`).
pub(crate) fn shown_key(name: &str) -> String {
    parse_vk(name).map_or_else(|| name.to_owned(), shown_name)
}

fn normalize_rebind_vk(vk: u8) -> u8 {
    match vk {
        0xA0 | 0xA1 => 0x10, // LShift / RShift -> Shift
        0xA2 | 0xA3 => 0x11, // LCtrl / RCtrl -> Ctrl
        0xA4 | 0xA5 => 0x12, // LAlt / RAlt -> Alt
        other => other,
    }
}

/// Decodes a controls/bindings file's raw bytes: UTF-16 LE/BE by BOM, else
/// UTF-8 with any non-UTF-8 bytes (e.g. ANSI code-page accented comments)
/// replaced so keys and values are never lost or wiped.
pub(crate) fn decode_controls(bytes: &[u8]) -> String {
    let utf16 = |rest: &[u8], word: fn([u8; 2]) -> u16| {
        let words = rest.chunks_exact(2).map(|c| word([c[0], c[1]]));
        char::decode_utf16(words)
            .map(|c| c.unwrap_or('\u{FFFD}'))
            .collect()
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Waits a moment for a file another program holds: passed over, the next place
/// (or the default keys) would take its part.
fn read_controls(path: &Path) -> Option<String> {
    try_read_controls(path).ok()
}

fn try_read_controls(path: &Path) -> std::io::Result<String> {
    use xiaohu_core::host_files::{SHORT_WAITS_MS, read_held};
    read_held(path, SHORT_WAITS_MS).map(|bytes| decode_controls(&bytes))
}

fn parse_ini_text(text: &str) -> HashMap<String, String> {
    let mut custom = HashMap::new();
    for line in text.trim_start_matches('\u{FEFF}').lines() {
        let t = line.split([';', '#']).next().unwrap_or("").trim();
        if t.is_empty() || t.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = t.split_once('=') {
            let key = k.trim().trim_start_matches('\u{FEFF}').to_ascii_lowercase();
            let val = v.trim().to_owned();
            if !key.is_empty() && !val.is_empty() {
                custom.insert(key, val);
            }
        }
    }
    custom
}

/// Updates `key = value` inside an INI text in place while preserving comments,
/// sections, and unrelated lines. Removes duplicate `aliases` so old alias keys
/// cannot shadow a newly edited value.
pub(super) fn upsert_ini_key(text: &str, key: &str, aliases: &[&str], value: &str) -> String {
    let matches_target = |k: &str| -> bool {
        k.eq_ignore_ascii_case(key) || aliases.iter().any(|a| k.eq_ignore_ascii_case(a))
    };
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out_lines: Vec<String> = Vec::new();
    let mut replaced = false;
    for raw_line in text.trim_start_matches('\u{FEFF}').lines() {
        let trimmed = raw_line.trim();
        let code = trimmed.split([';', '#']).next().unwrap_or("").trim();
        if !code.is_empty()
            && !code.starts_with('[')
            && let Some((lhs, _)) = code.split_once('=')
            && matches_target(lhs.trim())
        {
            if !replaced {
                out_lines.push(format!("{key} = {value}"));
                replaced = true;
            }
            continue;
        }
        out_lines.push(raw_line.to_owned());
    }
    if !replaced {
        if out_lines.is_empty() {
            out_lines.push(
                "# Mouse & Keyboard controls for Xiaohu (editable live via F1 -> Controls)"
                    .to_owned(),
            );
        }
        out_lines.push(format!("{key} = {value}"));
    }
    let mut joined = out_lines.join(eol);
    joined.push_str(eol);
    // A UTF-8 byte order mark the file had stays on its first line.
    if text.starts_with('\u{FEFF}') {
        joined.insert(0, '\u{FEFF}');
    }
    joined
}

static SAVE_LOCK: Mutex<()> = Mutex::new(());
#[cfg(test)]
static SAVE_SEQ: AtomicU64 = AtomicU64::new(1);
/// Set (under `SAVE_LOCK`) once the live store has saved its file: from then
/// on the file is ours and may be replaced.
static STORE_SAVED: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
fn temp_save_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .unwrap_or_else(|| OsStr::new("controls.ini"))
        .to_os_string();
    let seq = SAVE_SEQ.fetch_add(1, Ordering::Relaxed);
    name.push(format!(".{}.{seq}.tmp", std::process::id()));
    path.with_file_name(name)
}

#[cfg(test)]
fn save_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    save_atomic_as(path, text, true)
}

/// Publish a complete first save without replacing a file the store never read.
#[cfg(windows)]
fn publish_new(tmp: &Path, path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileW;

    // canonicalize supplies the extended-length prefix for long Windows paths.
    let from = tmp.canonicalize()?;
    let to = from.with_file_name(path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?);
    let wide = |p: &Path| p.as_os_str().encode_wide().chain(std::iter::once(0)).collect::<Vec<_>>();
    let (from, to) = (wide(&from), wide(&to));
    // SAFETY: both buffers are NUL-terminated and live for the duration of the call.
    // MoveFileW (no MOVEFILE_REPLACE_EXISTING) fails when the target is there.
    if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn publish_new(tmp: &Path, path: &Path) -> std::io::Result<()> {
    std::fs::hard_link(tmp, path)
}

/// `can_replace == false`: the store never read a file at `path` (none was
/// there, or it could not be read), so a file that is there now is left as it
/// is and the save fails instead of writing over it.
fn save_atomic_as(path: &Path, text: &str, can_replace: bool) -> std::io::Result<()> {
    #[cfg(test)]
    xiaohu_core::test_home::assert_safe_write_path(path, "controls/bindings");
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    crate::settings::save_ini_with(path, text, |temp, destination| {
        if can_replace {
            std::fs::rename(temp, destination)
        } else {
            publish_new(temp, destination)
        }
    })
}

fn key_held(keys: &[KeyState], vk: u8) -> bool {
    // Generic modifier bindings accept side-specific host reports.
    match vk {
        0x10 => keys
            .iter()
            .any(|k| matches!(k.virtual_key, 0x10 | 0xA0 | 0xA1)),
        0x11 => keys
            .iter()
            .any(|k| matches!(k.virtual_key, 0x11 | 0xA2 | 0xA3)),
        0x12 => keys
            .iter()
            .any(|k| matches!(k.virtual_key, 0x12 | 0xA4 | 0xA5)),
        _ => keys.iter().any(|k| k.virtual_key == vk),
    }
}

fn input_held(keys: &[KeyState], mb: u32, vk: u8) -> bool {
    match vk {
        VK_LBUTTON => mb & MB_LEFT != 0,
        VK_RBUTTON => mb & MB_RIGHT != 0,
        VK_MBUTTON => mb & MB_MIDDLE != 0,
        VK_XBUTTON1 => mb & MB_X1 != 0,
        VK_XBUTTON2 => mb & MB_X2 != 0,
        _ => key_held(keys, vk),
    }
}

fn any_input_held(keys: &[KeyState], mb: u32, vks: &[u8]) -> bool {
    vks.iter().any(|&vk| input_held(keys, mb, vk))
}

fn held_f32(keys: &[KeyState], mb: u32, vks: &[u8]) -> f32 {
    if any_input_held(keys, mb, vks) { 1.0 } else { 0.0 }
}

fn is_move_vk(cfg: &Bindings, vk: u8) -> bool {
    [&cfg.move_up, &cfg.move_down, &cfg.move_left, &cfg.move_right].iter().any(|vks| vks.contains(&vk))
}

/// Whether the player walks with the key `vk`, by the bindings in use.
pub(crate) fn walks_with(vk: u8) -> bool {
    match mnk_backend() {
        MnkBackend::Standard => is_move_vk(&load_config(), vk),
        MnkBackend::FoxHound | MnkBackend::Mapper => super::fox_input::walks_with(vk),
        MnkBackend::Off => false,
    }
}

/// The walk keys: `walk` in INI, else `XIAOHU_WALK_KEY` / `VICTORY_WALK_KEY`, else none.
fn walk_keys(custom: &HashMap<String, String>) -> Vec<u8> {
    let raw = custom
        .get("walk")
        .cloned()
        .or_else(|| {
            std::env::var("XIAOHU_WALK_KEY")
                .or_else(|_| std::env::var("VICTORY_WALK_KEY"))
                .ok()
        })
        .unwrap_or_default();
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("unbound")
    {
        return Vec::new();
    }
    let mut out = Vec::new();
    for part in trimmed.split(',') {
        if let Some(vk) = parse_vk(part.trim())
            && !out.contains(&vk)
        {
            out.push(vk);
        }
    }
    out
}

/// Builds parsed bindings plus `(sensitivity, use_bindings_scale)`.
///
/// When `is_victory_bindings` is true (`bindings.ini`), the file's exact keys
/// and sensitivity (`0.008 / dt` unit, default `0.135`) are honored verbatim
/// without injecting unwanted hardcoded secondary bindings (`P`, `M`, `E`,
/// `1`-`4`, `Enter`, `Backspace`, or implicit `Mouse4`/`Mouse5`) and without
/// distorting `sensitivity` by a `6.4x` multiplier.
fn build_bindings(
    custom: &HashMap<String, String>,
    is_victory_bindings: bool,
    base_sens: f32,
    victory_sens_override: Option<f32>,
) -> (Bindings, f32, bool) {
    let mut use_bindings_scale = is_victory_bindings;
    let mut sens = if is_victory_bindings { 0.135 } else { base_sens };
    if let Some(v) = custom
        .get("sensitivity")
        .or_else(|| custom.get("mouse_sensitivity"))
        .and_then(|s| s.parse::<f32>().ok())
        && v.is_finite()
        && v >= MIN_BINDINGS_SENS
    {
        sens = v.clamp(MIN_BINDINGS_SENS, MAX_SENS);
    }
    if let Some(v) = victory_sens_override {
        // Explicit `VICTORY_MOUSE_SENS` always uses the normalized 1.0 scale.
        sens = v.clamp(MIN_SENS, MAX_SENS);
        use_bindings_scale = false;
    }

    let parse_list = |names: &[&str]| -> Option<Vec<u8>> {
        for &name in names {
            if let Some(raw) = custom.get(name) {
                let trimmed = raw.trim();
                if trimmed.eq_ignore_ascii_case("none")
                    || trimmed.eq_ignore_ascii_case("unbound")
                {
                    return Some(Vec::new());
                }
                let mut parsed = Vec::new();
                for part in trimmed.split(',') {
                    if let Some(vk) = parse_vk(part.trim())
                        && !parsed.contains(&vk)
                    {
                        parsed.push(vk);
                    }
                }
                if !parsed.is_empty() {
                    return Some(parsed);
                }
            }
        }
        None
    };

    let single_key = |names: &[&str], default: u8| -> u8 {
        match parse_list(names) {
            Some(list) => list.first().copied().unwrap_or(0),
            None => default,
        }
    };
    let optional_keys = |names: &[&str]| -> Vec<u8> { parse_list(names).unwrap_or_default() };

    let binocular_zoom = ["binocular_zoom_in", "binocular_zoom_out"].map(|key| {
        custom.get(key).map_or(ZoomInput::None, |value| ZoomInput::parse(value))
    });

    if is_victory_bindings && !custom.is_empty() {
        let mut buttons: Vec<(u8, u32)> = Vec::new();
        let push_explicit = |buttons: &mut Vec<(u8, u32)>, names: &[&str], bit: u32| {
            if let Some(vks) = parse_list(names) {
                for vk in vks {
                    buttons.push((vk, bit));
                }
            }
        };
        push_explicit(&mut buttons, &["menu", "start"], MENU);
        push_explicit(&mut buttons, &["view", "back", "select"], VIEW);
        push_explicit(&mut buttons, &["a", "sprint"], A);
        push_explicit(&mut buttons, &["b", "reload"], B);
        push_explicit(&mut buttons, &["x", "jump"], X);
        push_explicit(&mut buttons, &["melee"], X);
        push_explicit(&mut buttons, &["y", "enter_vehicle"], Y);
        push_explicit(&mut buttons, &["lb", "weapon_wheel"], LEFT_SHOULDER);
        push_explicit(&mut buttons, &["rb", "cover"], RIGHT_SHOULDER);
        push_explicit(&mut buttons, &["ls", "crouch"], LEFT_STICK);
        push_explicit(&mut buttons, &["rs", "look_behind"], RIGHT_STICK);
        push_explicit(&mut buttons, &["dpadup", "dpad_up"], UP);
        push_explicit(&mut buttons, &["dpaddown", "dpad_down"], DOWN);
        push_explicit(&mut buttons, &["dpadleft", "dpad_left"], LEFT);
        push_explicit(&mut buttons, &["dpadright", "dpad_right", "interact"], RIGHT);

        let pad_layout = resolve_pad_layout(custom, &buttons);

        let bindings = Bindings {
            binocular_zoom,
            buttons,
            focus_vks: optional_keys(&["focus"]),
            left_trigger_vks: parse_list(&["lt", "aim_key"]).unwrap_or_default(),
            right_trigger_vks: parse_list(&["rt", "shoot_key"]).unwrap_or_default(),
            move_up: parse_list(&["moveup", "move_up"]).unwrap_or_default(),
            move_down: parse_list(&["movedown", "move_down"]).unwrap_or_default(),
            move_left: parse_list(&["moveleft", "move_left"]).unwrap_or_default(),
            move_right: parse_list(&["moveright", "move_right"]).unwrap_or_default(),
            handbrake_vk: single_key(&["handbrake"], 0x20),
            right_stick_mouse_vk: single_key(&["rightstickmouse", "right_stick_mouse"], 0x12),
            right_stick_up: parse_list(&["rightstickup", "right_stick_up"]).unwrap_or_else(|| vec![b'I']),
            right_stick_down: parse_list(&["rightstickdown", "right_stick_down"]).unwrap_or_else(|| vec![b'K']),
            right_stick_left: parse_list(&["rightstickleft", "right_stick_left"]).unwrap_or_else(|| vec![b'J']),
            right_stick_right: parse_list(&["rightstickright", "right_stick_right"]).unwrap_or_else(|| vec![b'L']),
            walk_vks: walk_keys(custom),
            soft_trigger_vks: optional_keys(&["soft_trigger", "softtrigger"]),
            horn_vks: optional_keys(&["horn"]),
            radio_vks: optional_keys(&["radio_wheel"]),
            headlights_vks: optional_keys(&["headlights"]),
            pad_layout,
            left_drag_vks: optional_keys(&["left_stick_drag"]),
            right_drag_vks: optional_keys(&["right_stick_drag"]),
            flight: FlightBinds {
                throttle_up: optional_keys(&["flight_throttle_up", "flightthrottleup"]),
                throttle_down: optional_keys(&["flight_throttle_down", "flightthrottledown"]),
                yaw_left: optional_keys(&["flight_yaw_left", "flightyawleft"]),
                yaw_right: optional_keys(&["flight_yaw_right", "flightyawright"]),
                pitch_down: optional_keys(&["flight_pitch_down", "flightpitchdown"]),
                pitch_up: optional_keys(&["flight_pitch_up", "flightpitchup"]),
                roll_left: optional_keys(&["flight_roll_left", "flightrollleft"]),
                roll_right: optional_keys(&["flight_roll_right", "flightrollright"]),
                fire: optional_keys(&["flight_fire", "flightfire"]),
                gear: optional_keys(&["flight_gear", "flightgear"]),
            },
            explicit_mouse_binds: true,
        };
        return (bindings, sens, use_bindings_scale);
    }

    // `controls.ini` (and default PC profile) path.
    // Only binding keys count toward `explicit_vks`: non-binding options such
    // as `smooth_steering = 1` or `invert_y = 1` must not look like explicit
    // bindings of digit keys (`1`..`4`), which would otherwise drop default
    // D-pad number keys and break Classic/Modern preset matching.
    let binding_keys = binding_key_names();
    let mut explicit_vks: Vec<u8> = Vec::new();
    for (key, raw) in custom {
        if !binding_keys.contains(&key.as_str()) {
            continue;
        }
        for part in raw.split(',') {
            if let Some(vk) = parse_vk(part.trim())
                && !explicit_vks.contains(&vk)
            {
                explicit_vks.push(vk);
            }
        }
    }

    let key_for = |names: &[&str], default: u8| -> Vec<u8> {
        parse_list(names).unwrap_or_else(|| vec![default])
    };

    let mut buttons: Vec<(u8, u32)> = Vec::new();
    let push_bind = |buttons: &mut Vec<(u8, u32)>, names: &[&str], default: u8, bit: u32| {
        for vk in key_for(names, default) {
            buttons.push((vk, bit));
        }
    };
    let push_secondary = |buttons: &mut Vec<(u8, u32)>, names: &[&str], default: u8, bit: u32| {
        if let Some(vks) = parse_list(names) {
            for vk in vks {
                buttons.push((vk, bit));
            }
        } else if !explicit_vks.contains(&default) {
            buttons.push((default, bit));
        }
    };

    push_bind(&mut buttons, &["menu", "start"], 0x1B, MENU);
    push_secondary(&mut buttons, &["pause"], b'P', MENU);
    push_bind(&mut buttons, &["view", "back", "select"], b'V', VIEW);
    // The built-in M -> Menu default stays. Only an explicitly bound `map`
    // key is routed to View; `none` / `unbound` give no key.
    let map_has_explicit_keys = custom
        .get("map")
        .is_some_and(|raw| raw.split(',').any(|part| parse_vk(part.trim()).is_some()));
    let map_bit = if map_has_explicit_keys { VIEW } else { MENU };
    push_secondary(&mut buttons, &["map"], b'M', map_bit);
    push_bind(&mut buttons, &["a", "sprint"], 0x10, A);
    push_secondary(&mut buttons, &["confirm"], 0x0D, A);
    push_bind(&mut buttons, &["x", "jump"], 0x20, X);
    push_bind(&mut buttons, &["b", "reload"], b'R', B);
    push_secondary(&mut buttons, &["cancel"], 0x08, B);
    push_bind(&mut buttons, &["y", "enter_vehicle"], b'F', Y);
    push_secondary(&mut buttons, &["interact"], b'E', RIGHT);
    push_bind(&mut buttons, &["lb", "weapon_wheel"], 0x09, LEFT_SHOULDER);
    push_bind(&mut buttons, &["rb", "cover"], b'Q', RIGHT_SHOULDER);
    push_bind(&mut buttons, &["ls", "crouch"], 0x11, LEFT_STICK);
    push_bind(&mut buttons, &["rs", "look_behind"], b'C', RIGHT_STICK);
    push_bind(&mut buttons, &["dpadup", "dpad_up"], 0x26, UP);
    push_bind(&mut buttons, &["dpaddown", "dpad_down"], 0x28, DOWN);
    push_bind(&mut buttons, &["dpadleft", "dpad_left"], 0x25, LEFT);
    push_bind(&mut buttons, &["dpadright", "dpad_right"], 0x27, RIGHT);
    // `melee`: more keys for X beside jump's, none by default.
    for vk in optional_keys(&["melee"]) {
        if vk != 0 {
            buttons.push((vk, X));
        }
    }
    let explicit_binds = custom.get("explicit_binds").is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "on"
        )
    });
    if !explicit_binds {
        for (vk, bit) in [(b'1', UP), (b'2', DOWN), (b'3', LEFT), (b'4', RIGHT)] {
            if !explicit_vks.contains(&vk) {
                buttons.push((vk, bit));
            }
        }
    }

    let pad_layout = resolve_pad_layout(custom, &buttons);

    let bindings = Bindings {
        binocular_zoom,
        buttons,
        focus_vks: key_for(&["focus"], 0x14),
        left_trigger_vks: key_for(&["lt", "aim_key"], b'Z'),
        right_trigger_vks: key_for(&["rt", "shoot_key"], b'X'),
        move_up: key_for(&["moveup", "move_up"], b'W'),
        move_down: key_for(&["movedown", "move_down"], b'S'),
        move_left: key_for(&["moveleft", "move_left"], b'A'),
        move_right: key_for(&["moveright", "move_right"], b'D'),
        handbrake_vk: single_key(&["handbrake"], 0x20),
        right_stick_mouse_vk: single_key(&["rightstickmouse", "right_stick_mouse"], 0x12),
        right_stick_up: key_for(&["rightstickup", "right_stick_up"], b'I'),
        right_stick_down: key_for(&["rightstickdown", "right_stick_down"], b'K'),
        right_stick_left: key_for(&["rightstickleft", "right_stick_left"], b'J'),
        right_stick_right: key_for(&["rightstickright", "right_stick_right"], b'L'),
        walk_vks: walk_keys(custom),
        soft_trigger_vks: optional_keys(&["soft_trigger", "softtrigger"]),
        horn_vks: optional_keys(&["horn"]),
        radio_vks: optional_keys(&["radio_wheel"]),
        headlights_vks: optional_keys(&["headlights"]),
        pad_layout,
        left_drag_vks: optional_keys(&["left_stick_drag"]),
        right_drag_vks: optional_keys(&["right_stick_drag"]),
        flight: FlightBinds {
            throttle_up: optional_keys(&["flight_throttle_up", "flightthrottleup"]),
            throttle_down: optional_keys(&["flight_throttle_down", "flightthrottledown"]),
            yaw_left: optional_keys(&["flight_yaw_left", "flightyawleft"]),
            yaw_right: optional_keys(&["flight_yaw_right", "flightyawright"]),
            pitch_down: optional_keys(&["flight_pitch_down", "flightpitchdown"]),
            pitch_up: optional_keys(&["flight_pitch_up", "flightpitchup"]),
            roll_left: optional_keys(&["flight_roll_left", "flightrollleft"]),
            roll_right: optional_keys(&["flight_roll_right", "flightrollright"]),
            fire: optional_keys(&["flight_fire", "flightfire"]),
            gear: optional_keys(&["flight_gear", "flightgear"]),
        },
        explicit_mouse_binds: explicit_binds,
    };
    (bindings, sens, use_bindings_scale)
}

/// Resolves which title controller layout (`Default` vs `Classic`) the active
/// bindings target, so vehicle `headlights` emits the matching pad button
/// (`B` on Default, `X` on Classic):
/// 1. Explicit `pad_layout` key (`default` / `classic`).
/// 2. Explicit preset `profile` (`classic` -> Default, `modern` / `suggested`
///    -> Classic), preserving layout identity even if all sentinel keys are rebound.
/// 3. Key-binding heuristics for bare or `profile = custom` configs without
///    `pad_layout`: `Space`, `Shift` (generic / `VK_LSHIFT` / `VK_RSHIFT`),
///    `Ctrl`, and `R` / `E` / `B`, defaulting to `PadLayout::Classic` (Modern PC).
fn resolve_pad_layout(custom: &HashMap<String, String>, buttons: &[(u8, u32)]) -> PadLayout {
    if let Some(layout) = custom.get("pad_layout").and_then(|v| PadLayout::parse(v)) {
        return layout;
    }
    if let Some(layout) = custom
        .get("profile")
        .and_then(|v| Profile::parse(v))
        .and_then(Profile::pad_layout)
    {
        return layout;
    }
    let has = |vk: u8, bit: u32| buttons.iter().any(|&(k, b)| k == vk && b == bit);
    let any_shift = |bit: u32| has(0x10, bit) || has(0xA0, bit) || has(0xA1, bit);
    let any_ctrl = |bit: u32| has(0x11, bit) || has(0xA2, bit) || has(0xA3, bit);

    let space_a = has(0x20, A);
    let space_x = has(0x20, X);
    if space_a != space_x {
        return if space_a { PadLayout::Default } else { PadLayout::Classic };
    }

    let shift_ls = any_shift(LEFT_STICK);
    let shift_a = any_shift(A);
    if shift_ls != shift_a {
        return if shift_ls { PadLayout::Default } else { PadLayout::Classic };
    }

    let ctrl_b = any_ctrl(B);
    let ctrl_ls = any_ctrl(LEFT_STICK);
    if ctrl_b != ctrl_ls {
        return if ctrl_b { PadLayout::Default } else { PadLayout::Classic };
    }

    if has(b'R', B) || has(b'E', RIGHT) {
        PadLayout::Classic
    } else if has(b'B', X) || has(b'E', Y) {
        PadLayout::Default
    } else {
        PadLayout::Classic
    }
}

/// The title's in-game controller layout that a controls file targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PadLayout {
    /// Title's Default layout (`Classic PC` preset): `B` toggles headlights (`X` is door shove).
    Default,
    /// Title's Classic layout (`Modern PC` / `Suggested` presets): `X` toggles headlights (`B` is door shove).
    Classic,
}

impl PadLayout {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Classic => "classic",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "default" => Some(Self::Default),
            "classic" => Some(Self::Classic),
            _ => None,
        }
    }

    const fn headlights_button(self) -> u32 {
        match self {
            Self::Default => B,
            Self::Classic => X,
        }
    }
}

/// A set of key & mouse bindings the F1 Controls page can switch between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Profile {
    Modern,
    Suggested,
    Classic,
    Custom,
}

/// The preset a player gets when they never chose one (no `profile` entry in
/// their controls file, a stock file, and no `XIAOHU_MNK_PRESET`).
pub(crate) const DEFAULT_PROFILE: Profile = Profile::Suggested;

/// Why the active preset is in effect (startup log line, in-effect report).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProfileSource {
    /// Never chosen: the default preset.
    Default,
    /// Chosen: a `profile` entry or edited bindings in the controls file, or a
    /// live F1 -> Controls choice.
    Chosen,
    /// `XIAOHU_MNK_PRESET` / `VICTORY_MNK_PRESET` (launcher setting).
    Env,
}

impl ProfileSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ProfileSource::Default => "default",
            ProfileSource::Chosen => "chosen",
            ProfileSource::Env => "env",
        }
    }
}

impl Profile {
    pub(crate) const ALL: [Profile; 4] = [
        Profile::Suggested,
        Profile::Modern,
        Profile::Classic,
        Profile::Custom,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Profile::Modern => "modern",
            Profile::Suggested => "suggested",
            Profile::Classic => "classic",
            Profile::Custom => "custom",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Profile::Modern => "Modern PC",
            Profile::Suggested => "Suggested (default)",
            Profile::Classic => "Classic PC",
            Profile::Custom => "Custom",
        }
    }

    /// Parses a named preset. `default` is NOT a preset name: it means "no
    /// choice" (see [`is_default_alias`]), so it never pins Modern PC.
    pub(crate) fn parse(text: &str) -> Option<Profile> {
        match text.trim().to_ascii_lowercase().as_str() {
            "modern" => Some(Profile::Modern),
            "suggested" => Some(Profile::Suggested),
            "classic" => Some(Profile::Classic),
            "custom" => Some(Profile::Custom),
            _ => None,
        }
    }

    fn preset(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Profile::Suggested => SUGGESTED_PRESET,
            Profile::Classic => CLASSIC_PRESET,
            Profile::Modern | Profile::Custom => &[],
        }
    }

    fn behavior(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Profile::Suggested => SUGGESTED_BEHAVIOR,
            Profile::Modern | Profile::Classic | Profile::Custom => &[],
        }
    }

    /// Target in-game controller layout for a preset profile, if fixed by it.
    fn pad_layout(self) -> Option<PadLayout> {
        match self {
            Profile::Classic => Some(PadLayout::Default),
            Profile::Modern | Profile::Suggested => Some(PadLayout::Classic),
            Profile::Custom => None,
        }
    }
}

/// An alternative layout many players prefer: explicit mouse/keyboard bindings
/// with no hidden secondary keys on foot, keyboard driving with free vehicle
/// camera, persistent radial weapon-wheel cursor + wheel-to-LT/RT variant
/// cycling, EMA right-stick smoothing, and half-speed WASD on the map/menus.
const SUGGESTED_PRESET: &[(&str, &str)] = &[
    ("binocular_zoom_in", "wheel_up"),
    ("binocular_zoom_out", "wheel_down"),
    ("move_up", "W"),
    ("move_down", "S"),
    ("move_left", "A"),
    ("move_right", "D"),
    ("sprint", "SHIFT"),
    ("confirm", "ENTER"),
    ("jump", "SPACE"),
    ("reload", "R"),
    ("cancel", "BACKSPACE"),
    ("enter_vehicle", "F"),
    ("interact", "none"),
    ("weapon_wheel", "TAB"),
    ("cover", "Q"),
    ("crouch", "CTRL"),
    ("look_behind", "MOUSE3"),
    ("focus", "none"),
    ("menu", "ESC"),
    ("pause", "none"),
    ("map", "none"),
    ("view", "V"),
    ("dpad_up", "UP"),
    ("dpad_down", "DOWN"),
    ("dpad_left", "LEFT"),
    ("dpad_right", "RIGHT"),
    ("aim_key", "MOUSE2, Z"),
    ("shoot_key", "MOUSE1, C"),
    ("handbrake", "none"),
    ("right_stick_mouse", "none"),
    ("walk", "none"),
    ("horn", "none"),
    ("radio_wheel", "none"),
    ("headlights", "none"),
    ("left_stick_drag", "none"),
    ("right_stick_drag", "none"),
    ("flight_throttle_up", "none"),
    ("flight_throttle_down", "none"),
    ("flight_yaw_left", "none"),
    ("flight_yaw_right", "none"),
    ("flight_pitch_down", "none"),
    ("flight_pitch_up", "none"),
    ("flight_roll_left", "none"),
    ("flight_roll_right", "none"),
    ("flight_fire", "none"),
    ("flight_gear", "none"),
    ("explicit_binds", "1"),
];

/// Preset-owned behaviour settings for [`Profile::Suggested`]; every setting
/// remains individually adjustable in `controls.ini`, F1 -> Controls, or env.
const SUGGESTED_BEHAVIOR: &[(&str, &str)] = &[
    ("keyboard_driving", "1"),
    ("driving_rmb_lb", "1"),
    ("vehicle_auto_center", "0"),
    ("mouse_look_mode", "ema"),
    ("mouse_stick_sens", "0.06"),
    ("mouse_stick_floor", "0.25"),
    ("mouse_stick_ema", "0.40"),
    ("radial_wheel_cursor", "1"),
    ("wheel_sensitivity", "0.008"),
    ("wheel_mode", "radial"),
    ("menu_stick_scale", "0.50"),
];

const BEHAVIOR_KEYS: &[&str] = &[
    "keyboard_driving",
    "driving_rmb_lb",
    "vehicle_auto_center",
    "mouse_look_mode",
    "mouse_stick_sens",
    "mouse_stick_floor",
    "mouse_stick_ema",
    "radial_wheel_cursor",
    "wheel_sensitivity",
    "wheel_mode",
    "menu_stick_scale",
    "explicit_binds",
];

/// Resolved preset-owned behaviour settings.
#[derive(Clone, Copy, Debug, PartialEq)]
struct BehaviorSettings {
    keyboard_driving: bool,
    driving_rmb_lb: bool,
    vehicle_auto_center: AutoCenterMode,
    mouse_look_mode: MouseLookMode,
    mouse_stick_sens: f32,
    mouse_stick_floor: f32,
    mouse_stick_ema: f32,
    radial_wheel_cursor: bool,
    wheel_sensitivity: f32,
    wheel_mode: WheelMode,
    menu_stick_scale: f32,
}

impl Default for BehaviorSettings {
    fn default() -> Self {
        Self {
            keyboard_driving: false,
            driving_rmb_lb: false,
            vehicle_auto_center: AutoCenterMode::On,
            mouse_look_mode: MouseLookMode::Default,
            mouse_stick_sens: DEFAULT_EMA_STICK_SENS,
            mouse_stick_floor: DEFAULT_EMA_STICK_FLOOR,
            mouse_stick_ema: DEFAULT_EMA_STICK_ALPHA,
            radial_wheel_cursor: false,
            wheel_sensitivity: DEFAULT_WHEEL_SENS,
            wheel_mode: WheelMode::Dpad,
            menu_stick_scale: DEFAULT_MENU_STICK_SCALE,
        }
    }
}

impl BehaviorSettings {
    fn from_entries(entries: &HashMap<String, String>) -> Self {
        let on_off = |v: &str| {
            v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on")
        };
        let f32_of = |key: &str| {
            entries
                .get(key)
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite())
        };
        Self {
            keyboard_driving: entries
                .get("keyboard_driving")
                .is_some_and(|v| switch_on("controls.ini (keyboard_driving)", v)),
            driving_rmb_lb: entries.get("driving_rmb_lb").is_some_and(|v| on_off(v)),
            vehicle_auto_center: entries
                .get("vehicle_auto_center")
                .and_then(|v| AutoCenterMode::parse(v))
                .unwrap_or(AutoCenterMode::On),
            mouse_look_mode: entries
                .get("mouse_look_mode")
                .and_then(|v| MouseLookMode::parse(v))
                .unwrap_or(MouseLookMode::Default),
            mouse_stick_sens: f32_of("mouse_stick_sens")
                .unwrap_or(DEFAULT_EMA_STICK_SENS)
                .clamp(0.005, 1.0),
            mouse_stick_floor: f32_of("mouse_stick_floor")
                .unwrap_or(DEFAULT_EMA_STICK_FLOOR)
                .clamp(0.0, 0.95),
            mouse_stick_ema: f32_of("mouse_stick_ema")
                .unwrap_or(DEFAULT_EMA_STICK_ALPHA)
                .clamp(0.05, 1.0),
            radial_wheel_cursor: entries
                .get("radial_wheel_cursor")
                .is_some_and(|v| on_off(v)),
            wheel_sensitivity: f32_of("wheel_sensitivity")
                .unwrap_or(DEFAULT_WHEEL_SENS)
                .clamp(0.0005, 0.1),
            wheel_mode: entries
                .get("wheel_mode")
                .and_then(|v| WheelMode::parse(v))
                .unwrap_or(WheelMode::Dpad),
            menu_stick_scale: f32_of("menu_stick_scale")
                .unwrap_or(DEFAULT_MENU_STICK_SCALE)
                .clamp(0.1, 1.0),
        }
    }
}

/// The Classic PC layout mapped onto the title's Default pad scheme:
/// Space jumps (A), Shift runs (LS), Ctrl crouches (B), Mouse3/B melee (X),
/// F/E interact or enter (Y), G walks on foot / horn in vehicle, Q radio in
/// vehicle, H headlights in vehicle.
const CLASSIC_PRESET: &[(&str, &str)] = &[
    ("move_up", "W"),
    ("move_down", "S"),
    ("move_left", "A"),
    ("move_right", "D"),
    ("walk", "G"),
    ("sprint", "SPACE"),
    ("jump", "MOUSE3, B"),
    ("crouch", "SHIFT"),
    ("reload", "CTRL"),
    ("enter_vehicle", "F, E"),
    ("interact", "none"),
    ("weapon_wheel", "TAB"),
    ("cover", "Q"),
    ("look_behind", "C"),
    ("focus", "CAPSLOCK"),
    ("confirm", "ENTER"),
    ("cancel", "BACKSPACE"),
    ("view", "V, M"),
    ("menu", "ESC"),
    ("pause", "P"),
    ("map", "none"),
    ("dpad_up", "UP, T"),
    ("dpad_down", "DOWN"),
    ("dpad_left", "LEFT"),
    ("dpad_right", "RIGHT"),
    ("aim_key", "Z"),
    ("shoot_key", "X"),
    ("handbrake", "SPACE"),
    ("right_stick_mouse", "ALT"),
    ("horn", "G"),
    ("radio_wheel", "Q"),
    ("headlights", "H"),
    // Added after the profile shipped (see `PRESET_ADDITIONS`): vehicle radio/headlights, puzzle drag
    // on the mouse's side buttons, and pilot-seat flight keys.
    ("left_stick_drag", "MOUSE4"),
    ("right_stick_drag", "MOUSE5"),
    // W/S work the throttle, A/D the rudder. IJKL mirror the numpad pitch and roll
    // so the throttle and stick can be held together on any keyboard.
    ("flight_throttle_up", "W, NUMADD"),
    ("flight_throttle_down", "S, NUMSUBTRACT"),
    ("flight_yaw_left", "A, NUM7"),
    ("flight_yaw_right", "D, NUM9"),
    ("flight_pitch_down", "NUM8, I"),
    ("flight_pitch_up", "NUM5, K"),
    ("flight_roll_left", "NUM4, J"),
    ("flight_roll_right", "NUM6, L"),
    ("flight_fire", "SPACE, NUM0"),
    ("flight_gear", "G"),
];

/// Preset keys added after `profile = classic` files were already written. A
/// file that names the profile but not these keys is still that profile:
/// the missing keys take the preset's value (filled in at load, so the
/// Classic PC profile picks up new bindings without turning Custom).
const PRESET_ADDITIONS: &[&str] = &[
    "radio_wheel",
    "headlights",
    "left_stick_drag",
    "right_stick_drag",
    "flight_throttle_up",
    "flight_throttle_down",
    "flight_yaw_left",
    "flight_yaw_right",
    "flight_pitch_down",
    "flight_pitch_up",
    "flight_roll_left",
    "flight_roll_right",
    "flight_fire",
    "flight_gear",
];

fn has_binding(entries: &HashMap<String, String>, key: &str) -> bool {
    entries.contains_key(key)
        || CONTROLS
            .iter()
            .any(|meta| meta.key == key && meta.aliases.iter().any(|alias| entries.contains_key(*alias)))
}

/// `entries` with every [`PRESET_ADDITIONS`] key it lacks set to `p`'s value.
fn with_preset_additions(entries: &HashMap<String, String>, p: Profile) -> HashMap<String, String> {
    let mut filled = entries.clone();
    for &(k, v) in p.preset() {
        if (PRESET_ADDITIONS.contains(&k) || k.starts_with("binocular_zoom_")) && !has_binding(entries, k) {
            filled.insert(k.to_owned(), v.to_owned());
        }
    }
    filled
}

fn binding_key_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = Vec::new();
    for m in CONTROLS {
        names.push(m.key);
        names.extend(m.aliases.iter().copied());
    }
    names.extend(["binocular_zoom_in", "binocular_zoom_out", "melee", "confirm", "cancel", "pause", "map"]);
    names
}

fn remove_ini_keys(text: &str, names: &[&str]) -> String {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let kept: Vec<&str> = text
        .trim_start_matches('\u{FEFF}')
        .lines()
        .filter(|raw_line| {
            let code = raw_line.split([';', '#']).next().unwrap_or("").trim();
            if code.is_empty() || code.starts_with('[') {
                return true;
            }
            match code.split_once('=') {
                Some((lhs, _)) => !names.iter().any(|n| lhs.trim().eq_ignore_ascii_case(n)),
                None => true,
            }
        })
        .collect();
    let mut joined = kept.join(eol);
    if !joined.is_empty() {
        joined.push_str(eol);
    }
    if text.starts_with('\u{FEFF}') {
        joined.insert(0, '\u{FEFF}');
    }
    joined
}

fn preset_entries(p: Profile) -> HashMap<String, String> {
    p.preset()
        .iter()
        .chain(p.behavior().iter())
        .map(|&(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

fn matches_preset(entries: &HashMap<String, String>, p: Profile) -> bool {
    let preset = preset_entries(p);
    let filled = with_preset_additions(entries, p);
    let bindings_match = build_bindings(&preset, false, 1.0, None).0
        == build_bindings(&filled, false, 1.0, None).0;
    let behavior_match =
        BehaviorSettings::from_entries(&preset) == BehaviorSettings::from_entries(&filled);
    bindings_match && behavior_match
}

const PREVIOUS_CLASSIC_FLIGHT: &[(&str, &str)] = &[
    ("flight_throttle_up", "NUMADD"),
    ("flight_throttle_down", "NUMSUBTRACT"),
    ("flight_yaw_left", "Q, NUM7"),
    ("flight_yaw_right", "E, NUM9"),
    ("flight_pitch_down", "W, NUM8"),
    ("flight_pitch_up", "S, NUM5"),
    ("flight_roll_left", "A, NUM4"),
    ("flight_roll_right", "D, NUM6"),
];

/// Recognize older stock Classic PC layouts (the previous aircraft flight
/// bindings) without treating edited layouts as presets.
fn matches_previous_classic(entries: &HashMap<String, String>) -> bool {
    let mut previous = preset_entries(Profile::Classic);
    let mut actual = with_preset_additions(entries, Profile::Classic);
    for &(key, value) in PREVIOUS_CLASSIC_FLIGHT {
        previous.insert(key.into(), value.into());
        if !has_binding(entries, key) {
            actual.insert(key.into(), value.into());
        }
    }
    let bindings_match = build_bindings(&previous, false, 1.0, None).0
        == build_bindings(&actual, false, 1.0, None).0;
    let behavior_match =
        BehaviorSettings::from_entries(&previous) == BehaviorSettings::from_entries(&actual);
    bindings_match && behavior_match
}

fn infer_profile(entries: &HashMap<String, String>, is_victory_bindings: bool) -> Profile {
    if is_victory_bindings {
        return Profile::Custom;
    }
    let matches = |p: Profile| {
        matches_preset(entries, p)
            || (p == Profile::Classic && matches_previous_classic(entries))
    };
    match entries.get("profile").and_then(|v| Profile::parse(v)) {
        Some(Profile::Custom) => Profile::Custom,
        Some(p) => {
            if matches(p) {
                p
            } else {
                Profile::Custom
            }
        }
        None => [Profile::Modern, Profile::Suggested, Profile::Classic]
            .into_iter()
            .find(|&p| matches(p))
            .unwrap_or(Profile::Custom),
    }
}

fn load_profile(
    raw_text: &mut String,
    entries: &mut HashMap<String, String>,
    is_victory_bindings: bool,
) -> Profile {
    let profile = infer_profile(entries, is_victory_bindings);
    if is_victory_bindings {
        return profile;
    }
    if matches!(profile, Profile::Classic | Profile::Suggested) {
        if matches_preset(entries, profile) {
            // Older Classic files may omit vehicle, puzzle and flight keys.
            let mut added = 0usize;
            for &(key, value) in profile.preset() {
                if (PRESET_ADDITIONS.contains(&key) || key.starts_with("binocular_zoom_")) && !has_binding(entries, key) {
                    entries.insert(key.to_owned(), value.to_owned());
                    *raw_text = upsert_ini_key(raw_text, key, &[], value);
                    added += 1;
                }
            }
            if added > 0 {
                tracing::info!(
                    profile = profile.as_str(),
                    added,
                    "controls profile: added new preset bindings"
                );
            }
        } else if profile == Profile::Classic && matches_previous_classic(entries) {
            apply_profile_to(raw_text, entries, Profile::Classic);
            tracing::info!(
                profile = profile.as_str(),
                "controls profile: upgraded stock Classic PC aircraft bindings"
            );
        }
    }
    profile
}

fn preserve_pad_layout(
    raw_text: &mut String,
    entries: &mut HashMap<String, String>,
    layout: PadLayout,
) {
    if !entries
        .get("pad_layout")
        .is_some_and(|v| PadLayout::parse(v).is_some())
    {
        let val = layout.as_str();
        entries.insert("pad_layout".to_owned(), val.to_owned());
        *raw_text = upsert_ini_key(raw_text, "pad_layout", &[], val);
    }
}

fn apply_profile_to(raw_text: &mut String, entries: &mut HashMap<String, String>, p: Profile) {
    if p == Profile::Custom {
        if let Some(layout) = entries
            .get("profile")
            .and_then(|v| Profile::parse(v))
            .and_then(Profile::pad_layout)
        {
            preserve_pad_layout(raw_text, entries, layout);
        }
    } else {
        let mut names = binding_key_names();
        names.extend_from_slice(BEHAVIOR_KEYS);
        *raw_text = remove_ini_keys(raw_text, &names);
        entries.retain(|k, _| !names.contains(&k.as_str()));
        for &(k, v) in p.preset().iter().chain(p.behavior().iter()) {
            entries.insert(k.to_owned(), v.to_owned());
            *raw_text = upsert_ini_key(raw_text, k, &[], v);
        }
        entries.remove("pad_layout");
        *raw_text = remove_ini_keys(raw_text, &["pad_layout"]);
    }
    entries.insert("profile".to_owned(), p.as_str().to_owned());
    *raw_text = upsert_ini_key(raw_text, "profile", &[], p.as_str());
}

/// Path of the automatic backup created when switching away from `Profile::Custom`.
fn custom_backup_path(controls_path: &Path) -> PathBuf {
    controls_path.with_file_name("controls.custom.bak.ini")
}

/// Switches `raw_text`/`entries` from `prev` to `next`, preserving any Custom
/// edits in `controls.custom.bak.ini` next to `controls_path` and restoring
/// them when switching back to `Profile::Custom`.
#[cfg(test)]
fn apply_profile_with_backup(
    controls_path: Option<&Path>,
    prev: Profile,
    next: Profile,
    raw_text: &mut String,
    entries: &mut HashMap<String, String>,
) -> Result<Option<PathBuf>, String> {
    let mut backup_written = None;
    if prev == Profile::Custom && next != Profile::Custom && !raw_text.trim().is_empty() {
        if let Some(path) = controls_path {
            let backup = custom_backup_path(path);
            save_atomic(&backup, raw_text).map_err(|e| format!("backup failed: {e}"))?;
            backup_written = Some(backup);
        }
    }
    if next == Profile::Custom && prev != Profile::Custom {
        if let Some(path) = controls_path {
            let backup = custom_backup_path(path);
            if let Some(saved) = read_controls(&backup) {
                *entries = parse_ini_text(&saved);
                *raw_text = saved;
            }
        }
    }
    apply_profile_to(raw_text, entries, next);
    Ok(backup_written)
}

/// `default` as a preset value (env, launcher, or `profile = default` in a
/// controls file) means "no choice": the controls file decides and an
/// untouched one gets [`DEFAULT_PROFILE`]. It used to mean Modern PC.
fn is_default_alias(raw: &str) -> bool {
    raw.trim().eq_ignore_ascii_case("default")
}

/// Parses `XIAOHU_MNK_PRESET` / `VICTORY_MNK_PRESET`
/// (`modern|suggested|classic`; empty or `default` = no override).
fn parse_preset_override(raw: Option<&str>) -> Option<Profile> {
    raw.and_then(Profile::parse)
        .filter(|&p| p != Profile::Custom)
}

/// Whether a loaded `bindings.ini` is still the stock file the layer or the
/// launcher seeds on first start (same keys and values; comments ignored).
fn is_stock_bindings_ini(entries: &HashMap<String, String>) -> bool {
    *entries == parse_ini_text(DEFAULT_BINDINGS_INI)
}

/// The `controls.ini` text a never-chosen stock `bindings.ini` starts from:
/// its sensitivity carried over in the controls scale (as F1 -> Controls does
/// when switching a `bindings.ini` to a preset), nothing else.
fn controls_text_from_stock_bindings(entries: &HashMap<String, String>) -> String {
    let mut text =
        "# Mouse & Keyboard controls for Xiaohu (editable live via F1 -> Controls)\n".to_owned();
    if let Some(v) = entries
        .get("sensitivity")
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
    {
        let converted = (v * BINDINGS_TO_CAMERA_SCALE).clamp(MIN_SENS, MAX_SENS);
        text.push_str(&format!("sensitivity = {converted:.2}\n"));
    }
    text
}

/// Whether the loaded controls file records no preset choice: no `profile`
/// entry (or `profile = default`) and the bindings are untouched: no file,
/// an empty file, a `controls.ini` still on the stock Modern PC layout (only
/// non-preset keys such as sensitivity / invert may differ), or the stock
/// seeded `bindings.ini`. Nothing on startup writes `profile = modern`, so a
/// present entry is always a player's choice (F1 -> Controls or hand edit).
fn never_chose_preset(entries: &HashMap<String, String>, is_victory_bindings: bool) -> bool {
    if entries.get("profile").and_then(|v| Profile::parse(v)).is_some()
        || entries.get("pad_layout").and_then(|v| PadLayout::parse(v)).is_some()
    {
        return false;
    }
    if is_victory_bindings {
        return is_stock_bindings_ini(entries);
    }
    // Only binding and preset-behaviour keys decide: `build_bindings` reads
    // every value as a possible key, so `invert_y = 1` would otherwise look
    // like a binding of the `1` key.
    let mut names = binding_key_names();
    names.extend_from_slice(BEHAVIOR_KEYS);
    let layout: HashMap<String, String> = entries
        .iter()
        .filter(|(k, _)| names.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    matches_preset(&layout, Profile::Modern)
}

/// The sensitivity of the stock `bindings.ini`, in that file's own unit.
const STOCK_BINDINGS_SENS: f32 = 0.135;

/// Up to 3.5.1 the first edit under `XIAOHU_MNK_PRESET` saved a stock
/// `bindings.ini` with a preset's keys and its own [`STOCK_BINDINGS_SENS`]
/// still in it. Read back as a preset's file that is a seventh of the normal
/// speed. Leaves the value out of such a file; whether there was one. The
/// menu and the keys write two decimals, so it is never a player's choice.
fn drop_left_over_sensitivity(
    raw_text: &mut String,
    entries: &mut HashMap<String, String>,
    is_victory_bindings: bool,
) -> bool {
    if is_victory_bindings || !entries.contains_key("profile") {
        return false;
    }
    let left_over = entries
        .get("sensitivity")
        .or_else(|| entries.get("mouse_sensitivity"))
        .is_some_and(|v| v.trim().parse::<f32>() == Ok(STOCK_BINDINGS_SENS));
    if left_over {
        drop_sensitivity(raw_text, entries);
    }
    left_over
}

/// Takes the sensitivity out of the controls text and its entries.
fn drop_sensitivity(raw_text: &mut String, entries: &mut HashMap<String, String>) {
    const NAMES: [&str; 2] = ["sensitivity", "mouse_sensitivity"];
    entries.retain(|k, _| !NAMES.contains(&k.as_str()));
    *raw_text = remove_ini_keys(raw_text, &NAMES);
}

/// Startup preset decision. Returns the preset to apply in memory (or `None`:
/// keep what the controls file holds) and why.
/// 1. `XIAOHU_MNK_PRESET` (launcher setting) wins.
/// 2. A choice in the controls file (a `profile` entry or edited bindings) is kept.
/// 3. Otherwise (never chosen) [`DEFAULT_PROFILE`].
fn startup_profile(
    env: Option<Profile>,
    entries: &HashMap<String, String>,
    is_victory_bindings: bool,
) -> (Option<Profile>, ProfileSource) {
    match env {
        Some(p) => (Some(p), ProfileSource::Env),
        None if never_chose_preset(entries, is_victory_bindings) => {
            (Some(DEFAULT_PROFILE), ProfileSource::Default)
        }
        None => (None, ProfileSource::Chosen),
    }
}

struct LiveStore {
    path: Option<PathBuf>,
    /// The store read `path` itself at start. A redirected save may replace
    /// the destination only after the store's own first save.
    loaded_from_disk: bool,
    raw_text: String,
    entries: HashMap<String, String>,
    is_victory_bindings: bool,
    use_bindings_scale: bool,
    base_sens: f32,
    victory_sens_override: Option<f32>,
    bindings: Arc<Bindings>,
    sens: f32,
    invert_y: bool,
    wheel_invert: bool,
    vehicle_auto_center: AutoCenterMode,
    keyboard_driving: bool,
    driving_rmb_lb: bool,
    mouse_look_mode: MouseLookMode,
    mouse_stick_sens: f32,
    mouse_stick_floor: f32,
    mouse_stick_ema: f32,
    radial_wheel_cursor: bool,
    wheel_sensitivity: f32,
    wheel_mode: WheelMode,
    menu_stick_scale: f32,
    lmb_melee: bool,
    ads_sens: f32,
    walk_scale: f32,
    profile: Profile,
    profile_source: ProfileSource,
}

fn parse_soft_trigger_scale(entries: &HashMap<String, String>) -> f32 {
    entries
        .get("soft_trigger_scale")
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(DEFAULT_SOFT_TRIGGER_SCALE)
        .clamp(0.05, 0.95)
}

fn sync_atomics(s: &LiveStore) {
    SOFT_TRIGGER_SCALE_BITS.store(parse_soft_trigger_scale(&s.entries).to_bits(), Ordering::Relaxed);
    SENS_BITS.store(s.sens.to_bits(), Ordering::Relaxed);
    USE_BINDINGS_SCALE.store(s.use_bindings_scale, Ordering::Relaxed);
    INVERT_Y.store(s.invert_y, Ordering::Relaxed);
    WHEEL_INVERT.store(s.wheel_invert, Ordering::Relaxed);
    VEHICLE_AUTO_CENTER_MODE.store(s.vehicle_auto_center as u8, Ordering::Relaxed);
    crate::vehicle::set_auto_center_mode(s.vehicle_auto_center);
    KEYBOARD_DRIVING.store(s.keyboard_driving, Ordering::Relaxed);
    DRIVING_RMB_LB.store(s.driving_rmb_lb, Ordering::Relaxed);
    MOUSE_LOOK_MODE.store(s.mouse_look_mode as u8, Ordering::Relaxed);
    MOUSE_STICK_SENS_BITS.store(s.mouse_stick_sens.to_bits(), Ordering::Relaxed);
    MOUSE_STICK_FLOOR_BITS.store(s.mouse_stick_floor.to_bits(), Ordering::Relaxed);
    MOUSE_STICK_EMA_BITS.store(s.mouse_stick_ema.to_bits(), Ordering::Relaxed);
    RADIAL_WHEEL_CURSOR.store(s.radial_wheel_cursor, Ordering::Relaxed);
    WHEEL_SENS_BITS.store(s.wheel_sensitivity.to_bits(), Ordering::Relaxed);
    WHEEL_MODE.store(s.wheel_mode as u8, Ordering::Relaxed);
    MENU_STICK_SCALE_BITS.store(s.menu_stick_scale.to_bits(), Ordering::Relaxed);
    LMB_MELEE.store(s.lmb_melee, Ordering::Relaxed);
    ADS_SENS_BITS.store(s.ads_sens.to_bits(), Ordering::Relaxed);
    WALK_SCALE_BITS.store(s.walk_scale.to_bits(), Ordering::Relaxed);
    CONFIG_REV.fetch_add(1, Ordering::Release);
    STORE_INIT.store(true, Ordering::Release);
}

/// The first of `candidates` that can be read, with its writability flag and
/// text (an empty file counts: it is the user's, and says "no custom keys");
/// and the places tried, in order, up to and with it.
fn first_controls(candidates: &[(PathBuf, bool)]) -> (Option<(PathBuf, bool, String)>, Vec<String>) {
    let mut tried = Vec::new();
    for (path, writable) in candidates {
        tried.push(path.display().to_string());
        if let Some(text) = read_controls(path) {
            return (Some((path.clone(), *writable, text)), tried);
        }
    }
    (None, tried)
}

/// The places a `controls.ini` is looked for, in order: `searched` (env
/// overrides, user config, install / exe / working folders), then the folder
/// of the title's `settings.ini` (its data folder, by `XIAOHU_DATA_DIR` or
/// the default user data folder), each place once.
fn controls_candidates(
    mut searched: Vec<(PathBuf, bool)>,
    settings: &Path,
) -> Vec<(PathBuf, bool)> {
    if let Some(dir) = settings.parent().filter(|d| !d.as_os_str().is_empty()) {
        searched.push((dir.join("controls.ini"), false));
    }
    let mut seen = std::collections::HashSet::new();
    searched.retain(|(p, _)| seen.insert(place_key(p)));
    searched
}

/// What makes two candidate paths one place on Windows: paths ignore case
/// and take either slash, so `C:\Games\Xiaohu` and `c:/games/xiaohu` name
/// the same folder.
fn place_key(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_lowercase()
}

/// Whether an already-read switch value (`controls.ini`) is on, under the
/// shared [`xiaohu_core::switch`] policy: `1`/`on`/`true`/`yes` are on,
/// `0`/`off`/`false`/`no`/empty are off, and any other value is on with a
/// warning (never silently off), so a typo fails visibly like every other
/// `XIAOHU_*` switch. `name` identifies the controls.ini key in the
/// warning.
fn switch_on(name: &str, v: &str) -> bool {
    xiaohu_core::switch::value_on(name, Some(std::ffi::OsStr::new(v)))
}

/// Whether a switch is on from the environment, trying `alias` only when
/// `primary` is not set at all (an explicitly set `XIAOHU_*`, even off or
/// non-text, wins). Each variable is read once and the value already read
/// decides, through the shared [`xiaohu_core::switch::value_on`], so unknown
/// words warn and read as on.
fn env_switch_on(primary: &str, alias: &str) -> bool {
    let primary_value = std::env::var_os(primary);
    let alias_value = std::env::var_os(alias);
    env_switch_on_values(
        primary,
        primary_value.as_deref(),
        alias,
        alias_value.as_deref(),
    )
}

/// [`env_switch_on`] of values already read: a set `primary` value decides on
/// its own, and `alias` is consulted only when `primary` is unset.
fn env_switch_on_values(
    primary: &str,
    primary_value: Option<&std::ffi::OsStr>,
    alias: &str,
    alias_value: Option<&std::ffi::OsStr>,
) -> bool {
    if let Some(value) = primary_value {
        xiaohu_core::switch::value_on(primary, Some(value))
    } else if let Some(value) = alias_value {
        xiaohu_core::switch::value_on(alias, Some(value))
    } else {
        false
    }
}

/// Optional env switch override for profile-defaulted settings (e.g.
/// `XIAOHU_KEYBOARD_DRIVING`): unset or blank returns `None` so the preset or
/// `controls.ini` value applies; any non-blank value decides via
/// [`xiaohu_core::switch::value_on`] (`XIAOHU_*` wins over `VICTORY_*`).
fn env_switch_opt(primary: &str, alias: &str) -> Option<bool> {
    let primary_value = std::env::var_os(primary);
    let alias_value = std::env::var_os(alias);
    env_switch_opt_values(
        primary,
        primary_value.as_deref(),
        alias,
        alias_value.as_deref(),
    )
}

fn env_switch_opt_values(
    primary: &str,
    primary_value: Option<&std::ffi::OsStr>,
    alias: &str,
    alias_value: Option<&std::ffi::OsStr>,
) -> Option<bool> {
    let non_blank = |v: &&std::ffi::OsStr| {
        v.to_str()
            .is_none_or(|s| !xiaohu_core::switch::unquoted(s).is_empty())
    };
    if let Some(value) = primary_value.filter(non_blank) {
        Some(xiaohu_core::switch::value_on(primary, Some(value)))
    } else if let Some(value) = alias_value.filter(non_blank) {
        Some(xiaohu_core::switch::value_on(alias, Some(value)))
    } else {
        None
    }
}

fn store() -> &'static Mutex<LiveStore> {
    static STORE: OnceLock<Mutex<LiveStore>> = OnceLock::new();
    STORE.get_or_init(|| {
        let on_off = |v: &str| {
            v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on")
        };
        let env_f32 = |names: &[&str]| {
            names.iter().find_map(|name| {
                std::env::var(name)
                    .ok()
                    .and_then(|v| v.trim().parse::<f32>().ok())
                    .filter(|v| v.is_finite())
            })
        };

        let victory_sens_override = std::env::var("XIAOHU_MOUSE_SENS")
            .or_else(|_| std::env::var("VICTORY_MOUSE_SENS"))
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > MIN_SENS);
        let base_sens = victory_sens_override.unwrap_or(1.0);
        let mut invert_y = env_switch_on("XIAOHU_MOUSE_INVERT_Y", "VICTORY_MOUSE_INVERT_Y");
        let mut wheel_inv =
            env_switch_on("XIAOHU_WHEEL_SCROLL_INVERT", "VICTORY_WHEEL_SCROLL_INVERT");
        let env_auto_center = std::env::var("XIAOHU_VEHICLE_AUTO_CENTER")
            .or_else(|_| std::env::var("VICTORY_VEHICLE_AUTO_CENTER"))
            .ok()
            .and_then(|v| AutoCenterMode::parse(&v));
        let env_keyboard_driving =
            env_switch_opt("XIAOHU_KEYBOARD_DRIVING", "VICTORY_KEYBOARD_DRIVING");
        let env_driving_rmb_lb = std::env::var("XIAOHU_DRIVING_RMB_LB")
            .or_else(|_| std::env::var("VICTORY_DRIVING_RMB_LB"))
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|v| on_off(v.trim()));
        let env_look_mode = std::env::var("XIAOHU_MOUSE_LOOK_MODE")
            .or_else(|_| std::env::var("VICTORY_MOUSE_LOOK_MODE"))
            .ok()
            .and_then(|v| MouseLookMode::parse(&v));
        let env_stick_sens = env_f32(&["XIAOHU_MOUSE_STICK_SENS", "VICTORY_MOUSE_STICK_SENS"]);
        let env_stick_floor = env_f32(&["XIAOHU_MOUSE_STICK_FLOOR", "VICTORY_MOUSE_STICK_FLOOR"]);
        let env_stick_ema = env_f32(&["XIAOHU_MOUSE_STICK_EMA", "VICTORY_MOUSE_STICK_EMA"]);
        let env_radial_cursor = std::env::var("XIAOHU_RADIAL_WHEEL_CURSOR")
            .or_else(|_| std::env::var("VICTORY_RADIAL_WHEEL_CURSOR"))
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|v| on_off(v.trim()));
        let env_wheel_sens = env_f32(&["XIAOHU_WHEEL_SENS", "VICTORY_WHEEL_SENS"]);
        let env_wheel_mode = std::env::var("XIAOHU_WHEEL_MODE")
            .or_else(|_| std::env::var("VICTORY_WHEEL_MODE"))
            .ok()
            .and_then(|v| WheelMode::parse(&v));
        let env_menu_stick_scale =
            env_f32(&["XIAOHU_MENU_STICK_SCALE", "VICTORY_MENU_STICK_SCALE"]);
        let preset_override = parse_preset_override(
            std::env::var("XIAOHU_MNK_PRESET")
                .or_else(|_| std::env::var("VICTORY_MNK_PRESET"))
                .ok()
                .as_deref(),
        );

        #[cfg(test)]
        let (explicit_victory, mnk_env, victory_home, local_appdata) = (
            None::<std::ffi::OsString>,
            None::<String>,
            xiaohu_core::test_home::current().map(PathBuf::into_os_string),
            None::<std::ffi::OsString>,
        );
        #[cfg(not(test))]
        let (explicit_victory, mnk_env, victory_home, local_appdata) = (
            std::env::var_os("VICTORY_MNK_BINDINGS"),
            std::env::var("VICTORY_MNK").ok(),
            std::env::var_os("VICTORY_HOME"),
            std::env::var_os("LOCALAPPDATA"),
        );

        // Each candidate carries whether edits may be written back in place.
        // User-config paths and explicit env overrides are writable; legacy
        // exe/install/cwd paths are read-only (edits redirect to user config).
        let mut candidates: Vec<(PathBuf, bool)> = Vec::new();
        let push_unique = |list: &mut Vec<(PathBuf, bool)>, path: PathBuf, writable: bool| {
            if !list.iter().any(|(p, _)| p == &path) {
                list.push((path, writable));
            }
        };
        if let Some(p) = resolve_victory_bindings_path(
            explicit_victory.as_deref(),
            mnk_env.as_deref(),
            victory_home.as_deref(),
            local_appdata.as_deref(),
        ) {
            push_unique(&mut candidates, p, true);
        }
        #[cfg(not(test))]
        if let Ok(explicit) = std::env::var("XIAOHU_CONTROLS_INI") {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() {
                push_unique(&mut candidates, PathBuf::from(trimmed), true);
            }
        }
        if let Some(dir) = user_config_dir(victory_home.as_deref(), local_appdata.as_deref()) {
            push_unique(&mut candidates, dir.join("controls.ini"), true);
        }
        if let Some(existing) =
            existing_victory_bindings_path(victory_home.as_deref(), local_appdata.as_deref())
        {
            push_unique(&mut candidates, existing, true);
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(root) = exe.parent().and_then(|p| p.parent()) {
                push_unique(&mut candidates, root.join("controls.ini"), false);
                push_unique(
                    &mut candidates,
                    root.join("data").join("7952987A").join("controls.ini"),
                    false,
                );
            }
            if let Some(bin) = exe.parent() {
                push_unique(&mut candidates, bin.join("controls.ini"), false);
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            push_unique(&mut candidates, cwd.join("controls.ini"), false);
        }
        let candidates =
            controls_candidates(candidates, &crate::runtime::title().settings_file());

        let mut custom: HashMap<String, String> = HashMap::new();
        let mut raw_text = String::new();
        let mut loaded_path: Option<PathBuf> = None;
        let mut save_path: Option<PathBuf> = None;
        let mut is_victory_bindings = false;
        let (found, tried) = first_controls(&candidates);
        if let Some((path, writable, text)) = found {
            custom = parse_ini_text(&text);
            raw_text = text;
            save_path = if writable {
                Some(path.clone())
            } else {
                default_controls_save_path()
            };
            is_victory_bindings = detect_bindings_ini(&path, &custom);
            tracing::info!(
                path = %path.display(),
                entries = custom.len(),
                format = if is_victory_bindings { "bindings.ini" } else { "controls.ini" },
                "loaded custom mouse & keyboard bindings"
            );
            if drop_left_over_sensitivity(&mut raw_text, &mut custom, is_victory_bindings) {
                tracing::info!(
                    "mouse: the sensitivity 0.135 in this file is left over from bindings.ini, where it has another unit; not used (write 0.13 or 0.14 to have it that slow)"
                );
            }
            loaded_path = Some(path);
        }
        if loaded_path.is_none() && preset_override.is_none() {
            tracing::warn!(
                searched = %tried.join("; "),
                "no controls.ini / bindings.ini found (default preset in use); edit live via F1 -> Controls or set XIAOHU_CONTROLS_INI / VICTORY_MNK_BINDINGS"
            );
        }

        // Startup preset: `XIAOHU_MNK_PRESET` wins, then a choice saved in the
        // controls file, else (never chosen) the default preset. Applied in
        // memory only; nothing on disk changes until the player edits.
        let (startup_preset, profile_source) =
            startup_profile(preset_override, &custom, is_victory_bindings);
        if let Some(preset) = startup_preset {
            let was_bindings_ini = is_victory_bindings;
            let loaded_entries = if was_bindings_ini { custom.clone() } else { HashMap::new() };
            if is_victory_bindings {
                // Avoid carrying bindings.ini's 0.135 stick scale into a controls.ini preset,
                // nor into the file the next live edit saves.
                drop_sensitivity(&mut raw_text, &mut custom);
            }
            is_victory_bindings = false;
            if profile_source == ProfileSource::Default {
                // Never chosen: take the default preset into the text too, so
                // a later live edit saves it (with `profile = suggested`)
                // instead of a file that would read back as something else.
                if was_bindings_ini {
                    raw_text = controls_text_from_stock_bindings(&loaded_entries);
                    custom = parse_ini_text(&raw_text);
                }
                apply_profile_to(&mut raw_text, &mut custom, preset);
                tracing::info!(
                    profile = preset.as_str(),
                    source = profile_source.as_str(),
                    "mouse & keyboard preset: none chosen, default preset applied (in-memory; controls file unchanged)"
                );
            } else {
                apply_profile_to(&mut raw_text, &mut custom, preset);
                tracing::info!(
                    profile = preset.as_str(),
                    source = profile_source.as_str(),
                    "XIAOHU_MNK_PRESET applied (in-memory; existing controls file unchanged)"
                );
            }
            key_places::mark(&mut raw_text, &mut custom);
        }

        if let Some(v) = custom.get("invert_y") {
            invert_y = switch_on("controls.ini (invert_y)", v);
        }
        if let Some(v) = custom.get("wheel_invert") {
            wheel_inv = switch_on("controls.ini (wheel_invert)", v);
        }
        let mut behavior = BehaviorSettings::from_entries(&custom);
        if let Some(mode) = env_auto_center {
            behavior.vehicle_auto_center = mode;
        }
        if let Some(on) = env_keyboard_driving {
            behavior.keyboard_driving = on;
        }
        if let Some(on) = env_driving_rmb_lb {
            behavior.driving_rmb_lb = on;
        }
        if let Some(mode) = env_look_mode {
            behavior.mouse_look_mode = mode;
        }
        if let Some(v) = env_stick_sens {
            behavior.mouse_stick_sens = v.clamp(0.005, 1.0);
        }
        if let Some(v) = env_stick_floor {
            behavior.mouse_stick_floor = v.clamp(0.0, 0.95);
        }
        if let Some(v) = env_stick_ema {
            behavior.mouse_stick_ema = v.clamp(0.05, 1.0);
        }
        if let Some(on) = env_radial_cursor {
            behavior.radial_wheel_cursor = on;
        }
        if let Some(v) = env_wheel_sens {
            behavior.wheel_sensitivity = v.clamp(0.0005, 0.1);
        }
        if let Some(mode) = env_wheel_mode {
            behavior.wheel_mode = mode;
        }
        if let Some(v) = env_menu_stick_scale {
            behavior.menu_stick_scale = v.clamp(0.1, 1.0);
        }
        let auto_center = behavior.vehicle_auto_center;
        let keyboard_driving = behavior.keyboard_driving;
        let lmb_melee = custom
            .get("lmb_melee")
            .map(|v| switch_on("controls.ini (lmb_melee)", v))
            .unwrap_or_else(|| env_switch_on("XIAOHU_LMB_MELEE", "VICTORY_LMB_MELEE"));
        let ads_sens = custom
            .get("ads_sensitivity")
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .or_else(|| env_f32(&["XIAOHU_ADS_SENS", "VICTORY_ADS_SENS"]))
            .unwrap_or(1.0)
            .clamp(0.1, 2.0);
        let walk_scale = custom
            .get("walk_scale")
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .or_else(|| env_f32(&["XIAOHU_WALK_SCALE", "VICTORY_WALK_SCALE"]))
            .unwrap_or(DEFAULT_WALK_SCALE)
            .clamp(0.1, 0.95);
        let flight_mouse = custom
            .get("flight_mouse")
            .map(|v| switch_on("controls.ini (flight_mouse)", v))
            .unwrap_or_else(|| env_switch_on("XIAOHU_FLIGHT_MOUSE", "VICTORY_FLIGHT_MOUSE"));
        let wheel_radial_panels = custom
            .get("wheel_radial_panels")
            .map(|v| switch_on("controls.ini (wheel_radial_panels)", v))
            .unwrap_or_else(|| {
                env_switch_on("XIAOHU_WHEEL_RADIAL_PANELS", "VICTORY_WHEEL_RADIAL_PANELS")
            });
        let menu_scroll = custom
            .get("menu_scroll")
            .filter(|v| !v.trim().is_empty())
            .map(|v| on_off(v.trim()))
            .unwrap_or_else(|| {
                std::env::var("XIAOHU_MENU_SCROLL")
                    .or_else(|_| std::env::var("VICTORY_MENU_SCROLL"))
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .map_or(true, |v| on_off(v.trim()))
            });
        let pool_controls = custom
            .get("pool_controls")
            .filter(|v| !v.trim().is_empty())
            .map(|v| on_off(v.trim()))
            .unwrap_or_else(|| {
                std::env::var("XIAOHU_POOL_CONTROLS")
                    .or_else(|_| std::env::var("VICTORY_POOL_CONTROLS"))
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .map_or(true, |v| on_off(v.trim()))
            });
        let drag_range = custom
            .get("stick_drag_range")
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .or_else(|| env_f32(&["XIAOHU_STICK_DRAG_RANGE", "VICTORY_STICK_DRAG_RANGE"]))
            .unwrap_or(DEFAULT_DRAG_RANGE)
            .clamp(50.0, 5000.0);
        let smooth_steering_ms = custom
            .get("smooth_steering")
            .and_then(|v| parse_smooth_steering_ms(v))
            .or_else(|| {
                if custom.contains_key("smooth_steering") {
                    None
                } else {
                    std::env::var("XIAOHU_SMOOTH_STEERING")
                        .or_else(|_| std::env::var("VICTORY_SMOOTH_STEERING"))
                        .ok()
                        .and_then(|v| parse_smooth_steering_ms(&v))
                }
            });
        FLIGHT_MOUSE.store(flight_mouse, Ordering::Relaxed);
        WHEEL_RADIAL_PANELS.store(wheel_radial_panels, Ordering::Relaxed);
        MENU_SCROLL.store(menu_scroll, Ordering::Relaxed);
        POOL_CONTROLS.store(pool_controls, Ordering::Relaxed);
        DRAG_RANGE_BITS.store(drag_range.to_bits(), Ordering::Relaxed);
        set_smooth_steering_ms(smooth_steering_ms);
        let smooth_throttle_ms = custom
            .get("smooth_throttle")
            .and_then(|v| super::pedals::parse(v))
            .or_else(|| {
                if custom.contains_key("smooth_throttle") {
                    None
                } else {
                    std::env::var("XIAOHU_SMOOTH_THROTTLE")
                        .or_else(|_| std::env::var("VICTORY_SMOOTH_THROTTLE"))
                        .ok()
                        .and_then(|v| super::pedals::parse(&v))
                }
            });
        super::pedals::set(smooth_throttle_ms);

        let profile = match startup_preset {
            Some(p) => p,
            None => load_profile(&mut raw_text, &mut custom, is_victory_bindings),
        };
        key_places::look_up();
        let (bindings, sens, use_bindings_scale) = live_bindings(
            &custom,
            is_victory_bindings,
            base_sens,
            victory_sens_override,
        );
        if lmb_melee
            || ads_sens != 1.0
            || !bindings.walk_vks.is_empty()
            || smooth_steering_ms.is_some()
            || smooth_throttle_ms.is_some()
        {
            tracing::info!(
                lmb_melee,
                ads_sensitivity = ads_sens,
                walk_keys = ?bindings.walk_vks.iter().map(|&vk| vk_name(vk)).collect::<Vec<_>>(),
                walk_scale,
                smooth_steering_ms,
                smooth_throttle_ms,
                "mouse & keyboard extras active"
            );
        }
        if bindings.flight.any() || !bindings.left_drag_vks.is_empty() || !bindings.right_drag_vks.is_empty() {
            let names = |vks: &[u8]| vks.iter().map(|&vk| vk_name(vk)).collect::<Vec<_>>();
            tracing::info!(
                left_stick_drag = ?names(&bindings.left_drag_vks),
                right_stick_drag = ?names(&bindings.right_drag_vks),
                stick_drag_range = drag_range,
                flight_keys = bindings.flight.any(),
                flight_mouse,
                "mouse & keyboard: puzzle drag / pilot-seat flight keys"
            );
        }
        tracing::info!(
            preset = profile.as_str(),
            preset_source = profile_source.as_str(),
            sensitivity = sens,
            bindings_scale = use_bindings_scale,
            invert_y,
            wheel_invert = wheel_inv,
            vehicle_auto_center = auto_center.as_str(),
            keyboard_driving,
            driving_rmb_lb = behavior.driving_rmb_lb,
            mouse_look_mode = behavior.mouse_look_mode.as_str(),
            radial_wheel_cursor = behavior.radial_wheel_cursor,
            wheel_mode = behavior.wheel_mode.as_str(),
            menu_stick_scale = behavior.menu_stick_scale,
            binds = bindings.buttons.len(),
            explicit_mouse_binds = bindings.explicit_mouse_binds,
            "mouse & keyboard config ready"
        );

        let live = LiveStore {
            loaded_from_disk: loaded_path.is_some() && loaded_path == save_path,
            path: save_path.or_else(default_controls_save_path),
            raw_text,
            entries: custom,
            is_victory_bindings,
            use_bindings_scale,
            base_sens,
            victory_sens_override,
            bindings: Arc::new(bindings),
            sens,
            invert_y,
            wheel_invert: wheel_inv,
            vehicle_auto_center: auto_center,
            keyboard_driving,
            driving_rmb_lb: behavior.driving_rmb_lb,
            mouse_look_mode: behavior.mouse_look_mode,
            mouse_stick_sens: behavior.mouse_stick_sens,
            mouse_stick_floor: behavior.mouse_stick_floor,
            mouse_stick_ema: behavior.mouse_stick_ema,
            radial_wheel_cursor: behavior.radial_wheel_cursor,
            wheel_sensitivity: behavior.wheel_sensitivity,
            wheel_mode: behavior.wheel_mode,
            menu_stick_scale: behavior.menu_stick_scale,
            lmb_melee,
            ads_sens,
            walk_scale,
            profile,
            profile_source,
        };
        sync_atomics(&live);
        Mutex::new(live)
    })
}

/// Returns the active bindings snapshot (cached per thread via `CONFIG_REV` so
/// the poll loop never contends on `store()` unless settings were edited).
fn load_config() -> Arc<Bindings> {
    if !STORE_INIT.load(Ordering::Acquire) {
        let _ = store();
    }
    thread_local! {
        static CACHE: std::cell::RefCell<Option<(u64, Arc<Bindings>)>> = const { std::cell::RefCell::new(None) };
    }
    let rev = CONFIG_REV.load(Ordering::Acquire);
    CACHE.with(|cell| {
        if let Some((cached_rev, ref b)) = *cell.borrow()
            && cached_rev == rev
        {
            return Arc::clone(b);
        }
        let guard = store().lock().unwrap_or_else(|e| e.into_inner());
        let b = Arc::clone(&guard.bindings);
        let cur_rev = CONFIG_REV.load(Ordering::Acquire);
        drop(guard);
        *cell.borrow_mut() = Some((cur_rev, Arc::clone(&b)));
        b
    })
}

/// Changes the live store; the change works at once.
fn mutate(f: impl FnOnce(&mut LiveStore)) -> MutexGuard<'static, LiveStore> {
    let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard);
    let (bindings, _, _) = live_bindings(
        &guard.entries,
        guard.is_victory_bindings,
        guard.base_sens,
        guard.victory_sens_override,
    );
    guard.bindings = Arc::new(bindings);
    sync_atomics(&guard);
    guard
}

fn mutate_and_save(f: impl FnOnce(&mut LiveStore)) -> Result<PathBuf, String> {
    // Lock order: `SAVE_LOCK` -> `STORE` (released before disk I/O).
    // Serialises disk writes across the saver ([`mutate_and_save_soon`]) and the
    // input-poll thread (`F1 -> Controls`) so concurrent saves never race.
    let _save_guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (path, text, loaded) = {
        let guard = mutate(f);
        (guard.path.clone(), guard.raw_text.clone(), guard.loaded_from_disk)
    };
    let Some(path) = path else {
        return Err("no user config folder (LOCALAPPDATA / VICTORY_HOME unset)".to_owned());
    };
    save_store(&path, &text, loaded)
        .map(|()| path)
        .map_err(|e| e.to_string())
}

/// Work done on a thread of its own, once more after the last time it was
/// asked for: any number of askings while it runs are one more run.
struct Soon {
    state: Mutex<SoonState>,
    idle: Condvar,
}

struct SoonState {
    asked: bool,
    running: bool,
}

impl Soon {
    const fn new() -> Self {
        Self {
            state: Mutex::new(SoonState {
                asked: false,
                running: false,
            }),
            idle: Condvar::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, SoonState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ask(&'static self, work: impl Fn() + Copy + Send + 'static) {
        {
            let mut state = self.state();
            state.asked = true;
            if state.running {
                return;
            }
            state.running = true;
        }
        let started = std::thread::Builder::new()
            .name("xiaohu-controls-save".into())
            .spawn(move || self.run(work));
        if started.is_err() {
            self.run(work);
        }
    }

    fn run(&self, work: impl Fn()) {
        loop {
            {
                let mut state = self.state();
                if !state.asked {
                    state.running = false;
                    self.idle.notify_all();
                    return;
                }
                state.asked = false;
            }
            // A panic must not leave `running` set: nothing would be saved again.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&work));
        }
    }

    /// Waits until all that was asked for is done, `limit` at most.
    fn finish(&self, limit: Duration) -> bool {
        !self
            .idle
            .wait_timeout_while(self.state(), limit, |state| state.running)
            .unwrap_or_else(|e| e.into_inner())
            .0
            .running
    }
}

static CONTROLS_SAVE: Soon = Soon::new();

/// [`mutate_and_save`] for a key pressed in play (`[`, `]`, `F8`): the window's
/// messages are handled inside the title's present, where a flush to the drive
/// is part of the frame. The change works at once; a thread writes the newest
/// text (`XIAOHU_CONTROLS_SAVE_SOON=0`: on the window's thread, as before).
fn mutate_and_save_soon(f: impl FnOnce(&mut LiveStore)) {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_CONTROLS_SAVE_SOON", "VICTORY_CONTROLS_SAVE_SOON")
            .unwrap_or(true)
    }) {
        let _ = mutate_and_save(f);
        return;
    }
    static AT_EXIT: std::sync::Once = std::sync::Once::new();
    AT_EXIT.call_once(|| {
        crate::modules::lifecycle::on_orderly_shutdown(Box::new(|| {
            CONTROLS_SAVE.finish(Duration::from_secs(1));
        }));
    });
    drop(mutate(f));
    CONTROLS_SAVE.ask(save_newest);
}

/// Writes the live store as it is now.
fn save_newest() {
    let _save_guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (path, text, loaded) = {
        let guard = store().lock().unwrap_or_else(|e| e.into_inner());
        (guard.path.clone(), guard.raw_text.clone(), guard.loaded_from_disk)
    };
    if let Some(path) = path
        && let Err(e) = save_store(&path, &text, loaded)
    {
        tracing::warn!(path = %path.display(), %e, "controls: the change works but could not be saved");
    }
}

/// A fallback must not replace the user's file or its Custom backup until
/// the store has successfully created the main file. Call with `SAVE_LOCK` held.
fn can_replace_controls(loaded_from_disk: bool) -> bool {
    loaded_from_disk || STORE_SAVED.load(Ordering::Relaxed)
}

/// Writes the live store's text. Call with `SAVE_LOCK` held.
fn save_store(path: &Path, text: &str, loaded_from_disk: bool) -> std::io::Result<()> {
    save_atomic_as(path, text, can_replace_controls(loaded_from_disk))?;
    STORE_SAVED.store(true, Ordering::Relaxed);
    Ok(())
}

pub(crate) fn controls_path() -> Option<PathBuf> {
    store().lock().unwrap_or_else(|e| e.into_inner()).path.clone()
}

pub(crate) fn set_capturing_rebind(capturing: bool) {
    REBIND_CAPTURING.store(capturing, Ordering::Relaxed);
    REBIND_MOUSE_VK.store(0, Ordering::Relaxed);
}

pub(crate) fn take_rebind_mouse_vk() -> Option<u8> {
    match REBIND_MOUSE_VK.swap(0, Ordering::Relaxed) {
        0 => None,
        vk => Some(vk),
    }
}

/// The saved sensitivity value in the active file's units (`0.135` nominal for
/// `bindings.ini`, `1.00` nominal for `controls.ini`).
pub(crate) fn saved_sensitivity() -> f32 {
    let _ = load_config();
    f32::from_bits(SENS_BITS.load(Ordering::Relaxed)).max(MIN_BINDINGS_SENS)
}

fn set_sensitivity(sens: f32) {
    mutate_and_save_soon(|s| {
        let min = if s.use_bindings_scale {
            MIN_BINDINGS_SENS
        } else {
            MIN_SENS
        };
        let clamped = sens.clamp(min, MAX_SENS);
        s.sens = clamped;
        let val = if s.use_bindings_scale {
            format!("{clamped:.3}")
        } else {
            format!("{clamped:.2}")
        };
        let key = if s.is_victory_bindings {
            "Sensitivity"
        } else {
            "sensitivity"
        };
        s.entries.insert("sensitivity".to_owned(), val.clone());
        s.entries.remove("mouse_sensitivity");
        s.raw_text = upsert_ini_key(&s.raw_text, key, &["sensitivity", "mouse_sensitivity"], &val);
    });
}

pub(crate) fn adjust_sensitivity(factor: f32) -> f32 {
    let cur = saved_sensitivity();
    let min = if USE_BINDINGS_SCALE.load(Ordering::Relaxed) {
        MIN_BINDINGS_SENS
    } else {
        MIN_SENS
    };
    let next = (cur * factor).clamp(min, MAX_SENS);
    set_sensitivity(next);
    next
}

pub(crate) fn set_invert_y(on: bool) -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        s.invert_y = on;
        let val = if on { "1" } else { "0" };
        s.entries.insert("invert_y".to_owned(), val.to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, "invert_y", &[], val);
    })
}

pub(crate) fn wheel_invert() -> bool {
    let _ = load_config();
    WHEEL_INVERT.load(Ordering::Relaxed)
}

pub(crate) fn set_wheel_invert(on: bool) -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        s.wheel_invert = on;
        let val = if on { "1" } else { "0" };
        s.entries.insert("wheel_invert".to_owned(), val.to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, "wheel_invert", &[], val);
    })
}

pub(crate) fn set_vehicle_auto_center_mode(mode: AutoCenterMode) -> Result<PathBuf, String> {
    mutate_and_save(|s| put_vehicle_auto_center(s, mode))
}

fn put_vehicle_auto_center(s: &mut LiveStore, mode: AutoCenterMode) {
    s.vehicle_auto_center = mode;
    let val = mode.ini_value();
    s.entries
        .insert("vehicle_auto_center".to_owned(), val.to_owned());
    s.raw_text = upsert_ini_key(&s.raw_text, "vehicle_auto_center", &[], val);
    mark_custom(s);
}

/// Saves whether W/S should drive the vehicle throttle and brake. It takes effect at once.
pub(crate) fn set_keyboard_driving(on: bool) -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        s.keyboard_driving = on;
        let val = if on { "1" } else { "0" };
        s.entries
            .insert("keyboard_driving".to_owned(), val.to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, "keyboard_driving", &[], val);
        mark_custom(s);
    })
}

pub(crate) fn driving_rmb_lb() -> bool {
    let _ = load_config();
    DRIVING_RMB_LB.load(Ordering::Relaxed)
}

pub(crate) fn set_driving_rmb_lb(on: bool) -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        s.driving_rmb_lb = on;
        let val = if on { "1" } else { "0" };
        s.entries
            .insert("driving_rmb_lb".to_owned(), val.to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, "driving_rmb_lb", &[], val);
        mark_custom(s);
    })
}

pub(crate) fn mouse_look_mode() -> MouseLookMode {
    let _ = load_config();
    MouseLookMode::from_u8(MOUSE_LOOK_MODE.load(Ordering::Relaxed))
}

pub(crate) fn set_mouse_look_mode(mode: MouseLookMode) -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        s.mouse_look_mode = mode;
        let val = mode.as_str();
        s.entries
            .insert("mouse_look_mode".to_owned(), val.to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, "mouse_look_mode", &[], val);
        mark_custom(s);
    })
}

pub(crate) fn radial_wheel_cursor() -> bool {
    let _ = load_config();
    RADIAL_WHEEL_CURSOR.load(Ordering::Relaxed)
}

pub(crate) fn set_radial_wheel_cursor(on: bool) -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        s.radial_wheel_cursor = on;
        let val = if on { "1" } else { "0" };
        s.entries
            .insert("radial_wheel_cursor".to_owned(), val.to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, "radial_wheel_cursor", &[], val);
        mark_custom(s);
    })
}

pub(crate) fn wheel_mode() -> WheelMode {
    let _ = load_config();
    WheelMode::from_u8(WHEEL_MODE.load(Ordering::Relaxed))
}

pub(crate) fn set_wheel_mode(mode: WheelMode) -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        s.wheel_mode = mode;
        let val = mode.as_str();
        s.entries.insert("wheel_mode".to_owned(), val.to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, "wheel_mode", &[], val);
        mark_custom(s);
    })
}

pub(crate) fn menu_stick_scale() -> f32 {
    let _ = load_config();
    match MENU_STICK_SCALE_BITS.load(Ordering::Relaxed) {
        0 => DEFAULT_MENU_STICK_SCALE,
        bits => f32::from_bits(bits).clamp(0.1, 1.0),
    }
}

pub(crate) fn set_menu_stick_scale(scale: f32) -> Result<PathBuf, String> {
    let clamped = scale.clamp(0.1, 1.0);
    mutate_and_save(|s| {
        s.menu_stick_scale = clamped;
        let val = format!("{clamped:.2}");
        s.entries.insert("menu_stick_scale".to_owned(), val.clone());
        s.raw_text = upsert_ini_key(&s.raw_text, "menu_stick_scale", &[], &val);
        mark_custom(s);
    })
}

pub(crate) fn lmb_melee() -> bool {
    let _ = load_config();
    LMB_MELEE.load(Ordering::Relaxed)
}

pub(crate) fn set_lmb_melee(on: bool) -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        s.lmb_melee = on;
        let val = if on { "1" } else { "0" };
        s.entries.insert("lmb_melee".to_owned(), val.to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, "lmb_melee", &[], val);
    })
}

pub(crate) fn ads_sensitivity() -> f32 {
    let _ = load_config();
    ads_multiplier()
}

pub(crate) fn set_ads_sensitivity(mult: f32) -> Result<PathBuf, String> {
    let clamped = mult.clamp(0.1, 2.0);
    mutate_and_save(|s| {
        s.ads_sens = clamped;
        let val = format!("{clamped:.2}");
        s.entries.insert("ads_sensitivity".to_owned(), val.clone());
        s.raw_text = upsert_ini_key(&s.raw_text, "ads_sensitivity", &[], &val);
    })
}

fn binding_display_name(vk: u8) -> String {
    #[cfg(windows)]
    if let Some(name) = xiaohu_game::prompts::printed_binding(vk) {
        return name;
    }
    shown_name(vk)
}

pub(crate) fn format_binding(control_key: &str) -> String {
    let guard = store().lock().unwrap_or_else(|e| e.into_inner());
    let Some(meta) = CONTROLS.iter().find(|m| m.key == control_key) else {
        return "(unknown)".to_owned();
    };
    let lookup = std::iter::once(meta.key)
        .chain(meta.aliases.iter().copied())
        .find_map(|k| guard.entries.get(k));
    let by_place = key_places::by_place(&guard.entries);
    let here = |vk: u8| if by_place { key_places::here(vk) } else { vk };
    let by_default = || {
        let shown = |name: &str| match parse_vk(name) {
            Some(vk) if here(vk) != vk => binding_display_name(here(vk)),
            _ => shown_key(name),
        };
        meta.default_text.split(", ").map(shown).collect::<Vec<_>>().join(", ")
    };
    match lookup {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("unbound") {
                "(unbound)".to_owned()
            } else {
                let names: Vec<String> = trimmed
                    .split(',')
                    .filter_map(|p| parse_vk(p.trim()).map(|vk| binding_display_name(here(vk))))
                    .collect();
                if names.is_empty() {
                    by_default()
                } else {
                    names.join(", ")
                }
            }
        }
        None if meta.key == "walk" => {
            let names: Vec<String> = guard.bindings.walk_vks.iter().map(|&vk| binding_display_name(vk)).collect();
            if names.is_empty() {
                "(unbound)".to_owned()
            } else {
                names.join(", ")
            }
        }
        None if guard.is_victory_bindings && meta.key == "focus" => "(unbound)".to_owned(),
        None if meta.default_text == "none" => "(unbound)".to_owned(),
        None => by_default(),
    }
}

/// The two keys that change the mouse sensitivity in the game, as this
/// keyboard prints them (`[` and `]` on a US one, `ß` and `´` on a German one).
pub(crate) fn sensitivity_keys() -> [String; 2] {
    [0xDB, 0xDD].map(binding_display_name)
}

fn mark_custom(s: &mut LiveStore) {
    let layout = s.profile.pad_layout().unwrap_or(s.bindings.pad_layout);
    preserve_pad_layout(&mut s.raw_text, &mut s.entries, layout);
    s.profile = Profile::Custom;
    s.profile_source = ProfileSource::Chosen;
    if !s.is_victory_bindings {
        s.entries
            .insert("profile".to_owned(), Profile::Custom.as_str().to_owned());
        s.raw_text = upsert_ini_key(&s.raw_text, "profile", &[], Profile::Custom.as_str());
    }
}

/// For `bindings.ini`, pick the canonical `bindings.ini` key name when one exists
/// so editing a key in place does not flip the file's format detection.
fn write_key_for(meta: &ControlMeta, is_victory_bindings: bool) -> &'static str {
    if is_victory_bindings {
        match meta.key {
            "move_up" => "MoveUp",
            "move_down" => "MoveDown",
            "move_left" => "MoveLeft",
            "move_right" => "MoveRight",
            "sprint" => "A",
            "jump" => "X",
            "reload" => "B",
            "enter_vehicle" => "Y",
            "weapon_wheel" => "LB",
            "cover" => "RB",
            "crouch" => "LS",
            "look_behind" => "RS",
            "menu" => "Menu",
            "view" => "View",
            "dpad_up" => "DpadUp",
            "dpad_down" => "DpadDown",
            "dpad_left" => "DpadLeft",
            "dpad_right" => "DpadRight",
            "shoot_key" => "RT",
            "aim_key" => "LT",
            _ => meta.key,
        }
    } else {
        meta.key
    }
}

pub(crate) fn rebind_control(control_key: &str, raw_vk: u8) -> Result<(String, PathBuf), String> {
    let meta = CONTROLS
        .iter()
        .find(|m| m.key == control_key)
        .ok_or_else(|| format!("unknown control: {control_key}"))?;
    let vk = normalize_rebind_vk(raw_vk);
    let name = vk_name(vk);
    let path = mutate_and_save(|s| {
        write_letters_out(&mut s.raw_text, &mut s.entries);
        let write_key = write_key_for(meta, s.is_victory_bindings);
        s.entries.remove(meta.key);
        for &alias in meta.aliases {
            s.entries.remove(alias);
        }
        s.entries.insert(write_key.to_ascii_lowercase(), name.clone());
        let mut all_aliases: Vec<&str> = Vec::with_capacity(meta.aliases.len() + 1);
        all_aliases.push(meta.key);
        all_aliases.extend_from_slice(meta.aliases);
        s.raw_text = upsert_ini_key(&s.raw_text, write_key, &all_aliases, &name);
        mark_custom(s);
    })?;
    Ok((binding_display_name(vk), path))
}

pub(crate) fn clear_control(control_key: &str) -> Result<PathBuf, String> {
    let meta = CONTROLS
        .iter()
        .find(|m| m.key == control_key)
        .ok_or_else(|| format!("unknown control: {control_key}"))?;
    mutate_and_save(|s| {
        write_letters_out(&mut s.raw_text, &mut s.entries);
        let write_key = write_key_for(meta, s.is_victory_bindings);
        s.entries.remove(meta.key);
        for &alias in meta.aliases {
            s.entries.remove(alias);
        }
        s.entries
            .insert(write_key.to_ascii_lowercase(), "none".to_owned());
        let mut all_aliases: Vec<&str> = Vec::with_capacity(meta.aliases.len() + 1);
        all_aliases.push(meta.key);
        all_aliases.extend_from_slice(meta.aliases);
        s.raw_text = upsert_ini_key(&s.raw_text, write_key, &all_aliases, "none");
        mark_custom(s);
    })
}

/// The active profile.
pub(crate) fn profile() -> Profile {
    store().lock().unwrap_or_else(|e| e.into_inner()).profile
}

/// The active M&K preset (`suggested|modern|classic|custom`) and why it is
/// active (`default` = never chosen, `chosen` = controls file / F1 choice,
/// `env` = `XIAOHU_MNK_PRESET`), for the in-effect report.
pub fn active_preset() -> (&'static str, &'static str) {
    let s = store().lock().unwrap_or_else(|e| e.into_inner());
    (s.profile.as_str(), s.profile_source.as_str())
}

/// Switches the active profile live, backing up any Custom settings to
/// `controls.custom.bak.ini` before applying a preset (and restoring that
/// backup when switching back to `Profile::Custom`).
pub(crate) fn set_profile(p: Profile) -> Result<(PathBuf, Option<PathBuf>), String> {
    // Lock order: `SAVE_LOCK` -> `STORE` (released before disk I/O).
    let _save_guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (prev_profile, path, prev_raw, can_replace) = {
        let guard = store().lock().unwrap_or_else(|e| e.into_inner());
        (
            guard.profile,
            guard.path.clone(),
            guard.raw_text.clone(),
            can_replace_controls(guard.loaded_from_disk),
        )
    };
    let mut backup_written = None;
    if prev_profile == Profile::Custom && p != Profile::Custom && !prev_raw.trim().is_empty() {
        if let Some(ref controls_path) = path {
            let backup = custom_backup_path(controls_path);
            save_atomic_as(&backup, &prev_raw, can_replace)
                .map_err(|e| format!("backup failed: {e}"))?;
            tracing::info!(
                backup = %backup.display(),
                "backed up custom M&K controls before switching preset"
            );
            backup_written = Some(backup);
        }
    }
    let restored_custom = if p == Profile::Custom && prev_profile != Profile::Custom
        && let Some(path) = &path
    {
        // Calling the current preset Custom would overwrite the unread backup
        // the next time the player switches away.
        match try_read_controls(&custom_backup_path(path)) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("cannot read custom backup: {e}")),
        }
    } else {
        None
    };

    let (save_path, text, loaded) = {
        let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
        let s = &mut *guard;
        let restoring = restored_custom.is_some();
        if let Some(saved) = restored_custom {
            s.entries = parse_ini_text(&saved);
            s.raw_text = saved;
            // The original filename can identify a sparse bindings.ini. Adding
            // a profile line would make it controls.ini on the next start.
            s.is_victory_bindings = path.as_ref().is_some_and(|path| detect_bindings_ini(path, &s.entries));
            if !s.is_victory_bindings {
                apply_profile_to(&mut s.raw_text, &mut s.entries, Profile::Custom);
            }
        } else {
            if p == Profile::Custom {
                let layout = s.profile.pad_layout().unwrap_or(s.bindings.pad_layout);
                preserve_pad_layout(&mut s.raw_text, &mut s.entries, layout);
            } else {
                s.is_victory_bindings = false;
                if s.use_bindings_scale {
                    let converted = (s.sens * BINDINGS_TO_CAMERA_SCALE).clamp(MIN_SENS, MAX_SENS);
                    s.sens = converted;
                    s.use_bindings_scale = false;
                    let val = format!("{converted:.2}");
                    s.entries.insert("sensitivity".to_owned(), val.clone());
                    s.entries.remove("mouse_sensitivity");
                    s.raw_text = upsert_ini_key(
                        &s.raw_text,
                        "sensitivity",
                        &["sensitivity", "mouse_sensitivity"],
                        &val,
                    );
                }
            }
            apply_profile_to(&mut s.raw_text, &mut s.entries, p);
            if p != Profile::Custom {
                key_places::mark(&mut s.raw_text, &mut s.entries);
            }
        }
        let behavior = BehaviorSettings::from_entries(&s.entries);
        s.keyboard_driving = behavior.keyboard_driving;
        s.driving_rmb_lb = behavior.driving_rmb_lb;
        s.vehicle_auto_center = behavior.vehicle_auto_center;
        s.mouse_look_mode = behavior.mouse_look_mode;
        s.mouse_stick_sens = behavior.mouse_stick_sens;
        s.mouse_stick_floor = behavior.mouse_stick_floor;
        s.mouse_stick_ema = behavior.mouse_stick_ema;
        s.radial_wheel_cursor = behavior.radial_wheel_cursor;
        s.wheel_sensitivity = behavior.wheel_sensitivity;
        s.wheel_mode = behavior.wheel_mode;
        s.menu_stick_scale = behavior.menu_stick_scale;
        s.profile = p;
        s.profile_source = ProfileSource::Chosen;
        let (bindings, sens, use_bindings_scale) = live_bindings(
            &s.entries,
            s.is_victory_bindings,
            s.base_sens,
            s.victory_sens_override,
        );
        if restoring {
            s.sens = sens;
            s.use_bindings_scale = use_bindings_scale;
        }
        s.bindings = Arc::new(bindings);
        sync_atomics(&s);
        (s.path.clone(), s.raw_text.clone(), s.loaded_from_disk)
    };
    let Some(save_path) = save_path else {
        return Err("no user config folder (LOCALAPPDATA / VICTORY_HOME unset)".to_owned());
    };
    save_store(&save_path, &text, loaded)
        .map(|()| (save_path, backup_written))
        .map_err(|e| e.to_string())
}

fn default_controls_ini_text(keyboard_driving: bool) -> String {
    let mut lines = vec![
        "# Mouse & Keyboard controls for Xiaohu (editable live via F1 -> Controls)".to_owned(),
        "sensitivity = 1.00".to_owned(),
        "invert_y = 0".to_owned(),
        "wheel_invert = 0".to_owned(),
        "vehicle_auto_center = 1".to_owned(),
        format!(
            "keyboard_driving = {}",
            if keyboard_driving { "1" } else { "0" }
        ),
    ];
    for m in CONTROLS.iter().filter(|m| m.default_text != "none") {
        lines.push(format!("{} = {}", m.key, m.default_text));
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// The controls file "reset to defaults" writes: stock sensitivity / invert
/// lines and the default preset ([`DEFAULT_PROFILE`]) with its `profile` entry.
fn reset_controls_text() -> (String, HashMap<String, String>) {
    let mut text = default_controls_ini_text(BehaviorSettings::default().keyboard_driving);
    let mut entries = parse_ini_text(&text);
    apply_profile_to(&mut text, &mut entries, DEFAULT_PROFILE);
    key_places::mark(&mut text, &mut entries);
    (text, entries)
}

/// Resets every M&K setting to the defaults: the default preset
/// ([`DEFAULT_PROFILE`], Suggested) with stock sensitivity and invert.
pub(crate) fn reset_defaults() -> Result<PathBuf, String> {
    mutate_and_save(|s| {
        s.is_victory_bindings = false;
        s.use_bindings_scale = false;
        let (text, entries) = reset_controls_text();
        s.raw_text = text;
        s.entries = entries;
        let def = BehaviorSettings::from_entries(&s.entries);
        s.sens = 1.0;
        s.invert_y = false;
        s.wheel_invert = false;
        s.vehicle_auto_center = def.vehicle_auto_center;
        s.keyboard_driving = def.keyboard_driving;
        s.driving_rmb_lb = def.driving_rmb_lb;
        s.mouse_look_mode = def.mouse_look_mode;
        s.mouse_stick_sens = def.mouse_stick_sens;
        s.mouse_stick_floor = def.mouse_stick_floor;
        s.mouse_stick_ema = def.mouse_stick_ema;
        s.radial_wheel_cursor = def.radial_wheel_cursor;
        s.wheel_sensitivity = def.wheel_sensitivity;
        s.wheel_mode = def.wheel_mode;
        s.menu_stick_scale = def.menu_stick_scale;
        s.lmb_melee = false;
        s.ads_sens = 1.0;
        s.profile = DEFAULT_PROFILE;
        s.profile_source = ProfileSource::Default;
    })
}

// The same right-stick and trigger icons are used for different actions.
// Sample context only when a UI movie requests its imported icons.
const PROMPT_BINOCULARS: u64 = 1;
const PROMPT_RADIAL: u64 = 2;

pub fn binding_revision() -> u64 {
    if foxhound_active() {
        return 0;
    }
    let cfg = load_config();
    let mut revision = CONFIG_REV.load(Ordering::Acquire) << 2;
    if mouse_captured() && !is_map_open_fast() {
        if wheel_mode() == WheelMode::Radial && crate::mousehook::is_radial_wheel_active() {
            revision |= PROMPT_RADIAL;
        } else if cfg.binocular_zoom != [ZoomInput::None; 2] && crate::vehicle::binoculars_equipped() {
            revision |= PROMPT_BINOCULARS;
        }
    }
    revision
}

pub fn prompt_keys(revision: u64) -> Vec<(xiaohu_core::pad::PadControl, Vec<xiaohu_game::prompts::PromptKey>)> {
    use xiaohu_game::prompts::PromptKey;
    if foxhound_active() {
        return super::foxhound::bound_keys().into_iter().map(|(control, keys)| {
            (control, keys.into_iter().map(PromptKey::Virtual).collect())
        }).collect();
    }
    let store = store().lock().unwrap_or_else(|e| e.into_inner());
    prompt_keys_of(&store.bindings, &store.entries, store.wheel_invert, store.wheel_mode, revision)
}

fn prompt_keys_of(
    cfg: &Bindings,
    entries: &HashMap<String, String>,
    wheel_invert: bool,
    wheel_mode: WheelMode,
    revision: u64,
) -> Vec<(xiaohu_core::pad::PadControl, Vec<xiaohu_game::prompts::PromptKey>)> {
    use xiaohu_core::pad::PadControl as C;
    use xiaohu_game::prompts::PromptKey;
    let physical_wheel = |positive: bool| {
        if positive != wheel_invert { PromptKey::WheelUp } else { PromptKey::WheelDown }
    };
    bound_keys_of(cfg).into_iter().map(|(control, vks)| {
        let mut keys: Vec<_> = vks.into_iter().map(PromptKey::Virtual).collect();
        // A trigger has a legacy mouse fallback even after rebinding it to a
        // key. Prefer the configured key when the player supplied one.
        let trigger = match control {
            C::LeftTrigger => Some(("aim_key", "lt", &cfg.left_trigger_vks)),
            C::RightTrigger => Some(("shoot_key", "rt", &cfg.right_trigger_vks)),
            _ => None,
        };
        if let Some((name, alias, vks)) = trigger
            && (entries.contains_key(name) || entries.contains_key(alias))
            && let Some(&vk) = vks.first()
        {
            keys.insert(0, PromptKey::Virtual(vk));
        }
        if revision & PROMPT_BINOCULARS != 0 && matches!(control, C::RightStickUp | C::RightStickDown) {
            let input = cfg.binocular_zoom[usize::from(control == C::RightStickDown)];
            match input {
                ZoomInput::WheelUp => keys.insert(0, physical_wheel(true)),
                ZoomInput::WheelDown => keys.insert(0, physical_wheel(false)),
                ZoomInput::Key(vk) => keys.insert(0, PromptKey::Virtual(vk)),
                ZoomInput::None => {}
            }
        } else if revision & PROMPT_RADIAL != 0 && matches!(control, C::LeftTrigger | C::RightTrigger) {
            keys.insert(0, physical_wheel(control == C::LeftTrigger));
        } else if wheel_mode == WheelMode::Dpad && matches!(control, C::Left | C::Right) {
            keys.push(physical_wheel(control == C::Left));
        }
        (control, keys)
    }).collect()
}

/// The keys mouse & keyboard binds to each gamepad control (`controls.txt` when
/// FoxHound is active, else `bindings.ini` / `controls.ini`), first choice
/// first: what the key-cap prompts show (`xiaohu_game::prompts::use_bound_keys`).
/// Right-stick directions include the keyboard fallback as well as mouse look.
pub fn bound_keys() -> Vec<(xiaohu_core::pad::PadControl, Vec<u8>)> {
    if foxhound_active() {
        return super::foxhound::bound_keys();
    }
    let cfg = load_config();
    bound_keys_of(&cfg)
}

fn bound_keys_of(cfg: &Bindings) -> Vec<(xiaohu_core::pad::PadControl, Vec<u8>)> {
    use xiaohu_core::pad::PadControl as C;

    let keys = |bit: u32| -> Vec<u8> {
        let mut found: Vec<u8> = Vec::new();
        for &(vk, bound) in &cfg.buttons {
            if bound == bit && !found.contains(&vk) {
                found.push(vk);
            }
        }
        found
    };
    let then = |mut first: Vec<u8>, more: &[u8]| -> Vec<u8> {
        for &vk in more {
            if vk != 0 && !first.contains(&vk) {
                first.push(vk);
            }
        }
        first
    };
    let mouse_claimed = |vk: u8| {
        cfg.buttons.iter().any(|&(k, _)| k == vk)
            || cfg.focus_vks.contains(&vk)
            || is_move_vk(cfg, vk)
            || cfg.walk_vks.contains(&vk)
            || cfg.soft_trigger_vks.contains(&vk)
            || cfg.left_trigger_vks.contains(&vk)
            || cfg.right_trigger_vks.contains(&vk)
            || cfg.left_drag_vks.contains(&vk)
            || cfg.right_drag_vks.contains(&vk)
            || [
                &cfg.right_stick_up,
                &cfg.right_stick_down,
                &cfg.right_stick_left,
                &cfg.right_stick_right,
            ]
            .iter()
            .any(|vks| vks.contains(&vk))
    };
    let then_mouse = |first: Vec<u8>, vk: u8| -> Vec<u8> {
        if mouse_claimed(vk) {
            first
        } else {
            then(first, &[vk])
        }
    };
    let lt_has_mouse = cfg.left_trigger_vks.iter().copied().any(is_mouse_vk);
    let rt_has_mouse = cfg.right_trigger_vks.iter().copied().any(is_mouse_vk);
    let (ls_keys, rs_keys, rstick_keys, lt_keys, rt_keys) = if cfg.explicit_mouse_binds {
        (
            keys(LEFT_SHOULDER),
            keys(RIGHT_SHOULDER),
            keys(RIGHT_STICK),
            then(Vec::new(), &cfg.left_trigger_vks),
            then(Vec::new(), &cfg.right_trigger_vks),
        )
    } else {
        (
            then_mouse(keys(LEFT_SHOULDER), VK_XBUTTON1),
            then_mouse(keys(RIGHT_SHOULDER), VK_XBUTTON2),
            then_mouse(keys(RIGHT_STICK), VK_MBUTTON),
            if lt_has_mouse {
                then(Vec::new(), &cfg.left_trigger_vks)
            } else {
                then(vec![VK_RBUTTON], &cfg.left_trigger_vks)
            },
            if rt_has_mouse {
                then(Vec::new(), &cfg.right_trigger_vks)
            } else {
                then(vec![VK_LBUTTON], &cfg.right_trigger_vks)
            },
        )
    };
    vec![
        (C::Menu, keys(MENU)),
        (C::View, keys(VIEW)),
        (C::A, keys(A)),
        (C::B, keys(B)),
        (C::X, keys(X)),
        (C::Y, keys(Y)),
        (C::Up, keys(UP)),
        (C::Down, keys(DOWN)),
        (C::Left, keys(LEFT)),
        (C::Right, keys(RIGHT)),
        (C::LeftShoulder, ls_keys),
        (C::RightShoulder, rs_keys),
        (C::LeftStick, keys(LEFT_STICK)),
        (C::RightStick, rstick_keys),
        (C::LeftTrigger, lt_keys),
        (C::RightTrigger, rt_keys),
        (C::LeftStickUp, cfg.move_up.clone()),
        (C::LeftStickDown, cfg.move_down.clone()),
        (C::LeftStickLeft, cfg.move_left.clone()),
        (C::LeftStickRight, cfg.move_right.clone()),
        (C::RightStickUp, cfg.right_stick_up.clone()),
        (C::RightStickDown, cfg.right_stick_down.clone()),
        (C::RightStickLeft, cfg.right_stick_left.clone()),
        (C::RightStickRight, cfg.right_stick_right.clone()),
    ]
}

pub fn mouse_captured() -> bool {
    CAPTURED.load(Ordering::Relaxed)
}

#[inline]
fn ensure_store_init() {
    if !STORE_INIT.load(Ordering::Acquire) {
        let _ = store();
    }
}

/// The base look sensitivity multiplier (1.0 nominal), unscaled by ADS.
/// Lock-free once initialised so `mousehook::look_returned` never locks or touches disk.
pub fn look_sensitivity() -> f32 {
    if foxhound_active() {
        return super::fox_input::look_sensitivity();
    }
    ensure_store_init();
    let sens = f32::from_bits(SENS_BITS.load(Ordering::Relaxed)).max(MIN_BINDINGS_SENS);
    if USE_BINDINGS_SCALE.load(Ordering::Relaxed) {
        (sens * BINDINGS_TO_CAMERA_SCALE).clamp(MIN_SENS, MAX_SENS)
    } else {
        sens
    }
}

/// Runtime camera look sensitivity: `look_sensitivity()` scaled by
/// `ads_sensitivity` while aiming a weapon on foot.
pub fn camera_look_sensitivity() -> f32 {
    effective_look_sensitivity(
        look_sensitivity(),
        ads_multiplier(),
        ARMED_AIMING.load(Ordering::Relaxed),
    )
}

fn effective_look_sensitivity(base: f32, ads_mult: f32, armed_aiming: bool) -> f32 {
    if armed_aiming {
        (base * ads_mult).max(0.01)
    } else {
        base.max(0.01)
    }
}

fn ads_multiplier() -> f32 {
    match ADS_SENS_BITS.load(Ordering::Relaxed) {
        0 => 1.0,
        bits => f32::from_bits(bits).clamp(0.1, 2.0),
    }
}

/// Whether weapon-aware extras (`lmb_melee` or `ads_sensitivity != 1.0`) need
/// the equipped weapon hash read (`crate::vehicle::install`).
pub fn weapon_read_wanted() -> bool {
    if foxhound_active() {
        return false;
    }
    load_config().binocular_zoom != [ZoomInput::None; 2]
        || LMB_MELEE.load(Ordering::Relaxed) || ads_multiplier() != 1.0
}

/// Vehicle camera auto-center mode (`vehicle_auto_center` / `XIAOHU_VEHICLE_AUTO_CENTER`).
pub fn vehicle_auto_center_mode() -> AutoCenterMode {
    if foxhound_active() {
        return std::env::var("XIAOHU_VEHICLE_AUTO_CENTER")
            .or_else(|_| std::env::var("VICTORY_VEHICLE_AUTO_CENTER"))
            .ok()
            .and_then(|v| AutoCenterMode::parse(&v))
            .unwrap_or(AutoCenterMode::On);
    }
    let _ = load_config();
    AutoCenterMode::from_u8(VEHICLE_AUTO_CENTER_MODE.load(Ordering::Relaxed))
}

/// Whether keyboard driving is requested (`keyboard_driving = 1` or `XIAOHU_KEYBOARD_DRIVING=1`).
pub fn keyboard_driving_wanted() -> bool {
    if foxhound_active() {
        return false;
    }
    let _ = load_config();
    KEYBOARD_DRIVING.load(Ordering::Relaxed)
}

/// Whether any pilot-seat flight key is bound (`flight_*` / `flight_gear`):
/// `crate::vehicle` then reads where the player sits.
pub fn flight_keys_wanted() -> bool {
    !foxhound_active() && mnk_enabled() && load_config().flight.any()
}

/// Whether vertical mouse look is inverted.
/// Lock-free once initialised so `mousehook::look_returned` never locks or touches disk.
pub fn look_invert_y() -> bool {
    if foxhound_active() {
        return super::fox_input::look_invert_y();
    }
    ensure_store_init();
    INVERT_Y.load(Ordering::Relaxed)
}

pub(super) fn foreground_is_ours() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetWindowThreadProcessId,
        };
        let mut pid = 0;
        // SAFETY: plain Win32 foreground query.
        unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut pid) };
        pid == std::process::id()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Whether Windows swaps the two main mouse buttons ("primary button: right").
#[cfg(windows)]
pub(crate) fn mouse_buttons_swapped() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};
    // SAFETY: plain query.
    unsafe { GetSystemMetrics(SM_SWAPBUTTON) != 0 }
}

/// The two main buttons as the player means them, (primary, secondary), from
/// the ones held down on the mouse itself, (left, right). `GetAsyncKeyState`
/// tells the latter whatever Windows makes of them, the window's messages the
/// former: with the buttons swapped, one press used to count as both, aim and
/// fire at once.
#[cfg(any(windows, test))]
pub(crate) fn as_meant((left, right): (bool, bool), swapped: bool) -> (bool, bool) {
    if swapped { (right, left) } else { (left, right) }
}

/// What the mouse is still left alone for after the window was out of front
/// ([`waits_for_buttons_up`]): one of the `FRONT_` kinds below in the two low
/// bits, above them the time (us, `super::now`) since when the window is known
/// to be in front with the buttons up (0: not yet). One word, so that what the
/// window's thread reads and what the poll thread finds never mix.
#[cfg(windows)]
static FRONT_WAIT: AtomicU64 = AtomicU64::new(FRONT_DONE);
/// Nothing: the mouse is the game's.
#[cfg(windows)]
const FRONT_DONE: u64 = 0;
/// Out of front, and the window has read no message yet that it is back. The
/// poll thread sees it in front earlier, and a quick click over before that.
#[cfg(windows)]
const FRONT_AWAY: u64 = 1;
/// A click brought it to the front, and the window has not read that click to
/// its end: the press comes after the message that it is in front.
#[cfg(windows)]
const FRONT_CLICK: u64 = 2;
/// Only for the buttons to be up.
#[cfg(windows)]
const FRONT_BUTTONS: u64 = 3;
#[cfg(windows)]
const FRONT_KIND: u64 = 3;
/// The longest a message is waited for ([`FRONT_AWAY`], [`FRONT_CLICK`]) with
/// the window in front and the buttons up. A mouse that stays dead is worse
/// than a stray shot, so what never comes is not waited for.
#[cfg(windows)]
const FRONT_UNREAD_US: u64 = 1_000_000;

/// `XIAOHU_CLICK_TO_FRONT` (alias `VICTORY_CLICK_TO_FRONT`, default on): the
/// click that brings the window to the front does only that. The mouse was
/// taken to the middle of the picture with the button still down, so the
/// title bar could not be dragged and its buttons not pressed, and a click
/// into the picture was a shot.
#[cfg(windows)]
fn click_to_front() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::asked_either("XIAOHU_CLICK_TO_FRONT", "VICTORY_CLICK_TO_FRONT").unwrap_or(true);
        tracing::info!(on, "mouse: the click that brings the window to the front does only that (XIAOHU_CLICK_TO_FRONT)");
        on
    })
}

/// Whether the mouse is still to be left alone after the window came to the
/// front. To be asked only while it is in front: the buttons up, and the click
/// read or not come within [`FRONT_UNREAD_US`], end it.
#[cfg(windows)]
fn waits_for_buttons_up() -> bool {
    waits_for_buttons_up_at(super::now())
}

#[cfg(windows)]
fn waits_for_buttons_up_at(now_us: u64) -> bool {
    let wait = FRONT_WAIT.load(Ordering::Relaxed);
    let kind = wait & FRONT_KIND;
    if kind == FRONT_DONE {
        return false;
    }
    // Loses to a message the window's thread has read meanwhile.
    let becomes = |next: u64| {
        FRONT_WAIT
            .compare_exchange(wait, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    };
    if click_to_front() {
        if os_main_button_down() {
            becomes(kind);
            return true;
        }
        if kind != FRONT_BUTTONS {
            let up_since = wait >> 2;
            if up_since == 0 {
                becomes((now_us.max(1) << 2) | kind);
                return true;
            }
            if now_us.saturating_sub(up_since) < FRONT_UNREAD_US {
                return true;
            }
        }
    }
    !becomes(FRONT_DONE)
}

/// The window has read what ends the wait `from`: on to `to`.
#[cfg(windows)]
fn front_wait_moves(from: u64, to: u64) {
    let _ = FRONT_WAIT.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |wait| {
        (wait & FRONT_KIND == from).then_some(to)
    });
}

/// Whether the left, right or middle mouse button is held down.
#[cfg(windows)]
fn os_main_button_down() -> bool {
    #[cfg(test)]
    if let Some(down) = with_mock_os(|mock| mock.button_down) {
        return down;
    }
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON]
        .iter()
        // SAFETY: plain synchronous hardware key-state query.
        .any(|&vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0)
}

/// Live mouse button bitmask: hardware `GetAsyncKeyState` ORed with WndProc
/// latches, cleared whenever focus is lost, the F1 menu is open, or the world
/// map is active.
pub(super) fn live_mouse_buttons() -> u32 {
    if !foreground_is_ours() || crate::settings::is_open() || crate::mapmouse::is_map_active() {
        return 0;
    }
    if !foxhound_active() && !CAPTURED.load(Ordering::Relaxed) {
        return 0;
    }
    #[cfg(windows)]
    if waits_for_buttons_up() {
        return 0;
    }
    let mut mb = MOUSE_BUTTONS.load(Ordering::Relaxed);
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        // SAFETY: plain synchronous hardware key-state queries.
        unsafe {
            let held = (
                GetAsyncKeyState(i32::from(VK_LBUTTON)) < 0,
                GetAsyncKeyState(i32::from(VK_RBUTTON)) < 0,
            );
            let (primary, secondary) = as_meant(held, mouse_buttons_swapped());
            if primary {
                mb |= MB_LEFT;
            }
            if secondary {
                mb |= MB_RIGHT;
            }
            if GetAsyncKeyState(i32::from(VK_MBUTTON)) < 0 {
                mb |= MB_MIDDLE;
            }
            if GetAsyncKeyState(i32::from(VK_XBUTTON1)) < 0 {
                mb |= MB_X1;
            }
            if GetAsyncKeyState(i32::from(VK_XBUTTON2)) < 0 {
                mb |= MB_X2;
            }
        }
    }
    mb
}

/// True when mouse button virtual key `vk` (`0x01`/`0x02`/`0x04`/`0x05`/`0x06`)
/// is currently held.
pub(super) fn mouse_button_held(vk: u8) -> bool {
    let mb = live_mouse_buttons();
    match vk {
        VK_LBUTTON => mb & MB_LEFT != 0,
        VK_RBUTTON => mb & MB_RIGHT != 0,
        VK_MBUTTON => mb & MB_MIDDLE != 0,
        VK_XBUTTON1 => mb & MB_X1 != 0,
        VK_XBUTTON2 => mb & MB_X2 != 0,
        _ => false,
    }
}

/// Snapshot of latched keyboard virtual keys (`0..=255`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct KeyLatch([u64; 4]);

impl KeyLatch {
    fn is_empty(self) -> bool {
        self.0 == [0; 4]
    }
}

fn encode_seen_tick(tick: u32) -> u64 {
    SEEN_TICK_VALID | u64::from(tick)
}

fn is_keydown_already_seen(seen_entry: u64, msg_time: u32) -> bool {
    if seen_entry & SEEN_TICK_VALID == 0 {
        return false;
    }
    let seen_tick = seen_entry as u32;
    let delta = seen_tick.wrapping_sub(msg_time) as i32;
    (0..=SEEN_TICK_WINDOW_MS).contains(&delta)
}

#[cfg(windows)]
fn os_tick_count() -> Option<u32> {
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        // SAFETY: plain Win32 millisecond tick counter query.
        Some(unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount() })
    }
}

#[cfg(not(windows))]
fn os_tick_count() -> Option<u32> {
    None
}

#[cfg(windows)]
fn os_message_time() -> Option<u32> {
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        // SAFETY: plain Win32 query for the current message's millisecond timestamp.
        Some(unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetMessageTime() } as u32)
    }
}

#[cfg(windows)]
fn map_vsc_to_vk_ex(scancode: u32) -> Option<u8> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VSC_TO_VK_EX, MapVirtualKeyW};
    // SAFETY: plain keyboard-layout lookup.
    let vk = unsafe { MapVirtualKeyW(scancode, MAPVK_VSC_TO_VK_EX) };
    u8::try_from(vk).ok().filter(|&v| v != 0)
}

/// Resolves a `WM_KEYDOWN` / `WM_SYSKEYDOWN` `(wparam, lparam)` into the
/// specific Windows virtual key code used by `host::keys()` (`VK_LSHIFT`/
/// `VK_RSHIFT`, `VK_LCONTROL`/`VK_RCONTROL`, `VK_LMENU`/`VK_RMENU`), falling
/// back to the generic modifier VK when no scan code is present, and
/// recovering the physical VK when an active IME reports `VK_PROCESSKEY`.
#[cfg(windows)]
fn resolve_keydown_vk(wparam: usize, lparam: isize) -> Option<u8> {
    let raw = u8::try_from(wparam).ok()?;
    let scancode = ((lparam >> 16) & 0xFF) as u32;
    let extended = (lparam & (1 << 24)) != 0;
    let vk = match raw {
        0x10 => match scancode {
            0x2A => 0xA0,
            0x36 => 0xA1,
            _ => 0x10,
        },
        0x11 => {
            if scancode != 0 || extended {
                if extended { 0xA3 } else { 0xA2 }
            } else {
                0x11
            }
        }
        0x12 => {
            if scancode != 0 || extended {
                if extended { 0xA5 } else { 0xA4 }
            } else {
                0x12
            }
        }
        0xE5 => {
            if scancode != 0 {
                map_vsc_to_vk_ex(if extended { scancode | 0xE000 } else { scancode })
                    .or_else(|| map_vsc_to_vk_ex(scancode))
                    .unwrap_or(0)
            } else {
                0
            }
        }
        other => other,
    };
    if (0x08..=0xFE).contains(&vk) && vk != 0xE5 {
        Some(vk)
    } else {
        None
    }
}

#[cfg(windows)]
fn already_seen_by_poll(vk: u8) -> bool {
    let Some(msg_time) = os_message_time() else {
        return false;
    };
    let seen = |code: u8| {
        is_keydown_already_seen(
            KEY_SEEN_DOWN_TICK[usize::from(code)].load(Ordering::Relaxed),
            msg_time,
        )
    };
    match vk {
        0x10 => seen(0x10) || seen(0xA0) || seen(0xA1),
        0x11 => seen(0x11) || seen(0xA2) || seen(0xA3),
        0x12 => seen(0x12) || seen(0xA4) || seen(0xA5),
        _ => seen(vk),
    }
}

fn latch_key_down(vk: u8) {
    if !(0x08..=0xFE).contains(&vk) {
        return;
    }
    let idx = usize::from(vk >> 6);
    let bit = 1u64 << (vk & 63);
    KEY_LATCH[idx].fetch_or(bit, Ordering::Relaxed);
}

fn take_latched_keys() -> KeyLatch {
    KeyLatch(std::array::from_fn(|i| KEY_LATCH[i].swap(0, Ordering::AcqRel)))
}

/// Clears all latched key-downs and live rising-edge tracking (on focus loss,
/// F1/F10 menu open, input mute, or capture release).
pub(super) fn clear_key_latch() {
    for word in &KEY_LATCH {
        word.store(0, Ordering::Relaxed);
    }
    for word in &PREV_POLLED_KEYS {
        word.store(0, Ordering::Relaxed);
    }
    for entry in &KEY_SEEN_DOWN_TICK {
        entry.store(0, Ordering::Relaxed);
    }
}

/// Clears latched key-downs only for `vks` (post-close menu swallowing),
/// leaving unrelated gameplay key-down latches intact.
pub(super) fn clear_latched_vks(vks: &[u8]) {
    for &vk in vks {
        if (0x08..=0xFE).contains(&vk) {
            let idx = usize::from(vk >> 6);
            let bit = 1u64 << (vk & 63);
            KEY_LATCH[idx].fetch_and(!bit, Ordering::Relaxed);
        }
    }
}

fn note_polled_keys(keys: &[KeyState]) {
    let mut curr = [0u64; 4];
    for k in keys {
        let vk = k.virtual_key;
        if (0x08..=0xFE).contains(&vk) {
            curr[usize::from(vk >> 6)] |= 1u64 << (vk & 63);
        }
    }
    let mut tick: Option<u64> = None;
    for (i, &bits) in curr.iter().enumerate() {
        let prev = PREV_POLLED_KEYS[i].swap(bits, Ordering::Relaxed);
        let mut rising = bits & !prev;
        while rising != 0 {
            let bit = rising.trailing_zeros() as usize;
            rising &= !(1u64 << bit);
            if tick.is_none() {
                tick = os_tick_count().map(encode_seen_tick);
            }
            if let Some(encoded) = tick {
                KEY_SEEN_DOWN_TICK[i * 64 + bit].store(encoded, Ordering::Relaxed);
            }
        }
    }
}

fn merge_latched_keys<'a>(keys: &'a [KeyState], latched: KeyLatch) -> Cow<'a, [KeyState]> {
    if latched.is_empty() {
        return Cow::Borrowed(keys);
    }
    let mut merged = keys.to_vec();
    for (word_idx, &word) in latched.0.iter().enumerate() {
        let mut bits = word;
        while bits != 0 {
            let bit = bits.trailing_zeros() as usize;
            bits &= !(1u64 << bit);
            let vk = (word_idx * 64 + bit) as u8;
            if !merged.iter().any(|k| k.virtual_key == vk) {
                merged.push(KeyState {
                    virtual_key: vk,
                    ..Default::default()
                });
            }
        }
    }
    Cow::Owned(merged)
}

/// Drains WndProc key-down latches once for this poll and ORs them into the
/// live `host::keys()` slice (shared by Standard and FoxHound M&K backends).
pub(super) fn poll_keys_with_latch(keys: &[KeyState]) -> Cow<'_, [KeyState]> {
    note_polled_keys(keys);
    let latched = take_latched_keys();
    merge_latched_keys(keys, latched)
}

#[cfg(windows)]
fn maybe_latch_keydown(wparam: usize, lparam: isize, target: usize) {
    // F1 / F10 open the settings menu (never latch; clear any pending taps).
    if wparam == 0x70 || wparam == 0x79 {
        clear_key_latch();
        return;
    }
    // F9 toggles the performance overlay and is stripped by `perf_key`.
    if wparam == 0x78 {
        return;
    }
    let is_repeat = (lparam & (1 << 30)) != 0;
    if is_repeat
        || REBIND_CAPTURING.load(Ordering::Relaxed)
        || MENU_CAPTURE.load(Ordering::Relaxed) == MENU_CAP_F10_PENDING
        || !owns_window_focus(capture_hwnd(), raw_input_hwnd(), target)
    {
        return;
    }
    if let Some(vk) = resolve_keydown_vk(wparam, lparam)
        && !crate::settings::is_swallowed_vk(vk)
        && !already_seen_by_poll(vk)
    {
        latch_key_down(vk);
    }
}

/// Drops all pending mouse look deltas, aiming flag, key-down latches, and
/// velocity filter state across both Standard and FoxHound backends.
pub(super) fn clear_motion() {
    RAW_MOTION.store(0, Ordering::Relaxed);
    WHEEL_ACCUM.store(0, Ordering::Relaxed);
    *ZOOM_PULSE.lock().unwrap_or_else(|e| e.into_inner()) = ZoomPulse::default();
    clear_key_latch();
    ARMED_AIMING.store(false, Ordering::Relaxed);
    RADIO_WHEEL_LATCH.store(RadioLatchState::Idle as u8, Ordering::Relaxed);
    RIGHT_STICK_MOUSE_ACTIVE.store(false, Ordering::Relaxed);
    super::pedals::let_go();
    crate::mousehook::clear_motion();
    super::fox_input::clear_motion();
    if let Ok(mut f) = LOOK_FILTER.lock() {
        f.vx = 0.0;
        f.vy = 0.0;
        f.last = None;
        f.last_motion = None;
    }
    if let Ok(mut ema) = EMA_LOOK_STATE.lock() {
        *ema = (0.0, 0.0);
    }
    if let Ok(mut w) = RADIAL_WHEEL.lock() {
        *w = RadialWheelState::default();
    }
    if let Ok(mut m) = LIST_MENU_WHEEL.lock() {
        *m = ListMenuWheelState::default();
    }
    clear_radial_wheel();
}

fn should_capture_now() -> bool {
    if !mnk_enabled() {
        return false;
    }
    should_capture_when_mnk_enabled()
}

fn should_capture_when_mnk_enabled() -> bool {
    if MANUAL_UNCAPTURED.load(Ordering::Relaxed)
        || crate::settings::is_open()
        || MENU_CAPTURE.load(Ordering::Relaxed) == MENU_CAP_F10_PENDING
        || (MAP_RELEASED.load(Ordering::Relaxed)
            && crate::mapmouse::is_map_active()
            && !crate::mapmouse::wheel_only())
    {
        return false;
    }
    if foxhound_active() {
        return super::fox_input::fox_capture();
    }
    true
}

/// Dedicated raw-input pump: receives `WM_INPUT` on a `HWND_MESSAGE` window
/// owned by its own `victory-rawinput` thread (`RIDEV_INPUTSINK` + foreground
/// check) so raw mouse deltas are never stalled behind title present waits.
#[cfg(windows)]
fn ensure_raw_input_thread() -> bool {
    use std::time::Duration;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    use windows_sys::core::{PCWSTR, w};

    static STARTED: OnceLock<bool> = OnceLock::new();
    *STARTED.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<bool>(1);
        let spawned = std::thread::Builder::new()
            .name("victory-rawinput".into())
            .spawn(move || {
                use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
                use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RegisterRawInputDevices};
                const CLASS_NAME: PCWSTR = w!("victory.rawinput");
                const HWND_MESSAGE: HWND = (-3isize) as HWND;
                const RIDEV_INPUTSINK: u32 = 0x0000_0100;
                super::input_thread();
                // SAFETY: message-only window and raw-input registration live on this thread.
                unsafe {
                    let hinst = GetModuleHandleW(std::ptr::null());
                    let wc = wm::WNDCLASSEXW {
                        cbSize: size_of::<wm::WNDCLASSEXW>() as u32,
                        style: 0,
                        lpfnWndProc: Some(raw_input_window_proc),
                        cbClsExtra: 0,
                        cbWndExtra: 0,
                        hInstance: hinst,
                        hIcon: std::ptr::null_mut(),
                        hCursor: std::ptr::null_mut(),
                        hbrBackground: std::ptr::null_mut(),
                        lpszMenuName: std::ptr::null(),
                        lpszClassName: CLASS_NAME,
                        hIconSm: std::ptr::null_mut(),
                    };
                    let _ = wm::RegisterClassExW(&wc);
                    let hwnd = wm::CreateWindowExW(
                        0,
                        CLASS_NAME,
                        w!(""),
                        0,
                        0,
                        0,
                        0,
                        0,
                        HWND_MESSAGE,
                        std::ptr::null_mut(),
                        hinst,
                        std::ptr::null(),
                    );
                    if hwnd.is_null() {
                        let _ = tx.send(false);
                        return;
                    }
                    let device = RAWINPUTDEVICE {
                        usUsagePage: 0x01,
                        usUsage: 0x02,
                        dwFlags: RIDEV_INPUTSINK,
                        hwndTarget: hwnd,
                    };
                    let ok =
                        RegisterRawInputDevices(&device, 1, size_of::<RAWINPUTDEVICE>() as u32)
                            != 0;
                    if !ok {
                        wm::DestroyWindow(hwnd);
                        let _ = tx.send(false);
                        return;
                    }
                    tracing::info!("mouse: dedicated victory-rawinput thread started");
                    let _ = tx.send(true);
                    let mut msg = std::mem::zeroed::<wm::MSG>();
                    while wm::GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                        wm::TranslateMessage(&msg);
                        wm::DispatchMessageW(&msg);
                    }
                }
            });
        match spawned {
            Ok(_) => rx.recv_timeout(Duration::from_secs(2)).unwrap_or(false),
            Err(error) => {
                tracing::warn!(%error, "mouse: could not spawn victory-rawinput thread; falling back to title window");
                false
            }
        }
    })
}

#[cfg(windows)]
extern "system" fn raw_input_window_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    if message == wm::WM_INPUT {
        raw_mouse_packet(lparam, super::now());
    }
    // SAFETY: standard default processing (also performs required WM_INPUT cleanup).
    unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) }
}

#[cfg(any(windows, test))]
fn needs_raw_input_registration(current_target: usize, hwnd: usize, force_retarget: bool) -> bool {
    if hwnd == 0 || current_target == hwnd {
        return false;
    }
    force_retarget || current_target == 0
}

#[cfg(any(windows, test))]
fn active_capture_matches(captured: bool, capture_hwnd: usize, hwnd: usize) -> bool {
    captured && hwnd != 0 && capture_hwnd == hwnd
}

#[cfg(any(windows, test))]
fn owns_window_focus(capture_hwnd: usize, raw_input_hwnd: usize, hwnd: usize) -> bool {
    if hwnd == 0 {
        return false;
    }
    if capture_hwnd != 0 {
        return capture_hwnd == hwnd;
    }
    raw_input_hwnd == 0 || raw_input_hwnd == hwnd
}

#[cfg(windows)]
thread_local! {
    static THREAD_HIDDEN_BY_HWND: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(windows)]
fn thread_hidden_by_hwnd() -> usize {
    THREAD_HIDDEN_BY_HWND.with(std::cell::Cell::get)
}

#[cfg(all(windows, test))]
fn set_thread_hidden_by_hwnd_for_test(hwnd: usize) {
    THREAD_HIDDEN_BY_HWND.with(|cell| cell.set(hwnd));
}

#[cfg(windows)]
fn is_captured() -> bool {
    CAPTURED.load(Ordering::Acquire)
}

#[cfg(windows)]
fn capture_hwnd() -> usize {
    CAPTURE_HWND.load(Ordering::Acquire)
}

#[cfg(windows)]
fn raw_input_hwnd() -> usize {
    *RAW_INPUT_HWND.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(windows)]
fn owns_capture(hwnd: usize) -> bool {
    active_capture_matches(is_captured(), capture_hwnd(), hwnd)
}

#[cfg(windows)]
fn hide_cursor_on_this_thread(hwnd: usize) {
    if hwnd == 0 {
        return;
    }
    let prev = THREAD_HIDDEN_BY_HWND.with(|cell| {
        let prev = cell.get();
        cell.set(hwnd);
        prev
    });
    if prev == 0 {
        os_hide_cursor();
    }
}

#[cfg(windows)]
fn show_cursor_on_this_thread() {
    if THREAD_HIDDEN_BY_HWND.with(|cell| cell.replace(0)) != 0 {
        os_show_cursor();
    }
}

#[cfg(windows)]
fn reconcile_thread_cursor() {
    let hidden_for = thread_hidden_by_hwnd();
    if hidden_for != 0 && !owns_capture(hidden_for) {
        show_cursor_on_this_thread();
    }
}

#[cfg(all(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MockOsOp {
    RegisterRaw(usize),
    ClipCenter(usize),
    HideCursor,
    ShowCursor,
    Unclip,
    PostCursorSync(usize),
    PostAsk(usize, WindowAsk),
}

#[cfg(all(windows, test))]
type RegisterHook = Arc<dyn Fn(usize) -> bool + Send + Sync>;

#[cfg(all(windows, test))]
struct MockOsState {
    register_result: bool,
    can_capture_result: bool,
    register_hook: Option<RegisterHook>,
    raw_mouse_delta: Option<(i32, i32)>,
    ops: Vec<MockOsOp>,
    thread_cursor_counts: HashMap<std::thread::ThreadId, (usize, usize)>,
    foreground: usize,
    clip_strayed: bool,
    button_down: bool,
}

#[cfg(all(windows, test))]
static MOCK_OS: Mutex<Option<MockOsState>> = Mutex::new(None);

#[cfg(all(windows, test))]
fn with_mock_os<R>(f: impl FnOnce(&mut MockOsState) -> R) -> Option<R> {
    let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_mut().map(f)
}

#[cfg(windows)]
fn os_auto_capture() -> bool {
    #[cfg(test)]
    if with_mock_os(|_| ()).is_some() {
        return false;
    }
    true
}

#[cfg(windows)]
fn os_can_capture_window(hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
    #[cfg(test)]
    if let Some(ok) = with_mock_os(|mock| mock.can_capture_result) {
        return ok && !hwnd.is_null();
    }
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    // SAFETY: plain top-level, foreground, and minimized checks on `hwnd`.
    !hwnd.is_null()
        && unsafe {
            wm::GetParent(hwnd).is_null()
                && wm::GetForegroundWindow() == hwnd
                && wm::IsIconic(hwnd) == 0
        }
}

#[cfg(windows)]
fn os_set_capture_timer(hwnd: windows_sys::Win32::Foundation::HWND) {
    #[cfg(test)]
    if with_mock_os(|_| ()).is_some() {
        return;
    }
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    if hwnd.is_null() {
        return;
    }
    // SAFETY: arm refresh timer on top-level window.
    unsafe {
        if wm::GetParent(hwnd).is_null() {
            wm::SetTimer(hwnd, KBM_CAPTURE_TIMER, 250, None);
        }
    }
}

#[cfg(windows)]
fn os_kill_capture_timer(hwnd: windows_sys::Win32::Foundation::HWND) {
    #[cfg(test)]
    if with_mock_os(|_| ()).is_some() {
        return;
    }
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    if hwnd.is_null() {
        return;
    }
    // SAFETY: stop refresh timer on this window.
    unsafe {
        wm::KillTimer(hwnd, KBM_CAPTURE_TIMER);
    }
}

#[cfg(windows)]
fn os_register_raw_mouse(hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
    #[cfg(test)]
    if let Some((default_ok, hook)) = with_mock_os(|mock| {
        mock.ops.push(MockOsOp::RegisterRaw(hwnd as usize));
        (mock.register_result, mock.register_hook.clone())
    }) {
        return hook.map_or(default_ok, |f| f(hwnd as usize));
    }
    // When the dedicated `victory-rawinput` `HWND_MESSAGE` thread is active
    // (`RIDEV_INPUTSINK` + `foreground_is_ours()`), keep its process-wide
    // registration intact rather than overwriting it with a window-bound target.
    if super::fast_input() && ensure_raw_input_thread() {
        return true;
    }
    use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RegisterRawInputDevices};
    let rid = RAWINPUTDEVICE {
        usUsagePage: 0x01, // HID_USAGE_PAGE_GENERIC
        usUsage: 0x02,     // HID_USAGE_GENERIC_MOUSE
        dwFlags: 0,
        hwndTarget: hwnd,
    };
    // SAFETY: one device description of the size given.
    unsafe { RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) != 0 }
}

/// Centre pixel of the active picture rectangle inside a `(w, h)` client area.
fn picture_center_in_client(w: i32, h: i32, pic: [f32; 4]) -> (i32, i32) {
    if w <= 0 || h <= 0 {
        return (0, 0);
    }
    let (nx, ny) = if pic[2] > 0.0 && pic[3] > 0.0 {
        (pic[0] + pic[2] * 0.5, pic[1] + pic[3] * 0.5)
    } else {
        (0.5, 0.5)
    };
    let cx = (nx * w as f32).round() as i32;
    let cy = (ny * h as f32).round() as i32;
    (cx.clamp(0, w - 1), cy.clamp(0, h - 1))
}

/// Pins the OS cursor to a 1x1 clip at the active picture's centre while captured.
/// Full-client `ClipCursor` lets the pointer ride window edges and can stall
/// relative Raw Input deltas; a 1x1 centre-lock matches relative-mouse FPS games.
#[cfg(windows)]
fn clip_cursor_to_client_center(hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    in_clip_pixels(|| {
        let Some(clip) = centre_clip(hwnd) else {
            return false;
        };
        // SAFETY: plain calls with a local rectangle.
        unsafe {
            let _ = wm::SetCursorPos(clip.left, clip.top);
            wm::ClipCursor(&clip) != 0
        }
    })
}

/// `f`, which sets the cursor's clip or compares it, in the pixels of the screens
/// (`XIAOHU_CLIP_REAL_PIXELS`, on; `0`: as before, in what Windows makes of them for a
/// program that knows nothing of a screen's scaling). At 150 % those are divided by 1.5
/// and rounded, both when the clip is set and when it is read back, so the one pixel
/// that was read need not be the one that was set, and was taken for another program's
/// clip and set again at every look. At 100 % the two are the same.
#[cfg(windows)]
fn in_clip_pixels<T>(f: impl FnOnce() -> T) -> T {
    static REAL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let real = *REAL.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_CLIP_REAL_PIXELS", "VICTORY_CLIP_REAL_PIXELS").unwrap_or(true)
    });
    if real { xiaohu_gpu::with_per_monitor_dpi(f) } else { f() }
}

/// The 1x1 clip on screen at the picture's centre in the window's client
/// area, where a captured cursor is kept ([`clip_cursor_to_client_center`]);
/// `None` for an empty client area (a minimized window). Called [`in_clip_pixels`].
#[cfg(windows)]
fn centre_clip(
    hwnd: windows_sys::Win32::Foundation::HWND,
) -> Option<windows_sys::Win32::Foundation::RECT> {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    let mut area = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: local geometry queries on `hwnd`.
    unsafe {
        if wm::GetClientRect(hwnd, &mut area) == 0
            || ClientToScreen(hwnd, &mut origin) == 0
            || area.right <= 0
            || area.bottom <= 0
        {
            return None;
        }
    }
    let pic = xiaohu_gpu::present_picture_rect_norm();
    let (dx, dy) = picture_center_in_client(area.right, area.bottom, pic);
    let center = (origin.x + dx, origin.y + dy);
    Some(RECT {
        left: center.0,
        top: center.1,
        right: center.0 + 1,
        bottom: center.1 + 1,
    })
}

/// When the captured cursor's clip was last checked (us, `super::now`).
static CLIP_CHECKED_AT: AtomicU64 = AtomicU64::new(0);
/// How often [`keep_clipped`] checks the clip at most, unless forced.
const CLIP_CHECK_US: u64 = 50_000;

/// Whether a check of the clip is due at `now`, the last at `last` (us).
fn clip_check_due(now: u64, last: u64, force: bool) -> bool {
    force || now.saturating_sub(last) >= CLIP_CHECK_US
}

/// Puts the captured cursor's clip back if it is not the window's any more,
/// at most every [`CLIP_CHECK_US`] unless `force`, and only while the
/// window is in front. `set_capture` clips the cursor once (and the capture
/// timer every 250 ms), but Windows drops or replaces a clip whenever
/// another window takes the front even for a moment (a notification, an
/// overlay, a launcher) or the window moves or changes display. The hidden
/// cursor then went where the mouse took it, and clicks landed on the
/// windows behind the game.
#[cfg(windows)]
fn keep_clipped(hwnd: windows_sys::Win32::Foundation::HWND, force: bool) {
    if !CAPTURED.load(Ordering::Relaxed) {
        return;
    }
    let now = super::now();
    if !clip_check_due(now, CLIP_CHECKED_AT.load(Ordering::Relaxed), force) {
        return;
    }
    CLIP_CHECKED_AT.store(now, Ordering::Relaxed);
    if clip_strayed(hwnd) {
        let _ = os_clip_center(hwnd);
    }
}

/// Whether the window is in front and the cursor's clip is not its own.
#[cfg(windows)]
fn clip_strayed(hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
    #[cfg(test)]
    if let Some(strayed) = with_mock_os(|mock| mock.clip_strayed) {
        return strayed;
    }
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClipCursor, GetForegroundWindow};
    // SAFETY: a plain call.
    if unsafe { GetForegroundWindow() } != hwnd {
        return false;
    }
    in_clip_pixels(|| {
        let Some(want) = centre_clip(hwnd) else {
            return false;
        };
        let mut clip = RECT::default();
        // SAFETY: a local out value.
        let same = unsafe { GetClipCursor(&mut clip) } != 0
            && (clip.left, clip.top, clip.right, clip.bottom) == (want.left, want.top, want.right, want.bottom);
        !same
    })
}

/// When the raw-input thread last asked the window to let go for the map (us).
#[cfg(windows)]
static MAP_TAKEN_AT: AtomicU64 = AtomicU64::new(0);
/// `wparam` of the `WM_NULL` that asks the window to let the mouse go for the
/// open map.
#[cfg(windows)]
const MOUSE_TAKES_MAP: usize = 0x4D41_5054;
/// `wparam` of the `WM_NULL` that asks the window for the capture timer's look
/// now. No `WM_TIMER`: Windows gives a timer's own only when no input waits, by
/// which a click to the front is known to be over, and gives a posted one ahead
/// of the click. (Nor one with an `lparam` of its own, which is taken for the
/// address of a function to call.)
#[cfg(windows)]
const MOUSE_CLIP_LOOK: usize = 0x434C_4950;

/// One mouse packet on the raw-input thread, at `now` (us). With that thread
/// the title's window gets no `WM_INPUT`, so what the window's handler does
/// beside the motion starts here: the clip's check, and the hand moving the
/// mouse over an open map. The window itself is asked to act: the cursor's
/// count is its thread's, and it may be letting go at this moment.
#[cfg(windows)]
fn raw_mouse_packet(lparam: isize, now: u64) {
    handle_raw_input_lparam(lparam, true);
    let hwnd = capture_hwnd();
    if hwnd == 0 || !is_captured() || crate::settings::is_open() {
        return;
    }
    if clip_check_due(now, CLIP_CHECKED_AT.load(Ordering::Relaxed), false) {
        CLIP_CHECKED_AT.store(now, Ordering::Relaxed);
        if clip_strayed(hwnd as windows_sys::Win32::Foundation::HWND) {
            os_post_to_window(hwnd, WindowAsk::Clip);
        }
    }
    if is_map_open_fast()
        && !crate::mapmouse::wheel_only()
        && clip_check_due(now, MAP_TAKEN_AT.load(Ordering::Relaxed), false)
        && os_is_foreground(hwnd)
        && os_raw_mouse_delta(lparam)
            .is_some_and(|(dx, dy)| dx.unsigned_abs().saturating_add(dy.unsigned_abs()) >= 4)
    {
        MAP_TAKEN_AT.store(now, Ordering::Relaxed);
        note_kbm_activity();
        os_post_to_window(hwnd, WindowAsk::Map);
    }
}

/// What the raw-input thread asks of the window that holds the mouse.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowAsk {
    /// The capture timer's look, now: clip the cursor again, or let go.
    Clip,
    /// Let the mouse go for the open map.
    Map,
}

#[cfg(windows)]
fn os_post_to_window(hwnd: usize, ask: WindowAsk) {
    #[cfg(test)]
    if with_mock_os(|mock| mock.ops.push(MockOsOp::PostAsk(hwnd, ask))).is_some() {
        return;
    }
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_NULL};
    let wparam = match ask {
        WindowAsk::Clip => MOUSE_CLIP_LOOK,
        WindowAsk::Map => MOUSE_TAKES_MAP,
    };
    // SAFETY: messages without pointers to a window of ours; one that is gone
    // fails the call.
    unsafe {
        let _ = PostMessageW(hwnd as windows_sys::Win32::Foundation::HWND, WM_NULL, wparam, 0);
    }
}

#[cfg(windows)]
fn os_clip_center(hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
    #[cfg(test)]
    if with_mock_os(|mock| mock.ops.push(MockOsOp::ClipCenter(hwnd as usize))).is_some() {
        return true;
    }
    clip_cursor_to_client_center(hwnd)
}

#[cfg(windows)]
fn os_hide_cursor() {
    #[cfg(test)]
    if with_mock_os(|mock| {
        mock.ops.push(MockOsOp::HideCursor);
        let counts = mock
            .thread_cursor_counts
            .entry(std::thread::current().id())
            .or_insert((0, 0));
        counts.0 += 1;
    })
    .is_some()
    {
        return;
    }
    use windows_sys::Win32::UI::WindowsAndMessaging::ShowCursor;
    // SAFETY: per-thread Win32 cursor display count.
    unsafe {
        while ShowCursor(0) >= 0 {}
    }
}

#[cfg(windows)]
fn os_show_cursor() {
    #[cfg(test)]
    if with_mock_os(|mock| {
        mock.ops.push(MockOsOp::ShowCursor);
        let counts = mock
            .thread_cursor_counts
            .entry(std::thread::current().id())
            .or_insert((0, 0));
        counts.1 += 1;
    })
    .is_some()
    {
        return;
    }
    use windows_sys::Win32::UI::WindowsAndMessaging::ShowCursor;
    // SAFETY: per-thread Win32 cursor display count.
    unsafe {
        while ShowCursor(1) < 0 {}
    }
}

#[cfg(windows)]
fn os_unclip() {
    #[cfg(test)]
    if with_mock_os(|mock| mock.ops.push(MockOsOp::Unclip)).is_some() {
        return;
    }
    use windows_sys::Win32::UI::WindowsAndMessaging::ClipCursor;
    // SAFETY: null unclips the cursor.
    unsafe {
        ClipCursor(std::ptr::null());
    }
}

#[cfg(windows)]
fn os_post_cursor_sync(hwnd: usize) {
    if hwnd == 0 {
        return;
    }
    #[cfg(test)]
    if with_mock_os(|mock| mock.ops.push(MockOsOp::PostCursorSync(hwnd))).is_some() {
        return;
    }
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_NULL};
    // SAFETY: harmless wake-up message to trigger per-thread cursor reconciliation.
    unsafe {
        let _ = PostMessageW(hwnd as windows_sys::Win32::Foundation::HWND, WM_NULL, 0, 0);
    }
}

#[cfg(windows)]
fn os_raw_mouse_delta(lparam: isize) -> Option<(i32, i32)> {
    #[cfg(test)]
    if let Some(delta) = with_mock_os(|mock| mock.raw_mouse_delta) {
        return delta;
    }
    use windows_sys::Win32::UI::Input::{
        GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTHEADER, RID_INPUT, RIM_TYPEMOUSE,
    };
    let mut raw = std::mem::MaybeUninit::<RAWINPUT>::zeroed();
    let mut size = size_of::<RAWINPUT>() as u32;
    // SAFETY: valid `HRAWINPUT` from `WM_INPUT` and properly sized output struct.
    let got = unsafe {
        GetRawInputData(
            lparam as HRAWINPUT,
            RID_INPUT,
            raw.as_mut_ptr().cast(),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if got == u32::MAX {
        return None;
    }
    // SAFETY: `GetRawInputData` filled `raw`.
    let raw = unsafe { raw.assume_init() };
    if raw.header.dwType != RIM_TYPEMOUSE {
        return None;
    }
    // SAFETY: `dwType == RIM_TYPEMOUSE` selects the mouse union arm.
    let m = unsafe { raw.data.mouse };
    // Ignore absolute coordinates (tablets / remote desktop).
    if (m.usFlags & 1) != 0 {
        return None;
    }
    Some((m.lLastX, m.lLastY))
}

#[cfg(windows)]
fn is_map_open_fast() -> bool {
    let last = LAST_MAP_POLL_US.load(Ordering::Acquire);
    let fresh = last != 0 && super::now().saturating_sub(last) <= MAP_HINT_MAX_AGE_US;
    if is_captured()
        && !MAP_RELEASED.load(Ordering::Relaxed)
        && fresh
        && !MAP_OPEN_HINT.load(Ordering::Relaxed)
    {
        false
    } else {
        crate::mapmouse::is_map_active()
    }
}

#[cfg(windows)]
fn note_raw_mouse_motion(dx: i32, dy: i32) {
    if dx.unsigned_abs().saturating_add(dy.unsigned_abs()) >= 4 {
        note_kbm_activity();
    }
    if dx != 0 || dy != 0 {
        super::note_camera_motion();
        crate::vehicle::note_mouse_motion();
    }
}

#[cfg(windows)]
fn handle_raw_input_lparam(lparam: isize, check_foreground: bool) {
    if !mnk_enabled() || crate::settings::is_open() || is_map_open_fast() {
        return;
    }
    if check_foreground && !foreground_is_ours() {
        return;
    }
    if !foxhound_active() && !is_captured() {
        return;
    }
    let Some((dx, dy)) = os_raw_mouse_delta(lparam) else {
        return;
    };
    note_raw_mouse_motion(dx, dy);
    if foxhound_active() {
        super::fox_input::mouse_moved(dx, dy);
    } else {
        add_raw_motion(dx, dy);
    }
    if !RIGHT_STICK_MOUSE_ACTIVE.load(Ordering::Relaxed) {
        crate::mousehook::add_motion(dx, dy);
    }
}

#[cfg(windows)]
pub fn register_raw_mouse(hwnd: windows_sys::Win32::Foundation::HWND) {
    let _ = register_raw_mouse_if_unset(hwnd as usize);
}

#[cfg(windows)]
fn register_raw_mouse_if_unset(hwnd: usize) -> bool {
    register_raw_mouse_inner(hwnd, false)
}

#[cfg(windows)]
fn register_raw_mouse_for(hwnd: usize) -> bool {
    register_raw_mouse_inner(hwnd, true)
}

#[cfg(windows)]
fn register_raw_mouse_inner(hwnd: usize, force_retarget: bool) -> bool {
    if hwnd == 0 || !mnk_enabled() {
        return false;
    }
    if foxhound_active() {
        let _ = super::fox_input::current_controls();
    } else {
        let _ = load_config();
    }
    let raw_hwnd = hwnd as windows_sys::Win32::Foundation::HWND;
    let outcome = {
        let mut guard = RAW_INPUT_HWND.lock().unwrap_or_else(|e| e.into_inner());
        let current = *guard;
        if current == hwnd {
            return true;
        }
        if !needs_raw_input_registration(current, hwnd, force_retarget) {
            return false;
        }
        if os_register_raw_mouse(raw_hwnd) {
            *guard = hwnd;
            Ok(current)
        } else {
            Err(())
        }
    };
    match outcome {
        Ok(0) => {
            tracing::info!(
                hwnd = format_args!("{raw_hwnd:p}"),
                "mouse: Raw Input registered for KB+M camera control"
            );
            true
        }
        Ok(prev) => {
            tracing::info!(
                from = format_args!("{prev:#x}"),
                to = format_args!("{raw_hwnd:p}"),
                "mouse: Raw Input retargeted to foreground window"
            );
            true
        }
        Err(()) => {
            tracing::warn!(
                hwnd = format_args!("{raw_hwnd:p}"),
                "mouse: RegisterRawInputDevices failed"
            );
            false
        }
    }
}

#[cfg(windows)]
fn clear_raw_input_hwnd(hwnd: usize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let mut guard = RAW_INPUT_HWND.lock().unwrap_or_else(|e| e.into_inner());
    if *guard == hwnd {
        *guard = 0;
        true
    } else {
        false
    }
}

#[cfg(windows)]
pub(crate) fn on_window_created(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    if !mnk_enabled() {
        return;
    }
    // SAFETY: top-level title window just created on this thread.
    unsafe {
        if !wm::GetParent(hwnd).is_null() {
            return;
        }
        register_raw_mouse(hwnd);
        wm::SetTimer(hwnd, KBM_CAPTURE_TIMER, 250, None);
    }
    if !set_capture(hwnd, true) && capture_hwnd() == 0 && !foreground_is_ours() {
        // Started behind another window: its first click is one that brings it
        // to the front.
        front_wait_moves(FRONT_DONE, FRONT_AWAY);
    }
}

#[cfg(windows)]
pub(crate) fn on_alt_enter(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    if !mnk_enabled() {
        return;
    }
    // SAFETY: plain parent check on this window thread.
    if !unsafe { wm::GetParent(hwnd) }.is_null() {
        return;
    }
    let _ = set_capture(hwnd, true);
}

#[cfg(windows)]
fn release_capture_locked() {
    let hidden_here = thread_hidden_by_hwnd();
    let prev_hwnd = CAPTURE_HWND.swap(0, Ordering::AcqRel);
    let prev = CAPTURED.swap(false, Ordering::AcqRel);
    clear_key_latch();
    if prev {
        os_unclip();
        if hidden_here != 0 {
            show_cursor_on_this_thread();
        }
        if prev_hwnd != 0 && hidden_here != prev_hwnd {
            os_post_cursor_sync(prev_hwnd);
        }
        MOUSE_BUTTONS.store(0, Ordering::Relaxed);
        clear_motion();
        tracing::debug!("mouse: released");
    } else if hidden_here != 0 {
        show_cursor_on_this_thread();
    }
}

/// Acquires, transfers, or releases relative mouse capture for `hwnd`.
///
/// Returns `true` when `capture` is `true` and `hwnd` holds active mouse capture
/// (with Raw Input registered to `hwnd`), or `false` when releasing capture
/// (`capture == false`) or when capture acquisition fails (`hwnd` is null,
/// KB+M is disabled, window is not foreground/capturable, or
/// `RegisterRawInputDevices` / `ClipCursor` fails — leaving any existing
/// capture owner undisturbed).
#[cfg(windows)]
pub fn set_capture(hwnd: windows_sys::Win32::Foundation::HWND, capture: bool) -> bool {
    let target = hwnd as usize;
    if capture {
        if target == 0 {
            return false;
        }
        let want = should_capture_now() && os_can_capture_window(hwnd) && !waits_for_buttons_up();
        let _state_guard = CAPTURE_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if !want {
            let current_hwnd = CAPTURE_HWND.load(Ordering::Acquire);
            if current_hwnd != target {
                drop(_state_guard);
                reconcile_thread_cursor();
                return false;
            }
            release_capture_locked();
            return false;
        }
        if !register_raw_mouse_for(target) {
            return false;
        }
        let prev_hwnd = CAPTURE_HWND.load(Ordering::Acquire);
        let prev = CAPTURED.load(Ordering::Acquire);
        if (!prev || prev_hwnd != target) && !os_clip_center(hwnd) {
            return false;
        }
        let hidden_here = thread_hidden_by_hwnd();
        let prev_hwnd = CAPTURE_HWND.swap(target, Ordering::AcqRel);
        let prev = CAPTURED.swap(true, Ordering::AcqRel);
        if !prev {
            hide_cursor_on_this_thread(target);
            if prev_hwnd != 0 && prev_hwnd != target && hidden_here != prev_hwnd {
                os_post_cursor_sync(prev_hwnd);
            }
            tracing::debug!(
                hwnd = format_args!("{hwnd:p}"),
                "mouse: captured for camera look (centre-locked)"
            );
        } else if prev_hwnd != target {
            // Win32 ShowCursor maintains a per-thread display count: hide once on
            // this thread (or hand off ownership on the same thread without a second
            // hide) and post WM_NULL to prev_hwnd when it ran on another thread.
            hide_cursor_on_this_thread(target);
            if prev_hwnd != 0 && hidden_here != prev_hwnd {
                os_post_cursor_sync(prev_hwnd);
            }
            tracing::debug!(
                from = format_args!("{prev_hwnd:#x}"),
                to = format_args!("{hwnd:p}"),
                "mouse: capture transferred to foreground window"
            );
        } else {
            hide_cursor_on_this_thread(target);
        }
        FOCUS_RELEASED.store(false, Ordering::Relaxed);
        reset_retake_backoff();
        true
    } else {
        let _state_guard = CAPTURE_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let current_hwnd = CAPTURE_HWND.load(Ordering::Acquire);
        if target != 0 && current_hwnd != 0 && current_hwnd != target {
            drop(_state_guard);
            reconcile_thread_cursor();
            return false;
        }
        release_capture_locked();
        false
    }
}

/// What the open world map does with a window message: whether the mouse is
/// let go for it (and taken back once the map closes), and whether the
/// message goes to the map (`crate::mapmouse`) instead of the play handling.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MapRoute {
    let_go: bool,
    to_map: bool,
}

/// [`MapRoute`] of `message` while the map is open. With
/// `XIAOHU_MAP_MOUSE=wheel` (`wheel_only`) the mouse is never let go and the
/// map gets the wheel alone: moves, raw input and the buttons stay on the
/// captured path, as in play.
#[cfg(windows)]
fn map_route(wheel_only: bool, message: u32) -> MapRoute {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    if wheel_only {
        return MapRoute {
            let_go: false,
            to_map: message == wm::WM_MOUSEWHEEL,
        };
    }
    let to_map = matches!(
        message,
        wm::WM_MOUSEMOVE
            | wm::WM_LBUTTONDOWN
            | wm::WM_LBUTTONUP
            | wm::WM_RBUTTONDOWN
            | wm::WM_RBUTTONUP
            | wm::WM_MBUTTONDOWN
            | wm::WM_MBUTTONUP
            | wm::WM_XBUTTONDOWN
            | wm::WM_MOUSEWHEEL
    );
    // Only physical mouse activity lets go of the capture: any other window
    // message leaves a pad-driven map alone, so opening the map with a
    // controller never pops the OS cursor. Touching the mouse still takes
    // over at once (raw input releases it; the next move or click drives).
    MapRoute {
        let_go: to_map || message == wm::WM_INPUT,
        to_map,
    }
}

#[cfg(windows)]
fn reset_retake_backoff() {
    RETAKE_ATTEMPTS.store(0, Ordering::Relaxed);
    RETAKE_LAST_US.store(0, Ordering::Relaxed);
}

#[cfg(windows)]
fn retake_nudge_due(now_us: u64) -> bool {
    let attempts = RETAKE_ATTEMPTS.load(Ordering::Relaxed);
    if attempts >= RETAKE_MAX_ATTEMPTS {
        return false;
    }
    if attempts > 0 {
        let last = RETAKE_LAST_US.load(Ordering::Relaxed);
        if now_us.saturating_sub(last) < RETAKE_BACKOFF_US {
            return false;
        }
    }
    RETAKE_ATTEMPTS.store(attempts + 1, Ordering::Relaxed);
    RETAKE_LAST_US.store(now_us, Ordering::Relaxed);
    true
}

/// A let-go for the map, the F1/F10 menu or a focus loss was taken back only on
/// a mouse move (or click), which a pad player never makes: the pointer stayed
/// on screen. Called from each input poll; once the map / menu is shut or the
/// window is in front again it nudges the window (`WM_NULL`), whose handling
/// takes the mouse back. Retries back off after a failed retake and stop after
/// [`RETAKE_MAX_ATTEMPTS`] until a real event re-arms them.
#[cfg(windows)]
pub(super) fn retake_after_release() {
    retake_after_release_at(super::now());
}

#[cfg(windows)]
fn retake_after_release_at(now_us: u64) {
    let hwnd = raw_input_hwnd();
    if hwnd == 0 || !mnk_enabled() {
        reset_retake_backoff();
        return;
    }
    if crate::settings::is_open() {
        // Promote an F1/F10 press observed before the poll thread opened the
        // menu even when no window message arrives while the menu is open.
        let _ = MENU_CAPTURE.compare_exchange(
            MENU_CAP_F10_PENDING,
            MENU_CAP_OPEN,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
        reset_retake_backoff();
        return;
    }
    // (Acquire: with the time stored before it, not that of an older press.)
    if MENU_CAPTURE.load(Ordering::Acquire) == MENU_CAP_F10_PENDING
        && now_us.saturating_sub(MENU_PENDING_AT.load(Ordering::Relaxed)) >= MENU_PENDING_US
    {
        stop_waiting_for_menu();
    }
    let pending = MAP_RELEASED.load(Ordering::Relaxed)
        || MENU_CAPTURE.load(Ordering::Relaxed) == MENU_CAP_OPEN
        || FOCUS_RELEASED.load(Ordering::Relaxed);
    // Only while the window is in front: the handler's take-back needs it, so a
    // window behind another is not nudged once a poll until it comes back.
    if !pending || !os_is_foreground(hwnd) || crate::mapmouse::is_map_active() {
        reset_retake_backoff();
        return;
    }
    if !should_capture_when_mnk_enabled() || waits_for_buttons_up_at(now_us) {
        return;
    }
    if retake_nudge_due(now_us) {
        os_post_cursor_sync(hwnd);
    }
}

/// Before a focus loss lets the mouse go: whether it was held (or only let go
/// for the map / menu), so it is taken back once the window is in front again.
#[cfg(windows)]
fn note_focus_release(target: usize) {
    FRONT_WAIT.store(FRONT_AWAY, Ordering::Relaxed);
    reset_retake_backoff();
    if owns_capture(target)
        || MAP_RELEASED.load(Ordering::Relaxed)
        || MENU_CAPTURE.load(Ordering::Relaxed) != MENU_CAP_IDLE
    {
        FOCUS_RELEASED.store(true, Ordering::Relaxed);
    }
}

#[cfg(windows)]
fn os_is_foreground(hwnd: usize) -> bool {
    #[cfg(test)]
    if let Some(fg) = with_mock_os(|mock| mock.foreground) {
        return fg == hwnd;
    }
    // SAFETY: `GetForegroundWindow` takes no arguments and the returned HWND is
    // compared solely as an address without dereferencing.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as usize == hwnd }
}

#[cfg(windows)]
fn should_hide_pad_cursor(message: u32, lparam: isize, foreground: bool) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    message == wm::WM_SETCURSOR && foreground && (lparam as u16) == wm::HTCLIENT as u16
}

/// Presenter-window callback adapter for [`xiaohu_gpu::on_presenter_message`].
///
/// The host presenter window (`xiaohu-gpu`) has no title WndProc behind it —
/// returning `false` falls straight through to `DefWindowProcW`, matching both
/// [`WindowAction::PassThrough`] and [`WindowAction::DefProc`].
#[cfg(windows)]
pub fn handle_presenter_message(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> bool {
    if crate::modules::front::message(hwnd, message, wparam) {
        return true;
    }
    matches!(
        handle_window_message(hwnd, message, wparam, lparam),
        WindowAction::Handled(_)
    )
}

#[cfg(windows)]
fn release_focus(hwnd: windows_sys::Win32::Foundation::HWND) {
    let target = hwnd as usize;
    if owns_window_focus(capture_hwnd(), raw_input_hwnd(), target) {
        reset_analog_trigger_levels();
        note_focus_release(target);
        MAP_RELEASED.store(false, Ordering::Relaxed);
        MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
        crate::mapmouse::on_focus_lost();
        clear_key_latch();
        let _ = set_capture(hwnd, false);
    }
}

#[cfg(windows)]
pub(crate) fn handle_window_message(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
) -> WindowAction {
    use xiaohu_core::mod_api::{INPUT, Input};
    if INPUT.active() && matches!(message, 0x0007 | 0x0008 | 0x00ff | 0x0100..=0x0109 | 0x0200..=0x020e | 0x02a3) {
        let event = Input { kind: 1, message, hwnd: hwnd as usize, wparam, lparam, pad: std::ptr::null() };
        let key = match message {
            wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN | wm::WM_KEYUP | wm::WM_SYSKEYUP if wparam < 256 => {
                let side = match wparam {
                    0x10 => if (lparam >> 16) & 255 == 0x36 { 0xa1 } else { 0xa0 },
                    0x11 => if lparam & (1 << 24) != 0 { 0xa3 } else { 0xa2 },
                    0x12 => if lparam & (1 << 24) != 0 { 0xa5 } else { 0xa4 },
                    key => key,
                };
                Some((side as u8, matches!(message, wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN)))
            }
            _ => None,
        };
        let consumed = INPUT.dispatch_key(&event, key);
        if message == wm::WM_KILLFOCUS { super::clear_mod_keys(); }
        if consumed {
            if message == wm::WM_KILLFOCUS { release_focus(hwnd); }
            return if message == wm::WM_INPUT { WindowAction::DefProc } else { WindowAction::Handled(0) };
        }
    }
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;

    super::host::keyboard_message(message, wparam, lparam);
    if matches!(message, wm::WM_SETFOCUS | wm::WM_INPUTLANGCHANGE) {
        follow_layout();
    }
    reconcile_thread_cursor();

    let target = hwnd as usize;
    let cleared_raw_target = if matches!(message, wm::WM_DESTROY | wm::WM_NCDESTROY) {
        clear_raw_input_hwnd(target)
    } else {
        false
    };

    // Clear analog levels for the owning window even when KB+M was disabled
    // before its focus or teardown message arrived.
    let loses_owning_focus = match message {
        wm::WM_KILLFOCUS => owns_window_focus(capture_hwnd(), raw_input_hwnd(), target),
        wm::WM_ACTIVATE if (wparam & 0xFFFF) == 0 => {
            owns_window_focus(capture_hwnd(), raw_input_hwnd(), target)
        }
        wm::WM_DESTROY | wm::WM_NCDESTROY => {
            let cap = capture_hwnd();
            target != 0
                && if cap != 0 {
                    cap == target
                } else {
                    cleared_raw_target || owns_window_focus(0, raw_input_hwnd(), target)
                }
        }
        _ => false,
    };
    if loses_owning_focus {
        reset_analog_trigger_levels();
    }

    if !mnk_enabled() {
        if owns_capture(target) {
            FOCUS_RELEASED.store(false, Ordering::Relaxed);
            MAP_RELEASED.store(false, Ordering::Relaxed);
            MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
            let _ = set_capture(hwnd, false);
        }
        // The wheel scrolls the open settings menu with a pad too.
        if message == wm::WM_MOUSEWHEEL && crate::settings::is_open() {
            menu_wheel_message(wparam);
            return WindowAction::Handled(0);
        }
        if !crate::settings::is_open()
            && !xiaohu_gpu::pipeline::holding_input()
            && matches!(
                message,
                wm::WM_LBUTTONDOWN
                    | wm::WM_LBUTTONDBLCLK
                    | wm::WM_RBUTTONDOWN
                    | wm::WM_RBUTTONDBLCLK
                    | wm::WM_MBUTTONDOWN
                    | wm::WM_MBUTTONDBLCLK
                    | wm::WM_XBUTTONDOWN
                    | wm::WM_XBUTTONDBLCLK
                    | wm::WM_MOUSEWHEEL
            )
        {
            super::note_input(super::LastInput::KeyboardMouse);
        }
        // SAFETY: plain foreground check on the window thread.
        let foreground = !hwnd.is_null() && unsafe { wm::GetForegroundWindow() == hwnd };
        if should_hide_pad_cursor(message, lparam, foreground) {
            // SAFETY: window thread cursor update; null hides cursor over client area.
            unsafe { wm::SetCursor(std::ptr::null_mut()) };
            return WindowAction::Handled(1);
        }
        return WindowAction::PassThrough;
    }

    handle_mnk_window_message(hwnd, message, wparam, lparam, cleared_raw_target)
}

#[cfg(windows)]
fn handle_mnk_window_message(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    cleared_raw_target: bool,
) -> WindowAction {
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;

    let target = hwnd as usize;
    if target != 0
        && !matches!(message, wm::WM_INPUT | wm::WM_DESTROY | wm::WM_NCDESTROY)
        && raw_input_hwnd() == 0
    {
        let _ = register_raw_mouse_if_unset(target);
    }
    if matches!(
        message,
        wm::WM_LBUTTONUP
            | wm::WM_RBUTTONUP
            | wm::WM_MBUTTONUP
            | wm::WM_XBUTTONUP
            | wm::WM_NCLBUTTONUP
            | wm::WM_NCRBUTTONUP
            | wm::WM_NCMBUTTONUP
            | wm::WM_NCXBUTTONUP
    ) {
        // The click that brought the window to the front is read to its end.
        front_wait_moves(FRONT_CLICK, FRONT_BUTTONS);
    }

    let timer = message == wm::WM_TIMER && wparam == KBM_CAPTURE_TIMER;
    if timer || (message == wm::WM_NULL && wparam == MOUSE_CLIP_LOOK) {
        // The title bar keeps the end of a click on it to itself. Windows
        // gives a timer's message only when no input waits to be read.
        if timer
            && FRONT_WAIT.load(Ordering::Relaxed) & FRONT_KIND == FRONT_CLICK
            && !os_main_button_down()
        {
            front_wait_moves(FRONT_CLICK, FRONT_BUTTONS);
        }
        if !crate::settings::is_open()
            && MENU_CAPTURE.load(Ordering::Relaxed) == MENU_CAP_OPEN
            && owns_window_focus(capture_hwnd(), raw_input_hwnd(), target)
        {
            MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
        }
        if owns_capture(target) {
            if should_capture_now() && os_can_capture_window(hwnd) {
                let _ = os_clip_center(hwnd);
            } else {
                let _ = set_capture(hwnd, false);
            }
        } else {
            let _ = set_capture(hwnd, true);
        }
        return WindowAction::Handled(0);
    }

    // SAFETY: plain foreground check on the window thread.
    if message == wm::WM_SETCURSOR
        && (lparam as u16) == wm::HTCLIENT as u16
        && !hwnd.is_null()
        && unsafe { wm::GetForegroundWindow() } == hwnd
    {
        let hide = should_capture_now();
        // SAFETY: window thread cursor update; null hides cursor, IDC_ARROW restores it.
        unsafe {
            wm::SetCursor(if hide {
                std::ptr::null_mut()
            } else {
                wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_ARROW)
            });
        }
        return WindowAction::Handled(1);
    }

    match message {
        wm::WM_DESTROY | wm::WM_NCDESTROY => {
            os_kill_capture_timer(hwnd);
            let cap = capture_hwnd();
            let owns_focus = if cap != 0 {
                cap == target
            } else {
                cleared_raw_target || owns_window_focus(0, raw_input_hwnd(), target)
            };
            if target != 0 && owns_focus {
                FOCUS_RELEASED.store(false, Ordering::Relaxed);
                MAP_RELEASED.store(false, Ordering::Relaxed);
                MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
                crate::mapmouse::on_focus_lost();
                clear_key_latch();
                let _ = set_capture(hwnd, false);
            }
            return WindowAction::PassThrough;
        }
        wm::WM_KILLFOCUS => {
            release_focus(hwnd);
            return WindowAction::PassThrough;
        }
        wm::WM_ACTIVATE => {
            let active = (wparam & 0xFFFF) != 0;
            if active {
                reset_retake_backoff();
                if target != 0 {
                    let _ = register_raw_mouse_for(target);
                }
                os_set_capture_timer(hwnd);
                let by_click =
                    (wparam & 0xFFFF) == wm::WA_CLICKACTIVE as usize && click_to_front();
                FRONT_WAIT.store(
                    if by_click { FRONT_CLICK } else { FRONT_BUTTONS },
                    Ordering::Relaxed,
                );
                if by_click {
                    // The window reads the click only after this message: a
                    // mouse taken before it is let go again, and the poll
                    // thread has it taken back once the click is over.
                    if owns_capture(target) {
                        let _ = set_capture(hwnd, false);
                    }
                    FOCUS_RELEASED.store(true, Ordering::Relaxed);
                } else if owns_capture(target) {
                    let _ = os_clip_center(hwnd);
                } else if os_auto_capture() {
                    let _ = set_capture(hwnd, true);
                }
            } else {
                os_kill_capture_timer(hwnd);
                if owns_window_focus(capture_hwnd(), raw_input_hwnd(), target) {
                    note_focus_release(target);
                    MAP_RELEASED.store(false, Ordering::Relaxed);
                    MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
                    crate::mapmouse::on_focus_lost();
                    clear_key_latch();
                    let _ = set_capture(hwnd, false);
                }
            }
            return WindowAction::PassThrough;
        }
        wm::WM_SETFOCUS => {
            reset_retake_backoff();
            // Back from another window of this thread, without `WM_ACTIVATE`.
            front_wait_moves(FRONT_AWAY, FRONT_BUTTONS);
            if target != 0 {
                let _ = register_raw_mouse_for(target);
            }
            if owns_capture(target) {
                let _ = os_clip_center(hwnd);
            } else if os_auto_capture() {
                let _ = set_capture(hwnd, true);
            }
            return WindowAction::PassThrough;
        }
        wm::WM_MOVE | wm::WM_SIZE => {
            if owns_capture(target) {
                let _ = os_clip_center(hwnd);
            } else if os_auto_capture() {
                let _ = set_capture(hwnd, true);
            }
            return WindowAction::PassThrough;
        }
        wm::WM_WINDOWPOSCHANGED | wm::WM_DISPLAYCHANGE => {
            if owns_capture(target) {
                keep_clipped(hwnd, true);
            }
            return WindowAction::PassThrough;
        }
        _ => {}
    }

    // While F1 -> Controls is capturing a live key/mouse rebind, catch mouse buttons.
    if REBIND_CAPTURING.load(Ordering::Relaxed) {
        match message {
            wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK => {
                REBIND_MOUSE_VK.store(VK_LBUTTON, Ordering::Relaxed);
                return WindowAction::Handled(0);
            }
            wm::WM_RBUTTONDOWN | wm::WM_RBUTTONDBLCLK => {
                REBIND_MOUSE_VK.store(VK_RBUTTON, Ordering::Relaxed);
                return WindowAction::Handled(0);
            }
            wm::WM_MBUTTONDOWN | wm::WM_MBUTTONDBLCLK => {
                REBIND_MOUSE_VK.store(VK_MBUTTON, Ordering::Relaxed);
                return WindowAction::Handled(0);
            }
            wm::WM_XBUTTONDOWN | wm::WM_XBUTTONDBLCLK => {
                let hi = (wparam >> 16) as u16;
                if hi & 1 != 0 {
                    REBIND_MOUSE_VK.store(VK_XBUTTON1, Ordering::Relaxed);
                    return WindowAction::Handled(0);
                } else if hi & 2 != 0 {
                    REBIND_MOUSE_VK.store(VK_XBUTTON2, Ordering::Relaxed);
                    return WindowAction::Handled(0);
                }
            }
            _ => {}
        }
    }

    // Release mouse capture cleanly whenever the overlay settings menu is open,
    // and track the open/close handoff so capture restores cleanly on close.
    let menu_open = crate::settings::is_open();
    if menu_open {
        clear_key_latch();
        reset_retake_backoff();
        if owns_capture(target) {
            let _ = set_capture(hwnd, false);
            MENU_CAPTURE.store(MENU_CAP_OPEN, Ordering::Relaxed);
        } else if MENU_CAPTURE.load(Ordering::Relaxed) == MENU_CAP_F10_PENDING
            && owns_window_focus(capture_hwnd(), raw_input_hwnd(), target)
        {
            MENU_CAPTURE.store(MENU_CAP_OPEN, Ordering::Relaxed);
        }
        // The wheel scrolls the menu, and only the menu (`take_menu_wheel_steps`).
        if message == wm::WM_MOUSEWHEEL {
            menu_wheel_message(wparam);
            return WindowAction::Handled(0);
        }
        menu_pointer_message(hwnd, message, wparam, lparam);
        return WindowAction::PassThrough;
    }

    if !xiaohu_gpu::pipeline::holding_input()
        && matches!(
            message,
            wm::WM_LBUTTONDOWN
                | wm::WM_LBUTTONDBLCLK
                | wm::WM_RBUTTONDOWN
                | wm::WM_RBUTTONDBLCLK
                | wm::WM_MBUTTONDOWN
                | wm::WM_MBUTTONDBLCLK
                | wm::WM_XBUTTONDOWN
                | wm::WM_XBUTTONDBLCLK
                | wm::WM_MOUSEWHEEL
        )
    {
        super::note_input(super::LastInput::KeyboardMouse);
    }

    // World map (`crate::mapmouse`): release cursor while map is open and let
    // `mapmouse` drive waypoint clicks, panning, and zoom; re-capture on close.
    let map_generation = if message == wm::WM_INPUT && !is_map_open_fast() {
        None
    } else {
        crate::mapmouse::active_input_generation()
    };
    if let Some(generation) = map_generation {
        if message == wm::WM_NULL && wparam == MOUSE_TAKES_MAP {
            if owns_capture(target) {
                let _ = set_capture(hwnd, false);
                MAP_RELEASED.store(true, Ordering::Relaxed);
            }
            return WindowAction::PassThrough;
        }
        let pad_active = pad_last_active();
        let route = map_route(crate::mapmouse::wheel_only(), message);
        if route.let_go && owns_capture(target) && !pad_active {
            let _ = set_capture(hwnd, false);
            MAP_RELEASED.store(true, Ordering::Relaxed);
        }
        if pad_active && owns_capture(target) {
            if message == wm::WM_INPUT {
                if os_raw_mouse_delta(lparam).is_some_and(|(dx, dy)| {
                    dx.unsigned_abs().saturating_add(dy.unsigned_abs()) >= 4
                }) {
                    note_kbm_activity();
                    let _ = set_capture(hwnd, false);
                    MAP_RELEASED.store(true, Ordering::Relaxed);
                }
                return WindowAction::PassThrough;
            }
            if matches!(message, wm::WM_LBUTTONDOWN | wm::WM_RBUTTONDOWN | wm::WM_MBUTTONDOWN) {
                // Reveal the cursor before forwarding a click whose position was hidden.
                note_kbm_activity();
                let _ = set_capture(hwnd, false);
                MAP_RELEASED.store(true, Ordering::Relaxed);
                return WindowAction::PassThrough;
            }
            if matches!(message, wm::WM_XBUTTONDOWN | wm::WM_MOUSEWHEEL) {
                note_kbm_activity();
                let _ = set_capture(hwnd, false);
                MAP_RELEASED.store(true, Ordering::Relaxed);
                if route.to_map {
                    let _ = crate::mapmouse::on_message(generation, hwnd, message, wparam, lparam);
                }
                return WindowAction::PassThrough;
            }
        }
        if route.to_map && owns_window_focus(capture_hwnd(), raw_input_hwnd(), target) {
            if crate::mapmouse::on_message(generation, hwnd, message, wparam, lparam) {
                note_kbm_activity();
                if pad_active && owns_capture(target) {
                    let _ = set_capture(hwnd, false);
                    MAP_RELEASED.store(true, Ordering::Relaxed);
                }
            }
            return WindowAction::PassThrough;
        }
        if route.let_go {
            if matches!(message, wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN) {
                maybe_latch_keydown(wparam, lparam, target);
            }
            return WindowAction::PassThrough;
        }
    } else if (MAP_RELEASED.load(Ordering::Relaxed)
        || MENU_CAPTURE.load(Ordering::Relaxed) == MENU_CAP_OPEN
        || (FOCUS_RELEASED.load(Ordering::Relaxed) && os_is_foreground(target)))
        && matches!(message, wm::WM_MOUSEMOVE | wm::WM_INPUT | wm::WM_NULL)
        && (message == wm::WM_NULL
            || !pad_last_active()
            || (message == wm::WM_MOUSEMOVE && uncaptured_mouse_moved(lparam) && {
                note_kbm_activity();
                true
            }))
        && owns_window_focus(capture_hwnd(), raw_input_hwnd(), target)
        && set_capture(hwnd, true)
    {
        MAP_RELEASED.store(false, Ordering::Relaxed);
        MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
        FOCUS_RELEASED.store(false, Ordering::Relaxed);
    }

    match message {
        wm::WM_MOUSEMOVE => {
            reset_retake_backoff();
            if !owns_capture(target) && os_auto_capture() {
                let _ = set_capture(hwnd, true);
            }
            if !owns_capture(target)
                && os_auto_capture()
                && yield_log_due(&LAST_YIELD_LOG_US, MouseLookYield::Uncaptured, super::now())
            {
                tracing::info!(
                    reason = MouseLookYield::Uncaptured.as_str(),
                    manual_uncaptured = MANUAL_UNCAPTURED.load(Ordering::Relaxed),
                    map_released = MAP_RELEASED.load(Ordering::Relaxed),
                    focus_released = FOCUS_RELEASED.load(Ordering::Relaxed),
                    pad_last_active = pad_last_active(),
                    "mouse look yielded"
                );
            }
            WindowAction::DefProc
        }
        wm::WM_LBUTTONDOWN | wm::WM_LBUTTONDBLCLK => {
            if !owns_capture(target) {
                MANUAL_UNCAPTURED.store(false, Ordering::Relaxed);
                stop_waiting_for_menu();
                if set_capture(hwnd, true) {
                    note_kbm_activity();
                    MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
                    MAP_RELEASED.store(false, Ordering::Relaxed);
                    return WindowAction::Handled(0);
                }
                return WindowAction::DefProc;
            }
            note_kbm_activity();
            MOUSE_BUTTONS.fetch_or(MB_LEFT, Ordering::Relaxed);
            WindowAction::DefProc
        }
        wm::WM_LBUTTONUP => {
            if !is_captured() || owns_capture(target) {
                MOUSE_BUTTONS.fetch_and(!MB_LEFT, Ordering::Relaxed);
            }
            WindowAction::DefProc
        }
        wm::WM_RBUTTONDOWN | wm::WM_RBUTTONDBLCLK => {
            if owns_capture(target) {
                note_kbm_activity();
                MOUSE_BUTTONS.fetch_or(MB_RIGHT, Ordering::Relaxed);
            }
            WindowAction::DefProc
        }
        wm::WM_RBUTTONUP => {
            if !is_captured() || owns_capture(target) {
                MOUSE_BUTTONS.fetch_and(!MB_RIGHT, Ordering::Relaxed);
            }
            WindowAction::DefProc
        }
        wm::WM_MBUTTONDOWN | wm::WM_MBUTTONDBLCLK => {
            if owns_capture(target) {
                note_kbm_activity();
                MOUSE_BUTTONS.fetch_or(MB_MIDDLE, Ordering::Relaxed);
            }
            WindowAction::DefProc
        }
        wm::WM_MBUTTONUP => {
            if !is_captured() || owns_capture(target) {
                MOUSE_BUTTONS.fetch_and(!MB_MIDDLE, Ordering::Relaxed);
            }
            WindowAction::DefProc
        }
        wm::WM_XBUTTONDOWN | wm::WM_XBUTTONDBLCLK => {
            let hi = (wparam >> 16) as u16;
            if owns_capture(target) {
                note_kbm_activity();
                if hi & 1 != 0 {
                    MOUSE_BUTTONS.fetch_or(MB_X1, Ordering::Relaxed);
                }
                if hi & 2 != 0 {
                    MOUSE_BUTTONS.fetch_or(MB_X2, Ordering::Relaxed);
                }
            }
            WindowAction::DefProc
        }
        wm::WM_XBUTTONUP => {
            let hi = (wparam >> 16) as u16;
            if !is_captured() || owns_capture(target) {
                if hi & 1 != 0 {
                    MOUSE_BUTTONS.fetch_and(!MB_X1, Ordering::Relaxed);
                }
                if hi & 2 != 0 {
                    MOUSE_BUTTONS.fetch_and(!MB_X2, Ordering::Relaxed);
                }
            }
            WindowAction::DefProc
        }
        wm::WM_MOUSEWHEEL => {
            if owns_capture(target) {
                note_kbm_activity();
            }
            if !foxhound_active() && owns_capture(target) {
                let delta = ((wparam >> 16) as u16) as i16;
                let signed = if WHEEL_INVERT.load(Ordering::Relaxed) {
                    -i32::from(delta)
                } else {
                    i32::from(delta)
                };
                WHEEL_ACCUM.fetch_add(signed, Ordering::Relaxed);
            }
            WindowAction::DefProc
        }
        wm::WM_MOUSEHWHEEL => WindowAction::DefProc,
        wm::WM_INPUT => {
            if owns_capture(target) {
                keep_clipped(hwnd, false);
            }
            if owns_capture(target)
                || (foxhound_active()
                    && !is_captured()
                    && owns_window_focus(capture_hwnd(), raw_input_hwnd(), target))
            {
                handle_raw_input_lparam(lparam, false);
            }
            WindowAction::DefProc
        }
        wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN => {
            let is_repeat = (lparam & (1 << 30)) != 0;
            if wparam == 0x70 /* VK_F1 */ || wparam == 0x79 /* VK_F10 */ {
                clear_key_latch();
                // A press the menu has already closed on, or a key held down,
                // opens no menu.
                let spent = late_menu_key()
                    && (is_repeat || crate::settings::is_swallowed_vk(wparam as u8));
                if owns_capture(target) && !menu_open && !spent {
                    let _ = set_capture(hwnd, false);
                    MENU_PENDING_AT.store(super::now(), Ordering::Relaxed);
                    MENU_CAPTURE.store(MENU_CAP_F10_PENDING, Ordering::Release);
                }
                return WindowAction::DefProc;
            } else if message == wm::WM_KEYDOWN
                && !is_repeat
                && !menu_open
                && !REBIND_CAPTURING.load(Ordering::Relaxed)
            {
                if wparam == 0x74 /* VK_F5 */
                    && !foxhound_active()
                    && crate::vehicle::keyboard_driving()
                {
                    let next = !FORCE_ON_FOOT_MODE.fetch_xor(true, Ordering::SeqCst);
                    tracing::info!(active = next, "mouse: force on-foot mode toggled (F5)");
                    return WindowAction::Handled(0);
                } else if wparam == 0x75 /* VK_F6 */ {
                    if is_captured() {
                        if owns_capture(target) {
                            MAP_RELEASED.store(false, Ordering::Relaxed);
                            FOCUS_RELEASED.store(false, Ordering::Relaxed);
                            MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
                            reset_retake_backoff();
                            MANUAL_UNCAPTURED.store(true, Ordering::Relaxed);
                            let _ = set_capture(hwnd, false);
                            tracing::info!(captured = false, "mouse: cursor capture toggled (F6)");
                            return WindowAction::Handled(0);
                        }
                    } else {
                        MANUAL_UNCAPTURED.store(false, Ordering::Relaxed);
                        reset_retake_backoff();
                        stop_waiting_for_menu();
                        if set_capture(hwnd, true) {
                            MAP_RELEASED.store(false, Ordering::Relaxed);
                            MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
                            tracing::info!(captured = true, "mouse: cursor capture toggled (F6)");
                            return WindowAction::Handled(0);
                        }
                    }
                } else if wparam == 0x7A /* VK_F11 */ {
                    toggle_analog_triggers();
                    return WindowAction::Handled(0);
                } else if wparam == 0x77 /* VK_F8 */
                    && crate::vehicle::auto_center_hook_active()
                    && !f8_used_by_passrec()
                    && !super::hook_keys::theirs()
                {
                    let next = crate::vehicle::cycle_auto_center();
                    if !foxhound_active() {
                        mutate_and_save_soon(|s| put_vehicle_auto_center(s, next));
                    }
                    return WindowAction::Handled(0);
                } else if !foxhound_active() && owns_capture(target) {
                    if wparam == 0xDB /* '[' */ {
                        let next = adjust_sensitivity(1.0 / 1.15);
                        tracing::info!(sensitivity = next, "mouse sensitivity decreased ([)");
                        return WindowAction::Handled(0);
                    } else if wparam == 0xDD /* ']' */ {
                        let next = adjust_sensitivity(1.15);
                        tracing::info!(sensitivity = next, "mouse sensitivity increased (])");
                        return WindowAction::Handled(0);
                    }
                }
            }
            if !menu_open {
                maybe_latch_keydown(wparam, lparam, target);
            }
            WindowAction::DefProc
        }
        wm::WM_KEYUP
        | wm::WM_CHAR
        | wm::WM_DEADCHAR
        | wm::WM_SYSKEYUP
        | wm::WM_SYSCHAR
        | wm::WM_SYSDEADCHAR => WindowAction::DefProc,
        _ => WindowAction::PassThrough,
    }
}

#[cfg(windows)]
fn f8_used_by_passrec() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        xiaohu_gpu::passrec::on()
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        false
    }
}

struct LookFilter {
    vx: f32,
    vy: f32,
    last: Option<Instant>,
    last_motion: Option<Instant>,
}

static LOOK_FILTER: Mutex<LookFilter> = Mutex::new(LookFilter {
    vx: 0.0,
    vy: 0.0,
    last: None,
    last_motion: None,
});

/// Converts raw mouse counts into a responsive right-stick vector using the
/// velocity-filtered radial deadzone-clear curve (`0.24 + 0.76 * len.min(1.0)`).
fn smooth_mouse_stick(
    dx: f32,
    dy: f32,
    sens: f32,
    use_bindings_scale: bool,
    invert_y: bool,
) -> (f32, f32) {
    let now = Instant::now();
    let (vx, vy) = {
        let mut f = LOOK_FILTER.lock().unwrap_or_else(|e| e.into_inner());
        let dt = f
            .last
            .replace(now)
            .map(|t| now.duration_since(t).as_secs_f32())
            .unwrap_or(0.004)
            .clamp(0.001, 0.05);
        if dx != 0.0 || dy != 0.0 {
            f.last_motion = Some(now);
        }
        if f.last_motion
            .is_none_or(|t| now.duration_since(t).as_millis() >= 40)
        {
            f.vx = 0.0;
            f.vy = 0.0;
            return (0.0, 0.0);
        }
        let weight = 1.0 - (-dt / 0.020).exp();
        let scale = if use_bindings_scale {
            sens * 0.008 / dt
        } else {
            sens * 0.00125 / dt
        };
        let y_sign = if invert_y { 1.0 } else { -1.0 };
        let target_x = dx * scale;
        let target_y = dy * y_sign * scale;
        f.vx += weight * (target_x - f.vx);
        f.vy += weight * (target_y - f.vy);
        (f.vx, f.vy)
    };

    let length = vx.hypot(vy);
    if length <= 0.001 {
        return (0.0, 0.0);
    }
    let gain = (0.24 + 0.76 * length.min(1.0)) / length;
    ((vx * gain).clamp(-1.0, 1.0), (vy * gain).clamp(-1.0, 1.0))
}

#[derive(Clone, Copy, Debug)]
struct EmaLookParams {
    sens: f32,
    floor: f32,
    alpha: f32,
    invert_y: bool,
}

static EMA_LOOK_STATE: Mutex<(f32, f32)> = Mutex::new((0.0, 0.0));

/// Per-poll exponential-smoothing right-stick curve with a per-axis deadzone
/// floor (used by the Suggested preset when emulated stick look is active).
fn ema_mouse_stick_step(state: &mut (f32, f32), dx: f32, dy: f32, p: EmaLookParams) -> (f32, f32) {
    let alpha = p.alpha.clamp(0.05, 1.0);
    let floor = p.floor.clamp(0.0, 0.95);
    let sens = p.sens.max(0.0);
    let y_sign = if p.invert_y { 1.0 } else { -1.0 };
    let wanted_x = dx * sens;
    let wanted_y = dy * sens * y_sign;
    state.0 = state.0 * (1.0 - alpha) + wanted_x * alpha;
    state.1 = state.1 * (1.0 - alpha) + wanted_y * alpha;
    let shape = |v: f32| {
        if v.abs() < 0.01 {
            0.0
        } else {
            (v.signum() * (floor + (1.0 - floor) * v.abs().min(1.0))).clamp(-1.0, 1.0)
        }
    };
    (shape(state.0), shape(state.1))
}

fn mouse_stick_for_mode(
    dx: f32,
    dy: f32,
    sens: f32,
    use_bindings_scale: bool,
    invert_y: bool,
) -> (f32, f32) {
    match MouseLookMode::from_u8(MOUSE_LOOK_MODE.load(Ordering::Relaxed)) {
        MouseLookMode::Default => smooth_mouse_stick(dx, dy, sens, use_bindings_scale, invert_y),
        MouseLookMode::Ema => {
            let stick_sens = match MOUSE_STICK_SENS_BITS.load(Ordering::Relaxed) {
                0 => DEFAULT_EMA_STICK_SENS,
                bits => f32::from_bits(bits).clamp(0.005, 1.0),
            };
            let floor = f32::from_bits(MOUSE_STICK_FLOOR_BITS.load(Ordering::Relaxed));
            let alpha = match MOUSE_STICK_EMA_BITS.load(Ordering::Relaxed) {
                0 => DEFAULT_EMA_STICK_ALPHA,
                bits => f32::from_bits(bits).clamp(0.05, 1.0),
            };
            let eff_sens = if use_bindings_scale {
                stick_sens * (sens * BINDINGS_TO_CAMERA_SCALE).clamp(MIN_SENS, MAX_SENS)
            } else {
                stick_sens * sens
            };
            let mut state = EMA_LOOK_STATE.lock().unwrap_or_else(|e| e.into_inner());
            ema_mouse_stick_step(
                &mut state,
                dx,
                dy,
                EmaLookParams {
                    sens: eff_sens,
                    floor,
                    alpha,
                    invert_y,
                },
            )
        }
    }
}

const RADIAL_WHEEL_DEADZONE: f32 = 0.28;
const RADIAL_WHEEL_MIN_SNAP: f32 = 0.90;
const RADIAL_WHEEL_PHASE_US: u64 = 45_000;
const RADIAL_WHEEL_NOTCH_CAP: i32 = 6;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RadialWheelPhase {
    #[default]
    Idle,
    PreRelease { rt: bool, start_us: u64 },
    Pulse { rt: bool, start_us: u64 },
    Gap { rt: bool, start_us: u64 },
}

#[derive(Clone, Copy, Debug, Default)]
struct RadialWheelState {
    active: bool,
    cx: f32,
    cy: f32,
    wheel_rem: i32,
    scroll_steps: i32,
    phase: RadialWheelPhase,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct RadialWheelOut {
    right_x: f32,
    right_y: f32,
    lt_override: Option<f32>,
    rt_override: Option<f32>,
}

static RADIAL_WHEEL: Mutex<RadialWheelState> = Mutex::new(RadialWheelState {
    active: false,
    cx: 0.0,
    cy: 0.0,
    wheel_rem: 0,
    scroll_steps: 0,
    phase: RadialWheelPhase::Idle,
});

fn radial_trigger_override(rt: bool, val: f32) -> (Option<f32>, Option<f32>) {
    if rt {
        (None, Some(val))
    } else {
        (Some(val), None)
    }
}

/// Advances the persistent radial-wheel virtual cursor and optional
/// scroll-wheel LT/RT variant-cycling pulses.
#[allow(clippy::too_many_arguments)]
fn step_radial_wheel(
    state: &mut RadialWheelState,
    open: bool,
    dx: f32,
    dy: f32,
    wheel_delta: i32,
    wheel_sens: f32,
    scroll_cycles_triggers: bool,
    now_us: u64,
    base_lt: f32,
    base_rt: f32,
) -> RadialWheelOut {
    if !open {
        *state = RadialWheelState::default();
        return RadialWheelOut::default();
    }
    let (rx, ry) = if !state.active {
        state.active = true;
        state.cx = 0.0;
        state.cy = 0.0;
        (0.0, 0.0)
    } else {
        let sens = wheel_sens.clamp(0.0005, 0.1);
        state.cx += dx * sens;
        state.cy -= dy * sens;
        let r = state.cx.hypot(state.cy);
        if r > 1.0 {
            state.cx /= r;
            state.cy /= r;
        }
        let r = state.cx.hypot(state.cy);
        if r < RADIAL_WHEEL_DEADZONE {
            (0.0, 0.0)
        } else {
            let out = r.clamp(RADIAL_WHEEL_MIN_SNAP, 1.0);
            (state.cx / r * out, state.cy / r * out)
        }
    };

    if scroll_cycles_triggers && wheel_delta != 0 {
        state.wheel_rem = state.wheel_rem.saturating_add(wheel_delta);
        let notches = state.wheel_rem / 120;
        if notches != 0 {
            state.wheel_rem %= 120;
            state.scroll_steps =
                (state.scroll_steps + notches).clamp(-RADIAL_WHEEL_NOTCH_CAP, RADIAL_WHEEL_NOTCH_CAP);
        }
    }

    if !scroll_cycles_triggers {
        state.wheel_rem = 0;
        state.scroll_steps = 0;
        state.phase = RadialWheelPhase::Idle;
        return RadialWheelOut {
            right_x: rx,
            right_y: ry,
            lt_override: None,
            rt_override: None,
        };
    }

    let begin_notch = |rt: bool, already_zero: bool| -> (RadialWheelPhase, (Option<f32>, Option<f32>)) {
        let held = if already_zero {
            false
        } else if rt {
            base_rt >= 0.5
        } else {
            base_lt >= 0.5
        };
        if held {
            (
                RadialWheelPhase::PreRelease { rt, start_us: now_us },
                radial_trigger_override(rt, 0.0),
            )
        } else {
            (
                RadialWheelPhase::Pulse { rt, start_us: now_us },
                radial_trigger_override(rt, 1.0),
            )
        }
    };

    let (lt_override, rt_override) = match state.phase {
        RadialWheelPhase::Idle => {
            if state.scroll_steps != 0 {
                let rt = state.scroll_steps < 0;
                state.scroll_steps += if rt { 1 } else { -1 };
                let (next_phase, ov) = begin_notch(rt, false);
                state.phase = next_phase;
                ov
            } else {
                (None, None)
            }
        }
        RadialWheelPhase::PreRelease { rt, start_us } => {
            if now_us.saturating_sub(start_us) >= RADIAL_WHEEL_PHASE_US {
                state.phase = RadialWheelPhase::Pulse { rt, start_us: now_us };
                radial_trigger_override(rt, 1.0)
            } else {
                radial_trigger_override(rt, 0.0)
            }
        }
        RadialWheelPhase::Pulse { rt, start_us } => {
            if now_us.saturating_sub(start_us) >= RADIAL_WHEEL_PHASE_US {
                state.phase = RadialWheelPhase::Gap { rt, start_us: now_us };
                radial_trigger_override(rt, 0.0)
            } else {
                radial_trigger_override(rt, 1.0)
            }
        }
        RadialWheelPhase::Gap { rt, start_us } => {
            if now_us.saturating_sub(start_us) >= RADIAL_WHEEL_PHASE_US {
                if state.scroll_steps != 0 {
                    let next_rt = state.scroll_steps < 0;
                    state.scroll_steps += if next_rt { 1 } else { -1 };
                    let (next_phase, ov) = begin_notch(next_rt, next_rt == rt);
                    state.phase = next_phase;
                    ov
                } else {
                    state.phase = RadialWheelPhase::Idle;
                    (None, None)
                }
            } else {
                radial_trigger_override(rt, 0.0)
            }
        }
    };

    RadialWheelOut {
        right_x: rx,
        right_y: ry,
        lt_override,
        rt_override,
    }
}

/// Scales keyboard-driven left stick deflection while on the map or in menus.
fn scale_menu_stick(x: f32, y: f32, scale: f32, in_menu_or_map: bool) -> (f32, f32) {
    if !in_menu_or_map || scale >= 1.0 {
        return (x, y);
    }
    let f = if scale.is_finite() {
        scale.clamp(0.1, 1.0)
    } else {
        1.0
    };
    (x * f, y * f)
}

fn normalize_unit_circle(x: f32, y: f32) -> (f32, f32) {
    let len = x.hypot(y);
    if len > 1.0 { (x / len, y / len) } else { (x, y) }
}

/// On foot and unarmed, LMB also presses X (melee) when `lmb_melee` is on.
fn apply_lmb_melee(
    on_foot: bool,
    wheel_open: bool,
    mb: u32,
    enabled: bool,
    unarmed: Option<bool>,
    buttons: &mut u32,
) {
    if enabled && on_foot && !wheel_open && mb & MB_LEFT != 0 && unarmed == Some(true) {
        *buttons |= X;
    }
}

/// The left stick shortened to `scale` (its direction kept) while walking.
fn walk_stick(x: f32, y: f32, scale: f32) -> (f32, f32) {
    let len = x.hypot(y);
    if len <= 0.001 {
        return (x, y);
    }
    (x / len * scale, y / len * scale)
}

fn lb_key_held(cfg: &Bindings, keys: &[KeyState], mb: u32) -> bool {
    cfg.buttons
        .iter()
        .any(|&(vk, bit)| bit == LEFT_SHOULDER && input_held(keys, mb, vk))
}

/// Whether keyboard driving overrides stay active (driver or boat-driver seat, outside pause/shop menus).
fn driving_active(
    keyboard_driving: bool,
    seat: crate::vehicle::Seat,
    hud_menu: crate::mousehook::HudMenuState,
) -> bool {
    keyboard_driving
        && !hud_menu.blocks_vehicle_overrides()
        && matches!(
            seat,
            crate::vehicle::Seat::Driver | crate::vehicle::Seat::BoatDriver
        )
}

/// Tracks how the current hold of the driving radio key (`Q` -> D-pad Left) began:
/// `Radio` when `Q` is pressed without `LB` held while driving (keeping D-pad Left
/// latched across subsequent `Tab` (`LB`) presses until `Q` is released), or
/// `TabFirst` when `LB` is already held (or driving overrides yield), preventing a
/// momentary `LB` release mid-hold from re-arming `Radio`.
fn advance_radio_latch(
    state: &mut RadioLatchState,
    driving: bool,
    radio_held: bool,
    lb_held: bool,
) -> bool {
    if !radio_held {
        *state = RadioLatchState::Idle;
        return false;
    }
    if !driving {
        *state = RadioLatchState::TabFirst;
        return false;
    }
    if *state == RadioLatchState::Idle {
        *state = if lb_held {
            RadioLatchState::TabFirst
        } else {
            RadioLatchState::Radio
        };
    }
    *state == RadioLatchState::Radio
}

fn eval_buttons(
    cfg: &Bindings,
    keys: &[KeyState],
    mb: u32,
    seat: Seat,
    cinematic: bool,
    direct_active: bool,
) -> u32 {
    eval_buttons_with_wheel(cfg, keys, mb, seat, cinematic, direct_active, false)
}

fn eval_buttons_with_wheel(
    cfg: &Bindings,
    keys: &[KeyState],
    mb: u32,
    seat: Seat,
    cinematic: bool,
    direct_active: bool,
    wheel_open: bool,
) -> u32 {
    // Land vehicles (`Seat::Driver`) and boats (`Seat::BoatDriver`) both drive
    // with the keyboard (Shift / Ctrl lean or trim, horn / radio / headlights).
    let driving = matches!(seat, Seat::Driver | Seat::BoatDriver);
    eval_buttons_latched(
        cfg,
        keys,
        mb,
        seat,
        driving,
        cinematic,
        direct_active,
        wheel_open,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn eval_buttons_latched(
    cfg: &Bindings,
    keys: &[KeyState],
    mb: u32,
    seat: Seat,
    driving: bool,
    cinematic: bool,
    direct_active: bool,
    wheel_open: bool,
    radio_latched: bool,
) -> u32 {
    let mouse_claimed_static = |vk: u8| {
        cfg.buttons.iter().any(|&(k, _)| k == vk)
            || cfg.focus_vks.contains(&vk)
            || (direct_active && cfg.right_stick_mouse_vk == vk)
            || cfg.left_trigger_vks.contains(&vk)
            || cfg.right_trigger_vks.contains(&vk)
            || is_move_vk(cfg, vk)
            || cfg.walk_vks.contains(&vk)
            || cfg.soft_trigger_vks.contains(&vk)
            || cfg.left_drag_vks.contains(&vk)
            || cfg.right_drag_vks.contains(&vk)
            || [
                &cfg.right_stick_up,
                &cfg.right_stick_down,
                &cfg.right_stick_left,
                &cfg.right_stick_right,
            ]
            .iter()
            .any(|vks| vks.contains(&vk))
    };
    let implicit_x1_wheel = !cfg.explicit_mouse_binds
        && (mb & MB_X1 != 0)
        && !mouse_claimed_static(VK_XBUTTON1)
        && !(driving && seat == Seat::Driver && !cinematic && cfg.handbrake_vk == VK_XBUTTON1)
        && !(driving
            && (cfg.horn_vks.contains(&VK_XBUTTON1)
                || cfg.radio_vks.contains(&VK_XBUTTON1)
                || cfg.headlights_vks.contains(&VK_XBUTTON1)));
    // While the weapon / radio wheel is open (either HUD visible or LB held,
    // including modify mode after releasing Tab), yield vehicle driving
    // remaps so Shift (A: change ammo / modify / quick use), Ctrl (LS),
    // Space (X: suppressor / stow), and shoulder/face keys all work in a car.
    // Exception: when the radio key was pressed before LB (`radio_latched`),
    // keep D-pad Left latched so `Q` -> `Tab` in the radio wheel keeps stepping
    // stations.
    let wheel_held = wheel_open || implicit_x1_wheel || lb_key_held(cfg, keys, mb);
    let in_vehicle = driving && !wheel_held;
    let radio_active = in_vehicle || (driving && radio_latched);
    let lean_key = |vk: u8| matches!(vk, 0x10 | 0x11 | 0xA0..=0xA3);
    let lean_active = in_vehicle && !cinematic;
    // Boats keep Space bound to jump even while steering.
    let handbrake_active = seat == Seat::Driver && lean_active && cfg.handbrake_vk != 0;
    let mut buttons = cfg
        .buttons
        .iter()
        .filter(|&&(vk, _)| {
            !(lean_active && lean_key(vk))
                && !(handbrake_active && vk == cfg.handbrake_vk)
                && !(in_vehicle
                    && (cfg.horn_vks.contains(&vk) || cfg.headlights_vks.contains(&vk)))
                && !(radio_active && cfg.radio_vks.contains(&vk))
                && input_held(keys, mb, vk)
        })
        .fold(0u32, |all, &(_, bit)| all | bit);

    if in_vehicle {
        if any_input_held(keys, mb, &cfg.horn_vks) {
            buttons |= LEFT_STICK;
        }
        if any_input_held(keys, mb, &cfg.headlights_vks) {
            buttons |= cfg.pad_layout.headlights_button();
        }
    }
    // D-pad Left is radio on foot and the indicator / vehicle menu at the wheel.
    if radio_active && any_input_held(keys, mb, &cfg.radio_vks) {
        buttons |= LEFT;
    }
    if handbrake_active && input_held(keys, mb, cfg.handbrake_vk) {
        buttons |= A;
    }
    if any_input_held(keys, mb, &cfg.focus_vks) {
        buttons |= LEFT_STICK | RIGHT_STICK;
    }

    if !cfg.explicit_mouse_binds {
        let mouse_claimed = |vk: u8| {
            mouse_claimed_static(vk)
                || (handbrake_active && cfg.handbrake_vk == vk)
                || (in_vehicle
                    && (cfg.horn_vks.contains(&vk) || cfg.headlights_vks.contains(&vk)))
                || (radio_active && cfg.radio_vks.contains(&vk))
        };
        if mb & MB_MIDDLE != 0 && !mouse_claimed(VK_MBUTTON) {
            buttons |= RIGHT_STICK;
        }
        if mb & MB_X1 != 0 && !mouse_claimed(VK_XBUTTON1) {
            buttons |= LEFT_SHOULDER;
        }
        if mb & MB_X2 != 0 && !mouse_claimed(VK_XBUTTON2) {
            buttons |= RIGHT_SHOULDER;
        }
    }
    buttons
}

/// Whether the handbrake key is down as the handbrake, at the wheel with the gameplay camera and no
/// radial wheel open (where [`eval_buttons_latched`] sends A for it).
fn handbrake_held(
    cfg: &Bindings,
    keys: &[KeyState],
    mb: u32,
    seat: Seat,
    wheel_open: bool,
    lb_held: bool,
) -> bool {
    seat == Seat::Driver
        && !wheel_open
        && !lb_held
        && cfg.handbrake_vk != 0
        && input_held(keys, mb, cfg.handbrake_vk)
}

/// A press of the handbrake key: what the prompts on the screen asked for when it began
/// (`super::prompted`). So a held handbrake does not answer one that comes later, and an answer
/// that is to be held is not cut off when its prompt changes.
struct HandbrakePress {
    held: AtomicBool,
    asked: AtomicU32,
}

static HANDBRAKE_PRESS: HandbrakePress = HandbrakePress::new();

impl HandbrakePress {
    const fn new() -> Self {
        Self { held: AtomicBool::new(false), asked: AtomicU32::new(0) }
    }

    fn asked_at_its_beginning(&self, held: bool, asked_now: u32) -> u32 {
        let was_held = self.held.swap(held, Ordering::Relaxed);
        if !held {
            return 0;
        }
        if !was_held {
            self.asked.store(asked_now, Ordering::Relaxed);
        }
        self.asked.load(Ordering::Relaxed)
    }
}

/// `buttons` with the handbrake key's on-foot button where a prompt `asked` for it. The handbrake
/// (A) stays with it, but where the prompts ask for A as well: the key is to answer the one it
/// names, not both. (An A of another key stays.)
fn answer_prompt(cfg: &Bindings, keys: &[KeyState], mb: u32, asked: u32, buttons: u32) -> u32 {
    let on_foot = cfg
        .buttons
        .iter()
        .filter(|&&(vk, _)| vk == cfg.handbrake_vk)
        .fold(0, |all, &(_, bit)| all | bit);
    let answer = asked & on_foot;
    if answer == 0 {
        return buttons;
    }
    let other_a = || {
        cfg.buttons
            .iter()
            .any(|&(vk, bit)| bit == A && vk != cfg.handbrake_vk && input_held(keys, mb, vk))
    };
    let kept = if asked & A != 0 && !other_a() { buttons & !A } else { buttons };
    kept | answer
}

#[allow(clippy::too_many_arguments)]
fn apply_driving_overrides(
    cfg: &Bindings,
    keys: &[KeyState],
    mb: u32,
    radial_wheel_active: bool,
    cinematic: bool,
    driving_rmb_lb: bool,
    buttons: &mut u32,
    left_trigger: &mut f32,
    right_trigger: &mut f32,
    left_y: &mut f32,
) {
    let on = |vk: u8| -> f32 { if key_held(keys, vk) { 1.0 } else { 0.0 } };
    let on_any = |vks: &[u8]| held_f32(keys, mb, vks);
    let on_any_key = |vks: &[u8]| -> f32 {
        if vks.iter().any(|&vk| !is_mouse_vk(vk) && key_held(keys, vk)) {
            1.0
        } else {
            0.0
        }
    };
    // While the radial wheel is open, leave the on-foot LT / RT triggers
    // (RMB / LMB) intact for the wheel without letting W / S latch the
    // triggers or LMB / RMB fire RB / LB.
    if !radial_wheel_active {
        if cinematic {
            *left_trigger = (*left_trigger).max(on_any(&cfg.move_down));
            *right_trigger = (*right_trigger).max(on_any(&cfg.move_up));
        } else {
            *left_trigger = on_any_key(&cfg.left_trigger_vks).max(on_any(&cfg.move_down));
            *right_trigger = on_any_key(&cfg.right_trigger_vks).max(on_any(&cfg.move_up));
            if (mb & MB_LEFT) != 0 {
                *buttons |= RIGHT_SHOULDER;
            }
            if driving_rmb_lb && (mb & MB_RIGHT) != 0 {
                *buttons |= LEFT_SHOULDER;
            }
        }
    }
    // With the gameplay camera Shift / Ctrl lean, and W / S, being gas / brake,
    // leave the stick; with the wheel open neither moves it, as Shift / Ctrl
    // press their bindings there (`eval_buttons_with_wheel`). In a non-gameplay
    // camera the move keys keep the left stick (menu up / down).
    if !cinematic {
        *left_y = if radial_wheel_active {
            0.0
        } else {
            on(0x10) - on(0x11)
        };
    }
}

/// The game's stick dead zone, cleared radially for the puzzle drag (as the
/// mouse-look curve does) so a small drag already registers its direction.
const DRAG_DEAD_ZONE: f32 = 0.24;
/// Drags shorter than this (stick units) stay centered.
const DRAG_REST: f32 = 0.02;
const DEFAULT_DRAG_RANGE: f32 = 400.0;

/// `stick_drag_range` / `XIAOHU_STICK_DRAG_RANGE`: mouse counts from the center
/// to a full stick (400 by default: about half an inch at 800 DPI).
static DRAG_RANGE_BITS: AtomicU32 = AtomicU32::new(0);
/// `flight_mouse` / `XIAOHU_FLIGHT_MOUSE` (off by default): in the pilot's seat
/// (with flight keys bound) the mouse flies (pitch / roll on the left stick)
/// instead of turning the camera.
static FLIGHT_MOUSE: AtomicBool = AtomicBool::new(false);
/// `wheel_radial_panels` / `XIAOHU_WHEEL_RADIAL_PANELS` (off by default): when
/// enabled, scrolling the mouse wheel while the radial wheel is open steps
/// panels (LB / RB) instead of sending D-pad Left / Right (or LT/RT variant
/// cycling in `wheel_mode = radial`).
static WHEEL_RADIAL_PANELS: AtomicBool = AtomicBool::new(false);
/// `menu_scroll` / `XIAOHU_MENU_SCROLL` (on by default): while a vertical
/// shop/bar/purchase list menu is open (never during weapon/radio wheel, phone,
/// map, binoculars, or active gameplay), scrolling the mouse wheel up/down
/// pulses D-pad Up/Down one notch per step.
static MENU_SCROLL: AtomicBool = AtomicBool::new(true);
/// `pool_controls` / `XIAOHU_POOL_CONTROLS` (on by default): while the pool
/// minigame's cue-aiming context (`INPUT_MINIGAME_POOL_ADJUST_AIM_LR`) is
/// active, route mouse movement and A/D / Left-Right arrows to `right_x` so
/// keyboard and mouse adjust the pool cue smoothly.
static POOL_CONTROLS: AtomicBool = AtomicBool::new(true);

const MENU_WHEEL_PHASE_US: u64 = 40_000;
const MENU_WHEEL_NOTCH_CAP: i32 = 6;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ListMenuWheelPhase {
    #[default]
    Idle,
    Pulse { up: bool, start_us: u64 },
    Gap { up: bool, start_us: u64 },
}

#[derive(Clone, Copy, Debug, Default)]
struct ListMenuWheelState {
    wheel_rem: i32,
    scroll_steps: i32,
    phase: ListMenuWheelPhase,
}

static LIST_MENU_WHEEL: Mutex<ListMenuWheelState> = Mutex::new(ListMenuWheelState {
    wheel_rem: 0,
    scroll_steps: 0,
    phase: ListMenuWheelPhase::Idle,
});

/// Steps the notched D-pad Up/Down pulse queue for vertical shop/bar purchase
/// lists. Each 120-unit wheel notch emits a clean 40 ms pulse followed by a
/// 40 ms release gap so fast scrolling steps one item per notch; reversing
/// scroll direction cancels queued steps in the old direction immediately.
fn step_menu_wheel(state: &mut ListMenuWheelState, open: bool, wheel_delta: i32, now_us: u64) -> u32 {
    if !open {
        *state = ListMenuWheelState::default();
        return 0;
    }
    if wheel_delta != 0 {
        state.wheel_rem = state.wheel_rem.saturating_add(wheel_delta);
        let notches = state.wheel_rem / 120;
        if notches != 0 {
            state.wheel_rem %= 120;
            if (state.scroll_steps > 0 && notches < 0) || (state.scroll_steps < 0 && notches > 0) {
                state.scroll_steps = 0;
            }
            state.scroll_steps =
                (state.scroll_steps + notches).clamp(-MENU_WHEEL_NOTCH_CAP, MENU_WHEEL_NOTCH_CAP);
        }
    }

    match state.phase {
        ListMenuWheelPhase::Idle => {
            if state.scroll_steps != 0 {
                let up = state.scroll_steps > 0;
                state.scroll_steps += if up { -1 } else { 1 };
                state.phase = ListMenuWheelPhase::Pulse { up, start_us: now_us };
                if up { UP } else { DOWN }
            } else {
                0
            }
        }
        ListMenuWheelPhase::Pulse { up, start_us } => {
            if now_us.saturating_sub(start_us) >= MENU_WHEEL_PHASE_US {
                state.phase = ListMenuWheelPhase::Gap { up, start_us: now_us };
                0
            } else if up {
                UP
            } else {
                DOWN
            }
        }
        ListMenuWheelPhase::Gap { start_us, .. } => {
            if now_us.saturating_sub(start_us) >= MENU_WHEEL_PHASE_US {
                if state.scroll_steps != 0 {
                    let next_up = state.scroll_steps > 0;
                    state.scroll_steps += if next_up { -1 } else { 1 };
                    state.phase = ListMenuWheelPhase::Pulse { up: next_up, start_us: now_us };
                    if next_up { UP } else { DOWN }
                } else {
                    state.phase = ListMenuWheelPhase::Idle;
                    0
                }
            } else {
                0
            }
        }
    }
}

/// While the pool minigame's cue-aiming context (`INPUT_MINIGAME_POOL_ADJUST_AIM_LR`,
/// bound to Right Stick X) is active, routes keyboard aiming (`A`/`D` when LT is
/// not held for cue-ball spin, plus Left/Right arrow keys always) into `right_x`
/// without clashing with W/S cue stroke (`left_y`) or LT+WASD spin (`left_x`).
#[allow(clippy::too_many_arguments)]
fn apply_pool_aim_inputs(
    pool_aim: bool,
    left_trigger: f32,
    keys: &[KeyState],
    mb: u32,
    cfg: &Bindings,
    left_x: &mut f32,
    right_x: &mut f32,
    buttons: &mut u32,
) {
    if !pool_aim {
        return;
    }
    let arrow_left = key_held(keys, 0x25);
    let arrow_right = key_held(keys, 0x27);
    let arrow_x = (if arrow_right { 1.0 } else { 0.0 }) - (if arrow_left { 1.0 } else { 0.0 });
    if arrow_x != 0.0 {
        *right_x = stronger(arrow_x, *right_x);
    }
    if arrow_left
        && !cfg
            .buttons
            .iter()
            .any(|&(vk, bit)| bit == LEFT && vk != 0x25 && input_held(keys, mb, vk))
    {
        *buttons &= !LEFT;
    }
    if arrow_right
        && !cfg
            .buttons
            .iter()
            .any(|&(vk, bit)| bit == RIGHT && vk != 0x27 && input_held(keys, mb, vk))
    {
        *buttons &= !RIGHT;
    }
    if left_trigger <= 0.5 {
        let wasd_x = held_f32(keys, mb, &cfg.move_right) - held_f32(keys, mb, &cfg.move_left);
        if wasd_x != 0.0 {
            *right_x = stronger(wasd_x, *right_x);
            *left_x = 0.0;
        }
    }
}

/// Where the puzzle drag has put each stick (raw, before the dead-zone clear),
/// and whether the right drag is the one pressed last.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct DragSticks {
    left: Option<(f32, f32)>,
    right: Option<(f32, f32)>,
    right_newest: bool,
}

static DRAG: Mutex<DragSticks> = Mutex::new(DragSticks {
    left: None,
    right: None,
    right_newest: false,
});

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct SteerState {
    raw: f32,
    last_us: u64,
}

static STEER: Mutex<SteerState> = Mutex::new(SteerState { raw: 0.0, last_us: 0 });

/// Parses `smooth_steering` / `XIAOHU_SMOOTH_STEERING`:
/// blank values explicitly disable (`None`), switch words (trimmed, any case; matched by
/// `xiaohu_core::switch::match_word`: `0`/`off`/`false`/`no` -> `None`; `1`/`on`/`true`/`yes`
/// -> default `120 ms`), and any
/// other finite number `> 0.0` clamps to `30..=500 ms`. Quoted values are not unquoted.
fn parse_smooth_steering_ms(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    match xiaohu_core::switch::match_word(trimmed, &["1", "on", "true", "yes", "0", "off", "false", "no"]) {
        Some("0" | "off" | "false" | "no") => None,
        Some(_) => Some(DEFAULT_STEERING_RAMP_MS),
        None => trimmed
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v.clamp(MIN_STEERING_RAMP_MS, MAX_STEERING_RAMP_MS)),
    }
}

fn smooth_steering_ms() -> Option<f32> {
    match SMOOTH_STEERING_MS_BITS.load(Ordering::Acquire) {
        0 => None,
        bits => Some(f32::from_bits(bits)),
    }
}

fn set_smooth_steering_ms(ms: Option<f32>) {
    let mut s = STEER.lock().unwrap_or_else(|e| e.into_inner());
    SMOOTH_STEERING_MS_BITS.store(ms.map_or(0, f32::to_bits), Ordering::Release);
    if ms.is_none() {
        *s = SteerState::default();
    }
}

fn poll_smooth_steering_with_hook(
    left_x: f32,
    now_us: impl FnOnce() -> u64,
    driving: bool,
    wheel_open: bool,
    map_open: bool,
    left_drag_active: bool,
    after_outer_read: impl FnOnce(),
) -> f32 {
    if smooth_steering_ms().is_none() {
        return left_x;
    }
    after_outer_read();
    let mut s = STEER.lock().unwrap_or_else(|e| e.into_inner());
    // Re-check under STEER so a concurrent disable cannot be repopulated by an in-flight poll.
    let Some(ramp_ms) = smooth_steering_ms() else {
        *s = SteerState::default();
        return left_x;
    };
    apply_smooth_steering_gate(&mut s, left_x, now_us(), ramp_ms, driving, wheel_open, map_open, left_drag_active)
}

fn apply_smooth_steering_gate(
    state: &mut SteerState,
    left_x: f32,
    now_us: u64,
    ramp_ms: f32,
    driving: bool,
    wheel_open: bool,
    map_open: bool,
    left_drag_active: bool,
) -> f32 {
    if driving && !wheel_open && !map_open && !left_drag_active {
        step_smooth_steering(state, left_x, now_us, ramp_ms)
    } else {
        *state = SteerState::default();
        left_x
    }
}

/// First-order exponential steering filter for keyboard driving (`Seat::Driver`):
/// smooth attack ramp (tau = `ramp_ms`), faster self-centering on release,
/// natural fast zero-cross on counter-steer, and dead-zone lift (`DRAG_DEAD_ZONE`).
fn step_smooth_steering(state: &mut SteerState, target: f32, now_us: u64, ramp_ms: f32) -> f32 {
    let target = target.clamp(-1.0, 1.0);
    let dt_s = if state.last_us == 0 || now_us.saturating_sub(state.last_us) > STEER_GAP_RESET_US {
        state.raw = 0.0;
        if target == 0.0 { 0.0 } else { STEER_FIRST_TICK_S }
    } else {
        (now_us.saturating_sub(state.last_us) as f32) * 1e-6
    };
    state.last_us = now_us;

    if dt_s > 0.0 {
        let base_tau_s = (ramp_ms.clamp(MIN_STEERING_RAMP_MS, MAX_STEERING_RAMP_MS)) * 1e-3;
        let tau_s = if target == 0.0 {
            base_tau_s * STEER_RELEASE_SCALE
        } else {
            base_tau_s
        };
        let alpha = 1.0 - (-dt_s / tau_s).exp();
        state.raw = (state.raw + (target - state.raw) * alpha).clamp(-1.0, 1.0);
        if target == 0.0 && state.raw.abs() < STEER_REST {
            state.raw = 0.0;
        }
    }

    let mag = state.raw.abs();
    if mag < STEER_REST {
        0.0
    } else {
        state.raw.signum() * (DRAG_DEAD_ZONE + (1.0 - DRAG_DEAD_ZONE) * mag.min(1.0))
    }
}

/// The stick's place after `dx`, `dy` mouse counts: `range` counts make a
/// full stick, mouse up is stick up (unless `invert_y`), and it stays inside
/// the unit circle, so circling the mouse turns the stick round its rim.
fn drag_step(pos: (f32, f32), dx: f32, dy: f32, range: f32, invert_y: bool) -> (f32, f32) {
    let y_sign = if invert_y { 1.0 } else { -1.0 };
    normalize_unit_circle(pos.0 + dx / range, pos.1 + dy * y_sign / range)
}

/// The stick a drag place gives the game: centered while short, else its
/// direction kept and its length lifted past the dead zone.
fn drag_output(pos: (f32, f32)) -> (f32, f32) {
    let len = pos.0.hypot(pos.1);
    if len < DRAG_REST {
        return (0.0, 0.0);
    }
    let out = DRAG_DEAD_ZONE + (1.0 - DRAG_DEAD_ZONE) * len.min(1.0);
    (pos.0 / len * out, pos.1 / len * out)
}

/// Advances one stick's drag: held, it starts at the center and follows the
/// mouse; released, it is gone (the stick recenters).
fn advance_drag(slot: &mut Option<(f32, f32)>, held: bool, dx: f32, dy: f32, range: f32, invert_y: bool) -> Option<(f32, f32)> {
    if !held {
        *slot = None;
        return None;
    }
    let pos = drag_step(slot.unwrap_or((0.0, 0.0)), dx, dy, range, invert_y);
    *slot = Some(pos);
    Some(drag_output(pos))
}

/// Advances both drags. With both held, the mouse moves only the one pressed
/// last and the other stays where it was left, so a two-stick puzzle
/// (hotwiring: each stick held at its own spot) can be set one stick at a time.
fn advance_drags(
    d: &mut DragSticks,
    left_held: bool,
    right_held: bool,
    dx: f32,
    dy: f32,
    range: f32,
    invert_y: bool,
) -> (Option<(f32, f32)>, Option<(f32, f32)>) {
    if right_held && d.right.is_none() {
        d.right_newest = true;
    }
    if left_held && d.left.is_none() {
        d.right_newest = false;
    }
    let both = left_held && right_held;
    let (left_moves, right_moves) = (!both || !d.right_newest, !both || d.right_newest);
    let delta = |moves: bool| if moves { (dx, dy) } else { (0.0, 0.0) };
    let (ldx, ldy) = delta(left_moves);
    let (rdx, rdy) = delta(right_moves);
    (
        advance_drag(&mut d.left, left_held, ldx, ldy, range, invert_y),
        advance_drag(&mut d.right, right_held, rdx, rdy, range, invert_y),
    )
}

/// Positional unit-disc mouse selector for the radial weapon / equipment / radio
/// wheel (`hud_quick_select`, #3172). Unlike `smooth_mouse_stick` (velocity
/// filtered with a 40 ms decay to center), this holds the pointer's position on
/// the unit circle while the mouse rests and lets circular sweeps glide around
/// all slots without fighting velocity tangents.
const RADIAL_WHEEL_BASE_COUNTS: f32 = 140.0;
const RADIAL_DISC_DEADZONE: f32 = 0.20;
const RADIAL_WHEEL_STICK_MIN: f32 = 0.35;

static RADIAL_WHEEL_ACTIVE: AtomicBool = AtomicBool::new(false);
static RADIAL_WHEEL_GEN: AtomicU64 = AtomicU64::new(0);
static RADIAL_DISC: Mutex<Option<(f32, f32)>> = Mutex::new(None);

fn poll_radial_wheel(active: bool, clear_gen: u64, dx: f32, dy: f32) -> (Option<(f32, f32)>, bool) {
    poll_radial_wheel_with_hook(active, clear_gen, dx, dy, || {})
}

fn poll_radial_wheel_with_hook(
    active: bool,
    clear_gen: u64,
    dx: f32,
    dy: f32,
    before_lock: impl FnOnce(),
) -> (Option<(f32, f32)>, bool) {
    if !active && !RADIAL_WHEEL_ACTIVE.load(Ordering::Acquire) {
        return (None, false);
    }
    let range = if active {
        radial_wheel_range(look_sensitivity())
    } else {
        RADIAL_WHEEL_BASE_COUNTS
    };
    before_lock();
    let mut w = RADIAL_DISC.lock().unwrap_or_else(|e| e.into_inner());
    if active && RADIAL_WHEEL_GEN.load(Ordering::Acquire) != clear_gen {
        // A concurrent `clear_radial_wheel()` ran after the caller snapshotted
        // `active = true`; refuse to resurrect the selector from stale state.
        return (None, false);
    }
    let (stick, just_closed) = advance_radial_wheel(&mut w, active, dx, dy, range);
    RADIAL_WHEEL_ACTIVE.store(w.is_some(), Ordering::Release);
    (stick, just_closed)
}

fn clear_radial_wheel() {
    // Always acquire `RADIAL_DISC` before clearing and bump `RADIAL_WHEEL_GEN`
    // while holding the lock: `clear_motion()` can run on `WndProc`
    // concurrently with `poll_radial_wheel()` on the input polling thread, so
    // both in-flight activations and polls carrying a pre-clear `active = true`
    // snapshot are serialized and cannot resurrect `Some`/true after a clear.
    let mut w = RADIAL_DISC.lock().unwrap_or_else(|e| e.into_inner());
    RADIAL_WHEEL_GEN.fetch_add(1, Ordering::AcqRel);
    *w = None;
    RADIAL_WHEEL_ACTIVE.store(false, Ordering::Release);
}

fn radial_wheel_range(sens: f32) -> f32 {
    (RADIAL_WHEEL_BASE_COUNTS / sens.clamp(0.2, 5.0)).clamp(35.0, 500.0)
}

fn radial_wheel_output(pos: (f32, f32)) -> (f32, f32) {
    let len = pos.0.hypot(pos.1);
    if len < RADIAL_DISC_DEADZONE {
        return (0.0, 0.0);
    }
    let frac = ((len - RADIAL_DISC_DEADZONE) / (1.0 - RADIAL_DISC_DEADZONE)).min(1.0);
    let out = RADIAL_WHEEL_STICK_MIN + (1.0 - RADIAL_WHEEL_STICK_MIN) * frac;
    (pos.0 / len * out, pos.1 / len * out)
}

fn radial_wheel_selector_active(
    wheel_open: bool,
    captured: bool,
    map_open: bool,
    right_drag_held: bool,
    left_drag_held: bool,
    flight_mouse: bool,
    rs_mouse_held: bool,
) -> bool {
    wheel_open
        && captured
        && !map_open
        && !right_drag_held
        && !left_drag_held
        && !flight_mouse
        && !rs_mouse_held
}

/// Advances the radial wheel selector: while `active`, starts at center `(0, 0)`
/// and integrates raw mouse counts `(dx, -dy)` (never Y-inverted) onto the unit
/// circle; when `active` becomes `false`, resets to `None` and reports whether
/// the wheel just closed so callers can clear stale look motion.
fn advance_radial_wheel(
    slot: &mut Option<(f32, f32)>,
    active: bool,
    dx: f32,
    dy: f32,
    range: f32,
) -> (Option<(f32, f32)>, bool) {
    if !active {
        let was_active = slot.take().is_some();
        return (None, was_active);
    }
    let cur = slot.unwrap_or((0.0, 0.0));
    let pos = normalize_unit_circle(cur.0 + dx / range, cur.1 - dy / range);
    *slot = Some(pos);
    (Some(radial_wheel_output(pos)), false)
}

fn drag_range() -> f32 {
    match DRAG_RANGE_BITS.load(Ordering::Relaxed) {
        0 => DEFAULT_DRAG_RANGE,
        bits => f32::from_bits(bits),
    }
}

/// `eval_buttons` in the pilot's seat: keys bound to flying do that only.
fn eval_flight_buttons(cfg: &Bindings, keys: &[KeyState], mb: u32, direct_active: bool) -> u32 {
    let mut free = Bindings {
        buttons: cfg.buttons.iter().copied().filter(|&(vk, _)| !cfg.flight.claims(vk)).collect(),
        focus_vks: cfg.focus_vks.iter().copied().filter(|&vk| !cfg.flight.claims(vk)).collect(),
        ..cfg.clone()
    };
    // A mouse button bound to flying does not also press its stand-in pad button.
    let mut mb_free = mb;
    for (vk, bit) in [(0x04, MB_MIDDLE), (0x05, MB_X1), (0x06, MB_X2)] {
        if cfg.flight.claims(vk) {
            mb_free &= !bit;
        }
    }
    free.walk_vks.clear();
    free.soft_trigger_vks.clear();
    eval_buttons(&free, keys, mb_free, Seat::None, false, direct_active)
}

/// The seat the keyboard drives from: cars / bikes and boats with
/// `keyboard_driving` on, else none (on-foot bindings). Boats keep Space's
/// on-foot binding in [`eval_buttons`].
fn driving_seat(keyboard_driving: bool, seat: Seat) -> Seat {
    if keyboard_driving && matches!(seat, Seat::Driver | Seat::BoatDriver) {
        seat
    } else {
        Seat::None
    }
}

/// The pilot's-seat keys on the pad the title's aircraft read (RT / LT throttle
/// or climb / descend, X / B yaw, the left stick pitch and roll, RB fire, L3
/// the landing gear). Move keys that are not flight keys still move the left
/// stick; LMB / RMB stay RT / LT unless claimed by a flight binding.
#[allow(clippy::too_many_arguments)]
fn apply_flight_overrides(
    cfg: &Bindings,
    keys: &[KeyState],
    mb: u32,
    buttons: &mut u32,
    left_trigger: &mut f32,
    right_trigger: &mut f32,
    left_x: &mut f32,
    left_y: &mut f32,
) {
    let f = &cfg.flight;
    let held = |vks: &[u8]| held_f32(keys, mb, vks);
    let free = |vks: &[u8]| -> f32 {
        if vks.iter().any(|&vk| !f.claims(vk) && input_held(keys, mb, vk)) { 1.0 } else { 0.0 }
    };
    *left_x = (held(&f.roll_right) - held(&f.roll_left) + free(&cfg.move_right) - free(&cfg.move_left)).clamp(-1.0, 1.0);
    *left_y = (held(&f.pitch_down) - held(&f.pitch_up) + free(&cfg.move_up) - free(&cfg.move_down)).clamp(-1.0, 1.0);
    *right_trigger = right_trigger.max(held(&f.throttle_up));
    *left_trigger = left_trigger.max(held(&f.throttle_down));
    if held(&f.yaw_left) > 0.0 {
        *buttons |= X;
    }
    if held(&f.yaw_right) > 0.0 {
        *buttons |= B;
    }
    if held(&f.fire) > 0.0 {
        *buttons |= RIGHT_SHOULDER;
    }
    if held(&f.gear) > 0.0 {
        *buttons |= LEFT_STICK;
    }
}

/// Of a key axis and a mouse axis, the one pushed further.
fn stronger(key: f32, mouse: f32) -> f32 {
    if mouse.abs() > key.abs() { mouse } else { key }
}

/// Evaluates a trigger (`LT` or `RT`) from its configured binds and (in
/// `controls.ini` mode) its hard mouse-button fallback (`MB_RIGHT` / `MB_LEFT`).
/// Rebinding the trigger to a mouse button frees the hard mouse button; in the
/// pilot's seat, any key or mouse button claimed by `flight` (e.g.
/// `flight_fire = Mouse1`) is suppressed here so it does not bleed into
/// throttle/brake.
#[allow(clippy::too_many_arguments)]
fn trigger_for_seat(
    keys: &[KeyState],
    mb: u32,
    vks: &[u8],
    explicit_mouse_binds: bool,
    hard_bit: u32,
    hard_vk: u8,
    flying: bool,
    flight: &FlightBinds,
) -> f32 {
    if vks
        .iter()
        .any(|&vk| !(flying && flight.claims(vk)) && input_held(keys, mb, vk))
    {
        1.0
    } else if !explicit_mouse_binds
        && !vks.iter().copied().any(is_mouse_vk)
        && !(flying && flight.claims(hard_vk))
        && (mb & hard_bit) != 0
    {
        1.0
    } else {
        0.0
    }
}

/// Keyboard fallback for the right stick (default `I/J/K/L`, rebindable in
/// F10), normalized to the unit circle, used while the mouse is idle. Mouse
/// buttons count too, like every other binding. While flying, any key claimed
/// by a pilot-seat flight bind (e.g. `flight_pitch_down = I`) is excluded so
/// aircraft controls do not spin the camera.
fn keyboard_right_stick(cfg: &Bindings, keys: &[KeyState], mb: u32, flying: bool) -> (f32, f32) {
    let axis = |vks: &[u8]| -> f32 {
        if vks.iter().any(|&vk| !(flying && cfg.flight.claims(vk)) && input_held(keys, mb, vk)) {
            1.0
        } else {
            0.0
        }
    };
    normalize_unit_circle(
        axis(&cfg.right_stick_right) - axis(&cfg.right_stick_left),
        axis(&cfg.right_stick_up) - axis(&cfg.right_stick_down),
    )
}

#[derive(Default)]
struct ZoomPulse {
    axis: f32,
    until: u64,
}

impl ZoomPulse {
    /// A wheel notch outlives the input poll so the next title frame can see
    /// the right stick. A bound keyboard key instead tracks the physical hold.
    fn sample(
        &mut self,
        bindings: [ZoomInput; 2],
        wheel: i32,
        keys: &[KeyState],
        mb: u32,
        now: u64,
        binocular_view: impl FnOnce() -> bool,
    ) -> (f32, bool) {
        let pressed = bindings.map(|input| input.pressed(wheel, keys, mb));
        let pending = now < self.until;
        if (!pending && !pressed.contains(&true)) || !binocular_view() {
            *self = Self::default();
            return (0.0, false);
        }
        let mut key_axis = 0.0;
        let mut wheel_axis = 0.0;
        for ((input, down), axis) in bindings.into_iter().zip(pressed).zip([1.0, -1.0]) {
            if down {
                match input {
                    ZoomInput::WheelUp | ZoomInput::WheelDown => wheel_axis += axis,
                    ZoomInput::Key(_) => key_axis += axis,
                    ZoomInput::None => {}
                }
            }
        }
        if wheel_axis != 0.0 {
            self.axis = wheel_axis;
            self.until = now.saturating_add(100_000);
        }
        let pulse = if now < self.until { self.axis } else { 0.0 };
        ((key_axis + pulse).clamp(-1.0, 1.0), wheel_axis != 0.0)
    }
}

/// Maps accumulated mouse-wheel notches to pad buttons: D-pad Left/Right by
/// default, or LB/RB (`LEFT_SHOULDER`/`RIGHT_SHOULDER`) while the radial wheel
/// is open when `wheel_radial_panels` / `XIAOHU_WHEEL_RADIAL_PANELS` is enabled.
fn wheel_scroll_buttons(wheel: i32, wheel_open: bool, radial_panels: bool) -> u32 {
    if wheel > 0 {
        if wheel_open && radial_panels { LEFT_SHOULDER } else { LEFT }
    } else if wheel < 0 {
        if wheel_open && radial_panels { RIGHT_SHOULDER } else { RIGHT }
    } else {
        0
    }
}

/// Scales active left/right triggers while the `soft_trigger` modifier is held
/// so keyboard/mouse players can hold partial trigger deflection in precision
/// minigames such as vault cracking (#5553).
///
/// Note on ADS sensitivity: [`is_armed_aiming`] requires `left_trigger > 0.5`,
/// so holding `soft_trigger` with `soft_trigger_scale <= 0.5` (including the
/// `0.45` default) uses ordinary unscaled look sensitivity, while scales
/// `> 0.5` keep `ads_sensitivity` active.
fn apply_soft_trigger(held: bool, scale: f32, left_trigger: &mut f32, right_trigger: &mut f32) {
    if !held {
        return;
    }
    let s = scale.clamp(0.05, 0.95);
    *left_trigger *= s;
    *right_trigger *= s;
}

/// Reason mouse look yielded or was redirected from the normal look path,
/// used for rate-limited `INFO` diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum MouseLookYield {
    Uncaptured = 0,
    MapOpen = 1,
    RadialWheel = 2,
    PoolAim = 3,
    LeftDrag = 4,
    RightDrag = 5,
    FlightMouse = 6,
    RightStickMouse = 7,
    CameraStale = 8,
    Activity = 9,
}

impl MouseLookYield {
    const COUNT: usize = 10;

    const fn as_str(self) -> &'static str {
        match self {
            Self::Uncaptured => "uncaptured",
            Self::MapOpen => "map_open",
            Self::RadialWheel => "radial_wheel",
            Self::PoolAim => "pool_aim",
            Self::LeftDrag => "left_drag",
            Self::RightDrag => "right_drag",
            Self::FlightMouse => "flight_mouse",
            Self::RightStickMouse => "right_stick_mouse",
            Self::CameraStale => "camera_stale",
            Self::Activity => "activity",
        }
    }
}

const YIELD_LOG_INTERVAL_US: u64 = 1_000_000;
static LAST_YIELD_LOG_US: [AtomicU64; MouseLookYield::COUNT] =
    [const { AtomicU64::new(0) }; MouseLookYield::COUNT];

fn yield_log_due(
    slots: &[AtomicU64; MouseLookYield::COUNT],
    reason: MouseLookYield,
    now_us: u64,
) -> bool {
    let stamp = now_us.max(1);
    let slot = &slots[reason as usize];
    let prev = slot.load(Ordering::Relaxed);
    if prev != 0 && stamp.saturating_sub(prev) < YIELD_LOG_INTERVAL_US {
        return false;
    }
    slot.compare_exchange(prev, stamp, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
}

/// Classifies why mouse look yielded or redirected on a poll (matching `mnk_pad`
/// precedence), or returns `None` on the normal active look path.
#[allow(clippy::too_many_arguments)]
fn mouse_look_yield_reason(
    direct_active: bool,
    camera_live: bool,
    captured: bool,
    map_open: bool,
    map_wheel_only_active: bool,
    wheel_open: bool,
    radial_cursor: bool,
    wheel_stick_active: bool,
    pool_aim: bool,
    left_drag_active: bool,
    right_drag_active: bool,
    flight_mouse: bool,
    rs_mouse_held: bool,
) -> Option<MouseLookYield> {
    if right_drag_active {
        Some(MouseLookYield::RightDrag)
    } else if left_drag_active {
        Some(MouseLookYield::LeftDrag)
    } else if (radial_cursor && wheel_open && captured && !map_open) || wheel_stick_active {
        Some(MouseLookYield::RadialWheel)
    } else if flight_mouse {
        Some(MouseLookYield::FlightMouse)
    } else if map_open || map_wheel_only_active {
        Some(MouseLookYield::MapOpen)
    } else if !captured {
        Some(MouseLookYield::Uncaptured)
    } else if pool_aim {
        Some(MouseLookYield::PoolAim)
    } else if rs_mouse_held {
        Some(MouseLookYield::RightStickMouse)
    } else if direct_active && !camera_live {
        Some(MouseLookYield::CameraStale)
    } else {
        None
    }
}

/// Whether the player is actively aiming an equipped weapon on foot (`LT > 0.5`).
fn is_armed_aiming(on_foot: bool, wheel_open: bool, unarmed: Option<bool>, left_trigger: f32) -> bool {
    on_foot && !wheel_open && unarmed == Some(false) && left_trigger > 0.5
}

/// Builds a `PadState` from Standard Mouse & Keyboard (`VICTORY_MNK=1` /
/// `bindings.ini` / `controls.ini`).
pub(super) fn mnk_pad(keys: &[KeyState]) -> PadState {
    if !foreground_is_ours() || crate::settings::is_open() {
        clear_motion();
        return PadState::default();
    }
    let keys = poll_keys_with_latch(keys);
    let keys = keys.as_ref();
    let cfg = load_config();
    let mb = live_mouse_buttons();
    let on_any = |vks: &[u8]| held_f32(keys, mb, vks);

    // Snapshot the clear generation before reading `CAPTURED` / `wheel_open`:
    // `clear_radial_wheel()` bumps `RADIAL_WHEEL_GEN` after `CAPTURED` drops on
    // capture loss / F10 transitions, so a stale `wheel_active = true` snapshot
    // cannot resurrect the selector after a concurrent clear.
    let wheel_gen = RADIAL_WHEEL_GEN.load(Ordering::Acquire);
    let direct_active = crate::mousehook::active();
    let captured = CAPTURED.load(Ordering::Relaxed);
    let map_open = crate::mapmouse::is_map_active();
    MAP_OPEN_HINT.store(map_open, Ordering::Relaxed);
    LAST_MAP_POLL_US.store(super::now(), Ordering::Release);
    let (wheel_open, hud_menu) = crate::mousehook::refresh_hud_state_cache();

    // Where the player sits, read only when a seat feature is on.
    let force_on_foot = FORCE_ON_FOOT_MODE.load(Ordering::Relaxed);
    let keyboard_driving = crate::vehicle::keyboard_driving();
    let seat = if !force_on_foot && (keyboard_driving || cfg.flight.any()) {
        crate::vehicle::seat()
    } else {
        crate::vehicle::Seat::None
    };
    let driving_seat = driving_seat(keyboard_driving, seat);
    let driving = driving_active(keyboard_driving, driving_seat, hud_menu);
    let flying = !hud_menu.blocks_vehicle_overrides()
        && cfg.flight.any()
        && seat == crate::vehicle::Seat::AircraftPilot;
    let flight_mouse = flying && captured && !map_open && FLIGHT_MOUSE.load(Ordering::Relaxed);
    let pool_aim = !wheel_open
        && !map_open
        && !driving
        && !flying
        && crate::mousehook::refresh_pool_aim_cache(POOL_CONTROLS.load(Ordering::Relaxed));
    // An activity that uses the right stick for itself and has no use for the
    // camera (a lock, a wheel to turn): the mouse goes there, as with a pad.
    let activity_stick = crate::mousehook::refresh_activity_stick(
        captured
            && !wheel_open
            && !map_open
            && !driving
            && !flying
            && !hud_menu.blocks_vehicle_overrides(),
    );

    // Right-Stick mouse hold (default Alt) under direct camera: temporarily pauses
    // direct camera look and steers the 360-degree analog right stick with mouse.
    let rs_mouse_held = direct_active
        && captured
        && !map_open
        && cfg.right_stick_mouse_vk != 0
        && input_held(keys, mb, cfg.right_stick_mouse_vk)
        && !key_held(keys, 0x0D) // don't collide with Alt+Enter
        && !key_held(keys, 0x09); // don't collide with Alt+Tab
    // Puzzle drag (`left_stick_drag` / `right_stick_drag`): while held the
    // mouse places that stick, and it stays where the mouse leaves it.
    let drag_ok = captured && !map_open;
    let left_drag_held = drag_ok && any_input_held(keys, mb, &cfg.left_drag_vks);
    let right_drag_held = drag_ok && any_input_held(keys, mb, &cfg.right_drag_vks);
    // The mouse is on a stick now, not the direct camera.
    let mouse_on_pad = rs_mouse_held
        || left_drag_held
        || right_drag_held
        || flight_mouse
        || activity_stick
        || (pool_aim && captured);
    let was_on_pad = RIGHT_STICK_MOUSE_ACTIVE.swap(mouse_on_pad, Ordering::Relaxed);
    if mouse_on_pad && !was_on_pad {
        crate::mousehook::clear_motion();
    }

    let cinematic = driving && crate::vehicle::is_cinematic_camera_active();
    let lb_held = lb_key_held(&cfg, keys, mb);
    let radio_held = any_input_held(keys, mb, &cfg.radio_vks);
    let radio_latched = {
        let mut state = RadioLatchState::from_u8(RADIO_WHEEL_LATCH.load(Ordering::Relaxed));
        let active = advance_radio_latch(&mut state, driving, radio_held, lb_held);
        RADIO_WHEEL_LATCH.store(state as u8, Ordering::Relaxed);
        active
    };
    let mut buttons = if flying && !wheel_open {
        eval_flight_buttons(&cfg, keys, mb, direct_active)
    } else {
        eval_buttons_latched(
            &cfg,
            keys,
            mb,
            driving_seat,
            driving,
            cinematic,
            direct_active,
            wheel_open,
            radio_latched,
        )
    };
    let braking = driving && !cinematic && handbrake_held(&cfg, keys, mb, driving_seat, wheel_open, lb_held);
    let asked = HANDBRAKE_PRESS.asked_at_its_beginning(braking, super::prompted::asked_for());
    buttons = answer_prompt(&cfg, keys, mb, asked, buttons);

    let wheel = WHEEL_ACCUM.swap(0, Ordering::Relaxed);
    let wheel_mode = WheelMode::from_u8(WHEEL_MODE.load(Ordering::Relaxed));
    // Triggers: in `bindings.ini` mode honor explicit trigger VKs only; in
    // `controls.ini` mode, hard LMB/RMB claims stand only when that trigger is
    // not itself bound to a mouse button and, in the pilot's seat, while no
    // flight binding (e.g. `flight_fire = Mouse1`) claims that key or button.
    let mut left_trigger = trigger_for_seat(
        keys,
        mb,
        &cfg.left_trigger_vks,
        cfg.explicit_mouse_binds,
        MB_RIGHT,
        0x02,
        flying && !wheel_open,
        &cfg.flight,
    );
    let mut right_trigger = trigger_for_seat(
        keys,
        mb,
        &cfg.right_trigger_vks,
        cfg.explicit_mouse_binds,
        MB_LEFT,
        0x01,
        flying && !wheel_open,
        &cfg.flight,
    );
    if !driving && !flying && any_input_held(keys, mb, &cfg.soft_trigger_vks) {
        let scale = f32::from_bits(SOFT_TRIGGER_SCALE_BITS.load(Ordering::Relaxed));
        apply_soft_trigger(true, scale, &mut left_trigger, &mut right_trigger);
    }
    let (zoom_axis, used_wheel) = ZOOM_PULSE.lock().unwrap_or_else(|e| e.into_inner()).sample(
        cfg.binocular_zoom, wheel, keys, mb, super::now(), || {
            captured && !wheel_open && !map_open && left_trigger > 0.5
                && !crate::mousehook::is_menu_or_paused() && crate::vehicle::binoculars_equipped()
        },
    );
    let menu_list_open = !used_wheel
        && !wheel_open
        && !map_open
        && MENU_SCROLL.load(Ordering::Relaxed)
        && crate::mousehook::is_vertical_list_menu_active();
    let menu_wheel_btns = {
        let mut mw = LIST_MENU_WHEEL.lock().unwrap_or_else(|e| e.into_inner());
        step_menu_wheel(&mut mw, menu_list_open, wheel, super::now())
    };
    if menu_list_open {
        buttons |= menu_wheel_btns;
    } else if !used_wheel {
        let radial_panels = WHEEL_RADIAL_PANELS.load(Ordering::Relaxed);
        if wheel_mode == WheelMode::Dpad {
            buttons |= wheel_scroll_buttons(wheel, wheel_open, radial_panels);
        } else if wheel_open && radial_panels {
            buttons |= wheel_scroll_buttons(wheel, true, true);
        }
    }
    let radial_panels = WHEEL_RADIAL_PANELS.load(Ordering::Relaxed);

    let mut left_y = on_any(&cfg.move_up) - on_any(&cfg.move_down);
    let mut left_x = on_any(&cfg.move_right) - on_any(&cfg.move_left);
    if driving {
        apply_driving_overrides(
            &cfg,
            keys,
            mb,
            wheel_open,
            cinematic,
            DRIVING_RMB_LB.load(Ordering::Relaxed),
            &mut buttons,
            &mut left_trigger,
            &mut right_trigger,
            &mut left_y,
        );
    } else if flying && !wheel_open {
        apply_flight_overrides(
            &cfg,
            keys,
            mb,
            &mut buttons,
            &mut left_trigger,
            &mut right_trigger,
            &mut left_x,
            &mut left_y,
        );
    }

    // Analog trigger keys (F11): serialize the enabled check and output
    // override with the toggle/reset so a stale poll cannot consume movement.
    if ANALOG_TRIGGERS.load(Ordering::Relaxed) {
        let dirs = analog_trigger_dirs(&cfg, keys, mb);
        let mut levels = TRIGGER_LEVELS.lock().unwrap_or_else(|e| e.into_inner());
        let enabled = ANALOG_TRIGGERS.load(Ordering::Relaxed);
        apply_analog_trigger_override(
            &mut levels,
            enabled,
            dirs,
            Instant::now(),
            &mut buttons,
            &mut left_x,
            &mut left_trigger,
            &mut right_trigger,
        );
    }

    // (The F11 keys set the levels themselves.)
    let pedals = driving && !wheel_open && !map_open && !ANALOG_TRIGGERS.load(Ordering::Relaxed);
    [left_trigger, right_trigger] =
        super::pedals::poll([left_trigger, right_trigger], pedals, super::now);

    let map = crate::mapmouse::pad();
    for (pressed, bit) in [
        (map.a, A),
        (map.b, B),
        (map.x, X),
        (map.left_shoulder, LEFT_SHOULDER),
        (map.right_shoulder, RIGHT_SHOULDER),
    ] {
        if pressed {
            buttons |= bit;
        }
    }
    if map.left_trigger {
        left_trigger = 1.0;
    }
    if map.right_trigger {
        right_trigger = 1.0;
    }

    // Weapon-aware extras (opt-in): unarmed LMB melee & ADS sensitivity multiplier.
    let weapon_extras = LMB_MELEE.load(Ordering::Relaxed) || ads_multiplier() != 1.0;
    let on_foot = weapon_extras && crate::vehicle::seat() == crate::vehicle::Seat::None;
    let unarmed = if weapon_extras && on_foot {
        crate::vehicle::is_unarmed()
    } else {
        None
    };
    apply_lmb_melee(
        on_foot,
        wheel_open,
        mb,
        LMB_MELEE.load(Ordering::Relaxed),
        unarmed,
        &mut buttons,
    );
    let armed_aiming = is_armed_aiming(on_foot, wheel_open, unarmed, left_trigger);
    ARMED_AIMING.store(armed_aiming, Ordering::Relaxed);

    let (pending_dx, pending_dy) = take_raw_motion();
    let dx = pending_dx as f32;
    let dy = pending_dy as f32;
    let use_bindings_scale = USE_BINDINGS_SCALE.load(Ordering::Relaxed);
    let raw_sens = f32::from_bits(SENS_BITS.load(Ordering::Relaxed)).max(MIN_BINDINGS_SENS);
    let sens = effective_look_sensitivity(raw_sens, ads_multiplier(), armed_aiming);
    let invert_y = INVERT_Y.load(Ordering::Relaxed);
    let (left_drag, right_drag) = {
        let mut d = DRAG.lock().unwrap_or_else(|e| e.into_inner());
        advance_drags(&mut d, left_drag_held, right_drag_held, dx, dy, drag_range(), invert_y)
    };
    let radial_cursor = RADIAL_WHEEL_CURSOR.load(Ordering::Relaxed);
    let radial_out = if radial_cursor || wheel_mode == WheelMode::Radial {
        let wheel_sens = match WHEEL_SENS_BITS.load(Ordering::Relaxed) {
            0 => DEFAULT_WHEEL_SENS,
            bits => f32::from_bits(bits).clamp(0.0005, 0.1),
        };
        let mut rw = RADIAL_WHEEL.lock().unwrap_or_else(|e| e.into_inner());
        step_radial_wheel(
            &mut rw,
            wheel_open && captured && !map_open,
            dx,
            dy,
            wheel,
            wheel_sens,
            wheel_mode == WheelMode::Radial && !radial_panels,
            super::now(),
            left_trigger,
            right_trigger,
        )
    } else {
        RadialWheelOut::default()
    };
    if let Some(lt) = radial_out.lt_override {
        left_trigger = lt;
    }
    if let Some(rt) = radial_out.rt_override {
        right_trigger = rt;
    }
    let wheel_active = !radial_cursor
        && radial_wheel_selector_active(
            wheel_open,
            captured,
            map_open,
            right_drag_held,
            left_drag_held,
            flight_mouse,
            rs_mouse_held,
        );
    let (wheel_stick, wheel_just_closed) = poll_radial_wheel(wheel_active, wheel_gen, dx, dy);
    if wheel_just_closed {
        crate::mousehook::clear_motion();
        let mut f = LOOK_FILTER.lock().unwrap_or_else(|e| e.into_inner());
        f.vx = 0.0;
        f.vy = 0.0;
        f.last = None;
        f.last_motion = None;
    }
    // With the direct camera (XIAOHU_MOUSE_CAMERA=direct) live, the mouse turns the camera
    // itself (`mousehook`), not the stick; on the radial wheel a positional unit-disc
    // selector holds the chosen slot without snapping back to center (#3172); in menus,
    // the map, and while holding `right_stick_mouse` (Alt) for minigames it uses the stick.
    let camera_live = crate::mousehook::camera_live();
    let map_wheel_only_active =
        crate::mapmouse::wheel_only() && MAP_OPEN_HINT.load(Ordering::Relaxed);
    let (mut rx, mut ry) = if let Some(r) = right_drag {
        r
    } else if left_drag.is_some() {
        (0.0, 0.0)
    } else if radial_cursor && wheel_open && captured && !map_open {
        (radial_out.right_x, radial_out.right_y)
    } else if flight_mouse {
        let (mx, my) = mouse_stick_for_mode(dx, dy, sens, use_bindings_scale, invert_y);
        left_x = stronger(left_x, mx);
        left_y = stronger(left_y, my);
        (0.0, 0.0)
    } else if let Some(w) = wheel_stick {
        w
    } else if !(rs_mouse_held || pool_aim || activity_stick) && (camera_live || map_open) {
        (0.0, 0.0)
    } else if map_wheel_only_active {
        // On the map with `XIAOHU_MAP_MOUSE=wheel` the mouse moves nothing.
        (0.0, 0.0)
    } else {
        mouse_stick_for_mode(dx, dy, sens, use_bindings_scale, invert_y)
    };
    if (pending_dx != 0 || pending_dy != 0)
        && let Some(reason) = mouse_look_yield_reason(
            direct_active,
            camera_live,
            captured,
            map_open,
            map_wheel_only_active,
            wheel_open,
            radial_cursor,
            wheel_stick.is_some(),
            pool_aim,
            left_drag.is_some(),
            right_drag.is_some(),
            flight_mouse,
            rs_mouse_held,
        )
        .map(|reason| match reason {
            MouseLookYield::CameraStale if activity_stick => MouseLookYield::Activity,
            reason => reason,
        })
        && yield_log_due(&LAST_YIELD_LOG_US, reason, super::now())
    {
        tracing::info!(
            reason = reason.as_str(),
            direct_active,
            camera_live,
            captured,
            wheel_open,
            map_open,
            pool_aim,
            ?seat,
            driving,
            lt = left_trigger,
            rt = right_trigger,
            rx,
            ry,
            "mouse look yielded"
        );
    }

    // Keyboard fallback for right stick (I/J/K/L by default), normalized to a
    // unit circle so diagonal minigame sweeps do not exceed full stick deflection.
    if rx == 0.0 && ry == 0.0 {
        (rx, ry) = keyboard_right_stick(&cfg, keys, mb, flying);
    }

    apply_pool_aim_inputs(
        pool_aim,
        left_trigger,
        keys,
        mb,
        &cfg,
        &mut left_x,
        &mut rx,
        &mut buttons,
    );

    if zoom_axis != 0.0 {
        ry = zoom_axis;
    }

    if !driving && !flying && any_input_held(keys, mb, &cfg.walk_vks) {
        let scale = match WALK_SCALE_BITS.load(Ordering::Relaxed) {
            0 => DEFAULT_WALK_SCALE,
            bits => f32::from_bits(bits),
        };
        (left_x, left_y) = walk_stick(left_x, left_y, scale);
    }
    left_x = poll_smooth_steering_with_hook(
        left_x,
        super::now,
        driving,
        wheel_open,
        map_open,
        left_drag.is_some(),
        || {},
    );
    if let Some(l) = left_drag {
        (left_x, left_y) = l;
    } else {
        let menu_scale = match MENU_STICK_SCALE_BITS.load(Ordering::Relaxed) {
            0 => DEFAULT_MENU_STICK_SCALE,
            bits => f32::from_bits(bits).clamp(0.1, 1.0),
        };
        if menu_scale < 1.0 {
            let in_menu = map_open || crate::mousehook::is_menu_or_paused();
            (left_x, left_y) = scale_menu_stick(left_x, left_y, menu_scale, in_menu);
        }
    }

    PadState {
        buttons,
        left_trigger,
        right_trigger,
        left_x,
        left_y,
        right_x: rx,
        right_y: ry,
    }
}

/// A drive that stands for 300 ms does not hold the key, and what was asked for
/// last is written, also when it was asked for during a write.
#[cfg(test)]
#[test]
fn a_controls_save_asked_for_by_a_key_returns_at_once_and_ends_with_the_newest() {
    static SOON: Soon = Soon::new();
    static NEWEST: AtomicU32 = AtomicU32::new(0);
    static WRITTEN: AtomicU32 = AtomicU32::new(0);
    static WRITES: AtomicU32 = AtomicU32::new(0);
    fn write() {
        let text = NEWEST.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(300));
        WRITTEN.store(text, Ordering::SeqCst);
        WRITES.fetch_add(1, Ordering::SeqCst);
    }
    let began = Instant::now();
    for text in 1..=20 {
        NEWEST.store(text, Ordering::SeqCst);
        SOON.ask(write);
    }
    // One after the other they would take 6 s.
    assert!(began.elapsed() < Duration::from_secs(3), "the keys waited for the drive");
    assert!(!SOON.finish(Duration::from_millis(1)));
    assert!(SOON.finish(Duration::from_secs(60)));
    assert_eq!(WRITTEN.load(Ordering::SeqCst), 20);
    assert!(WRITES.load(Ordering::SeqCst) <= 2);
    // One asked for later has a thread again, also after a write that panicked.
    SOON.ask(|| panic!("a write that fails badly"));
    assert!(SOON.finish(Duration::from_secs(60)));
    NEWEST.store(21, Ordering::SeqCst);
    SOON.ask(write);
    assert!(SOON.finish(Duration::from_secs(60)));
    assert_eq!(WRITTEN.load(Ordering::SeqCst), 21);
}

#[cfg(test)]
pub(super) static KEY_LATCH_TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(super) fn latch_key_down_for_test(vk: u8) {
    latch_key_down(vk);
}

#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    tests::MOUSE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
pub(crate) fn swap_keyboard_driving_for_test(on: bool) -> bool {
    let _ = load_config();
    KEYBOARD_DRIVING.swap(on, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) static MOUSE_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn the_clip_is_checked_at_most_every_50_ms_unless_forced() {
        assert!(clip_check_due(1_000_000, 0, false));
        assert!(!clip_check_due(1_000_000 + CLIP_CHECK_US - 1, 1_000_000, false));
        assert!(clip_check_due(1_000_000 + CLIP_CHECK_US, 1_000_000, false));
        assert!(clip_check_due(1_000_001, 1_000_000, true));
    }

    #[test]
    fn one_press_is_one_button_with_the_main_buttons_swapped() {
        // The window's message names the button the player means; the state
        // of the mouse itself has to come to the same one.
        for (held, swapped, meant) in [
            ((true, false), false, (true, false)),
            ((false, true), false, (false, true)),
            // The right button is the primary one: it fires, and does not aim.
            ((false, true), true, (true, false)),
            ((true, false), true, (false, true)),
            ((true, true), true, (true, true)),
            ((false, false), true, (false, false)),
        ] {
            assert_eq!(as_meant(held, swapped), meant, "{held:?} swapped {swapped}");
        }
    }

    fn ks(vk: u8) -> KeyState {
        KeyState {
            virtual_key: vk,
            ..Default::default()
        }
    }

    #[test]
    fn modern_map_default_keeps_menu_without_an_explicit_map_entry() {
        let (cfg, _, _) = build_bindings(&HashMap::new(), false, 1.0, None);
        let pressed_m = eval_buttons(&cfg, &[ks(b'M')], 0, Seat::None, false, false);
        assert_ne!(pressed_m & MENU, 0, "default M should press menu: {pressed_m:#x}");
        assert_eq!(pressed_m & VIEW, 0, "default M should not press view: {pressed_m:#x}");
    }

    #[test]
    fn reported_keyboard_bindings_do_not_cross_wire() {
        assert_eq!(parse_vk("cntrl"), Some(0x11));
        let custom = HashMap::from([
            ("map".to_owned(), "m".to_owned()),
            ("sprint".to_owned(), "shift".to_owned()),
            ("jump".to_owned(), "space".to_owned()),
            ("crouch".to_owned(), "cntrl".to_owned()),
        ]);
        let (cfg, _, _) = build_bindings(&custom, false, 1.0, None);
        let pressed = |vk| eval_buttons(&cfg, &[ks(vk)], 0, Seat::None, false, false);

        let map = pressed(b'M');
        assert_ne!(map & VIEW, 0, "map key should open the map, not menu: {map:#x}");
        assert_eq!(map & MENU, 0, "map key must not press menu: {map:#x}");

        let sprint = pressed(0xA0); // left Shift; right Shift uses 0xA1
        assert_ne!(sprint & A, 0, "sprint key should press A: {sprint:#x}");
        assert_eq!(sprint & X, 0, "sprint key must not press X: {sprint:#x}");

        let jump = pressed(0x20);
        assert_ne!(jump & X, 0, "jump key should press X: {jump:#x}");
        assert_eq!(jump & A, 0, "jump key must not press A: {jump:#x}");

        let crouch = pressed(0xA2); // left Ctrl; right Ctrl uses 0xA3
        assert_ne!(crouch & LEFT_STICK, 0, "crouch key should press L3: {crouch:#x}");
        assert_eq!(crouch & A, 0, "crouch key must not press A: {crouch:#x}");

        let menu = pressed(0x1B);
        assert_ne!(menu & MENU, 0, "menu key should press menu: {menu:#x}");
        assert_eq!(menu & VIEW, 0, "menu key must not press view: {menu:#x}");
    }

    #[test]
    fn ini_parses_with_utf8_bom_comments_and_sections() {
        let raw = "\u{FEFF}sensitivity = 2.5 ; fast\r\n[Controls]\r\njump = E # remap jump\r\nsprint = LSHIFT\r\n";
        let map = parse_ini_text(raw);
        assert_eq!(map.get("sensitivity").map(String::as_str), Some("2.5"));
        assert_eq!(map.get("jump").map(String::as_str), Some("E"));
        assert_eq!(map.get("sprint").map(String::as_str), Some("LSHIFT"));
    }

    #[test]
    fn a_controls_ini_that_is_not_utf8_is_read() {
        let dir = std::env::temp_dir().join(format!("xiaohu-controls-enc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let text = "jump = E\r\nsensitivity = 2\r\n";
        let mut le = vec![0xFF, 0xFE];
        le.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        let mut be = vec![0xFE, 0xFF];
        be.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
        let ansi = b"; touche \xE9\r\njump = E\r\nsensitivity = 2\r\n".to_vec();
        for (name, bytes) in [("le.ini", le), ("be.ini", be), ("ansi.ini", ansi)] {
            let path = dir.join(name);
            std::fs::write(&path, bytes).expect("file written");
            let map = parse_ini_text(&read_controls(&path).unwrap_or_default());
            assert_eq!(map.get("jump").map(String::as_str), Some("E"), "{name}");
            assert_eq!(
                map.get("sensitivity").map(String::as_str),
                Some("2"),
                "{name}"
            );
        }
        assert_eq!(read_controls(&dir.join("missing.ini")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_controls_ini_held_for_a_moment_is_not_passed_over() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let dir = std::env::temp_dir().join(format!("xiaohu-controls-held-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let (own, other) = (dir.join("bindings.ini"), dir.join("controls.ini"));
        std::fs::write(&own, "jump = E\n").expect("file written");
        std::fs::write(&other, "jump = Q\n").expect("file written");
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&own).expect("held");
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            drop(held);
        });
        let (found, _) = first_controls(&[(own.clone(), true), (other, false)]);
        release.join().expect("released");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(found, Some((own, true, "jump = E\n".to_owned())));
    }

    #[test]
    fn modifier_vks_match_left_and_right_host_keys() {
        let keys = [ks(0xA0), ks(0xA3), ks(0xA4)];
        assert!(key_held(&keys, 0x10), "generic SHIFT must match VK_LSHIFT");
        assert!(key_held(&keys, 0xA0), "explicit LSHIFT must match VK_LSHIFT");
        assert!(
            !key_held(&keys, 0xA1),
            "explicit RSHIFT must not match VK_LSHIFT"
        );
        assert!(key_held(&keys, 0x11), "generic CTRL must match VK_RCONTROL");
        assert!(key_held(&keys, 0x12), "generic ALT must match VK_LMENU");
    }

    fn default_bindings() -> Bindings {
        Bindings {
            binocular_zoom: [ZoomInput::None; 2],
            buttons: vec![
                (0x1B, MENU),
                (b'V', VIEW),
                (0x10, A),
                (0x0D, A),
                (0x20, X),
                (b'R', B),
                (0x08, B),
                (b'F', Y),
                (b'E', RIGHT),
                (0x27, RIGHT),
                (0x09, LEFT_SHOULDER),
                (b'Q', RIGHT_SHOULDER),
                (0x11, LEFT_STICK),
                (b'C', RIGHT_STICK),
            ],
            focus_vks: vec![0x14],
            left_trigger_vks: vec![b'Z'],
            right_trigger_vks: vec![b'X'],
            move_up: vec![b'W'],
            move_down: vec![b'S'],
            move_left: vec![b'A'],
            move_right: vec![b'D'],
            handbrake_vk: 0x20,
            right_stick_mouse_vk: 0x12,
            right_stick_up: vec![b'I'],
            right_stick_down: vec![b'K'],
            right_stick_left: vec![b'J'],
            right_stick_right: vec![b'L'],
            walk_vks: Vec::new(),
            soft_trigger_vks: Vec::new(),
            horn_vks: Vec::new(),
            radio_vks: Vec::new(),
            headlights_vks: Vec::new(),
            pad_layout: PadLayout::Classic,
            left_drag_vks: Vec::new(),
            right_drag_vks: Vec::new(),
            flight: FlightBinds::default(),
            explicit_mouse_binds: false,
        }
    }

    fn keys_of(
        bound: &[(xiaohu_core::pad::PadControl, Vec<u8>)],
        control: xiaohu_core::pad::PadControl,
    ) -> Vec<u8> {
        bound
            .iter()
            .find(|(c, _)| *c == control)
            .map(|(_, keys)| keys.clone())
            .unwrap_or_default()
    }

    #[cfg(windows)]
    #[test]
    fn on_the_map_the_wheel_mode_keeps_the_mouse_and_gives_the_map_the_wheel_alone() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;
        let buttons = [
            wm::WM_LBUTTONDOWN,
            wm::WM_LBUTTONUP,
            wm::WM_RBUTTONDOWN,
            wm::WM_RBUTTONUP,
            wm::WM_MBUTTONDOWN,
            wm::WM_MBUTTONUP,
            wm::WM_XBUTTONDOWN,
            wm::WM_XBUTTONUP,
        ];
        // `XIAOHU_MAP_MOUSE=wheel`: the wheel goes to the map and only there
        // (the play handling, which makes D-pad presses of it, never sees it).
        assert_eq!(map_route(true, wm::WM_MOUSEWHEEL), MapRoute { let_go: false, to_map: true });
        // Moves, raw input, the buttons and non-mouse window messages stay on
        // the captured path, as in play. The mouse is never let go, so nothing
        // is taken back when the map closes.
        let non_mouse = [
            wm::WM_KEYDOWN,
            wm::WM_PAINT,
            wm::WM_TIMER,
            wm::WM_SIZE,
            wm::WM_KILLFOCUS,
            wm::WM_SETCURSOR,
            wm::WM_NCHITTEST,
            wm::WM_XBUTTONUP,
        ];
        for m in [wm::WM_MOUSEMOVE, wm::WM_INPUT, wm::WM_KILLFOCUS, wm::WM_SETFOCUS, wm::WM_ACTIVATE]
            .into_iter()
            .chain(buttons)
            .chain(non_mouse)
        {
            assert_eq!(map_route(true, m), MapRoute { let_go: false, to_map: false }, "message {m:#x}");
        }
        // The full map mouse: the map takes moves, buttons (except XBUTTONUP),
        // and the wheel — and only physical mouse activity lets go of capture,
        // so non-mouse window messages leave a pad-opened map alone.
        for m in [wm::WM_MOUSEMOVE, wm::WM_MOUSEWHEEL].into_iter().chain(buttons) {
            let to_map = m != wm::WM_XBUTTONUP;
            assert_eq!(map_route(false, m), MapRoute { let_go: to_map, to_map }, "message {m:#x}");
        }
        assert_eq!(map_route(false, wm::WM_INPUT), MapRoute { let_go: true, to_map: false });
        for m in non_mouse {
            assert_eq!(map_route(false, m), MapRoute { let_go: false, to_map: false }, "message {m:#x}");
        }
    }

    #[test]
    #[cfg(windows)]
    fn gamepad_cursor_hides_only_over_foreground_client_area() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;
        assert!(should_hide_pad_cursor(wm::WM_SETCURSOR, wm::HTCLIENT as isize, true));
        assert!(!should_hide_pad_cursor(wm::WM_SETCURSOR, wm::HTCAPTION as isize, true));
        assert!(!should_hide_pad_cursor(wm::WM_SETCURSOR, wm::HTLEFT as isize, true));
        assert!(!should_hide_pad_cursor(wm::WM_SETCURSOR, wm::HTCLIENT as isize, false));
        assert!(!should_hide_pad_cursor(wm::WM_MOUSEMOVE, wm::HTCLIENT as isize, true));
    }

    #[test]
    fn zoom_caps_use_the_configured_key_or_physical_wheel_direction() {
        use xiaohu_core::pad::PadControl as C;
        use xiaohu_game::prompts::PromptKey;
        let mut entries = preset_entries(Profile::Suggested);
        entries.insert("binocular_zoom_out".into(), "Mouse4".into());
        let cfg = build_bindings(&entries, false, 1.0, None).0;
        for inverted in [false, true] {
            let bindings = prompt_keys_of(&cfg, &entries, inverted, WheelMode::Radial, PROMPT_BINOCULARS);
            let key = |control| bindings.iter().find(|(c, _)| *c == control).unwrap().1[0];
            assert_eq!(key(C::RightStickUp), if inverted { PromptKey::WheelDown } else { PromptKey::WheelUp });
            assert_eq!(key(C::RightStickDown), PromptKey::Virtual(VK_XBUTTON1));
        }
    }

    #[test]
    fn classic_phone_cancel_prompt_follows_the_key_used_by_input() {
        use xiaohu_core::pad::PadControl;
        let mut entries = preset_entries(Profile::Classic);
        for (name, expected) in [("CTRL", 0x11), ("E", b'E'), ("Mouse4", VK_XBUTTON1)] {
            entries.insert("reload".into(), name.into());
            let cfg = build_bindings(&entries, false, 1.0, None).0;
            assert_eq!(keys_of(&bound_keys_of(&cfg), PadControl::B)[0], expected);
            assert!(cfg.buttons.contains(&(expected, B)));
        }
    }

    #[test]
    fn prompts_get_the_keys_that_drive_each_control() {
        use xiaohu_core::pad::PadControl as C;
        let bound = bound_keys_of(&default_bindings());
        assert_eq!(keys_of(&bound, C::Y), vec![b'F']);
        assert_eq!(keys_of(&bound, C::X), vec![0x20]);
        assert_eq!(keys_of(&bound, C::A), vec![0x10, 0x0D]);
        assert_eq!(keys_of(&bound, C::Right), vec![b'E', 0x27]);
        assert_eq!(keys_of(&bound, C::LeftStick), vec![0x11]);
        assert_eq!(keys_of(&bound, C::RightStick), vec![b'C', 0x04]);
        assert_eq!(keys_of(&bound, C::LeftShoulder), vec![0x09, 0x05]);
        assert_eq!(keys_of(&bound, C::RightTrigger), vec![0x01, b'X']);
        assert_eq!(keys_of(&bound, C::LeftTrigger), vec![0x02, b'Z']);
        assert_eq!(keys_of(&bound, C::LeftStickUp), vec![b'W']);
        assert_eq!(keys_of(&bound, C::RightStickUp), vec![b'I']);
        assert_eq!(keys_of(&bound, C::RightStickDown), vec![b'K']);
        assert_eq!(keys_of(&bound, C::RightStickLeft), vec![b'J']);
        assert_eq!(keys_of(&bound, C::RightStickRight), vec![b'L']);
    }

    #[test]
    fn a_key_bound_twice_to_one_control_is_listed_once() {
        use xiaohu_core::pad::PadControl as C;
        let mut cfg = default_bindings();
        cfg.buttons.push((b'F', Y));
        cfg.right_trigger_vks = vec![0x01];
        let bound = bound_keys_of(&cfg);
        assert_eq!(keys_of(&bound, C::Y), vec![b'F']);
        assert_eq!(keys_of(&bound, C::RightTrigger), vec![0x01]);
    }

    #[test]
    fn parse_vk_supports_extended_keys_and_mouse_buttons() {
        assert_eq!(parse_vk("SHIFT"), Some(0x10));
        assert_eq!(parse_vk("LSHIFT"), Some(0xA0));
        assert_eq!(parse_vk("RCTRL"), Some(0xA3));
        assert_eq!(parse_vk("F5"), Some(0x74));
        assert_eq!(parse_vk("NUM0"), Some(0x60));
        assert_eq!(parse_vk("0x45"), Some(0x45));
        assert_eq!(parse_vk("Mouse1"), Some(VK_LBUTTON));
        assert_eq!(parse_vk("Mouse2"), Some(VK_RBUTTON));
        assert_eq!(parse_vk("Mouse3"), Some(VK_MBUTTON));
        assert_eq!(parse_vk("Mouse4"), Some(VK_XBUTTON1));
        assert_eq!(parse_vk("Mouse5"), Some(VK_XBUTTON2));
        assert!(input_held(&[], MB_LEFT, VK_LBUTTON));
        assert!(input_held(&[], MB_RIGHT, VK_RBUTTON));
        assert!(input_held(&[], MB_MIDDLE, VK_MBUTTON));
    }

    fn preset_map(p: Profile) -> HashMap<String, String> {
        p.preset()
            .iter()
            .map(|&(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    }

    #[test]
    fn a_punctuation_key_shows_the_character_its_layout_prints() {
        // German layout (MapVirtualKeyW's characters on Windows 11, 0x0407).
        for (vk, layout, shown) in [
            (0xC0, 'ö', "Ö"),
            (0xBA, 'ü', "Ü"),
            (0xDE, 'ä', "Ä"),
            (0xDB, 'ß', "ß"),
            (0xBF, '#', "#"),
            (0xBB, '+', "+"),
            (0xDC, '^', "^"),
            (0xDD, '´', "´"),
            (0xE2, '<', "<"),
        ] {
            assert_eq!(key_label(vk, Some(layout)), shown, "{vk:#x}");
        }
    }

    #[test]
    fn a_key_keeps_its_name_where_the_layout_agrees_or_says_nothing() {
        // US layout: the names describe these characters.
        assert_eq!(key_label(0xC0, Some('`')), "Grave");
        assert_eq!(key_label(0xBA, Some(';')), "Semicolon");
        // Same character on the German layout.
        assert_eq!(key_label(0xBC, Some(',')), "Comma");
        // No character (no layout, or not Windows).
        assert_eq!(key_label(0xC0, None), "Grave");
        assert_eq!(key_label(0xE2, None), "0xE2");
        // Not a punctuation key: letters, F keys and the mouse keep their names.
        assert_eq!(key_label(b'Z', Some('Y')), "Z");
        assert_eq!(key_label(0x70, Some('x')), "F1");
        assert_eq!(key_label(0x05, Some('x')), "Mouse4");
        // A blank or control character is no label.
        assert_eq!(key_label(0xC0, Some(' ')), "Grave");
        assert_eq!(key_label(0xC0, Some('\u{8}')), "Grave");
    }

    /// The F10 menu and the rebind note name a key by its cap, but the settings export and
    /// controls.ini keep the US name: an export is read on other machines and layouts, and its
    /// import (`clean_binding`) only knows those names. `walk` has no line in this controls.ini,
    /// so its keys come from `XIAOHU_WALK_KEY` and must follow the same split. The store is
    /// process-wide, so the case runs in its own process with its own controls.ini.
    #[test]
    fn vk_name_round_trips_with_parse_vk() {
        for vk in [
            b'W', b'E', b'0', b'9', 0x20, 0x10, 0x11, 0x12, 0x09, 0x0D, 0x1B, 0x08, 0x25, 0x26,
            0x27, 0x28, 0x14, 0x2D, 0x2E, 0x24, 0x23, 0x21, 0x22, 0x70, 0x7B, 0x60, 0x69, 0x6A,
            0x6B, 0x6D, 0x6E, 0x6F, 0xBD, 0xBB, 0xBC, 0xBE, 0xBF, 0xBA, 0xDB, 0xDD, 0xDC, 0xC0,
            0xDE,
        ] {
            let name = vk_name(vk);
            assert_eq!(
                parse_vk(&name),
                Some(vk),
                "round-trip failed for {vk:#x} ({name})"
            );
        }
    }

    #[test]
    fn profiles_roundtrip_and_preserve_options() {
        assert_eq!(
            infer_profile(&parse_ini_text("sensitivity = 2.0\n"), false),
            Profile::Modern
        );
        assert_eq!(
            infer_profile(&parse_ini_text("sprint = Ctrl\n"), false),
            Profile::Custom
        );
        assert_eq!(
            infer_profile(&preset_map(Profile::Classic), false),
            Profile::Classic
        );

        let mut text = "# custom\nsensitivity = 2.5\nsprint = Ctrl\nA = Shift\n".to_owned();
        let mut entries = parse_ini_text(&text);
        apply_profile_to(&mut text, &mut entries, Profile::Classic);
        let parsed = parse_ini_text(&text);
        assert_eq!(parsed.get("sensitivity").map(String::as_str), Some("2.5"));
        assert_eq!(parsed.get("sprint").map(String::as_str), Some("SPACE"));
        assert_eq!(parsed.get("crouch").map(String::as_str), Some("SHIFT"));
        assert_eq!(parsed.get("profile").map(String::as_str), Some("classic"));
        assert!(text.contains("# custom"));
        assert_eq!(infer_profile(&parsed, false), Profile::Classic);
    }

    #[test]
    fn classic_preset_and_driving_controls_emit_expected_buttons() {
        let (b, _, _) = build_bindings(&preset_map(Profile::Classic), false, 1.0, None);
        let press = |vk: u8| eval_buttons(&b, &[ks(vk)], 0, Seat::None, false, false);
        assert_eq!(press(0x10), LEFT_STICK);
        assert_eq!(press(0x20), A);
        assert_eq!(press(0x11), B);
        assert_eq!(press(b'F'), Y);
        assert_eq!(press(b'E'), Y);
        assert_eq!(press(b'Q'), RIGHT_SHOULDER);
        assert_eq!(press(0x14), LEFT_STICK | RIGHT_STICK);
        assert_eq!(eval_buttons(&b, &[], MB_MIDDLE, Seat::None, false, false), X);
        // In vehicle: Space handbrake = A, G horn = LS, Q radio = D-pad Left, H headlights = B.
        assert_eq!(eval_buttons(&b, &[ks(0x20)], 0, Seat::Driver, false, false), A);
        assert_eq!(
            eval_buttons(&b, &[ks(b'G')], 0, Seat::Driver, false, false),
            LEFT_STICK
        );
        assert_eq!(eval_buttons(&b, &[ks(b'Q')], 0, Seat::Driver, false, false), LEFT);
        assert_eq!(eval_buttons(&b, &[ks(b'H')], 0, Seat::Driver, false, false), B);
        assert_eq!(eval_buttons(&b, &[ks(0x09), ks(b'Q')], 0, Seat::Driver, false, false), LEFT_SHOULDER | RIGHT_SHOULDER);
        assert_eq!(eval_buttons(&b, &[ks(0x11)], 0, Seat::Driver, true, false), B);
        assert_eq!(eval_buttons(&b, &[ks(0x11)], 0, Seat::Driver, false, false), 0);
        // Cinematic camera: Space yields handbrake back to on-foot binding.
        let def = default_bindings();
        assert_eq!(eval_buttons(&def, &[ks(0x20)], 0, Seat::Driver, false, false), A);
        assert_eq!(eval_buttons(&def, &[ks(0x20)], 0, Seat::Driver, true, false), X);
        // Boats keep Space as X (boat-to-boat jump), never remapping to A handbrake.
        assert_eq!(eval_buttons(&def, &[ks(0x20)], 0, Seat::BoatDriver, false, false), X);
        // Mouse4 bound to handbrake: stays LB on foot and on boats, pulls A while driving a land vehicle.
        let mut mb_cfg = default_bindings();
        mb_cfg.handbrake_vk = 0x05;
        assert_eq!(eval_buttons(&mb_cfg, &[], MB_X1, Seat::None, false, false), LEFT_SHOULDER);
        assert_eq!(eval_buttons(&mb_cfg, &[], MB_X1, Seat::Driver, false, false), A);
        assert_eq!(
            eval_buttons(&mb_cfg, &[], MB_X1, Seat::BoatDriver, false, false),
            LEFT_SHOULDER
        );
    }

    /// Space through the routing boundary (`driving_seat` then `eval_buttons`):
    /// on foot it jumps (X), on a boat it still jumps (X), in a car it is the
    /// handbrake (A) with keyboard driving on and the jump (X) with it off; an
    /// aircraft seat keeps on-foot bindings here.
    #[test]
    fn space_routes_by_seat_and_keyboard_driving() {
        let mut cfg = default_bindings();
        cfg.buttons.push((0x20, X));
        let space = [ks(0x20)];
        let press = |kbd: bool, seat: Seat| {
            eval_buttons(&cfg, &space, 0, driving_seat(kbd, seat), false, false)
        };
        for kbd in [true, false] {
            assert_eq!(press(kbd, Seat::None), X, "on foot, keyboard_driving={kbd}");
            assert_eq!(press(kbd, Seat::BoatDriver), X, "boat, keyboard_driving={kbd}");
            assert_eq!(press(kbd, Seat::AircraftPilot), X, "aircraft, keyboard_driving={kbd}");
        }
        assert_eq!(press(true, Seat::Driver), A);
        assert_eq!(press(false, Seat::Driver), X);
        assert_eq!(driving_seat(true, Seat::BoatDriver), Seat::BoatDriver);
        assert_eq!(driving_seat(false, Seat::BoatDriver), Seat::None);
    }

    /// Space at the wheel, over a prompt: its on-foot button (X) goes with the handbrake (A), or in
    /// its place where the prompts ask for both. Without a prompt for X nothing changes.
    #[test]
    fn the_handbrake_key_answers_a_prompt_for_its_on_foot_button() {
        let mut cfg = default_bindings();
        cfg.handbrake_vk = 0x20;
        cfg.buttons.retain(|&(vk, _)| vk != 0x20 && vk != b'K');
        cfg.buttons.extend([(0x20, X), (b'K', A)]);
        let space = [ks(0x20)];
        let press = |asked| answer_prompt(&cfg, &space, 0, asked, A);
        assert_eq!(press(0), A);
        assert_eq!(press(Y | B), A, "another button's prompt");
        assert_eq!(press(A), A);
        assert_eq!(press(X), X | A);
        assert_eq!(press(X | A), X);
        assert_eq!(answer_prompt(&cfg, &[ks(0x20), ks(b'K')], 0, X | A, A), X | A, "A by a key of its own");
        // A key that is only the handbrake answers nothing.
        cfg.handbrake_vk = 0xDE;
        assert_eq!(answer_prompt(&cfg, &[ks(0xDE)], 0, X | A, A), A);
    }

    #[test]
    fn a_press_of_the_handbrake_keeps_what_it_was_at_its_beginning() {
        let press = HandbrakePress::new();
        assert_eq!(press.asked_at_its_beginning(false, X), 0);
        assert_eq!(press.asked_at_its_beginning(true, 0), 0);
        assert_eq!(press.asked_at_its_beginning(true, X), 0, "a prompt that comes while it is held");
        assert_eq!(press.asked_at_its_beginning(false, X), 0);
        assert_eq!(press.asked_at_its_beginning(true, X), X);
        assert_eq!(press.asked_at_its_beginning(true, 0), X, "held on after the prompt has gone");
        assert_eq!(press.asked_at_its_beginning(false, 0), 0);
    }

    #[test]
    fn headlights_button_follows_active_control_layout() {
        let build = |entries: &HashMap<String, String>| build_bindings(entries, false, 1.0, None).0;
        let drive_h = |b: &Bindings| eval_buttons(b, &[ks(b'H')], 0, Seat::Driver, false, false);

        // Classic PC preset targets the game's Default controller layout -> H emits B.
        let classic_pc = build(&preset_map(Profile::Classic));
        assert_eq!(eval_buttons(&classic_pc, &[ks(b'H')], 0, Seat::None, false, false), 0);
        assert_eq!(drive_h(&classic_pc), B);

        // Modern PC and Suggested presets target the game's Classic controller layout -> H emits X.
        let modern_pc = build(&parse_ini_text("profile = modern\nheadlights = H\n"));
        assert_eq!(eval_buttons(&modern_pc, &[ks(b'H')], 0, Seat::None, false, false), 0);
        assert_eq!(drive_h(&modern_pc), X);

        let mut suggested_map = preset_entries(Profile::Suggested);
        suggested_map.insert("profile".to_owned(), "suggested".to_owned());
        suggested_map.insert("headlights".to_owned(), "H".to_owned());
        let suggested_pc = build(&suggested_map);
        assert_eq!(drive_h(&suggested_pc), X);

        // Custom layout started from Modern PC (keeping Space -> X) still emits X.
        let custom_from_modern = build(&parse_ini_text("profile = custom\nheadlights = H\n"));
        assert_eq!(drive_h(&custom_from_modern), X);

        // Custom layout started from Classic PC (keeping Space -> A) still emits B.
        let mut custom_from_classic_map = preset_entries(Profile::Classic);
        custom_from_classic_map.insert("profile".to_owned(), "custom".to_owned());
        custom_from_classic_map.insert("focus".to_owned(), "V".to_owned());
        let custom_from_classic = build(&custom_from_classic_map);
        assert_eq!(drive_h(&custom_from_classic), B);

        // Rebinding Space away falls back to Shift (including VK_RSHIFT 0xA1):
        // Shift -> A (Classic game layout -> X) vs Shift -> LS (Default game layout -> B).
        for shift in ["SHIFT", "LSHIFT", "RSHIFT"] {
            let classic_game = build(&parse_ini_text(&format!(
                "jump = C\nsprint = {shift}\nheadlights = H\n"
            )));
            assert_eq!(drive_h(&classic_game), X, "sprint = {shift}");

            let default_game = build(&parse_ini_text(&format!(
                "sprint = C\njump = B\ncrouch = {shift}\nheadlights = H\n"
            )));
            assert_eq!(drive_h(&default_game), B, "crouch = {shift}");
        }

        let default_rshift_sprint = build(&parse_ini_text(
            "profile = classic\nsprint = RSHIFT\njump = D\nheadlights = H\n",
        ));
        assert_eq!(drive_h(&default_rshift_sprint), B);

        // Rebinding both jump and sprint preserves layout identity across Modern vs Classic
        // origins (explicit profile, persisted pad_layout, and bare defaults).
        let dual_modern_profile = build(&parse_ini_text(
            "profile = modern\njump = C\nsprint = D\nheadlights = H\n",
        ));
        assert_eq!(drive_h(&dual_modern_profile), X);

        let dual_classic_profile = build(&parse_ini_text(
            "profile = classic\njump = C\nsprint = D\ncrouch = V\nreload = G\nheadlights = H\n",
        ));
        assert_eq!(drive_h(&dual_classic_profile), B);

        let dual_modern_pad_layout = build(&parse_ini_text(
            "profile = custom\npad_layout = classic\njump = C\nsprint = D\nheadlights = H\n",
        ));
        assert_eq!(drive_h(&dual_modern_pad_layout), X);

        let dual_classic_pad_layout = build(&parse_ini_text(
            "profile = custom\npad_layout = default\njump = C\nsprint = D\nheadlights = H\n",
        ));
        assert_eq!(drive_h(&dual_classic_pad_layout), B);

        let dual_modern_bare = build(&parse_ini_text(
            "jump = C\nsprint = D\nheadlights = H\n",
        ));
        assert_eq!(drive_h(&dual_modern_bare), X);

        let mut dual_classic_custom_map = preset_entries(Profile::Classic);
        dual_classic_custom_map.insert("profile".to_owned(), "custom".to_owned());
        dual_classic_custom_map.insert("jump".to_owned(), "C".to_owned());
        dual_classic_custom_map.insert("sprint".to_owned(), "D".to_owned());
        let dual_classic_custom = build(&dual_classic_custom_map);
        assert_eq!(drive_h(&dual_classic_custom), B);
    }

    #[test]
    fn apply_profile_to_preserves_and_clears_pad_layout() {
        let build = |entries: &HashMap<String, String>| build_bindings(entries, false, 1.0, None).0;

        // Switching from a preset to Custom preserves pad_layout; returning to a preset clears it.
        let mut modern_text = "profile = modern\njump = C\nsprint = D\nheadlights = H\n".to_owned();
        let mut modern_entries = parse_ini_text(&modern_text);
        apply_profile_to(&mut modern_text, &mut modern_entries, Profile::Custom);
        assert_eq!(modern_entries.get("pad_layout").map(String::as_str), Some("classic"));
        assert_eq!(build(&modern_entries).pad_layout, PadLayout::Classic);
        apply_profile_to(&mut modern_text, &mut modern_entries, Profile::Classic);
        assert!(!modern_entries.contains_key("pad_layout"));
        assert_eq!(build(&modern_entries).pad_layout, PadLayout::Default);

        apply_profile_to(&mut modern_text, &mut modern_entries, Profile::Custom);
        assert_eq!(modern_entries.get("pad_layout").map(String::as_str), Some("default"));
        assert_eq!(build(&modern_entries).pad_layout, PadLayout::Default);
        apply_profile_to(&mut modern_text, &mut modern_entries, Profile::Suggested);
        assert!(!modern_entries.contains_key("pad_layout"));
        assert_eq!(build(&modern_entries).pad_layout, PadLayout::Classic);

        apply_profile_to(&mut modern_text, &mut modern_entries, Profile::Custom);
        assert_eq!(modern_entries.get("pad_layout").map(String::as_str), Some("classic"));
        assert_eq!(build(&modern_entries).pad_layout, PadLayout::Classic);
        apply_profile_to(&mut modern_text, &mut modern_entries, Profile::Modern);
        assert!(!modern_entries.contains_key("pad_layout"));
        assert_eq!(build(&modern_entries).pad_layout, PadLayout::Classic);
    }

    /// W / S drive only with keyboard_driving on; their help says so.
    #[test]
    fn gas_and_brake_help_names_keyboard_driving() {
        for key in ["move_up", "move_down"] {
            let m = CONTROLS.iter().find(|m| m.key == key).expect("a row");
            assert!(m.about.contains("Keyboard driving"), "{key}: {}", m.about);
            assert!(!m.about.contains("restart"), "{key}: {}", m.about);
        }
    }

    #[test]
    fn walk_ads_lmb_melee_and_circle_normalization() {
        let (x, y) = walk_stick(1.0, 1.0, 0.4);
        assert!((x.hypot(y) - 0.4).abs() < 1e-5);
        assert!((effective_look_sensitivity(0.8, 0.5, false) - 0.8).abs() < 1e-6);
        assert!((effective_look_sensitivity(0.8, 0.5, true) - 0.4).abs() < 1e-6);
        let (nx, ny) = normalize_unit_circle(1.0, 1.0);
        assert!((nx.hypot(ny) - 1.0).abs() < 1e-5);

        let mut b = 0;
        apply_lmb_melee(true, false, MB_LEFT, true, Some(true), &mut b);
        assert_eq!(b, X);
        let mut b2 = 0;
        apply_lmb_melee(true, false, MB_LEFT, true, Some(false), &mut b2);
        assert_eq!(b2, 0);
    }

    #[test]
    fn mouse_button_on_a_move_key_skips_its_default_pad_button() {
        use xiaohu_core::pad::PadControl as C;
        let cfg = build_bindings(&parse_ini_text("move_up = W, Mouse4\n"), false, 1.0, None).0;
        assert_eq!(cfg.move_up, vec![b'W', 0x05]);
        assert_eq!(eval_buttons(&cfg, &[], MB_X1, Seat::None, false, false) & LEFT_SHOULDER, 0);
        assert_eq!(eval_buttons(&cfg, &[], MB_X1, Seat::Driver, false, false) & LEFT_SHOULDER, 0);
        assert!(any_input_held(&[], MB_X1, &cfg.move_up));
        let bound = bound_keys_of(&cfg);
        assert!(!keys_of(&bound, C::LeftShoulder).contains(&0x05));
        assert!(keys_of(&bound, C::LeftStickUp).contains(&0x05));
    }

    #[test]
    fn right_stick_mouse_button_claims_fallback_and_prompts() {
        // `right_stick_left = Mouse4`: Mouse4 moves the right stick only, and
        // no longer also presses the LB fallback (the weapon wheel).
        let b = build_bindings(&parse_ini_text("right_stick_left = Mouse4\n"), false, 1.0, None).0;
        assert_eq!(eval_buttons(&b, &[], MB_X1, Seat::None, false, false), 0);
        assert_eq!(eval_buttons(&b, &[], MB_X2, Seat::None, false, false), RIGHT_SHOULDER);
        // The prompts agree: Mouse4 shows on the right-stick row, not on LB.
        use xiaohu_core::pad::PadControl as C;
        let bound = bound_keys_of(&b);
        assert!(!keys_of(&bound, C::LeftShoulder).contains(&0x05));
        assert_eq!(keys_of(&bound, C::RightStickLeft), vec![0x05]);
        assert!(keys_of(&bound, C::RightShoulder).contains(&0x06));
        // `rt = Mouse4`: the trigger claims Mouse4, so the LB prompt drops it too.
        let b = build_bindings(&parse_ini_text("rt = Mouse4\n"), false, 1.0, None).0;
        assert!(!keys_of(&bound_keys_of(&b), C::LeftShoulder).contains(&0x05));
    }

    #[test]
    fn melee_adds_a_key_for_x_beside_jump() {
        let mouse4 = |b: &Bindings| eval_buttons(b, &[], MB_X1, Seat::None, false, false);
        let space = |b: &Bindings| eval_buttons(b, &[ks(0x20)], 0, Seat::None, false, false);
        // controls.example.ini has `jump = SPACE` and suggests `melee = Mouse4`.
        let b = build_bindings(&parse_ini_text("jump = SPACE\nmelee = Mouse4\n"), false, 1.0, None).0;
        assert_eq!(mouse4(&b), X, "Mouse4 presses X, not LB");
        assert_eq!(space(&b), X, "Space still jumps");
        // Melee alone keeps jump's default key.
        let b = build_bindings(&parse_ini_text("melee = Mouse4\n"), false, 1.0, None).0;
        assert_eq!(space(&b), X, "Space still jumps");
        // Each is cleared on its own.
        let b = build_bindings(&parse_ini_text("jump = none\nmelee = Mouse4\n"), false, 1.0, None).0;
        assert_eq!(mouse4(&b), X);
        assert_eq!(space(&b), 0);
        let b = build_bindings(&parse_ini_text("jump = SPACE\nmelee = none\n"), false, 1.0, None).0;
        assert_eq!(space(&b), X);
    }

    #[test]
    fn directional_controls_accept_comma_separated_alternatives() {
        use xiaohu_core::pad::PadControl as C;
        let custom = parse_ini_text(
            "move_up = W, Up, W\nmove_down = S, Down\nmove_left = A, Left\nmove_right = D, Right\n",
        );
        let cfg = build_bindings(&custom, false, 1.0, None).0;
        assert_eq!(cfg.move_up, vec![b'W', 0x26]);
        assert_eq!(cfg.move_down, vec![b'S', 0x28]);
        assert_eq!(cfg.move_left, vec![b'A', 0x25]);
        assert_eq!(cfg.move_right, vec![b'D', 0x27]);

        let bound = bound_keys_of(&cfg);
        let keys_of = |c: C| {
            bound
                .iter()
                .find(|(k, _)| *k == c)
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        assert_eq!(keys_of(C::LeftStickUp), vec![b'W', 0x26]);
        assert_eq!(keys_of(C::LeftStickDown), vec![b'S', 0x28]);
        assert_eq!(keys_of(C::LeftStickLeft), vec![b'A', 0x25]);
        assert_eq!(keys_of(C::LeftStickRight), vec![b'D', 0x27]);
        assert!(any_input_held(&[ks(0x26)], 0, &cfg.move_up));
        assert!(any_input_held(&[ks(b'W')], 0, &cfg.move_up));
        assert!(!any_input_held(&[ks(b'X')], 0, &cfg.move_up));

        let unbound = build_bindings(&parse_ini_text("move_up = none\n"), false, 1.0, None).0;
        assert!(unbound.move_up.is_empty());
    }

    #[test]
    fn controls_candidates_add_the_data_folder_last_and_each_place_once() {
        let bin = PathBuf::from("/xiaohu/bin/controls.ini");
        let got: Vec<PathBuf> = controls_candidates(
            vec![
                (PathBuf::from("/xiaohu/controls.ini"), true),
                (bin.clone(), false),
                (bin.clone(), false),
            ],
            std::path::Path::new("/data/7952987A/settings.ini"),
        )
        .into_iter()
        .map(|(p, _)| p)
        .collect();
        assert_eq!(
            got,
            vec![
                PathBuf::from("/xiaohu/controls.ini"),
                bin,
                PathBuf::from("/data/7952987A/controls.ini"),
            ]
        );
    }

    #[test]
    fn controls_candidates_skip_a_settings_file_with_no_folder() {
        let got: Vec<PathBuf> = controls_candidates(
            vec![(PathBuf::from("controls.ini"), true)],
            std::path::Path::new("settings.ini"),
        )
        .into_iter()
        .map(|(p, _)| p)
        .collect();
        assert_eq!(got, vec![PathBuf::from("controls.ini")]);
    }

    #[test]
    fn controls_candidates_take_a_folder_once_whatever_its_case_or_slashes() {
        let got: Vec<PathBuf> = controls_candidates(
            vec![
                (PathBuf::from(r"C:\Games\Xiaohu\controls.ini"), true),
                (PathBuf::from(r"c:\games\xiaohu\CONTROLS.INI"), false),
                (PathBuf::from("c:/Games/Xiaohu/controls.ini"), false),
            ],
            std::path::Path::new(r"C:\GAMES\XIAOHU\settings.ini"),
        )
        .into_iter()
        .map(|(p, _)| p)
        .collect();
        // The first spelling met is the one kept.
        assert_eq!(got, vec![PathBuf::from(r"C:\Games\Xiaohu\controls.ini")]);
    }

    #[test]
    fn driving_radial_wheel_keeps_mouse_triggers_without_ws_latching() {
        let cfg = default_bindings();

        // While driving with the radial wheel open, on-foot mouse triggers
        // (RMB -> LT, LMB -> RT) stay intact for cycling items in a slot,
        // and LMB / RMB must not fire RB / LB.
        for driving_rmb_lb in [false, true] {
            let (mut buttons, mut lt, mut rt, mut ly) = (0u32, 1.0, 0.0, 0.0);
            apply_driving_overrides(
                &cfg,
                &[],
                MB_RIGHT,
                true,
                false,
                driving_rmb_lb,
                &mut buttons,
                &mut lt,
                &mut rt,
                &mut ly,
            );
            assert_eq!((buttons, lt, rt), (0, 1.0, 0.0));

            let (mut buttons, mut lt, mut rt, mut ly) = (0u32, 0.0, 1.0, 0.0);
            apply_driving_overrides(
                &cfg,
                &[],
                MB_LEFT,
                true,
                false,
                driving_rmb_lb,
                &mut buttons,
                &mut lt,
                &mut rt,
                &mut ly,
            );
            assert_eq!((buttons, lt, rt), (0, 0.0, 1.0));
        }

        // Holding W / S while the radial wheel is open must not latch RT / LT
        // (which would otherwise block fresh LMB / RMB clicks or cycle items).
        let ws = [ks(b'W'), ks(b'S')];
        for cinematic in [false, true] {
            let (mut buttons, mut lt, mut rt, mut ly) = (0u32, 0.0, 0.0, 0.0);
            apply_driving_overrides(
                &cfg,
                &ws,
                0,
                true,
                cinematic,
                false,
                &mut buttons,
                &mut lt,
                &mut rt,
                &mut ly,
            );
            assert_eq!(
                (buttons, lt, rt),
                (0, 0.0, 0.0),
                "W/S must not drive LT/RT while radial wheel is open (cinematic={cinematic})"
            );
        }
    }

    #[test]
    fn first_controls_takes_the_first_readable_file_even_when_empty() {
        let root = std::env::temp_dir().join(format!("xiaohu-controls-first-{}", std::process::id()));
        let (high, data) = (root.join("xiaohu"), root.join("data").join("7952987A"));
        std::fs::create_dir_all(&high).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let missing = root.join("bin").join("controls.ini");
        std::fs::write(data.join("controls.ini"), "sensitivity=2.5\n").unwrap();

        // Only the title's data folder has one: it is loaded, its keys read.
        let order = [
            (missing.clone(), false),
            (high.join("controls.ini"), true),
            (data.join("controls.ini"), false),
        ];
        let (found, tried) = first_controls(&order);
        let (path, writable, text) = found.unwrap();
        assert_eq!(path, data.join("controls.ini"));
        assert!(!writable);
        assert_eq!(
            parse_ini_text(&text).get("sensitivity").map(String::as_str),
            Some("2.5")
        );
        assert_eq!(tried.len(), 3);

        // An empty file earlier in the order wins: loaded (no warning), no keys.
        std::fs::write(high.join("controls.ini"), "").unwrap();
        let (found, tried) = first_controls(&order);
        let (path, writable, text) = found.unwrap();
        assert_eq!(path, high.join("controls.ini"));
        assert!(writable);
        assert!(parse_ini_text(&text).is_empty());
        assert_eq!(tried.len(), 2);

        // None anywhere: nothing loaded, every place tried.
        let none = [
            (missing.clone(), false),
            (root.join("nowhere").join("controls.ini"), false),
        ];
        assert_eq!(
            first_controls(&none),
            (
                None,
                none.iter().map(|(p, _)| p.display().to_string()).collect()
            )
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn victory_mnk_resolves_mode_and_seeds_default_bindings() {
        assert_eq!(
            resolve_mnk_backend(Some("1"), None, None),
            MnkBackend::Standard
        );
        assert_eq!(
            resolve_mnk_backend(Some("foxhound"), None, None),
            MnkBackend::FoxHound
        );
        assert_eq!(
            resolve_mnk_backend(Some("mapper"), None, None),
            MnkBackend::Mapper
        );
        assert_eq!(resolve_mnk_backend(Some("0"), None, None), MnkBackend::Off);
        assert_eq!(
            resolve_mnk_backend(Some("off"), None, None),
            MnkBackend::Off
        );
        assert_eq!(
            resolve_mnk_backend(Some("pad"), None, None),
            MnkBackend::Off
        );
        // Unset / blank = the default, ON since 3.1.12.
        assert_eq!(resolve_mnk_backend(Some(""), None, None), MnkBackend::Standard);
        assert_eq!(resolve_mnk_backend(None, None, None), MnkBackend::Standard);
        assert_eq!(resolve_mnk_backend(None, Some("auto"), None), MnkBackend::Standard);
        assert!(mnk_chosen_by_default(None, None, None, None));
        assert!(mnk_chosen_by_default(Some(" "), Some("auto"), None, None));
        assert!(!mnk_chosen_by_default(Some("1"), None, None, None));
        assert!(!mnk_chosen_by_default(None, Some("mnk"), None, None));
        assert!(!mnk_chosen_by_default(None, None, Some(OsStr::new("b.ini")), None));
        assert!(!mnk_chosen_by_default(None, None, None, Some("suggested")));
        assert!(!parse_follow_device(None, None));
        assert!(!parse_follow_device(Some(OsStr::new("0")), None));
        assert!(!parse_follow_device(Some(OsStr::new("off")), None));
        assert!(!parse_follow_device(Some(OsStr::new("bogus")), None));
        for on in ["1", "on", "true", "yes", " ON ", "\"1\""] {
            assert!(parse_follow_device(Some(OsStr::new(on)), None), "xiaohu={on:?}");
            assert!(parse_follow_device(None, Some(OsStr::new(on))), "victory={on:?}");
        }
        assert!(!parse_follow_device(Some(OsStr::new("0")), Some(OsStr::new("1"))));
        assert!(parse_follow_device(Some(OsStr::new("1")), Some(OsStr::new("0"))));
        assert!(parse_follow_device(Some(OsStr::new(" ")), Some(OsStr::new("1"))));
        assert_eq!(resolve_controls_mode(true, true, false), ControlsMode::Mnk);
        assert_eq!(resolve_controls_mode(true, false, false), ControlsMode::Mnk);
        assert_eq!(resolve_controls_mode(true, true, true), ControlsMode::Auto);
        assert_eq!(resolve_controls_mode(true, false, true), ControlsMode::Mnk);
        assert_eq!(resolve_controls_mode(false, true, false), ControlsMode::Pad);
        assert_eq!(resolve_controls_mode(false, false, false), ControlsMode::Pad);
        assert_eq!(resolve_controls_mode(false, true, true), ControlsMode::Pad);
        assert_eq!(resolve_controls_mode(false, false, true), ControlsMode::Pad);
        assert_eq!(
            resolve_mnk_backend(None, Some("mnk"), None),
            MnkBackend::Standard
        );
        assert_eq!(
            resolve_mnk_backend(None, Some("foxhound"), None),
            MnkBackend::FoxHound
        );
        assert_eq!(
            resolve_mnk_backend(None, Some("pad"), None),
            MnkBackend::Off
        );
        assert_eq!(
            resolve_mnk_backend(None, None, Some(OsStr::new("bindings.ini"))),
            MnkBackend::Standard
        );
        assert_eq!(
            resolve_mnk_backend(Some("0"), None, Some(OsStr::new("bindings.ini"))),
            MnkBackend::Off
        );
        assert_eq!(
            resolve_mnk_backend(Some("foxhound"), None, Some(OsStr::new("bindings.ini"))),
            MnkBackend::FoxHound
        );

        let dir = std::env::temp_dir().join(format!("xiaohu-mnk-seed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            resolve_victory_bindings_path(None, None, Some(dir.as_os_str()), None),
            None
        );
        let seeded = resolve_victory_bindings_path(None, Some("1"), Some(dir.as_os_str()), None)
            .expect("VICTORY_MNK=1 must resolve and seed bindings.ini");
        assert_eq!(seeded, dir.join("bindings.ini"));
        assert!(seeded.is_file());

        let parsed = parse_ini_text(&std::fs::read_to_string(&seeded).unwrap());
        let (cfg, sens, use_bindings_scale) = build_bindings(&parsed, true, 1.0, None);
        assert!(cfg.explicit_mouse_binds);
        assert!(use_bindings_scale);
        assert_eq!(cfg.right_trigger_vks, vec![VK_LBUTTON]);
        assert_eq!(cfg.left_trigger_vks, vec![VK_RBUTTON]);
        assert!(cfg.buttons.contains(&(VK_MBUTTON, RIGHT_STICK)));
        assert!(cfg.buttons.contains(&(b'F', Y)));
        assert!((sens - 0.135).abs() < 1e-4);
        assert!(!cfg.buttons.iter().any(|&(vk, _)| matches!(
            vk,
            b'P' | b'M' | b'E' | b'1' | b'2' | b'3' | b'4'
        )));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_save_path_stays_inside_user_config_folder() {
        assert_eq!(default_controls_save_path_for(None, None, None, None), None);
        assert_eq!(
            default_controls_save_path_for(None, None, None, Some(OsStr::new(r"E:\AppData"))),
            Some(PathBuf::from(r"E:\AppData\victory\controls.ini"))
        );
        assert_eq!(
            default_controls_save_path_for(
                None,
                None,
                Some(OsStr::new(r"E:\CustomHome")),
                Some(OsStr::new(r"E:\AppData")),
            ),
            Some(PathBuf::from(r"E:\CustomHome\controls.ini"))
        );
        assert_eq!(
            default_controls_save_path_for(
                Some(OsStr::new(r"E:\explicit\bindings.ini")),
                None,
                None,
                None,
            ),
            Some(PathBuf::from(r"E:\explicit\bindings.ini"))
        );
    }

    #[test]
    fn keyboard_right_stick_defaults_custom_and_mouse_button() {
        let defaults = build_bindings(&HashMap::new(), false, 1.0, None).0;
        assert_eq!(keyboard_right_stick(&defaults, &[ks(b'I')], 0, false), (0.0, 1.0));
        assert_eq!(keyboard_right_stick(&defaults, &[ks(b'K')], 0, false), (0.0, -1.0));
        assert_eq!(keyboard_right_stick(&defaults, &[ks(b'J')], 0, false), (-1.0, 0.0));
        assert_eq!(keyboard_right_stick(&defaults, &[ks(b'L')], 0, false), (1.0, 0.0));
        let (x, y) = keyboard_right_stick(&defaults, &[ks(b'I'), ks(b'L')], 0, false);
        assert!((x.hypot(y) - 1.0).abs() < 1e-5);

        let custom = build_bindings(
            &parse_ini_text(
                "right_stick_up = U\nright_stick_down = N\nright_stick_left = H\nright_stick_right = K\n",
            ),
            false,
            1.0,
            None,
        )
        .0;
        assert_eq!(keyboard_right_stick(&custom, &[ks(b'U')], 0, false), (0.0, 1.0));
        assert_eq!(keyboard_right_stick(&custom, &[ks(b'K')], 0, false), (1.0, 0.0));

        // A mouse button bound to a direction moves the stick like a key.
        let mouse = build_bindings(&parse_ini_text("right_stick_left = Mouse4\n"), false, 1.0, None).0;
        assert_eq!(keyboard_right_stick(&mouse, &[], MB_X1, false), (-1.0, 0.0));
        assert_eq!(keyboard_right_stick(&mouse, &[], 0, false), (0.0, 0.0));
    }

    #[test]
    fn save_atomic_uses_unique_temp_and_preserves_existing_file_on_error() {
        let dir = std::env::temp_dir().join(format!("xiaohu-atomic-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let path = dir.join("bindings.ini.new");
        let t1 = temp_save_path(&path);
        let t2 = temp_save_path(&path);
        assert_ne!(t1, path);
        assert_ne!(t1, t2);
        save_atomic(&path, "Sensitivity = 0.135\n").expect("first save");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "Sensitivity = 0.135\n"
        );
        save_atomic(&path, "Sensitivity = 0.200\n").expect("second save");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "Sensitivity = 0.200\n"
        );
        // Attempting to save over a directory must fail cleanly without leaving a stray .tmp.
        let bad = dir.join("blocked");
        std::fs::create_dir_all(&bad).unwrap();
        assert!(save_atomic(&bad, "x = 1\n").is_err());
        let stray_tmps = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(stray_tmps, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn first_controls_save_creates_a_missing_file_and_preserves_an_unread_file() {
        let dir = std::env::temp_dir().join(format!("xiaohu-controls-first-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("controls.ini");
        save_atomic_as(&path, "jump = E", false).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "jump = E");
        // Another writer won after our complete first save was staged.
        let other = dir.join("other.new");
        std::fs::write(&other, "invert_y = 1").unwrap();
        assert!(publish_new(&other, &path).is_err());
        assert!(save_atomic_as(&path, "invert_y = 1", false).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "jump = E");
        // A refused first save leaves no temp file behind.
        let stray_tmps = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(stray_tmps, 0);
        // Once the file is the store's, a save replaces it.
        save_atomic_as(&path, "invert_y = 1", true).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "invert_y = 1");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn editing_controls_keeps_the_utf8_bom_and_updates_the_first_key_once() {
        let raw = "\u{FEFF}invert_y = off\r\njump = E\r\ninvert_y = on\r\n";
        let edited = upsert_ini_key(raw, "invert_y", &[], "0");
        assert_eq!(edited, "\u{FEFF}invert_y = 0\r\njump = E\r\n");
        assert_eq!(remove_ini_keys(&edited, &["jump"]), "\u{FEFF}invert_y = 0\r\n");
    }

    #[test]
    fn editing_a_later_key_keeps_one_utf8_bom_on_the_first_line() {
        let raw = "\u{FEFF}jump = E\r\ninvert_y = off\r\n";
        let edited = upsert_ini_key(raw, "invert_y", &[], "1");
        assert_eq!(edited, "\u{FEFF}jump = E\r\ninvert_y = 1\r\n");
        assert_eq!(remove_ini_keys(&edited, &["invert_y"]), "\u{FEFF}jump = E\r\n");
    }

    #[test]
    fn modern_default_binds_no_flight_or_drag_keys() {
        let b = build_bindings(&HashMap::new(), false, 1.0, None).0;
        assert!(!b.flight.any());
        assert!(b.left_drag_vks.is_empty() && b.right_drag_vks.is_empty());
        // The Modern PC profile is still a file that binds nothing.
        assert_eq!(infer_profile(&HashMap::new(), false), Profile::Modern);
        let mut modern = HashMap::new();
        modern.insert("profile".to_owned(), "modern".to_owned());
        assert_eq!(with_preset_additions(&modern, Profile::Modern), modern);
    }

    #[test]
    fn classic_preset_flies_with_letter_keys_and_the_numpad() {
        let b = build_bindings(&preset_map(Profile::Classic), false, 1.0, None).0;
        let f = &b.flight;
        assert_eq!(f.throttle_up, vec![b'W', 0x6B]);
        assert_eq!(f.throttle_down, vec![b'S', 0x6D]);
        assert_eq!(f.yaw_left, vec![b'A', 0x67]);
        assert_eq!(f.yaw_right, vec![b'D', 0x69]);
        assert_eq!(f.pitch_down, vec![0x68, b'I']);
        assert_eq!(f.pitch_up, vec![0x65, b'K']);
        assert_eq!(f.roll_left, vec![0x64, b'J']);
        assert_eq!(f.roll_right, vec![0x66, b'L']);
        assert_eq!(f.fire, vec![0x20, 0x60]);
        assert_eq!(f.gear, vec![b'G']);
        // No key does two flight actions.
        let all: Vec<u8> = f.all().collect();
        let mut unique = all.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(all.len(), unique.len(), "a key is bound to two flight actions: {all:?}");
        assert_eq!(b.left_drag_vks, vec![0x05]);
        assert_eq!(b.right_drag_vks, vec![0x06]);
        for k in PRESET_ADDITIONS {
            assert!(CLASSIC_PRESET.iter().any(|&(n, _)| n == *k), "{k} is not in the preset");
            assert!(CONTROLS.iter().any(|m| m.key == *k && m.default_text == "none"), "{k}: unbound by default");
        }
    }

    #[test]
    fn a_classic_file_from_before_preset_additions_stays_classic_and_takes_them() {
        // The user's file: profile = classic with the layout as it shipped.
        let mut old = preset_map(Profile::Classic);
        for k in PRESET_ADDITIONS {
            old.remove(*k);
        }
        old.insert("profile".to_owned(), "classic".to_owned());
        assert_eq!(infer_profile(&old, false), Profile::Classic);
        let filled = with_preset_additions(&old, Profile::Classic);
        assert_eq!(filled.get("flight_pitch_down").map(String::as_str), Some("NUM8, I"));
        assert_eq!(filled.get("left_stick_drag").map(String::as_str), Some("MOUSE4"));
        assert_eq!(filled.get("radio_wheel").map(String::as_str), Some("Q"));
        assert_eq!(filled.get("headlights").map(String::as_str), Some("H"));
        let bindings = build_bindings(&filled, false, 1.0, None).0;
        assert_eq!(bindings.radio_vks, vec![b'Q']);
        assert_eq!(bindings.headlights_vks, vec![b'H']);
        // Without the profile line, the old exact layout is Classic PC too.
        old.remove("profile");
        assert_eq!(infer_profile(&old, false), Profile::Classic);
        // An edited old binding is still Custom; additions are not forced on Custom.
        old.insert("jump".to_owned(), "J".to_owned());
        assert_eq!(infer_profile(&old, false), Profile::Custom);
        assert!(
            !build_bindings(&with_preset_additions(&old, Profile::Custom), false, 1.0, None)
                .0
                .flight
                .any()
        );
        // A flight key the user cleared is respected (not refilled): Custom.
        let mut cleared = preset_map(Profile::Classic);
        cleared.insert("profile".to_owned(), "classic".to_owned());
        cleared.insert("flight_pitch_down".to_owned(), "none".to_owned());
        assert_eq!(infer_profile(&cleared, false), Profile::Custom);
    }

    #[test]
    fn stock_classic_preset_additions_upgrade_and_custom_bindings_stay() {
        let mut stock = preset_entries(Profile::Classic);
        stock.remove("radio_wheel");
        stock.remove("headlights");
        for &(key, value) in PREVIOUS_CLASSIC_FLIGHT {
            stock.insert(key.into(), value.into());
        }
        stock.insert("profile".into(), "classic".into());

        let load = |entries: &mut HashMap<String, String>| {
            let mut text: String = entries.iter().map(|(key, value)| format!("{key} = {value}\n")).collect();
            load_profile(&mut text, entries, false)
        };
        let mut custom = stock.clone();
        custom.insert("flight_pitch_up".into(), "T".into());
        assert_eq!(load(&mut custom), Profile::Custom);
        assert_eq!(build_bindings(&custom, false, 1.0, None).0.flight.pitch_up, vec![b'T']);
        assert!(!custom.contains_key("radio_wheel"));
        assert!(!custom.contains_key("headlights"));

        let mut compact = stock.clone();
        compact.remove("flight_pitch_up");
        compact.insert("flightpitchup".into(), "T".into());
        assert_eq!(load(&mut compact), Profile::Custom);
        assert_eq!(build_bindings(&compact, false, 1.0, None).0.flight.pitch_up, vec![b'T']);

        let mut pre_flight = preset_entries(Profile::Classic);
        for &key in PRESET_ADDITIONS {
            pre_flight.remove(key);
        }
        pre_flight.insert("profile".into(), "classic".into());
        assert_eq!(load(&mut pre_flight), Profile::Classic);
        assert_eq!(
            build_bindings(&pre_flight, false, 1.0, None).0,
            build_bindings(&preset_entries(Profile::Classic), false, 1.0, None).0
        );

        assert_eq!(load(&mut stock), Profile::Classic);
        assert_eq!(
            build_bindings(&stock, false, 1.0, None).0,
            build_bindings(&preset_entries(Profile::Classic), false, 1.0, None).0
        );
    }

    #[test]
    fn switching_to_modern_removes_flight_and_drag_keys() {
        let mut text = "sensitivity = 2.0\nflight_pitch_down = NUM8\nleft_stick_drag = MOUSE4\nprofile = classic\n".to_owned();
        let mut entries = parse_ini_text(&text);
        apply_profile_to(&mut text, &mut entries, Profile::Modern);
        let parsed = parse_ini_text(&text);
        assert!(!parsed.contains_key("flight_pitch_down"));
        assert!(!parsed.contains_key("left_stick_drag"));
        assert_eq!(parsed.get("sensitivity").map(String::as_str), Some("2.0"));
        apply_profile_to(&mut text, &mut entries, Profile::Classic);
        let parsed = parse_ini_text(&text);
        assert_eq!(parsed.get("flight_roll_right").map(String::as_str), Some("NUM6, L"));
        assert_eq!(infer_profile(&parsed, false), Profile::Classic);
    }

    fn fly(b: &Bindings, keys: &[KeyState], mb: u32) -> (u32, f32, f32, f32, f32) {
        let mut buttons = eval_flight_buttons(b, keys, mb, true);
        let (mut lt, mut rt) = (0.0, 0.0);
        let mut lx = 0.0;
        let mut ly = 0.0;
        apply_flight_overrides(b, keys, mb, &mut buttons, &mut lt, &mut rt, &mut lx, &mut ly);
        (buttons, lt, rt, lx, ly)
    }

    #[test]
    fn pilot_seat_keys_map_to_pad_flight_controls() {
        let b = build_bindings(&preset_map(Profile::Classic), false, 1.0, None).0;
        // Pitch and roll stay independent of throttle.
        for vk in [0x68, b'I'] {
            assert_eq!(fly(&b, &[ks(vk)], 0), (0, 0.0, 0.0, 0.0, 1.0));
        }
        for vk in [0x65, b'K'] {
            assert_eq!(fly(&b, &[ks(vk)], 0), (0, 0.0, 0.0, 0.0, -1.0));
        }
        for vk in [0x64, b'J'] {
            assert_eq!(fly(&b, &[ks(vk)], 0), (0, 0.0, 0.0, -1.0, 0.0));
        }
        for vk in [0x66, b'L'] {
            assert_eq!(fly(&b, &[ks(vk)], 0), (0, 0.0, 0.0, 1.0, 0.0));
        }
        // Yaw sends the game's rudder buttons with the left stick centered.
        for vk in [b'A', 0x67] {
            assert_eq!(fly(&b, &[ks(vk)], 0), (X, 0.0, 0.0, 0.0, 0.0));
        }
        for vk in [b'D', 0x69] {
            assert_eq!(fly(&b, &[ks(vk)], 0), (B, 0.0, 0.0, 0.0, 0.0));
        }
        for vk in [b'W', 0x6B] {
            assert_eq!(fly(&b, &[ks(vk)], 0), (0, 0.0, 1.0, 0.0, 0.0));
        }
        for vk in [b'S', 0x6D] {
            assert_eq!(fly(&b, &[ks(vk)], 0), (0, 1.0, 0.0, 0.0, 0.0));
        }
        // Takeoff: keep W held and pull up with either pitch key, no mouse buttons.
        for vk in [0x65, b'K'] {
            let held = [ks(b'W'), ks(vk)];
            assert_eq!(fly(&b, &held, 0), (0, 0.0, 1.0, 0.0, -1.0));
            assert_eq!(keyboard_right_stick(&b, &held, 0, true), (0.0, 0.0));
        }
        // Helicopter: climb and pitch forward together, without mouse input.
        assert_eq!(fly(&b, &[ks(b'W'), ks(b'I')], 0), (0, 0.0, 1.0, 0.0, 1.0));
        assert_eq!(fly(&b, &[ks(b'S'), ks(b'I')], 0), (0, 1.0, 0.0, 0.0, 1.0));
        // Space / Num0 fire (RB), it does not jump / handbrake (A).
        for vk in [0x20, 0x60] {
            assert_eq!(fly(&b, &[ks(vk)], 0).0, RIGHT_SHOULDER);
        }
        // G landing gear (L3), not walk.
        assert_eq!(fly(&b, &[ks(b'G')], 0).0, LEFT_STICK);
        // LMB / RMB keep RT / LT (the triggers mnk_pad sets are not cleared).
        let (mut buttons, mut lt, mut rt, mut lx, mut ly) = (0, 1.0, 1.0, 0.0, 0.0);
        apply_flight_overrides(&b, &[], MB_LEFT | MB_RIGHT, &mut buttons, &mut lt, &mut rt, &mut lx, &mut ly);
        assert_eq!((lt, rt), (1.0, 1.0));
        // Diagonals: nose up + roll right together.
        let (_, _, _, lx, ly) = fly(&b, &[ks(0x65), ks(0x66)], 0);
        assert_eq!((lx, ly), (1.0, -1.0));
        // The key and its numpad twin together do not double the stick.
        assert_eq!(fly(&b, &[ks(b'I'), ks(0x68)], 0).4, 1.0);
    }

    #[test]
    fn classic_pc_w_and_s_drive_independent_aircraft_throttle() {
        let classic = build_bindings(&preset_map(Profile::Classic), false, 1.0, None).0;
        // W = throttle up / helicopter climb (RT), S = throttle down / descend (LT), stick centered.
        assert_eq!(fly(&classic, &[ks(b'W')], 0), (0, 0.0, 1.0, 0.0, 0.0));
        assert_eq!(fly(&classic, &[ks(b'S')], 0), (0, 1.0, 0.0, 0.0, 0.0));
        // Plane takeoff: W + K (or Num5) holds RT and pulls nose up without spinning the camera.
        for vk in [0x65, b'K'] {
            let held = [ks(b'W'), ks(vk)];
            assert_eq!(fly(&classic, &held, 0), (0, 0.0, 1.0, 0.0, -1.0));
            assert_eq!(keyboard_right_stick(&classic, &held, 0, true), (0.0, 0.0));
        }
        // Helicopter: climb (W) or descend (S) while tilting nose forward (I).
        assert_eq!(fly(&classic, &[ks(b'W'), ks(b'I')], 0), (0, 0.0, 1.0, 0.0, 1.0));
        assert_eq!(fly(&classic, &[ks(b'S'), ks(b'I')], 0), (0, 1.0, 0.0, 0.0, 1.0));
        // Modern PC and Suggested keep flight_* unbound so W/S remain Left Stick pitch and LMB/RMB remain RT/LT.
        let modern = build_bindings(&HashMap::new(), false, 1.0, None).0;
        let suggested = build_bindings(&preset_map(Profile::Suggested), false, 1.0, None).0;
        assert!(!modern.flight.any());
        assert!(!suggested.flight.any());
    }

    #[test]
    fn flight_keys_win_over_their_on_foot_button_and_free_move_keys_still_steer() {
        // Custom: Num8 also bound to D-pad Up, W left as a move key only.
        let b = build_bindings(
            &parse_ini_text("dpad_up = NUM8\nflight_pitch_down = NUM8\nflight_yaw_left = Q\n"),
            false,
            1.0,
            None,
        )
        .0;
        let (buttons, _, rt, _, ly) = fly(&b, &[ks(0x68)], 0);
        assert_eq!(buttons & UP, 0, "Num8 flies, it does not press D-pad Up");
        assert_eq!(ly, 1.0);
        assert_eq!(rt, 0.0);
        // Q is yaw (X), not cover (RB); W still pushes the left stick.
        assert_eq!(fly(&b, &[ks(b'Q')], 0).0, X);
        assert_eq!(fly(&b, &[ks(b'W')], 0).4, 1.0);
        // Off the pilot seat nothing changes: Num8 is D-pad Up, Q is cover.
        assert_eq!(eval_buttons(&b, &[ks(0x68)], 0, Seat::None, false, false), UP);
        assert_eq!(eval_buttons(&b, &[ks(b'Q')], 0, Seat::None, false, false), RIGHT_SHOULDER);
    }

    #[test]
    fn flight_keys_accept_compact_spelling() {
        let b = build_bindings(
            &parse_ini_text(
                "FlightPitchDown = Num8\nflightyawleft = Q\nFlightFire = Mouse4, Space\nflightgear = G\n",
            ),
            false,
            1.0,
            None,
        )
        .0;
        assert_eq!(b.flight.pitch_down, vec![0x68]);
        assert_eq!(b.flight.yaw_left, vec![b'Q']);
        assert_eq!(parse_vk("NumAdd"), Some(0x6B));
        assert_eq!(vk_name(0x6D), "NumSubtract");
        assert_eq!(b.flight.fire, vec![0x05, 0x20]);
        assert_eq!(b.flight.gear, vec![b'G']);
        // Flying with a fire key: Space does not also jump, and Mouse4 is not LB.
        assert_eq!(fly(&b, &[ks(0x20)], 0).0, RIGHT_SHOULDER);
        assert_eq!(fly(&b, &[], MB_X1).0, RIGHT_SHOULDER);
    }

    #[test]
    fn puzzle_drag_holds_its_place_and_turns_round_the_rim() {
        let range = 400.0;
        // 200 counts right: half a stick, held while the mouse rests.
        let p = drag_step((0.0, 0.0), 200.0, 0.0, range, false);
        assert!((p.0 - 0.5).abs() < 1e-6 && p.1 == 0.0);
        assert_eq!(drag_step(p, 0.0, 0.0, range, false), p);
        // Mouse up (negative counts) is stick up; invert_y flips it.
        assert!(drag_step((0.0, 0.0), 0.0, -400.0, range, false).1 > 0.99);
        assert!(drag_step((0.0, 0.0), 0.0, -400.0, range, true).1 < -0.99);
        // Pushed past the rim it stays on the unit circle and turns with the mouse.
        let rim = drag_step((0.0, 0.0), 4000.0, 0.0, range, false);
        assert!((rim.0 - 1.0).abs() < 1e-6);
        let turned = drag_step(rim, 0.0, -400.0, range, false);
        assert!((turned.0.hypot(turned.1) - 1.0).abs() < 1e-5);
        assert!(turned.1 > 0.5, "moving up at the right rim turns it upward");
        // Output: tiny drags rest, others clear the dead zone keeping the angle.
        assert_eq!(drag_output((0.01, 0.0)), (0.0, 0.0));
        let o = drag_output((0.1, 0.1));
        assert!((o.0 - o.1).abs() < 1e-6 && o.0.hypot(o.1) > DRAG_DEAD_ZONE);
        let full = drag_output((1.0, 0.0));
        assert!((full.0 - 1.0).abs() < 1e-6);
    }

    #[test]
    fn puzzle_drag_recenters_on_release_and_starts_from_the_center() {
        let mut slot = None;
        assert!(advance_drag(&mut slot, true, 400.0, 0.0, 400.0, false).is_some());
        let held = advance_drag(&mut slot, true, 0.0, 0.0, 400.0, false).unwrap();
        assert!((held.0 - 1.0).abs() < 1e-5 && held.1 == 0.0, "held where the mouse left it");
        assert_eq!(advance_drag(&mut slot, false, 50.0, 0.0, 400.0, false), None);
        assert_eq!(slot, None);
        let again = advance_drag(&mut slot, true, 0.0, 0.0, 400.0, false);
        assert_eq!(again, Some((0.0, 0.0)), "a new hold starts centered");
    }

    #[test]
    fn with_both_drags_held_the_mouse_moves_only_the_one_pressed_last() {
        let mut d = DragSticks::default();
        let (left, right) = advance_drags(&mut d, true, false, 400.0, 0.0, 400.0, false);
        assert!(left.is_some_and(|l| (l.0 - 1.0).abs() < 1e-5) && right.is_none());
        let (left, right) = advance_drags(&mut d, true, true, -400.0, 0.0, 400.0, false);
        assert!(left.is_some_and(|l| (l.0 - 1.0).abs() < 1e-5), "the left stick stays right");
        assert!(right.is_some_and(|r| (r.0 + 1.0).abs() < 1e-5), "the right stick goes left");
        let (left, right) = advance_drags(&mut d, true, true, 0.0, -400.0, 400.0, false);
        assert!(left.is_some_and(|l| (l.0 - 1.0).abs() < 1e-5));
        assert!(right.is_some_and(|r| r.1 > 0.5), "the newest drag keeps the mouse");
        let (left, right) = advance_drags(&mut d, true, false, 0.0, 400.0, 400.0, false);
        assert!(right.is_none());
        assert!(left.is_some_and(|l| l.1 < -0.5), "alone again, the left drag takes the mouse back");
    }

    #[test]
    fn side_buttons_bound_to_a_drag_do_not_press_lb_rb_or_show_in_prompts() {
        let b = build_bindings(&preset_map(Profile::Classic), false, 1.0, None).0;
        assert_eq!(eval_buttons(&b, &[], MB_X1, Seat::None, false, true), 0);
        assert_eq!(eval_buttons(&b, &[], MB_X2, Seat::None, false, true), 0);
        use xiaohu_core::pad::PadControl as C;
        let bound = bound_keys_of(&b);
        assert!(!keys_of(&bound, C::LeftShoulder).contains(&0x05));
        assert!(!keys_of(&bound, C::RightShoulder).contains(&0x06));
        // Modern PC default: the side buttons are still LB / RB.
        let d = default_bindings();
        assert_eq!(eval_buttons(&d, &[], MB_X1, Seat::None, false, true), LEFT_SHOULDER);
        assert_eq!(eval_buttons(&d, &[], MB_X2, Seat::None, false, true), RIGHT_SHOULDER);
    }

    #[test]
    fn raw_input_retarget_and_capture_ownership_policies() {
        // Null HWND never triggers registration; initial non-null HWND does.
        assert!(!needs_raw_input_registration(0, 0, false));
        assert!(!needs_raw_input_registration(0, 0, true));
        assert!(!needs_raw_input_registration(0x1000, 0, true));
        assert!(needs_raw_input_registration(0, 0x1000, false));
        assert!(needs_raw_input_registration(0, 0x1000, true));

        // Same HWND never re-registers even with `force_retarget = true`.
        assert!(!needs_raw_input_registration(0x1000, 0x1000, false));
        assert!(!needs_raw_input_registration(0x1000, 0x1000, true));

        // Distinct HWND only retargets when `force_retarget = true`.
        assert!(!needs_raw_input_registration(0x1000, 0x2000, false));
        assert!(needs_raw_input_registration(0x1000, 0x2000, true));

        // Active capture ownership requires `captured == true`, non-null HWND, and exact match.
        assert!(!active_capture_matches(false, 0, 0));
        assert!(!active_capture_matches(false, 0x2000, 0x2000));
        assert!(!active_capture_matches(true, 0, 0));
        assert!(!active_capture_matches(true, 0, 0x1000));
        assert!(!active_capture_matches(true, 0x2000, 0));
        assert!(active_capture_matches(true, 0x2000, 0x2000));
        assert!(!active_capture_matches(true, 0x2000, 0x1000));

        // Window focus ownership rejects null HWNDs and falls back to RAW_INPUT_HWND when released for F1/F10/map.
        assert!(!owns_window_focus(0, 0, 0));
        assert!(!owns_window_focus(0x2000, 0x2000, 0));
        assert!(owns_window_focus(0x2000, 0x1000, 0x2000));
        assert!(!owns_window_focus(0x2000, 0x1000, 0x1000));
        assert!(owns_window_focus(0, 0, 0x1000));
        assert!(owns_window_focus(0, 0x2000, 0x2000));
        assert!(!owns_window_focus(0, 0x2000, 0x1000));
    }

    #[cfg(windows)]
    struct MockOsGuard;

    #[cfg(windows)]
    impl MockOsGuard {
        fn install() -> Self {
            let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(MockOsState {
                register_result: true,
                can_capture_result: true,
                register_hook: None,
                raw_mouse_delta: None,
                ops: Vec::new(),
                thread_cursor_counts: HashMap::new(),
                foreground: 0,
                clip_strayed: false,
                button_down: false,
            });
            Self
        }

        fn set_foreground(hwnd: usize) {
            let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mock) = guard.as_mut() {
                mock.foreground = hwnd;
            }
        }

        fn set_register_result(ok: bool) {
            let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mock) = guard.as_mut() {
                mock.register_result = ok;
            }
        }

        fn set_can_capture_result(ok: bool) {
            let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mock) = guard.as_mut() {
                mock.can_capture_result = ok;
            }
        }

        fn set_register_hook(hook: Option<RegisterHook>) {
            let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mock) = guard.as_mut() {
                mock.register_hook = hook;
            }
        }

        fn set_raw_mouse_delta(delta: Option<(i32, i32)>) {
            let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mock) = guard.as_mut() {
                mock.raw_mouse_delta = delta;
            }
        }

        fn take_ops() -> Vec<MockOsOp> {
            let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_mut()
                .map(|mock| std::mem::take(&mut mock.ops))
                .unwrap_or_default()
        }

        fn thread_cursor_counts(tid: std::thread::ThreadId) -> (usize, usize) {
            let guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .as_ref()
                .and_then(|mock| mock.thread_cursor_counts.get(&tid).copied())
                .unwrap_or((0, 0))
        }
    }

    #[cfg(windows)]
    impl Drop for MockOsGuard {
        fn drop(&mut self) {
            let mut guard = MOCK_OS.lock().unwrap_or_else(|e| e.into_inner());
            *guard = None;
        }
    }

    #[cfg(windows)]
    struct CaptureStateReset {
        prev_presenter_handler: Option<xiaohu_gpu::WindowMessageHandler>,
        install_presenter: bool,
        captured: bool,
        raw_input_hwnd: usize,
        capture_hwnd: usize,
        thread_hidden_by_hwnd: usize,
        mnk_test_override: u8,
        controls_follow_device_test_override: u8,
        manual_uncaptured: bool,
        rebind_capturing: bool,
        map_released: bool,
        map_active_for_test: bool,
        map_open_hint: bool,
        last_map_poll_us: u64,
        focus_released: bool,
        front_wait: u64,
        retake_attempts: u32,
        retake_last_us: u64,
        pad_last_active: bool,
        uncaptured_mouse_xy: u32,
        uncaptured_mouse_xy_valid: bool,
        menu_open: bool,
        menu_capture: u8,
        mouse_buttons: u32,
        key_latch: [u64; 4],
        right_stick_mouse_active: bool,
        raw_motion: u64,
        wheel_accum: i32,
        radio_wheel_latch: u8,
        analog_triggers: bool,
        trigger_levels: (f32, f32, Option<Instant>),
    }

    #[cfg(windows)]
    impl CaptureStateReset {
        fn save_and_reset(install_presenter: bool) -> Self {
            let prev_presenter_handler = if install_presenter {
                xiaohu_gpu::on_presenter_message(Some(handle_presenter_message))
            } else {
                None
            };
            let analog_triggers = ANALOG_TRIGGERS.swap(false, Ordering::Relaxed);
            let trigger_levels = {
                let mut levels = TRIGGER_LEVELS.lock().unwrap_or_else(|e| e.into_inner());
                let saved = (levels.left, levels.right, levels.last);
                reset_trigger_levels(&mut levels);
                saved
            };
            let saved = Self {
                prev_presenter_handler,
                install_presenter,
                captured: CAPTURED.load(Ordering::Relaxed),
                raw_input_hwnd: raw_input_hwnd(),
                capture_hwnd: CAPTURE_HWND.load(Ordering::Relaxed),
                thread_hidden_by_hwnd: thread_hidden_by_hwnd(),
                mnk_test_override: MNK_TEST_OVERRIDE.load(Ordering::Relaxed),
                controls_follow_device_test_override: CONTROLS_FOLLOW_DEVICE_TEST_OVERRIDE
                    .load(Ordering::Relaxed),
                manual_uncaptured: MANUAL_UNCAPTURED.load(Ordering::Relaxed),
                rebind_capturing: REBIND_CAPTURING.load(Ordering::Relaxed),
                map_released: MAP_RELEASED.load(Ordering::Relaxed),
                map_active_for_test: crate::mapmouse::map_active_for_test(),
                map_open_hint: MAP_OPEN_HINT.load(Ordering::Relaxed),
                last_map_poll_us: LAST_MAP_POLL_US.load(Ordering::Relaxed),
                focus_released: FOCUS_RELEASED.load(Ordering::Relaxed),
                front_wait: FRONT_WAIT.load(Ordering::Relaxed),
                retake_attempts: RETAKE_ATTEMPTS.load(Ordering::Relaxed),
                retake_last_us: RETAKE_LAST_US.load(Ordering::Relaxed),
                pad_last_active: PAD_LAST_ACTIVE.load(Ordering::Relaxed),
                uncaptured_mouse_xy: UNCAPTURED_MOUSE_XY.load(Ordering::Relaxed),
                uncaptured_mouse_xy_valid: UNCAPTURED_MOUSE_XY_VALID.load(Ordering::Relaxed),
                menu_open: crate::settings::is_open(),
                menu_capture: MENU_CAPTURE.load(Ordering::Relaxed),
                mouse_buttons: MOUSE_BUTTONS.load(Ordering::Relaxed),
                key_latch: std::array::from_fn(|i| KEY_LATCH[i].load(Ordering::Relaxed)),
                right_stick_mouse_active: RIGHT_STICK_MOUSE_ACTIVE.load(Ordering::Relaxed),
                raw_motion: RAW_MOTION.load(Ordering::Relaxed),
                wheel_accum: WHEEL_ACCUM.load(Ordering::Relaxed),
                radio_wheel_latch: RADIO_WHEEL_LATCH.load(Ordering::Relaxed),
                analog_triggers,
                trigger_levels,
            };
            MNK_TEST_OVERRIDE.store(2, Ordering::Relaxed);
            CONTROLS_FOLLOW_DEVICE_TEST_OVERRIDE.store(0, Ordering::Relaxed);
            MANUAL_UNCAPTURED.store(false, Ordering::Relaxed);
            REBIND_CAPTURING.store(false, Ordering::Relaxed);
            MAP_RELEASED.store(false, Ordering::Relaxed);
            crate::mapmouse::set_map_active_for_test(false);
            MAP_OPEN_HINT.store(false, Ordering::Relaxed);
            LAST_MAP_POLL_US.store(0, Ordering::Relaxed);
            FOCUS_RELEASED.store(false, Ordering::Relaxed);
            FRONT_WAIT.store(FRONT_DONE, Ordering::Relaxed);
            reset_retake_backoff();
            PAD_LAST_ACTIVE.store(false, Ordering::Relaxed);
            UNCAPTURED_MOUSE_XY_VALID.store(false, Ordering::Relaxed);
            crate::settings::set_menu_open_for_test(false);
            MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);
            CAPTURED.store(false, Ordering::Relaxed);
            *RAW_INPUT_HWND.lock().unwrap_or_else(|e| e.into_inner()) = 0;
            CAPTURE_HWND.store(0, Ordering::Relaxed);
            set_thread_hidden_by_hwnd_for_test(0);
            MOUSE_BUTTONS.store(0, Ordering::Relaxed);
            clear_key_latch();
            RIGHT_STICK_MOUSE_ACTIVE.store(false, Ordering::Relaxed);
            RAW_MOTION.store(0, Ordering::Relaxed);
            WHEEL_ACCUM.store(0, Ordering::Relaxed);
            RADIO_WHEEL_LATCH.store(RadioLatchState::Idle as u8, Ordering::Relaxed);
            saved
        }
    }

    #[cfg(windows)]
    impl Drop for CaptureStateReset {
        fn drop(&mut self) {
            if self.install_presenter {
                let _ = xiaohu_gpu::on_presenter_message(self.prev_presenter_handler);
            }
            CAPTURED.store(self.captured, Ordering::Relaxed);
            *RAW_INPUT_HWND.lock().unwrap_or_else(|e| e.into_inner()) = self.raw_input_hwnd;
            CAPTURE_HWND.store(self.capture_hwnd, Ordering::Relaxed);
            set_thread_hidden_by_hwnd_for_test(self.thread_hidden_by_hwnd);
            MNK_TEST_OVERRIDE.store(self.mnk_test_override, Ordering::Relaxed);
            CONTROLS_FOLLOW_DEVICE_TEST_OVERRIDE
                .store(self.controls_follow_device_test_override, Ordering::Relaxed);
            MANUAL_UNCAPTURED.store(self.manual_uncaptured, Ordering::Relaxed);
            REBIND_CAPTURING.store(self.rebind_capturing, Ordering::Relaxed);
            MAP_RELEASED.store(self.map_released, Ordering::Relaxed);
            crate::mapmouse::set_map_active_for_test(self.map_active_for_test);
            MAP_OPEN_HINT.store(self.map_open_hint, Ordering::Relaxed);
            LAST_MAP_POLL_US.store(self.last_map_poll_us, Ordering::Relaxed);
            FOCUS_RELEASED.store(self.focus_released, Ordering::Relaxed);
            FRONT_WAIT.store(self.front_wait, Ordering::Relaxed);
            RETAKE_ATTEMPTS.store(self.retake_attempts, Ordering::Relaxed);
            RETAKE_LAST_US.store(self.retake_last_us, Ordering::Relaxed);
            PAD_LAST_ACTIVE.store(self.pad_last_active, Ordering::Relaxed);
            UNCAPTURED_MOUSE_XY.store(self.uncaptured_mouse_xy, Ordering::Relaxed);
            UNCAPTURED_MOUSE_XY_VALID.store(self.uncaptured_mouse_xy_valid, Ordering::Relaxed);
            crate::settings::set_menu_open_for_test(self.menu_open);
            MENU_CAPTURE.store(self.menu_capture, Ordering::Relaxed);
            MOUSE_BUTTONS.store(self.mouse_buttons, Ordering::Relaxed);
            clear_key_latch();
            for (word, saved) in KEY_LATCH.iter().zip(self.key_latch) {
                word.store(saved, Ordering::Relaxed);
            }
            RIGHT_STICK_MOUSE_ACTIVE.store(self.right_stick_mouse_active, Ordering::Relaxed);
            RAW_MOTION.store(self.raw_motion, Ordering::Relaxed);
            WHEEL_ACCUM.store(self.wheel_accum, Ordering::Relaxed);
            RADIO_WHEEL_LATCH.store(self.radio_wheel_latch, Ordering::Relaxed);
            {
                let mut levels = TRIGGER_LEVELS.lock().unwrap_or_else(|e| e.into_inner());
                let (left, right, last) = self.trigger_levels;
                levels.left = left;
                levels.right = right;
                levels.last = last;
            }
            ANALOG_TRIGGERS.store(self.analog_triggers, Ordering::Relaxed);
        }
    }

    #[cfg(windows)]
    #[test]
    fn wheel_notches_keep_the_sign_and_the_rest_of_a_notch() {
        assert_eq!(wheel_notches(0), (0, 0));
        assert_eq!(wheel_notches(60), (0, 60));
        assert_eq!(wheel_notches(120), (1, 0));
        assert_eq!(wheel_notches(250), (2, 10));
        assert_eq!(wheel_notches(-130), (-1, -10));
        assert_eq!(wheel_notches(-119), (0, -119));
    }

    #[cfg(windows)]
    #[test]
    fn wheel_goes_to_the_open_menu_only_and_to_the_title_otherwise() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);
        MENU_WHEEL.store(0, Ordering::Relaxed);

        const TEST_RAW: usize = 0x1002;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        let up = |notches: i16| ((notches * 120) as u16 as usize) << 16;
        assert!(set_capture(hwnd, true));

        // Menu closed, captured: the title's wheel (binocular zoom, D-pad), never the menu's.
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEWHEEL, up(1), 0));
        assert_eq!(WHEEL_ACCUM.load(Ordering::Relaxed), 120);
        assert_eq!(MENU_WHEEL.load(Ordering::Relaxed), 0);
        assert_eq!(take_menu_wheel_steps(), 0);

        // Menu open: the wheel is the menu's only, handled, and the title sees nothing of it.
        WHEEL_ACCUM.store(0, Ordering::Relaxed);
        crate::settings::set_menu_open_for_test(true);
        assert!(handle_presenter_message(hwnd, wm::WM_MOUSEWHEEL, up(2), 0));
        assert!(handle_presenter_message(hwnd, wm::WM_MOUSEWHEEL, up(-1), 0));
        // A smooth wheel's part of a notch is kept for the next poll.
        assert!(handle_presenter_message(hwnd, wm::WM_MOUSEWHEEL, (60u16 as usize) << 16, 0));
        assert_eq!(WHEEL_ACCUM.load(Ordering::Relaxed), 0);
        assert_eq!(take_menu_wheel_steps(), 1);
        assert_eq!(take_menu_wheel_steps(), 0);
        assert!(handle_presenter_message(hwnd, wm::WM_MOUSEWHEEL, (60u16 as usize) << 16, 0));
        assert_eq!(take_menu_wheel_steps(), 1);
        assert_eq!(WHEEL_ACCUM.load(Ordering::Relaxed), 0);

        // Turned, then the menu closed before the poll: dropped, never applied later.
        assert!(handle_presenter_message(hwnd, wm::WM_MOUSEWHEEL, up(3), 0));
        crate::settings::set_menu_open_for_test(false);
        assert_eq!(take_menu_wheel_steps(), 0);
        crate::settings::set_menu_open_for_test(true);
        assert_eq!(take_menu_wheel_steps(), 0);
        crate::settings::set_menu_open_for_test(false);
        MENU_WHEEL.store(0, Ordering::Relaxed);
    }

    #[cfg(windows)]
    #[test]
    fn the_left_button_over_the_open_menu_is_told_to_it_and_to_the_title() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);
        const AWAY: crate::settings::Pointer = crate::settings::Pointer::AWAY;
        let hwnd = 0x1003usize as windows_sys::Win32::Foundation::HWND;
        let put = |p| {
            *MENU_POINTER.lock().unwrap_or_else(|e| e.into_inner()) = p;
            MENU_POINTER_NEWS.store(true, Ordering::Relaxed);
        };
        let (here, there) = (Some([0.5, 0.5]), Some([0.6, 0.5]));

        crate::settings::set_menu_open_for_test(true);
        // A press and what followed it are told once; the button stays down.
        put(crate::settings::Pointer { pressed: here, at: there, down: true });
        assert_eq!(take_menu_pointer(), Some(crate::settings::Pointer { pressed: here, at: there, down: true }));
        assert_eq!(take_menu_pointer(), None);
        // Let go over another window: the next move here has no button. The title gets it as before.
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert_eq!(take_menu_pointer(), Some(AWAY));
        // A move or a release without a press is nothing.
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEMOVE, 1, 0));
        assert!(!handle_presenter_message(hwnd, wm::WM_LBUTTONUP, 0, 0));
        assert_eq!(take_menu_pointer(), None);

        // The menu closed before the poll: dropped, and nothing is held at the next one.
        put(crate::settings::Pointer { pressed: here, at: None, down: true });
        crate::settings::set_menu_open_for_test(false);
        assert_eq!(take_menu_pointer(), None);
        crate::settings::set_menu_open_for_test(true);
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEMOVE, 1, 0));
        assert_eq!(take_menu_pointer(), None);
        crate::settings::set_menu_open_for_test(false);
    }

    #[cfg(windows)]
    #[test]
    fn syskeydown_f10_releases_mouse_capture_without_releasing_on_other_syskeys() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const TEST_RAW: usize = 0x1001;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        assert!(set_capture(hwnd, true));

        // Non-menu system key (VK_MENU / Alt) must leave capture intact.
        assert!(!handle_presenter_message(hwnd, wm::WM_SYSKEYDOWN, 0x12, 0));
        assert!(mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);

        // Windows delivers F10 via WM_SYSKEYDOWN: releases capture and arms handoff.
        assert!(!handle_presenter_message(hwnd, wm::WM_SYSKEYDOWN, 0x79, 0));
        assert!(!mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_F10_PENDING);
        assert!(!should_capture_when_mnk_enabled());

        // Mouse motion before the 8 ms poll thread opens the menu must not re-capture early.
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_F10_PENDING);

        // Once the menu opens, the handoff promotes to MENU_CAP_OPEN while staying released.
        crate::settings::set_menu_open_for_test(true);
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_OPEN);

        // Closing the menu clears MENU_CAPTURE on the next mouse event and re-captures.
        crate::settings::set_menu_open_for_test(false);
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);
        assert!(should_capture_when_mnk_enabled());

        // F1 via WM_KEYDOWN also follows the same menu release/re-capture handoff.
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x70, 0));
        assert!(!mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_F10_PENDING);
        crate::settings::set_menu_open_for_test(true);
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_OPEN);
        crate::settings::set_menu_open_for_test(false);
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);

        // If capture was already off before F1/F10 (e.g. F6), opening/closing does not arm handoff.
        assert!(!set_capture(hwnd, false));
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x79, 0));
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);
        crate::settings::set_menu_open_for_test(true);
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);
        crate::settings::set_menu_open_for_test(false);
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!mouse_captured());

        // Losing focus while the menu is open cancels pending re-capture.
        assert!(set_capture(hwnd, true));
        assert!(!handle_presenter_message(hwnd, wm::WM_SYSKEYDOWN, 0x79, 0));
        crate::settings::set_menu_open_for_test(true);
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_OPEN);
        assert!(!handle_presenter_message(hwnd, wm::WM_KILLFOCUS, 0, 0));
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);
        crate::settings::set_menu_open_for_test(false);
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!mouse_captured());
    }

    #[cfg(windows)]
    #[test]
    fn pad_opened_map_keeps_capture_on_non_mouse_messages_and_releases_per_pad_activity() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);
        let hwnd = 0x1001usize as windows_sys::Win32::Foundation::HWND;

        crate::mapmouse::set_map_active_for_test(true);
        assert!(crate::mapmouse::is_map_active());
        assert!(set_capture(hwnd, true));
        MockOsGuard::take_ops();

        // When pad_last_active() is false (mouse was captured before opening the map),
        // non-mouse window messages keep capture instead of popping the OS cursor.
        assert!(!pad_last_active());
        for (msg, lparam) in [
            (wm::WM_SETCURSOR, wm::HTCLIENT as isize),
            (wm::WM_NCHITTEST, 0),
            (wm::WM_TIMER, 0),
            (wm::WM_PAINT, 0),
            (wm::WM_XBUTTONUP, 0),
        ] {
            assert!(!handle_presenter_message(hwnd, msg, 0, lparam), "message {msg:#x}");
            assert!(mouse_captured(), "capture lost on message {msg:#x}");
            assert!(!MAP_RELEASED.load(Ordering::Relaxed), "MAP_RELEASED set on {msg:#x}");
        }
        assert!(MockOsGuard::take_ops().is_empty());

        // Real mouse activity while !pad_last_active() releases capture and marks MAP_RELEASED.
        assert!(!handle_presenter_message(hwnd, wm::WM_INPUT, 0, 0));
        assert!(!mouse_captured());
        assert!(MAP_RELEASED.load(Ordering::Relaxed));

        MAP_RELEASED.store(false, Ordering::Relaxed);
        assert!(set_capture(hwnd, true));
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!mouse_captured());
        assert!(MAP_RELEASED.load(Ordering::Relaxed));

        MAP_RELEASED.store(false, Ordering::Relaxed);
        assert!(set_capture(hwnd, true));
        assert!(!handle_presenter_message(hwnd, wm::WM_LBUTTONDOWN, 0, 0));
        assert!(!mouse_captured());
        assert!(MAP_RELEASED.load(Ordering::Relaxed));

        // When pad_last_active() is true, non-mouse messages and sub-threshold jitter
        // preserve both capture and pad ownership; deliberate motion or clicks release.
        CONTROLS_FOLLOW_DEVICE_TEST_OVERRIDE.store(2, Ordering::Relaxed);
        MAP_RELEASED.store(false, Ordering::Relaxed);
        assert!(set_capture(hwnd, true));
        PAD_LAST_ACTIVE.store(true, Ordering::Relaxed);
        assert!(pad_last_active());
        assert!(!handle_presenter_message(hwnd, wm::WM_SETCURSOR, 0, wm::HTCLIENT as isize));
        assert!(!handle_presenter_message(hwnd, wm::WM_NCHITTEST, 0, 0));
        assert!(mouse_captured());
        assert!(pad_last_active());
        assert!(!MAP_RELEASED.load(Ordering::Relaxed));

        MockOsGuard::set_raw_mouse_delta(Some((1, 1)));
        assert!(!handle_presenter_message(hwnd, wm::WM_INPUT, 0, 0));
        assert!(mouse_captured());
        assert!(pad_last_active());
        assert!(!MAP_RELEASED.load(Ordering::Relaxed));

        MockOsGuard::set_raw_mouse_delta(Some((4, 0)));
        assert!(!handle_presenter_message(hwnd, wm::WM_INPUT, 0, 0));
        assert!(!mouse_captured());
        assert!(!pad_last_active());
        assert!(MAP_RELEASED.load(Ordering::Relaxed));

        MAP_RELEASED.store(false, Ordering::Relaxed);
        assert!(set_capture(hwnd, true));
        PAD_LAST_ACTIVE.store(true, Ordering::Relaxed);
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(mouse_captured());
        assert!(pad_last_active());

        assert!(!handle_presenter_message(hwnd, wm::WM_LBUTTONDOWN, 0, 0));
        assert!(!mouse_captured());
        assert!(!pad_last_active());
        assert!(MAP_RELEASED.load(Ordering::Relaxed));
    }

    #[cfg(windows)]
    #[test]
    fn closed_map_menu_or_refocus_takes_the_mouse_back_without_a_mouse_move() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const TEST_RAW: usize = 0x1003;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        MockOsGuard::set_foreground(TEST_RAW);
        let retaken_by_the_poll = || {
            let _ = MockOsGuard::take_ops();
            retake_after_release();
            assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::PostCursorSync(TEST_RAW)]);
            assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
            assert!(mouse_captured());
            let _ = MockOsGuard::take_ops();
            retake_after_release();
            assert_eq!(MockOsGuard::take_ops(), vec![]);
        };

        // The map let the mouse go; it has closed since, and only the pad is used.
        assert!(set_capture(hwnd, true));
        set_capture(hwnd, false);
        MAP_RELEASED.store(true, Ordering::Relaxed);
        retaken_by_the_poll();
        assert!(!MAP_RELEASED.load(Ordering::Relaxed));

        // F10 menu opened and closed with the pad.
        assert!(!handle_presenter_message(hwnd, wm::WM_SYSKEYDOWN, 0x79, 0));
        crate::settings::set_menu_open_for_test(true);
        assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
        retake_after_release();
        assert!(!MockOsGuard::take_ops().contains(&MockOsOp::PostCursorSync(TEST_RAW)));
        crate::settings::set_menu_open_for_test(false);
        retaken_by_the_poll();
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);

        // Alt-tab away and back: not while another window is in front.
        assert!(!handle_presenter_message(hwnd, wm::WM_ACTIVATE, 0, 0));
        assert!(!handle_presenter_message(hwnd, wm::WM_KILLFOCUS, 0, 0));
        assert!(!mouse_captured());
        MockOsGuard::set_foreground(0x2222);
        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert_eq!(MockOsGuard::take_ops(), vec![]);
        assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(!mouse_captured());
        // Nor for a map let-go left pending while another window is in front.
        MAP_RELEASED.store(true, Ordering::Relaxed);
        for _ in 0..3 {
            retake_after_release();
        }
        assert_eq!(MockOsGuard::take_ops(), vec![]);
        MockOsGuard::set_foreground(TEST_RAW);
        assert!(!handle_presenter_message(hwnd, wm::WM_ACTIVATE, 1, 0));
        assert!(!handle_presenter_message(hwnd, wm::WM_SETFOCUS, 0, 0));
        retaken_by_the_poll();
        assert!(!MAP_RELEASED.load(Ordering::Relaxed));

        // Let go with F6 (the player's choice): a later refocus leaves it let go.
        assert!(handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x75, 0));
        assert!(!mouse_captured());
        assert!(!handle_presenter_message(hwnd, wm::WM_KILLFOCUS, 0, 0));
        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert_eq!(MockOsGuard::take_ops(), vec![]);
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!mouse_captured());
    }

    #[cfg(windows)]
    #[test]
    fn f10_open_and_close_without_window_message_still_retakes_capture_and_keeps_pad_active() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);
        CONTROLS_FOLLOW_DEVICE_TEST_OVERRIDE.store(2, Ordering::Relaxed);
        assert_eq!(controls_mode(), ControlsMode::Auto);

        const TEST_RAW: usize = 0x1005;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        MockOsGuard::set_foreground(TEST_RAW);
        assert!(set_capture(hwnd, true));
        PAD_LAST_ACTIVE.store(true, Ordering::Relaxed);
        assert!(pad_last_active());

        // Windows delivers F10 via WM_SYSKEYDOWN: releases capture and leaves MENU_CAP_F10_PENDING.
        assert!(!handle_presenter_message(hwnd, wm::WM_SYSKEYDOWN, 0x79, 0));
        assert!(!mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_F10_PENDING);

        // Before the 8 ms poll opens the menu, neither the poll nor a stray WM_NULL recaptures.
        let _ = MockOsGuard::take_ops();
        retake_after_release_at(MENU_PENDING_AT.load(Ordering::Relaxed) + 8_000);
        assert_eq!(MockOsGuard::take_ops(), vec![]);
        assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(!mouse_captured());

        // Settings menu opens and closes with pad input only (no intervening window messages).
        crate::settings::set_menu_open_for_test(true);
        retake_after_release();
        assert!(!MockOsGuard::take_ops().contains(&MockOsOp::PostCursorSync(TEST_RAW)));
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_OPEN);
        crate::settings::set_menu_open_for_test(false);

        // Next poll nudges with WM_NULL, which recaptures while keeping pad_last_active().
        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::PostCursorSync(TEST_RAW)]);
        assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(mouse_captured());
        assert!(pad_last_active());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);

        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert_eq!(MockOsGuard::take_ops(), vec![]);

        // A stationary cursor or zero-delta raw input after recapture leaves pad ownership intact.
        MockOsGuard::set_raw_mouse_delta(Some((0, 0)));
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!handle_presenter_message(hwnd, wm::WM_INPUT, 0, 0));
        assert!(mouse_captured());
        assert!(pad_last_active());
    }

    /// The poll thread closes the menu when F1 goes down; the window reads the
    /// message of that press only after it has taken the mouse back.
    #[cfg(windows)]
    #[test]
    fn the_late_message_of_the_key_that_closed_the_menu_does_not_keep_the_mouse() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);
        const TEST_RAW: usize = 0x1008;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        MockOsGuard::set_foreground(TEST_RAW);
        assert!(set_capture(hwnd, true));

        // Opened and closed; the mouse is taken back by the poll's nudge.
        crate::settings::set_menu_open_for_test(true);
        assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(!mouse_captured());
        crate::settings::set_menu_open_for_test(false);
        retake_after_release();
        assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(mouse_captured());

        // Now the key's own message: let go for a menu that does not come.
        let late_press = || {
            assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x70, 0));
            assert!(!mouse_captured());
            assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_F10_PENDING);
            let _ = MockOsGuard::take_ops();
            MENU_PENDING_AT.load(Ordering::Relaxed)
        };
        let at = late_press();
        retake_after_release_at(at + MENU_PENDING_US - 1);
        assert_eq!(MockOsGuard::take_ops(), vec![]);
        retake_after_release_at(at + 150_000);
        assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::PostCursorSync(TEST_RAW)]);
        assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);

        // A click or F6 does not have to wait.
        for (message, key) in [(wm::WM_LBUTTONDOWN, 0), (wm::WM_KEYDOWN, 0x75)] {
            late_press();
            assert!(handle_presenter_message(hwnd, message, key, 0));
            assert!(mouse_captured());
            assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);
        }

        // The key held down opens nothing more.
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x70, 1 << 30));
        assert!(mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);
    }

    /// The same with the menu itself closed by the key: while the menu holds
    /// that press back, its late message opens nothing, and lets nothing go.
    #[cfg(windows)]
    #[test]
    fn the_press_the_menu_closed_on_lets_no_mouse_go() {
        use crate::settings::{InputTake, TOGGLE, input_take};
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        if !alone("the_press_the_menu_closed_on_lets_no_mouse_go", &[]) {
            return;
        }
        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _home = xiaohu_core::test_home::TestHome::new("late-menu-key");
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);
        const TEST_RAW: usize = 0x100C;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        MockOsGuard::set_foreground(TEST_RAW);
        assert!(set_capture(hwnd, true));

        for key in [0x70u8, 0x79] {
            crate::settings::open_real_menu_for_test();
            assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
            assert!(!mouse_captured());
            // The poll sees the key go down first, and the mouse is back.
            assert_eq!(input_take(TOGGLE, 0, &[key]), InputTake::All);
            assert!(!crate::settings::is_open());
            retake_after_release();
            assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
            assert!(mouse_captured());
            // Its message comes now, or after another poll with the key down.
            for _ in 0..2 {
                assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, usize::from(key), 0));
                assert!(mouse_captured(), "key {key:#x}");
                assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);
                assert!(matches!(input_take(TOGGLE, 0, &[key]), InputTake::Swallow(_)));
            }
            // Let go: the next press is one that opens the menu.
            assert_eq!(input_take(0, 0, &[]), InputTake::None);
            assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, usize::from(key), 0));
            assert!(!mouse_captured());
            assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_F10_PENDING);
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_click_that_brings_the_window_to_the_front_takes_no_mouse() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);
        const TEST_RAW: usize = 0x1009;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        let button = |down: bool| {
            let _ = with_mock_os(|mock| mock.button_down = down);
        };
        let away = || {
            assert!(!handle_presenter_message(hwnd, wm::WM_ACTIVATE, 0, 0));
            assert!(!handle_presenter_message(hwnd, wm::WM_KILLFOCUS, 0, 0));
            assert!(!mouse_captured());
            MockOsGuard::set_foreground(0x2222);
        };
        MockOsGuard::set_foreground(TEST_RAW);

        // A button held in play is none of this.
        button(true);
        assert!(!waits_for_buttons_up());
        assert!(set_capture(hwnd, true));

        // Clicked back to the front. The input poll can see the button before
        // the window has read a message.
        away();
        MockOsGuard::set_foreground(TEST_RAW);
        assert!(waits_for_buttons_up());
        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert_eq!(MockOsGuard::take_ops(), vec![]);
        assert!(!handle_presenter_message(hwnd, wm::WM_ACTIVATE, 2, 0));
        assert!(!handle_presenter_message(hwnd, wm::WM_SETFOCUS, 0, 0));
        assert!(!set_capture(hwnd, true));
        // Held on the title bar: neither the timer nor the moves take it.
        assert!(handle_presenter_message(hwnd, wm::WM_TIMER, KBM_CAPTURE_TIMER, 0));
        assert!(!handle_presenter_message(hwnd, wm::WM_MOVE, 0, 0));
        assert!(!handle_presenter_message(hwnd, wm::WM_LBUTTONDOWN, 0, 0));
        assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(!mouse_captured());
        assert_eq!(MOUSE_BUTTONS.load(Ordering::Relaxed), 0);
        assert!(!MockOsGuard::take_ops().contains(&MockOsOp::ClipCenter(TEST_RAW)));
        // Let go: the timer takes it, and the next press counts.
        button(false);
        assert!(handle_presenter_message(hwnd, wm::WM_TIMER, KBM_CAPTURE_TIMER, 0));
        assert!(mouse_captured());
        button(true);
        assert!(!waits_for_buttons_up());

        // Back with Alt+Tab, no button down: at once.
        button(false);
        away();
        MockOsGuard::set_foreground(TEST_RAW);
        assert!(!handle_presenter_message(hwnd, wm::WM_ACTIVATE, 1, 0));
        assert!(set_capture(hwnd, true));
    }

    /// The window reads a click late, in a long frame: the button is up by the
    /// time it reads that it is in front, and the click itself comes after that.
    #[cfg(windows)]
    #[test]
    fn a_quick_click_to_the_front_is_over_only_when_the_window_has_read_it() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);
        const TEST_RAW: usize = 0x100A;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        let sent = |message: u32, wparam: usize| handle_presenter_message(hwnd, message, wparam, 0);
        let nudged = |now_us: u64| {
            let _ = MockOsGuard::take_ops();
            retake_after_release_at(now_us);
            MockOsGuard::take_ops() == vec![MockOsOp::PostCursorSync(TEST_RAW)]
        };
        // Nothing takes the mouse, and no button counts.
        let left_alone = || {
            assert!(!set_capture(hwnd, true));
            for message in [wm::WM_SETFOCUS, wm::WM_MOVE, wm::WM_MOUSEMOVE, wm::WM_NULL] {
                assert!(!sent(message, 0));
            }
            assert!(!mouse_captured());
            assert_eq!(MOUSE_BUTTONS.load(Ordering::Relaxed), 0);
        };
        MockOsGuard::set_foreground(TEST_RAW);

        // Started behind another window: the first click ever. Then one after
        // the window was left.
        for first in [true, false] {
            if !first {
                assert!(!sent(wm::WM_ACTIVATE, 0));
                assert!(!sent(wm::WM_KILLFOCUS, 0));
                assert!(!mouse_captured());
                let at = super::super::now();
                assert!(!nudged(at), "in front, but the window has not read it yet");
                assert!(!nudged(at + 50_000));
            }
            assert!(!sent(wm::WM_ACTIVATE, 2));
            left_alone();
            assert!(!sent(wm::WM_LBUTTONDOWN, 1), "first {first}: the click takes no mouse");
            left_alone();
            assert!(!nudged(super::super::now()));
            assert!(!sent(wm::WM_LBUTTONUP, 0));
            assert!(nudged(super::super::now()), "first {first}: over");
            assert!(!sent(wm::WM_NULL, 0));
            assert!(mouse_captured());
            // The next press is the game's.
            assert!(!sent(wm::WM_LBUTTONDOWN, 1));
            assert_eq!(MOUSE_BUTTONS.load(Ordering::Relaxed), MB_LEFT);
            assert!(!sent(wm::WM_LBUTTONUP, 0));
        }

        // Taken before the window read that it was clicked: let go for the click.
        assert!(!sent(wm::WM_ACTIVATE, 2));
        left_alone();
        // On the title bar, which keeps the end of the click: the timer ends it.
        assert!(!sent(wm::WM_NCLBUTTONDOWN, wm::HTCLOSE as usize));
        left_alone();
        // Not the look the raw-input thread asked for, read ahead of the click.
        assert!(sent(wm::WM_NULL, MOUSE_CLIP_LOOK));
        left_alone();
        assert!(sent(wm::WM_TIMER, KBM_CAPTURE_TIMER));
        assert!(mouse_captured());
    }

    /// No message that is waited for has to come: the wait ends by itself.
    #[cfg(windows)]
    #[test]
    fn the_wait_for_a_click_to_the_front_ends_by_itself() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);
        const TEST_RAW: usize = 0x100B;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        let nudged = |now_us: u64| {
            let _ = MockOsGuard::take_ops();
            retake_after_release_at(now_us);
            MockOsGuard::take_ops() == vec![MockOsOp::PostCursorSync(TEST_RAW)]
        };
        MockOsGuard::set_foreground(TEST_RAW);
        assert!(set_capture(hwnd, true));
        for clicked in [false, true] {
            assert!(!handle_presenter_message(hwnd, wm::WM_KILLFOCUS, 0, 0));
            if clicked {
                assert!(!handle_presenter_message(hwnd, wm::WM_ACTIVATE, 2, 0));
            }
            // Held down for ten seconds: the time runs from when it is up.
            let _ = with_mock_os(|mock| mock.button_down = true);
            assert!(!nudged(1_000_000));
            assert!(!nudged(11_000_000));
            let _ = with_mock_os(|mock| mock.button_down = false);
            let up = 11_004_000;
            assert!(!nudged(up));
            assert!(!nudged(up + FRONT_UNREAD_US - 1), "clicked {clicked}");
            assert!(nudged(up + FRONT_UNREAD_US), "clicked {clicked}");
            assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
            assert!(mouse_captured(), "clicked {clicked}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_raw_input_thread_has_a_lost_clip_put_back_and_the_map_let_go() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);
        const TEST_RAW: usize = 0x1007;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        MockOsGuard::set_foreground(TEST_RAW);
        CLIP_CHECKED_AT.store(0, Ordering::Relaxed);
        MAP_TAKEN_AT.store(0, Ordering::Relaxed);
        let packet = |now: u64| {
            raw_mouse_packet(0, now);
            MockOsGuard::take_ops()
        };
        let strayed = |on: bool| {
            let _ = with_mock_os(|mock| mock.clip_strayed = on);
        };

        // Nobody's mouse: nothing to put back.
        strayed(true);
        assert_eq!(packet(1_000_000), vec![]);
        assert!(set_capture(hwnd, true));
        MockOsGuard::take_ops();
        // Lost: asked for at once, then every 50 ms until it is back.
        assert_eq!(packet(1_000_000), vec![MockOsOp::PostAsk(TEST_RAW, WindowAsk::Clip)]);
        assert_eq!(packet(1_049_999), vec![]);
        assert_eq!(packet(1_050_000), vec![MockOsOp::PostAsk(TEST_RAW, WindowAsk::Clip)]);
        assert!(handle_presenter_message(hwnd, wm::WM_NULL, MOUSE_CLIP_LOOK, 0));
        assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::ClipCenter(TEST_RAW)]);
        assert!(mouse_captured());
        strayed(false);
        assert_eq!(packet(1_200_000), vec![]);

        // A map opened with the pad: a nudge leaves it, a real move takes it.
        crate::mapmouse::set_map_active_for_test(true);
        CONTROLS_FOLLOW_DEVICE_TEST_OVERRIDE.store(2, Ordering::Relaxed);
        PAD_LAST_ACTIVE.store(true, Ordering::Relaxed);
        MockOsGuard::set_raw_mouse_delta(Some((1, -2)));
        assert_eq!(packet(2_000_000), vec![]);
        assert!(pad_last_active());
        MockOsGuard::set_raw_mouse_delta(Some((3, -2)));
        assert_eq!(packet(2_000_000), vec![MockOsOp::PostAsk(TEST_RAW, WindowAsk::Map)]);
        assert!(!pad_last_active());
        assert_eq!(packet(2_001_000), vec![], "asked for a moment ago");
        assert!(mouse_captured(), "the window lets go, not this thread");
        // The stick moved in between: the window lets go all the same.
        PAD_LAST_ACTIVE.store(true, Ordering::Relaxed);
        assert!(!handle_presenter_message(hwnd, wm::WM_NULL, MOUSE_TAKES_MAP, 0));
        assert!(!mouse_captured());
        assert!(MAP_RELEASED.load(Ordering::Relaxed));

        CLIP_CHECKED_AT.store(0, Ordering::Relaxed);
        MAP_TAKEN_AT.store(0, Ordering::Relaxed);
    }

    #[cfg(windows)]
    #[test]
    fn f10_open_and_close_retakes_capture_under_default_mnk_mode_with_pad_last_active_false() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);
        // Default: XIAOHU_CONTROLS_FOLLOW_DEVICE is off, so controls_mode() stays Mnk
        // and pad_last_active() stays false even if PAD_LAST_ACTIVE was set.
        assert!(!controls_follow_device());
        assert_eq!(controls_mode(), ControlsMode::Mnk);

        const TEST_RAW: usize = 0x1006;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        MockOsGuard::set_foreground(TEST_RAW);
        assert!(set_capture(hwnd, true));
        PAD_LAST_ACTIVE.store(true, Ordering::Relaxed);
        assert!(!pad_last_active());

        // Open and close F10 with no intervening window messages.
        assert!(!handle_presenter_message(hwnd, wm::WM_SYSKEYDOWN, 0x79, 0));
        assert!(!mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_F10_PENDING);

        crate::settings::set_menu_open_for_test(true);
        retake_after_release();
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_OPEN);
        crate::settings::set_menu_open_for_test(false);

        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::PostCursorSync(TEST_RAW)]);
        assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(mouse_captured());
        assert!(!pad_last_active());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);
    }

    /// A pad, then a mouse movement too small to change the prompts, then the pad again: the
    /// vehicle camera's hold follows the device that moves it. In a process of its own for each
    /// controls mode, which is read once and shares its state with every other input test.
    #[cfg(windows)]
    #[test]
    fn the_vehicle_camera_hold_follows_a_slow_mouse_after_a_pad() {
        use super::super::{A, LastInput, PadState, Packets, camera_input, last_input};

        const CHILD: &str = "XIAOHU_TEST_CAMERA_INPUT_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let ini = std::env::temp_dir()
                .join(format!("xiaohu-camera-input-{}.ini", std::process::id()));
            std::fs::write(&ini, "vehicle_auto_center = auto\n").unwrap();
            for (controls, follow) in [("auto", "1"), ("mnk", "0"), ("pad", "0")] {
                let result = std::process::Command::new(std::env::current_exe().unwrap())
                    .arg("modules::gameinput::mouse::tests::the_vehicle_camera_hold_follows_a_slow_mouse_after_a_pad")
                    .arg("--exact")
                    .arg("--nocapture")
                    .env_remove("VICTORY_MNK")
                    .env_remove("VICTORY_CONTROLS")
                    .env_remove("VICTORY_MNK_BINDINGS")
                    .env_remove("XIAOHU_MNK_PRESET")
                    .env_remove("VICTORY_MNK_PRESET")
                    .env_remove("VICTORY_CONTROLS_FOLLOW_DEVICE")
                    .env(CHILD, "1")
                    .env("XIAOHU_CONTROLS", controls)
                    .env("XIAOHU_CONTROLS_FOLLOW_DEVICE", follow)
                    .env("XIAOHU_CONTROLS_INI", &ini)
                    .output()
                    .unwrap();
                let out = String::from_utf8_lossy(&result.stdout);
                assert!(
                    result.status.success() && out.contains("1 passed"),
                    "{controls}: {out}\n{}",
                    String::from_utf8_lossy(&result.stderr)
                );
            }
            let _ = std::fs::remove_file(ini);
            return;
        }

        let holds = crate::vehicle::should_bypass_auto_center;
        let mouse_mode = controls_mode() != ControlsMode::Pad;
        crate::vehicle::set_hooked_for_test();
        let _ = store();
        let pressed = PadState {
            buttons: A,
            ..PadState::default()
        };
        let mut packets = Packets::default();
        let mut packet = 0;
        for mode in [AutoCenterMode::Auto, AutoCenterMode::Off] {
            crate::vehicle::set_auto_center_mode(mode);
            let mut pad = || {
                packet += 1;
                packets.read(0, packet, A, &pressed);
            };
            pad();
            assert_eq!(camera_input(), Some(LastInput::Pad));
            assert!(!holds(), "{mode:?}: the pad has the camera");

            note_raw_mouse_motion(0, 0);
            assert!(!holds(), "{mode:?}: a packet without motion takes nothing");
            note_raw_mouse_motion(1, 0);
            assert_eq!(last_input(), Some(LastInput::Pad), "too small for the prompts");
            assert_eq!(camera_input(), Some(LastInput::KeyboardMouse));
            assert_eq!(holds(), mouse_mode, "{mode:?}: the mouse has the camera");

            pad();
            assert_eq!(camera_input(), Some(LastInput::Pad));
            assert!(!holds(), "{mode:?}: the pad has it again");
        }
    }

    #[cfg(windows)]
    #[test]
    fn rejecting_set_capture_bounds_retake_nudges_until_rearmed() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const TEST_RAW: usize = 0x1007;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        MockOsGuard::set_foreground(TEST_RAW);
        assert!(set_capture(hwnd, true));
        set_capture(hwnd, false);

        // Pending retake while set_capture keeps rejecting (e.g. window not capturable).
        MAP_RELEASED.store(true, Ordering::Relaxed);
        MockOsGuard::set_can_capture_result(false);
        let _ = MockOsGuard::take_ops();

        // Poll every 8 ms for 5 seconds: nudges must back off by >= 250 ms and stop at RETAKE_MAX_ATTEMPTS.
        let mut nudges = Vec::new();
        for step in 0..625u64 {
            let now_us = 1_000_000 + step * 8_000;
            retake_after_release_at(now_us);
            let ops = MockOsGuard::take_ops();
            if ops.contains(&MockOsOp::PostCursorSync(TEST_RAW)) {
                nudges.push(now_us);
                assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
                assert!(!mouse_captured());
                let _ = MockOsGuard::take_ops();
            }
        }
        assert_eq!(nudges.len(), RETAKE_MAX_ATTEMPTS as usize);
        for pair in nudges.windows(2) {
            assert!(
                pair[1] - pair[0] >= RETAKE_BACKOFF_US,
                "nudges must back off by at least {RETAKE_BACKOFF_US} us: {nudges:?}"
            );
        }

        // Additional polls stay silent while still exhausted.
        retake_after_release_at(20_000_000);
        assert_eq!(MockOsGuard::take_ops(), vec![]);

        // A real event (focus change or mouse move) re-arms retries; once capture succeeds, it retakes immediately.
        MockOsGuard::set_can_capture_result(true);
        assert!(!handle_presenter_message(hwnd, wm::WM_SETFOCUS, 0, 0));
        let _ = MockOsGuard::take_ops();
        retake_after_release_at(20_008_000);
        assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::PostCursorSync(TEST_RAW)]);
        assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(mouse_captured());
        assert!(!MAP_RELEASED.load(Ordering::Relaxed));

        // Manual F6 release blocks nudges even if a release flag is set.
        assert!(handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x75, 0));
        assert!(!mouse_captured());
        MAP_RELEASED.store(true, Ordering::Relaxed);
        let _ = MockOsGuard::take_ops();
        retake_after_release_at(30_000_000);
        assert_eq!(MockOsGuard::take_ops(), vec![]);
    }

    #[cfg(windows)]
    #[test]
    fn a_retake_nudge_in_flight_loses_to_focus_loss_f10_and_mouse_keyboard_off() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const TEST_RAW: usize = 0x1004;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        MockOsGuard::set_foreground(TEST_RAW);
        let nudged_after_map_let_go = || {
            MAP_RELEASED.store(true, Ordering::Relaxed);
            let _ = MockOsGuard::take_ops();
            retake_after_release();
            assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::PostCursorSync(TEST_RAW)]);
        };
        assert!(set_capture(hwnd, true));
        set_capture(hwnd, false);

        // Focus moves to another window between the nudge and its arrival: no capture.
        nudged_after_map_let_go();
        MockOsGuard::set_foreground(0x2222);
        assert!(!handle_presenter_message(hwnd, wm::WM_KILLFOCUS, 0, 0));
        assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(!mouse_captured());
        MockOsGuard::set_foreground(TEST_RAW);
        assert!(!handle_presenter_message(hwnd, wm::WM_SETFOCUS, 0, 0));
        FOCUS_RELEASED.store(false, Ordering::Relaxed);

        // F10 opens between the nudge and its arrival: no capture, and the let-go
        // waits for the menu to close.
        nudged_after_map_let_go();
        crate::settings::set_menu_open_for_test(true);
        assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(!mouse_captured());
        crate::settings::set_menu_open_for_test(false);
        MAP_RELEASED.store(false, Ordering::Relaxed);
        MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);

        // Mouse & Keyboard turned off between the nudge and its arrival: no capture,
        // and the poll stops nudging while it stays off.
        nudged_after_map_let_go();
        MNK_TEST_OVERRIDE.store(1, Ordering::Relaxed);
        assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(!mouse_captured());
        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert_eq!(MockOsGuard::take_ops(), vec![]);
    }

    #[cfg(windows)]
    #[test]
    fn mouse_takeover_on_map_retakes_capture_when_pad_closes_map() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const TEST_RAW: usize = 0x1006;
        let hwnd = TEST_RAW as windows_sys::Win32::Foundation::HWND;
        CONTROLS_FOLLOW_DEVICE_TEST_OVERRIDE.store(2, Ordering::Relaxed);
        MockOsGuard::set_foreground(TEST_RAW);
        assert!(set_capture(hwnd, true));
        PAD_LAST_ACTIVE.store(true, Ordering::Relaxed);
        assert!(pad_last_active());

        // Pad opens the map: non-mouse window messages keep capture intact.
        crate::mapmouse::set_map_active_for_test(true);
        assert!(crate::mapmouse::is_map_active());
        let _ = MockOsGuard::take_ops();
        assert!(!handle_presenter_message(hwnd, wm::WM_SETCURSOR, 0, wm::HTCLIENT as isize));
        assert!(mouse_captured());
        assert!(!MAP_RELEASED.load(Ordering::Relaxed));
        assert!(MockOsGuard::take_ops().is_empty());

        // Mouse takes over on the map: drops capture and marks MAP_RELEASED.
        MockOsGuard::set_raw_mouse_delta(Some((4, 0)));
        assert!(!handle_presenter_message(hwnd, wm::WM_INPUT, 0, 0));
        assert!(!mouse_captured());
        assert!(!pad_last_active());
        assert!(MAP_RELEASED.load(Ordering::Relaxed));

        // Pad activity drives map close: poll must wait while the map is still open.
        PAD_LAST_ACTIVE.store(true, Ordering::Relaxed);
        assert!(pad_last_active());
        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert_eq!(MockOsGuard::take_ops(), vec![]);
        assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(!mouse_captured());
        assert!(MAP_RELEASED.load(Ordering::Relaxed));

        // Once the map closes, stationary mouse events still leave pad ownership uncaptured,
        // and the next poll nudges with WM_NULL to retake capture while keeping pad_last_active().
        crate::mapmouse::set_map_active_for_test(false);
        assert!(!crate::mapmouse::is_map_active());
        MockOsGuard::set_raw_mouse_delta(Some((0, 0)));
        assert!(!handle_presenter_message(hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!handle_presenter_message(hwnd, wm::WM_INPUT, 0, 0));
        assert!(!mouse_captured());
        assert!(pad_last_active());
        assert!(MAP_RELEASED.load(Ordering::Relaxed));

        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::PostCursorSync(TEST_RAW)]);
        assert!(!handle_presenter_message(hwnd, wm::WM_NULL, 0, 0));
        assert!(mouse_captured());
        assert!(owns_capture(TEST_RAW));
        assert!(!MAP_RELEASED.load(Ordering::Relaxed));
        assert!(pad_last_active());

        let _ = MockOsGuard::take_ops();
        retake_after_release();
        assert_eq!(MockOsGuard::take_ops(), vec![]);
    }

    #[cfg(windows)]
    #[test]
    fn presenter_hwnd_captures_retargets_raw_input_and_handles_f10_focus_and_teardown() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(true);

        const TITLE_RAW: usize = 0x1001;
        const PRESENTER_RAW: usize = 0x2002;
        const NEXT_PRESENTER_RAW: usize = 0x3003;
        let title_hwnd = TITLE_RAW as windows_sys::Win32::Foundation::HWND;
        let presenter_hwnd = PRESENTER_RAW as windows_sys::Win32::Foundation::HWND;
        let next_presenter_hwnd = NEXT_PRESENTER_RAW as windows_sys::Win32::Foundation::HWND;

        // (a) Initial title HWND registration (plus failed registration does not latch).
        MockOsGuard::set_register_result(false);
        assert!(!handle_presenter_message(title_hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert_eq!(raw_input_hwnd(), 0);
        assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::RegisterRaw(TITLE_RAW)]);

        MockOsGuard::set_register_result(true);
        assert!(!handle_presenter_message(title_hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert_eq!(raw_input_hwnd(), TITLE_RAW);
        assert!(!mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), 0);
        assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::RegisterRaw(TITLE_RAW)]);

        // Passive mouse move on presenter does not steal Raw Input before focus/click.
        assert!(!xiaohu_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_MOUSEMOVE,
            0,
            0,
        ));
        assert_eq!(raw_input_hwnd(), TITLE_RAW);
        assert!(MockOsGuard::take_ops().is_empty());

        // (b) Clicking PRESENTER_HWND captures on PRESENTER_HWND and retargets Raw Input.
        assert!(xiaohu_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_LBUTTONDOWN,
            1,
            0,
        ));
        assert!(mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), PRESENTER_RAW);
        assert_eq!(raw_input_hwnd(), PRESENTER_RAW);
        assert_eq!(MOUSE_BUTTONS.load(Ordering::Relaxed) & MB_LEFT, 0);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![
                MockOsOp::RegisterRaw(PRESENTER_RAW),
                MockOsOp::ClipCenter(PRESENTER_RAW),
                MockOsOp::HideCursor,
            ]
        );

        // Subsequent click while captured on PRESENTER_HWND records MB_LEFT without re-capturing.
        assert!(!xiaohu_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_LBUTTONDOWN,
            1,
            0,
        ));
        assert_ne!(MOUSE_BUTTONS.load(Ordering::Relaxed) & MB_LEFT, 0);
        assert!(!xiaohu_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_LBUTTONUP,
            0,
            0,
        ));
        assert_eq!(MOUSE_BUTTONS.load(Ordering::Relaxed) & MB_LEFT, 0);
        assert!(MockOsGuard::take_ops().is_empty());

        // (c) Background TITLE_HWND focus loss, deactivation, resize, or teardown must NOT
        // release PRESENTER_HWND's capture or wipe PRESENTER_HWND's Raw Input target.
        assert!(!handle_presenter_message(title_hwnd, wm::WM_KILLFOCUS, 0, 0));
        assert!(!handle_presenter_message(title_hwnd, wm::WM_ACTIVATE, 0, 0));
        assert!(!handle_presenter_message(title_hwnd, wm::WM_SIZE, 0, 0));
        assert!(!handle_presenter_message(title_hwnd, wm::WM_DESTROY, 0, 0));
        assert!(!handle_presenter_message(title_hwnd, wm::WM_NCDESTROY, 0, 0));
        assert!(mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), PRESENTER_RAW);
        assert_eq!(raw_input_hwnd(), PRESENTER_RAW);
        assert!(MockOsGuard::take_ops().is_empty());

        // (d) VK_F10 (WM_SYSKEYDOWN) on PRESENTER_HWND releases and re-acquires after menu close.
        assert!(!xiaohu_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_SYSKEYDOWN,
            0x79,
            0,
        ));
        assert!(!mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), 0);
        assert_eq!(raw_input_hwnd(), PRESENTER_RAW);
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_F10_PENDING);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::Unclip, MockOsOp::ShowCursor]
        );

        crate::settings::set_menu_open_for_test(true);
        assert!(!xiaohu_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_MOUSEMOVE,
            0,
            0,
        ));
        assert!(!mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_OPEN);

        // Background TITLE_HWND focus loss while menu is open on PRESENTER_HWND must
        // preserve MENU_CAPTURE, and a stray TITLE_HWND mouse move after close cannot
        // steal recapture from PRESENTER_HWND.
        assert!(!handle_presenter_message(title_hwnd, wm::WM_KILLFOCUS, 0, 0));
        assert!(!handle_presenter_message(title_hwnd, wm::WM_ACTIVATE, 0, 0));
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_OPEN);

        crate::settings::set_menu_open_for_test(false);
        assert!(!handle_presenter_message(title_hwnd, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!mouse_captured());
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_OPEN);
        assert!(MockOsGuard::take_ops().is_empty());

        assert!(!xiaohu_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_MOUSEMOVE,
            0,
            0,
        ));
        assert!(mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), PRESENTER_RAW);
        assert_eq!(MENU_CAPTURE.load(Ordering::Relaxed), MENU_CAP_IDLE);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::ClipCenter(PRESENTER_RAW), MockOsOp::HideCursor]
        );

        // (e) WM_KILLFOCUS on PRESENTER_HWND releases capture.
        assert!(!xiaohu_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_KILLFOCUS,
            0,
            0,
        ));
        assert!(!mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), 0);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::Unclip, MockOsOp::ShowCursor]
        );

        // (f) WM_DESTROY / WM_NCDESTROY on PRESENTER_HWND releases capture AND clears
        // RAW_INPUT_HWND to 0 so a new presenter HWND re-registers cleanly.
        assert!(!handle_presenter_message(presenter_hwnd, wm::WM_SETFOCUS, 0, 0));
        assert!(xiaohu_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_LBUTTONDOWN,
            1,
            0,
        ));
        assert!(mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), PRESENTER_RAW);
        let _ = MockOsGuard::take_ops();

        assert!(!xiaohu_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_DESTROY,
            0,
            0,
        ));
        assert!(!xiaohu_gpu::dispatch_presenter_message(
            presenter_hwnd,
            wm::WM_NCDESTROY,
            0,
            0,
        ));
        assert!(!mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), 0);
        assert_eq!(raw_input_hwnd(), 0);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::Unclip, MockOsOp::ShowCursor]
        );

        assert!(!xiaohu_gpu::dispatch_presenter_message(
            next_presenter_hwnd,
            wm::WM_MOUSEMOVE,
            0,
            0,
        ));
        assert_eq!(raw_input_hwnd(), NEXT_PRESENTER_RAW);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::RegisterRaw(NEXT_PRESENTER_RAW)]
        );

        // WM_SETFOCUS retargets Raw Input, and clicking a new foreground window on the
        // same thread hands off cursor hide ownership without double-hiding.
        assert!(handle_presenter_message(title_hwnd, wm::WM_LBUTTONDOWN, 1, 0));
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), TITLE_RAW);
        assert_eq!(raw_input_hwnd(), TITLE_RAW);
        let _ = MockOsGuard::take_ops();

        assert!(!xiaohu_gpu::dispatch_presenter_message(
            next_presenter_hwnd,
            wm::WM_SETFOCUS,
            0,
            0,
        ));
        assert_eq!(raw_input_hwnd(), NEXT_PRESENTER_RAW);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::RegisterRaw(NEXT_PRESENTER_RAW)]
        );

        assert!(xiaohu_gpu::dispatch_presenter_message(
            next_presenter_hwnd,
            wm::WM_LBUTTONDOWN,
            1,
            0,
        ));
        assert!(mouse_captured());
        assert_eq!(CAPTURE_HWND.load(Ordering::Acquire), NEXT_PRESENTER_RAW);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::ClipCenter(NEXT_PRESENTER_RAW)]
        );

        // WM_DESTROY clears RAW_INPUT_HWND even when MNK is temporarily disabled.
        MNK_TEST_OVERRIDE.store(1, Ordering::Relaxed);
        assert!(!xiaohu_gpu::dispatch_presenter_message(
            next_presenter_hwnd,
            wm::WM_DESTROY,
            0,
            0,
        ));
        assert_eq!(raw_input_hwnd(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn per_thread_cursor_balances_across_thread_transfer_release_and_same_thread_retarget() {
        use std::sync::mpsc::sync_channel;
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const HWND_A: usize = 0x1101;
        const HWND_B: usize = 0x2202;

        enum Step {
            Capture(usize),
            Message(usize, u32),
            Release(usize),
            Quit,
        }

        std::thread::scope(|scope| {
            let (cmd_a_tx, cmd_a_rx) = sync_channel::<Step>(0);
            let (ack_a_tx, ack_a_rx) = sync_channel::<usize>(0);
            let (cmd_b_tx, cmd_b_rx) = sync_channel::<Step>(0);
            let (ack_b_tx, ack_b_rx) = sync_channel::<usize>(0);

            let handle_a = scope.spawn(move || {
                while let Ok(step) = cmd_a_rx.recv() {
                    match step {
                        Step::Capture(raw) => {
                            let h = raw as windows_sys::Win32::Foundation::HWND;
                            assert!(handle_presenter_message(h, wm::WM_LBUTTONDOWN, 1, 0));
                        }
                        Step::Message(raw, msg) => {
                            let h = raw as windows_sys::Win32::Foundation::HWND;
                            let _ = handle_presenter_message(h, msg, 0, 0);
                        }
                        Step::Release(raw) => {
                            let h = raw as windows_sys::Win32::Foundation::HWND;
                            assert!(!set_capture(h, false));
                        }
                        Step::Quit => break,
                    }
                    ack_a_tx.send(thread_hidden_by_hwnd()).unwrap();
                }
            });

            let handle_b = scope.spawn(move || {
                while let Ok(step) = cmd_b_rx.recv() {
                    match step {
                        Step::Capture(raw) => {
                            let h = raw as windows_sys::Win32::Foundation::HWND;
                            assert!(handle_presenter_message(h, wm::WM_LBUTTONDOWN, 1, 0));
                        }
                        Step::Message(raw, msg) => {
                            let h = raw as windows_sys::Win32::Foundation::HWND;
                            let _ = handle_presenter_message(h, msg, 0, 0);
                        }
                        Step::Release(raw) => {
                            let h = raw as windows_sys::Win32::Foundation::HWND;
                            assert!(!set_capture(h, false));
                        }
                        Step::Quit => break,
                    }
                    ack_b_tx.send(thread_hidden_by_hwnd()).unwrap();
                }
            });

            let tid_a = handle_a.thread().id();
            let tid_b = handle_b.thread().id();

            // 1. Thread A acquires capture for hwnd_a (hides cursor once on A).
            cmd_a_tx.send(Step::Capture(HWND_A)).unwrap();
            assert_eq!(ack_a_rx.recv().unwrap(), HWND_A);
            assert!(owns_capture(HWND_A));
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_a), (1, 0));
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_b), (0, 0));
            let _ = MockOsGuard::take_ops();

            // 2. Thread B transfers capture to hwnd_b: hides cursor once on B and posts WM_NULL to hwnd_a.
            cmd_b_tx.send(Step::Capture(HWND_B)).unwrap();
            assert_eq!(ack_b_rx.recv().unwrap(), HWND_B);
            assert!(owns_capture(HWND_B));
            assert!(!owns_capture(HWND_A));
            assert_eq!(
                MockOsGuard::take_ops(),
                vec![
                    MockOsOp::RegisterRaw(HWND_B),
                    MockOsOp::ClipCenter(HWND_B),
                    MockOsOp::HideCursor,
                    MockOsOp::PostCursorSync(HWND_A),
                ]
            );
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_a), (1, 0));
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_b), (1, 0));

            // 3. Thread A processes WM_NULL and reconciles ShowCursor back to balanced (1 == 1).
            cmd_a_tx.send(Step::Message(HWND_A, wm::WM_NULL)).unwrap();
            assert_eq!(ack_a_rx.recv().unwrap(), 0);
            assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::ShowCursor]);
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_a), (1, 1));
            assert!(owns_capture(HWND_B));
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_b), (1, 0));

            // 4. Thread B releases capture on focus loss and balances ShowCursor back to (1 == 1).
            cmd_b_tx.send(Step::Message(HWND_B, wm::WM_KILLFOCUS)).unwrap();
            assert_eq!(ack_b_rx.recv().unwrap(), 0);
            assert!(!mouse_captured());
            assert_eq!(
                MockOsGuard::take_ops(),
                vec![MockOsOp::Unclip, MockOsOp::ShowCursor]
            );
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_b), (1, 1));

            // 5. Cross-thread release: Thread A captures hwnd_a, Thread B releases hwnd_a,
            //    emitting PostCursorSync(HWND_A) without corrupting B's ShowCursor count.
            cmd_a_tx.send(Step::Message(HWND_A, wm::WM_SETFOCUS)).unwrap();
            assert_eq!(ack_a_rx.recv().unwrap(), 0);
            cmd_a_tx.send(Step::Capture(HWND_A)).unwrap();
            assert_eq!(ack_a_rx.recv().unwrap(), HWND_A);
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_a), (2, 1));
            let _ = MockOsGuard::take_ops();

            cmd_b_tx.send(Step::Release(HWND_A)).unwrap();
            assert_eq!(ack_b_rx.recv().unwrap(), 0);
            assert!(!mouse_captured());
            assert_eq!(
                MockOsGuard::take_ops(),
                vec![MockOsOp::Unclip, MockOsOp::PostCursorSync(HWND_A)]
            );
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_b), (1, 1));

            cmd_a_tx.send(Step::Message(HWND_A, wm::WM_NULL)).unwrap();
            assert_eq!(ack_a_rx.recv().unwrap(), 0);
            assert_eq!(MockOsGuard::thread_cursor_counts(tid_a), (2, 2));

            cmd_a_tx.send(Step::Quit).unwrap();
            cmd_b_tx.send(Step::Quit).unwrap();
        });

        // 6. Same-thread transfer hwnd_a -> hwnd_b does NOT double-hide and does NOT unhide
        //    on stray messages for hwnd_a while hwnd_b holds capture.
        let tid_main = std::thread::current().id();
        let hwnd_a = HWND_A as windows_sys::Win32::Foundation::HWND;
        let hwnd_b = HWND_B as windows_sys::Win32::Foundation::HWND;
        let _ = MockOsGuard::take_ops();

        assert!(handle_presenter_message(hwnd_a, wm::WM_LBUTTONDOWN, 1, 0));
        assert_eq!(thread_hidden_by_hwnd(), HWND_A);
        assert_eq!(MockOsGuard::thread_cursor_counts(tid_main), (1, 0));
        let _ = MockOsGuard::take_ops();

        assert!(handle_presenter_message(hwnd_b, wm::WM_LBUTTONDOWN, 1, 0));
        assert!(owns_capture(HWND_B));
        assert!(!owns_capture(HWND_A));
        assert_eq!(thread_hidden_by_hwnd(), HWND_B);
        assert_eq!(MockOsGuard::thread_cursor_counts(tid_main), (1, 0));
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::RegisterRaw(HWND_B), MockOsOp::ClipCenter(HWND_B)]
        );

        // Stray messages on hwnd_a on the same thread must not unhide hwnd_b's cursor.
        assert!(!handle_presenter_message(hwnd_a, wm::WM_NULL, 0, 0));
        assert!(!handle_presenter_message(hwnd_a, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!handle_presenter_message(hwnd_a, wm::WM_KILLFOCUS, 0, 0));
        assert!(owns_capture(HWND_B));
        assert_eq!(thread_hidden_by_hwnd(), HWND_B);
        assert_eq!(MockOsGuard::thread_cursor_counts(tid_main), (1, 0));
        assert!(MockOsGuard::take_ops().is_empty());

        assert!(!handle_presenter_message(hwnd_b, wm::WM_KILLFOCUS, 0, 0));
        assert!(!mouse_captured());
        assert_eq!(thread_hidden_by_hwnd(), 0);
        assert_eq!(MockOsGuard::thread_cursor_counts(tid_main), (1, 1));
    }

    #[cfg(windows)]
    #[test]
    fn raw_input_hwnd_serializes_concurrent_registrations_and_teardowns() {
        use std::sync::Barrier;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let overlap_violations = Arc::new(AtomicUsize::new(0));
        let call_seq = Arc::new(AtomicUsize::new(0));
        let os_registered = Arc::new(AtomicUsize::new(0));

        {
            let in_flight = Arc::clone(&in_flight);
            let max_in_flight = Arc::clone(&max_in_flight);
            let overlap_violations = Arc::clone(&overlap_violations);
            let call_seq = Arc::clone(&call_seq);
            let os_registered = Arc::clone(&os_registered);
            MockOsGuard::set_register_hook(Some(Arc::new(move |hwnd| {
                let active = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                max_in_flight.fetch_max(active, Ordering::SeqCst);
                if active != 1 {
                    overlap_violations.fetch_add(1, Ordering::SeqCst);
                }
                std::thread::yield_now();
                let seq = call_seq.fetch_add(1, Ordering::SeqCst);
                let ok = (seq + hwnd) % 3 != 1;
                if ok {
                    os_registered.store(hwnd, Ordering::SeqCst);
                }
                in_flight.fetch_sub(1, Ordering::SeqCst);
                ok
            })));
        }

        // Null HWND never enters OS registration or mutates tracked state.
        assert!(!register_raw_mouse_for(0));
        assert!(!clear_raw_input_hwnd(0));
        assert_eq!(call_seq.load(Ordering::SeqCst), 0);

        const HWNDS: [usize; 4] = [0x4101, 0x4202, 0x4303, 0x4404];
        let barrier = Barrier::new(HWNDS.len());

        // Phase 1: concurrent register_raw_mouse_for + clear_raw_input_hwnd across 4 threads.
        std::thread::scope(|scope| {
            for (idx, &my_hwnd) in HWNDS.iter().enumerate() {
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    for step in 0..96usize {
                        let candidate = HWNDS[(idx + step) % HWNDS.len()];
                        if step % 3 == 2 {
                            let _ = clear_raw_input_hwnd(candidate);
                        } else {
                            let _ = register_raw_mouse_for(my_hwnd);
                        }
                    }
                });
            }
        });

        assert_eq!(overlap_violations.load(Ordering::SeqCst), 0);
        assert_eq!(max_in_flight.load(Ordering::SeqCst), 1);
        let tracked_after_mixed = raw_input_hwnd();
        assert!(
            tracked_after_mixed == 0
                || tracked_after_mixed == os_registered.load(Ordering::SeqCst)
        );

        // Phase 2: concurrent register_raw_mouse_for without clears must converge to the
        // exact last successful OS registration target.
        std::thread::scope(|scope| {
            for &my_hwnd in &HWNDS {
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    for _ in 0..64 {
                        let _ = register_raw_mouse_for(my_hwnd);
                    }
                });
            }
        });

        assert_eq!(overlap_violations.load(Ordering::SeqCst), 0);
        assert_eq!(max_in_flight.load(Ordering::SeqCst), 1);
        let final_os_target = os_registered.load(Ordering::SeqCst);
        assert_ne!(final_os_target, 0);
        assert_eq!(raw_input_hwnd(), final_os_target);

        // Phase 3: clearing a non-owning HWND preserves the tracked target; clearing the
        // active target resets it to 0.
        let non_owner = HWNDS
            .into_iter()
            .find(|&h| h != final_os_target)
            .unwrap();
        assert!(!clear_raw_input_hwnd(non_owner));
        assert_eq!(raw_input_hwnd(), final_os_target);
        assert!(clear_raw_input_hwnd(final_os_target));
        assert_eq!(raw_input_hwnd(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn failed_raw_input_retarget_preserves_prior_capture_and_wm_input_ignores_non_owner() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const HWND_A: usize = 0x5101;
        const HWND_B: usize = 0x5202;
        let hwnd_a = HWND_A as windows_sys::Win32::Foundation::HWND;
        let hwnd_b = HWND_B as windows_sys::Win32::Foundation::HWND;

        // hwnd_a acquires capture cleanly.
        assert!(handle_presenter_message(hwnd_a, wm::WM_LBUTTONDOWN, 1, 0));
        assert!(mouse_captured());
        assert!(owns_capture(HWND_A));
        assert!(!owns_capture(HWND_B));
        assert_eq!(raw_input_hwnd(), HWND_A);
        assert_eq!(thread_hidden_by_hwnd(), HWND_A);
        let _ = MockOsGuard::take_ops();

        // Simulate RegisterRawInputDevices failing when attempting to transfer to hwnd_b.
        MockOsGuard::set_register_result(false);
        assert!(!set_capture(std::ptr::null_mut(), true));
        assert!(!set_capture(hwnd_b, true));
        // WM_LBUTTONDOWN on hwnd_b must NOT swallow the click or latch MB_LEFT on failure.
        assert!(!handle_presenter_message(hwnd_b, wm::WM_LBUTTONDOWN, 1, 0));

        assert!(mouse_captured());
        assert!(owns_capture(HWND_A));
        assert!(!owns_capture(HWND_B));
        assert_eq!(capture_hwnd(), HWND_A);
        assert_eq!(raw_input_hwnd(), HWND_A);
        assert_eq!(thread_hidden_by_hwnd(), HWND_A);
        assert_eq!(MOUSE_BUTTONS.load(Ordering::Relaxed) & MB_LEFT, 0);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::RegisterRaw(HWND_B), MockOsOp::RegisterRaw(HWND_B)]
        );

        // WM_INPUT arriving on non-owner hwnd_b (or null HWND) is ignored while hwnd_a owns capture.
        MockOsGuard::set_raw_mouse_delta(Some((18, -11)));
        RAW_MOTION.store(0, Ordering::Relaxed);

        assert!(!handle_presenter_message(hwnd_b, wm::WM_INPUT, 0, 0xCAFE));
        assert!(!handle_presenter_message(
            std::ptr::null_mut(),
            wm::WM_INPUT,
            0,
            0xCAFE,
        ));
        assert_eq!(pending_motion(), (0, 0));

        // WM_INPUT arriving on owning hwnd_a accumulates relative motion normally.
        assert!(!handle_presenter_message(hwnd_a, wm::WM_INPUT, 0, 0xCAFE));
        assert_eq!(pending_motion(), (18, -11));

        // Also verify uncaptured click when RegisterRawInputDevices fails falls through unhandled.
        assert!(!set_capture(hwnd_a, false));
        let _ = MockOsGuard::take_ops();
        assert!(!handle_presenter_message(hwnd_b, wm::WM_LBUTTONDOWN, 1, 0));
        assert!(!mouse_captured());
        assert_eq!(capture_hwnd(), 0);
        assert_eq!(thread_hidden_by_hwnd(), 0);
        assert_eq!(MockOsGuard::take_ops(), vec![MockOsOp::RegisterRaw(HWND_B)]);
    }

    #[test]
    fn a_raw_packet_is_taken_together_not_split() {
        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // With two separate statics, a poll after the X update and before
        // the Y update delivered (18, 0) then (0, -11). One packed word: a
        // poll before the packet lands sees nothing, after it sees both
        // axes, and concurrent packets accumulate.
        RAW_MOTION.store(0, Ordering::Relaxed);
        assert_eq!(take_raw_motion(), (0, 0));
        add_raw_motion(18, -11);
        assert_eq!(take_raw_motion(), (18, -11));
        assert_eq!(take_raw_motion(), (0, 0));
        add_raw_motion(1, 2);
        add_raw_motion(3, 4);
        assert_eq!(take_raw_motion(), (4, 6));
        // Concurrent producers, taken from while they run: every packet
        // lands exactly once. The assertion is on the drained total
        // after joining, never on timing.
        const PRODUCERS: i32 = 4;
        const PACKETS: i32 = 250;
        let producers: Vec<_> = (0..PRODUCERS)
            .map(|_| {
                std::thread::spawn(|| {
                    for _ in 0..PACKETS {
                        add_raw_motion(1, -1);
                    }
                })
            })
            .collect();
        let mut taken = (0i32, 0i32);
        while producers.iter().any(|p| !p.is_finished()) {
            let (x, y) = take_raw_motion();
            taken.0 += x;
            taken.1 += y;
        }
        for p in producers {
            p.join().unwrap();
        }
        let (x, y) = take_raw_motion();
        taken.0 += x;
        taken.1 += y;
        assert_eq!(taken, (PRODUCERS * PACKETS, -PRODUCERS * PACKETS));
        assert_eq!(take_raw_motion(), (0, 0));
    }

    #[cfg(windows)]
    #[test]
    fn disabled_mnk_releases_capture_only_for_owning_hwnd() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const HWND_A: usize = 0x6101;
        const HWND_B: usize = 0x6202;
        let hwnd_a = HWND_A as windows_sys::Win32::Foundation::HWND;
        let hwnd_b = HWND_B as windows_sys::Win32::Foundation::HWND;

        assert!(handle_presenter_message(hwnd_a, wm::WM_LBUTTONDOWN, 1, 0));
        assert!(owns_capture(HWND_A));
        assert_eq!(thread_hidden_by_hwnd(), HWND_A);
        let _ = MockOsGuard::take_ops();

        // Disable KB+M live: messages on non-owning hwnd_b must NOT drop hwnd_a's capture.
        MNK_TEST_OVERRIDE.store(1, Ordering::Relaxed);
        assert!(!mnk_enabled());

        assert!(!handle_presenter_message(hwnd_b, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!handle_presenter_message(hwnd_b, wm::WM_KILLFOCUS, 0, 0));
        assert!(!handle_presenter_message(hwnd_b, wm::WM_ACTIVATE, 0, 0));
        assert!(mouse_captured());
        assert!(owns_capture(HWND_A));
        assert_eq!(capture_hwnd(), HWND_A);
        assert_eq!(thread_hidden_by_hwnd(), HWND_A);
        assert!(MockOsGuard::take_ops().is_empty());

        // A message on owning hwnd_a releases capture cleanly.
        assert!(!handle_presenter_message(hwnd_a, wm::WM_MOUSEMOVE, 0, 0));
        assert!(!mouse_captured());
        assert!(!owns_capture(HWND_A));
        assert_eq!(capture_hwnd(), 0);
        assert_eq!(thread_hidden_by_hwnd(), 0);
        assert_eq!(
            MockOsGuard::take_ops(),
            vec![MockOsOp::Unclip, MockOsOp::ShowCursor]
        );
    }

    #[test]
    fn flight_claimed_mouse_trigger_and_ijkl_do_not_bleed_into_throttle_or_camera() {
        let map = parse_ini_text(
            "flight_throttle_up = W\n\
             flight_pitch_down = I\n\
             flight_pitch_up = K\n\
             flight_roll_left = A, J\n\
             flight_roll_right = D, L\n\
             flight_yaw_left = X\n\
             flight_fire = SPACE, MOUSE1\n",
        );
        let (cfg, _, _) = build_bindings(&map, false, 1.0, None);

        // On foot: LMB still drives RT via the hard fallback, and shoot_key (X) drives RT.
        assert_eq!(
            trigger_for_seat(
                &[],
                MB_LEFT,
                &cfg.right_trigger_vks,
                cfg.explicit_mouse_binds,
                MB_LEFT,
                0x01,
                false,
                &cfg.flight,
            ),
            1.0
        );
        assert_eq!(
            trigger_for_seat(
                &[ks(b'X')],
                0,
                &cfg.right_trigger_vks,
                cfg.explicit_mouse_binds,
                MB_LEFT,
                0x01,
                false,
                &cfg.flight,
            ),
            1.0
        );

        // Flying: LMB claimed by flight_fire and X claimed by flight_yaw_left do not bleed into RT,
        // while unclaimed RMB still drives LT.
        assert_eq!(
            trigger_for_seat(
                &[],
                MB_LEFT,
                &cfg.right_trigger_vks,
                cfg.explicit_mouse_binds,
                MB_LEFT,
                0x01,
                true,
                &cfg.flight,
            ),
            0.0
        );
        assert_eq!(
            trigger_for_seat(
                &[ks(b'X')],
                0,
                &cfg.right_trigger_vks,
                cfg.explicit_mouse_binds,
                MB_LEFT,
                0x01,
                true,
                &cfg.flight,
            ),
            0.0
        );
        assert_eq!(
            trigger_for_seat(
                &[],
                MB_RIGHT,
                &cfg.left_trigger_vks,
                cfg.explicit_mouse_binds,
                MB_RIGHT,
                0x02,
                true,
                &cfg.flight,
            ),
            1.0
        );

        // I/J/K/L drive the right-stick fallback on foot, but not while claimed by flight keys.
        assert_eq!(keyboard_right_stick(&cfg, &[ks(b'I')], 0, false), (0.0, 1.0));
        assert_eq!(keyboard_right_stick(&cfg, &[ks(b'I')], 0, true), (0.0, 0.0));
        assert_eq!(keyboard_right_stick(&cfg, &[ks(b'J')], 0, true), (0.0, 0.0));
        assert_eq!(keyboard_right_stick(&cfg, &[ks(b'K')], 0, true), (0.0, 0.0));
        assert_eq!(keyboard_right_stick(&cfg, &[ks(b'L')], 0, true), (0.0, 0.0));
    }

    #[test]
    fn default_preset_matches_original_bindings_and_behavior_bit_for_bit() {
        let empty = HashMap::new();
        let (b, sens, use_bindings_scale) = build_bindings(&empty, false, 1.0, None);
        assert_eq!(sens, 1.0);
        assert!(!use_bindings_scale);
        assert!(!b.explicit_mouse_binds);
        assert_eq!(b.move_up, vec![b'W']);
        assert_eq!(b.move_down, vec![b'S']);
        assert_eq!(b.move_left, vec![b'A']);
        assert_eq!(b.move_right, vec![b'D']);
        assert_eq!(b.left_trigger_vks, vec![b'Z']);
        assert_eq!(b.right_trigger_vks, vec![b'X']);
        assert_eq!(b.focus_vks, vec![0x14]);
        assert_eq!(b.handbrake_vk, 0x20);
        assert_eq!(b.right_stick_mouse_vk, 0x12);
        assert!(b.walk_vks.is_empty());
        assert!(b.horn_vks.is_empty());
        assert!(b.radio_vks.is_empty());
        assert!(b.headlights_vks.is_empty());
        assert!(b.left_drag_vks.is_empty());
        assert!(b.right_drag_vks.is_empty());
        assert!(!b.flight.any());
        // Exact button table guard:
        let expected_buttons = vec![
            (0x1B, MENU),
            (b'P', MENU),
            (b'V', VIEW),
            (b'M', MENU),
            (0x10, A),
            (0x0D, A),
            (0x20, X),
            (b'R', B),
            (0x08, B),
            (b'F', Y),
            (b'E', RIGHT),
            (0x09, LEFT_SHOULDER),
            (b'Q', RIGHT_SHOULDER),
            (0x11, LEFT_STICK),
            (b'C', RIGHT_STICK),
            (0x26, UP),
            (0x28, DOWN),
            (0x25, LEFT),
            (0x27, RIGHT),
            (b'1', UP),
            (b'2', DOWN),
            (b'3', LEFT),
            (b'4', RIGHT),
        ];
        assert_eq!(b.buttons, expected_buttons);
        // Exact default behavior guard:
        let beh = BehaviorSettings::from_entries(&empty);
        assert_eq!(beh, BehaviorSettings::default());
        assert!(!beh.keyboard_driving);
        assert!(!beh.driving_rmb_lb);
        assert_eq!(beh.vehicle_auto_center, AutoCenterMode::On);
        assert_eq!(beh.mouse_look_mode, MouseLookMode::Default);
        assert!(!beh.radial_wheel_cursor);
        assert_eq!(beh.wheel_mode, WheelMode::Dpad);
        assert_eq!(beh.menu_stick_scale, 1.0);
        assert_eq!(infer_profile(&empty, false), Profile::Modern);
    }

    #[test]
    fn suggested_preset_loads_completely_with_no_conflicts_and_matches_prompts() {
        let mut entries: HashMap<String, String> = Profile::Suggested
            .preset()
            .iter()
            .chain(Profile::Suggested.behavior().iter())
            .map(|&(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        entries.insert("profile".to_owned(), "suggested".to_owned());

        assert_eq!(infer_profile(&entries, false), Profile::Suggested);
        let (b, sens, use_bindings_scale) = build_bindings(&entries, false, 1.0, None);
        assert_eq!(sens, 1.0);
        assert!(!use_bindings_scale);
        assert!(b.explicit_mouse_binds);

        // Collect every bound VK across all on-foot actions and assert zero duplicates.
        let mut seen: HashMap<u8, &str> = HashMap::new();
        let mut claim = |vk: u8, what: &'static str| {
            if let Some(prev) = seen.insert(vk, what) {
                panic!(
                    "Suggested preset conflict: VK {vk:#04x} ({}) bound to both {prev} and {what}",
                    vk_name(vk)
                );
            }
        };
        for &vk in &b.move_up {
            claim(vk, "move_up");
        }
        for &vk in &b.move_down {
            claim(vk, "move_down");
        }
        for &vk in &b.move_left {
            claim(vk, "move_left");
        }
        for &vk in &b.move_right {
            claim(vk, "move_right");
        }
        for &vk in &b.left_trigger_vks {
            claim(vk, "LT");
        }
        for &vk in &b.right_trigger_vks {
            claim(vk, "RT");
        }
        for &(vk, _) in &b.buttons {
            claim(vk, "button");
        }
        for &vk in &b.focus_vks {
            claim(vk, "focus");
        }
        assert!(b.focus_vks.is_empty(), "reference lacks single-key Focus");
        assert_eq!(b.handbrake_vk, 0, "reference has no separate handbrake override");
        assert_eq!(b.right_stick_mouse_vk, 0);
        assert!(!b.flight.any());

        // Verify key on-foot bindings and absence of implicit extras.
        let press = |vk: u8| eval_buttons(&b, &[ks(vk)], 0, Seat::None, false, true);
        assert_eq!(press(0x10), A);
        assert_eq!(press(0x0D), A);
        assert_eq!(press(b'R'), B);
        assert_eq!(press(0x08), B);
        assert_eq!(press(0x20), X);
        assert_eq!(press(b'F'), Y);
        assert_eq!(press(0x09), LEFT_SHOULDER);
        assert_eq!(press(b'Q'), RIGHT_SHOULDER);
        assert_eq!(press(0x11), LEFT_STICK);
        assert_eq!(eval_buttons(&b, &[], MB_MIDDLE, Seat::None, false, true), RIGHT_STICK);
        assert_eq!(press(0x1B), MENU);
        assert_eq!(press(b'V'), VIEW);
        assert_eq!(press(0x26), UP);
        assert_eq!(press(0x28), DOWN);
        assert_eq!(press(0x25), LEFT);
        assert_eq!(press(0x27), RIGHT);
        // No implicit secondary binds on foot:
        assert_eq!(press(b'E'), 0);
        assert_eq!(press(b'P'), 0);
        assert_eq!(press(b'M'), 0);
        assert_eq!(press(b'1'), 0);
        assert_eq!(eval_buttons(&b, &[], MB_X1, Seat::None, false, true), 0);
        assert_eq!(eval_buttons(&b, &[], MB_X2, Seat::None, false, true), 0);

        // Verify driving overrides with Suggested behavior (`driving_rmb_lb = true`).
        let beh = BehaviorSettings::from_entries(&entries);
        assert!(beh.keyboard_driving);
        assert!(beh.driving_rmb_lb);
        assert_eq!(beh.vehicle_auto_center, AutoCenterMode::Off);
        assert_eq!(beh.mouse_look_mode, MouseLookMode::Ema);
        assert!(beh.radial_wheel_cursor);
        assert_eq!(beh.wheel_mode, WheelMode::Radial);
        assert_eq!(beh.menu_stick_scale, 0.5);

        let (mut btns, mut lt, mut rt, mut ly) = (0u32, 0.0f32, 0.0f32, 0.0f32);
        apply_driving_overrides(
            &b,
            &[ks(b'W'), ks(0xA0)],
            MB_LEFT | MB_RIGHT,
            false,
            false,
            beh.driving_rmb_lb,
            &mut btns,
            &mut lt,
            &mut rt,
            &mut ly,
        );
        assert_eq!(rt, 1.0, "W is gas");
        assert_eq!(lt, 0.0);
        assert_eq!(ly, 1.0, "Shift leans forward");
        assert_eq!(btns, LEFT_SHOULDER | RIGHT_SHOULDER, "RMB=LB and LMB=RB while driving");

        // While radial wheel is open in a car, LMB/RMB do not fire LB/RB.
        let (mut w_btns, mut w_lt, mut w_rt, mut w_ly) = (0u32, 0.0f32, 0.0f32, 0.0f32);
        apply_driving_overrides(
            &b,
            &[],
            MB_LEFT | MB_RIGHT,
            true,
            false,
            beh.driving_rmb_lb,
            &mut w_btns,
            &mut w_lt,
            &mut w_rt,
            &mut w_ly,
        );
        assert_eq!(w_btns, 0);

        // Default driving (`driving_rmb_lb = false`) does NOT map RMB -> LB.
        let (mut d_btns, mut d_lt, mut d_rt, mut d_ly) = (0u32, 0.0f32, 0.0f32, 0.0f32);
        apply_driving_overrides(
            &b,
            &[],
            MB_RIGHT,
            false,
            false,
            false,
            &mut d_btns,
            &mut d_lt,
            &mut d_rt,
            &mut d_ly,
        );
        assert_eq!(d_btns, 0);

        // On-screen prompts reflect Suggested's exact bindings.
        use xiaohu_core::pad::PadControl as C;
        let bound = bound_keys_of(&b);
        assert_eq!(keys_of(&bound, C::RightTrigger), vec![VK_LBUTTON, b'C']);
        assert_eq!(keys_of(&bound, C::LeftTrigger), vec![VK_RBUTTON, b'Z']);
        assert_eq!(keys_of(&bound, C::RightStick), vec![VK_MBUTTON]);
        assert_eq!(keys_of(&bound, C::LeftShoulder), vec![0x09]);
        assert_eq!(keys_of(&bound, C::RightShoulder), vec![b'Q']);
        assert_eq!(keys_of(&bound, C::A), vec![0x10, 0x0D]);
        assert_eq!(keys_of(&bound, C::B), vec![b'R', 0x08]);
        assert_eq!(keys_of(&bound, C::X), vec![0x20]);
        assert_eq!(keys_of(&bound, C::Y), vec![b'F']);
        assert_eq!(keys_of(&bound, C::Menu), vec![0x1B]);
        assert_eq!(keys_of(&bound, C::View), vec![b'V']);
        assert_eq!(keys_of(&bound, C::Right), vec![0x27]);
        assert_eq!(keys_of(&bound, C::RightStickUp), vec![b'I']);
        assert_eq!(keys_of(&bound, C::RightStickDown), vec![b'K']);
        assert_eq!(keys_of(&bound, C::RightStickLeft), vec![b'J']);
        assert_eq!(keys_of(&bound, C::RightStickRight), vec![b'L']);
    }

    #[test]
    fn preset_custom_backup_round_trip_preserves_and_restores_custom_bindings() {
        let dir = std::env::temp_dir().join(format!(
            "xiaohu-mnk-preset-bak-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let controls_file = dir.join("controls.ini");

        // Start from a player's Custom bindings.
        let mut raw = "# player custom\nsensitivity = 1.75\njump = J\nsprint = K\nprofile = custom\n".to_owned();
        let mut entries = parse_ini_text(&raw);
        assert_eq!(infer_profile(&entries, false), Profile::Custom);

        // Switching Custom -> Suggested backs up the custom file and fills Suggested.
        let bak = apply_profile_with_backup(
            Some(&controls_file),
            Profile::Custom,
            Profile::Suggested,
            &mut raw,
            &mut entries,
        )
        .expect("switch to Suggested")
        .expect("backup written");
        assert_eq!(bak, custom_backup_path(&controls_file));
        assert!(bak.is_file());
        assert_eq!(infer_profile(&entries, false), Profile::Suggested);
        assert_eq!(entries.get("sensitivity").map(String::as_str), Some("1.75"));
        assert_eq!(entries.get("keyboard_driving").map(String::as_str), Some("1"));
        assert_eq!(entries.get("vehicle_auto_center").map(String::as_str), Some("0"));
        assert_eq!(entries.get("mouse_look_mode").map(String::as_str), Some("ema"));
        assert_eq!(entries.get("radial_wheel_cursor").map(String::as_str), Some("1"));
        assert_eq!(entries.get("wheel_mode").map(String::as_str), Some("radial"));
        assert_eq!(entries.get("menu_stick_scale").map(String::as_str), Some("0.50"));

        // Editing a Suggested behavior setting turns it Custom.
        let mut edited = entries.clone();
        edited.insert("radial_wheel_cursor".to_owned(), "0".to_owned());
        assert_eq!(infer_profile(&edited, false), Profile::Custom);

        // Switching Suggested -> Modern restores Default bindings & behavior without clobbering backup.
        let no_bak = apply_profile_with_backup(
            Some(&controls_file),
            Profile::Suggested,
            Profile::Modern,
            &mut raw,
            &mut entries,
        )
        .expect("switch to Modern");
        assert!(no_bak.is_none(), "only leaving Custom writes backup");
        assert_eq!(infer_profile(&entries, false), Profile::Modern);
        assert_eq!(BehaviorSettings::from_entries(&entries), BehaviorSettings::default());

        // Switching Modern -> Custom restores the backed-up Custom bindings verbatim!
        let _ = apply_profile_with_backup(
            Some(&controls_file),
            Profile::Modern,
            Profile::Custom,
            &mut raw,
            &mut entries,
        )
        .expect("restore Custom");
        assert_eq!(infer_profile(&entries, false), Profile::Custom);
        assert_eq!(entries.get("jump").map(String::as_str), Some("J"));
        assert_eq!(entries.get("sprint").map(String::as_str), Some("K"));
        assert_eq!(entries.get("sensitivity").map(String::as_str), Some("1.75"));
        assert!(raw.contains("# player custom"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn env_preset_override_selects_backend_and_preset_without_touching_disk() {
        assert_eq!(parse_preset_override(None), None);
        assert_eq!(parse_preset_override(Some("")), None);
        assert_eq!(parse_preset_override(Some("custom")), None);
        // `default` is no override (the controls file decides); Modern PC is `modern`.
        assert_eq!(parse_preset_override(Some("default")), None);
        assert_eq!(parse_preset_override(Some("modern")), Some(Profile::Modern));
        assert_eq!(parse_preset_override(Some("Suggested")), Some(Profile::Suggested));
        assert_eq!(parse_preset_override(Some("classic")), Some(Profile::Classic));
        // A hand-set `default` / `modern` still turns the standard backend on.
        for v in ["default", "modern"] {
            assert_eq!(
                resolve_mnk_backend_with_preset(None, None, None, Some(v)),
                MnkBackend::Standard
            );
        }

        // Standalone XIAOHU_MNK_PRESET=suggested activates Standard backend,
        // while explicit VICTORY_MNK=0 / XIAOHU_CONTROLS=pad still wins.
        assert_eq!(
            resolve_mnk_backend_with_preset(None, None, None, Some("suggested")),
            MnkBackend::Standard
        );
        assert_eq!(
            resolve_mnk_backend_with_preset(Some("0"), None, None, Some("suggested")),
            MnkBackend::Off
        );
        assert_eq!(
            resolve_mnk_backend_with_preset(None, Some("pad"), None, Some("suggested")),
            MnkBackend::Off
        );

        // In-memory override replaces bindings/behavior while preserving unrelated user keys.
        let mut entries = parse_ini_text("jump = J\nsensitivity = 1.50\n");
        apply_profile_to(&mut String::new(), &mut entries, Profile::Suggested);
        assert_eq!(infer_profile(&entries, false), Profile::Suggested);
        assert_eq!(entries.get("jump").map(String::as_str), Some("SPACE"));
        assert_eq!(entries.get("sensitivity").map(String::as_str), Some("1.50"));

        apply_profile_to(&mut String::new(), &mut entries, Profile::Modern);
        assert_eq!(infer_profile(&entries, false), Profile::Modern);
        assert_eq!(BehaviorSettings::from_entries(&entries), BehaviorSettings::default());
    }

    #[test]
    fn suggested_is_the_default_preset_with_its_labels() {
        assert_eq!(DEFAULT_PROFILE, Profile::Suggested);
        assert_eq!(Profile::ALL[0], Profile::Suggested);
        assert_eq!(Profile::Suggested.label(), "Suggested (default)");
        assert_eq!(Profile::Modern.label(), "Modern PC");
        assert_eq!(Profile::parse("modern"), Some(Profile::Modern));
        assert_eq!(Profile::parse("default"), None);
    }

    #[test]
    fn never_chosen_preset_starts_suggested() {
        let default = (Some(Profile::Suggested), ProfileSource::Default);
        // No file, or an empty one.
        assert_eq!(startup_profile(None, &HashMap::new(), false), default);
        // (The full "reset to defaults" text is not tested here: it always
        // carried a `profile` line, so it is a choice, never "untouched".)
        // Only non-preset keys edited (sensitivity via `[` / `]`, invert): still no choice.
        let sens_only = parse_ini_text("sensitivity = 1.40\ninvert_y = 1\n");
        assert_eq!(startup_profile(None, &sens_only, false), default);
        // `profile = default` names no preset.
        let named_default = parse_ini_text("profile = default\n");
        assert_eq!(startup_profile(None, &named_default, false), default);
        // The stock bindings.ini the layer seeds, and the launcher's seed
        // (same keys, other comments, CRLF).
        let seeded = parse_ini_text(DEFAULT_BINDINGS_INI);
        assert_eq!(startup_profile(None, &seeded, true), default);
        let launcher_seed: String = std::iter::once("# Edit while the game is closed, or save for your next launch.")
            .chain(DEFAULT_BINDINGS_INI.lines().filter(|l| !l.starts_with('#')))
            .map(|l| format!("{l}\r\n"))
            .collect();
        assert_eq!(startup_profile(None, &parse_ini_text(&launcher_seed), true), default);
        // Its 0.135 stick scale is carried in the controls scale (0.135 * 6.4).
        let from_seed = parse_ini_text(&controls_text_from_stock_bindings(&seeded));
        assert_eq!(from_seed.get("sensitivity").map(String::as_str), Some("0.86"));
        assert!(!detect_bindings_ini(std::path::Path::new("bindings.ini"), &{
            let mut e = from_seed.clone();
            e.insert("profile".to_owned(), "suggested".to_owned());
            e
        }));

        // Applying the default keeps non-preset keys and reads back as Suggested
        // (what a later live edit saves).
        let mut text = "sensitivity = 1.40\ninvert_y = 1\n".to_owned();
        let mut entries = parse_ini_text(&text);
        apply_profile_to(&mut text, &mut entries, DEFAULT_PROFILE);
        let back = parse_ini_text(&text);
        assert_eq!(back.get("sensitivity").map(String::as_str), Some("1.40"));
        assert_eq!(back.get("invert_y").map(String::as_str), Some("1"));
        assert_eq!(infer_profile(&back, false), Profile::Suggested);
        assert_eq!(startup_profile(None, &back, false), (None, ProfileSource::Chosen));
    }

    /// Runs the test `name` of this module once more in a process of its own,
    /// with `envs` set, for what a process has only once. True in that process.
    fn alone(name: &str, envs: &[(&str, &std::ffi::OsStr)]) -> bool {
        const CHILD: &str = "XIAOHU_TEST_ALONE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            return true;
        }
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .arg(format!("modules::gameinput::mouse::tests::{name}"))
            .args(["--exact", "--nocapture"]);
        for var in [
            "XIAOHU_MOUSE_SENS",
            "VICTORY_MOUSE_SENS",
            "XIAOHU_MNK_PRESET",
            "VICTORY_MNK_PRESET",
        ] {
            command.env_remove(var);
        }
        let result = command.env(CHILD, "1").envs(envs.iter().copied()).output().unwrap();
        let out = String::from_utf8_lossy(&result.stdout);
        assert!(
            result.status.success() && out.contains("1 passed"),
            "{envs:?}: {out}\n{}",
            String::from_utf8_lossy(&result.stderr)
        );
        false
    }

    #[cfg(windows)]
    #[test]
    fn redirected_controls_edits_cannot_replace_an_unread_user_file() {
        use std::os::windows::fs::OpenOptionsExt;

        if !alone("redirected_controls_edits_cannot_replace_an_unread_user_file", &[]) {
            return;
        }
        let home = xiaohu_core::test_home::TestHome::new("redirect");
        let file = home.path().join("controls.ini");
        std::fs::write(&file, "jump = K").unwrap();
        let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(&file).unwrap();
        let legacy = home.path().join("legacy");
        std::fs::create_dir(&legacy).unwrap();
        std::fs::write(legacy.join("controls.ini"), "profile = custom\njump = J").unwrap();
        let cwd = std::env::current_dir().unwrap();
        std::env::set_current_dir(&legacy).unwrap();
        let jump = format_binding("jump");
        std::env::set_current_dir(cwd).unwrap();
        assert_eq!(jump, binding_display_name(b'J'));
        drop(lock);
        let backup = custom_backup_path(&file);
        std::fs::write(&backup, "jump = H").unwrap();
        assert!(set_profile(Profile::Suggested).is_err());
        assert_eq!(profile(), Profile::Custom);
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "jump = H");
        assert!(rebind_control("jump", b'L').is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "jump = K");
        std::fs::remove_file(&file).unwrap();
        rebind_control("jump", b'L').unwrap();
        rebind_control("jump", b'M').unwrap();
        assert_eq!(parse_ini_text(&read_controls(&file).unwrap())["jump"], "M");
        set_profile(Profile::Suggested).unwrap();
        assert_eq!(parse_ini_text(&read_controls(&backup).unwrap())["jump"], "M");
    }

    #[cfg(windows)]
    #[test]
    fn a_locked_custom_backup_leaves_the_preset_in_place_until_retry() {
        use std::os::windows::fs::OpenOptionsExt;

        if !alone("a_locked_custom_backup_leaves_the_preset_in_place_until_retry", &[]) {
            return;
        }
        let _home = xiaohu_core::test_home::TestHome::new("locked-backup");
        let (_, file) = rebind_control("jump", b'J').unwrap();
        let custom = std::fs::read(&file).unwrap();
        let (_, backup) = set_profile(Profile::Suggested).unwrap();
        let backup = backup.unwrap();
        let preset = std::fs::read(&file).unwrap();
        let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(&backup).unwrap();
        assert!(set_profile(Profile::Custom).is_err());
        assert_eq!(profile(), Profile::Suggested);
        assert_eq!(std::fs::read(&file).unwrap(), preset);
        drop(lock);
        set_profile(Profile::Custom).unwrap();
        assert_eq!(format_binding("jump"), binding_display_name(b'J'));
        assert_eq!(std::fs::read(&backup).unwrap(), custom);
    }

    #[test]
    fn restoring_custom_keeps_legacy_keys_and_sensitivity_units() {
        if !alone("restoring_custom_keeps_legacy_keys_and_sensitivity_units", &[]) {
            return;
        }
        let home = xiaohu_core::test_home::TestHome::new("legacy-custom");
        let file = home.path().join("bindings.ini");
        std::fs::write(&file, "X = J\nSensitivity = 0.20\n").unwrap();
        let before = load_config();
        assert_eq!(profile(), Profile::Custom);
        set_profile(Profile::Suggested).unwrap();
        set_profile(Profile::Custom).unwrap();
        assert_eq!(load_config(), before);
        assert_eq!(saved_sensitivity(), 0.20);
        assert!(USE_BINDINGS_SCALE.load(Ordering::Relaxed));
        let entries = parse_ini_text(&read_controls(&file).unwrap());
        let legacy = detect_bindings_ini(&file, &entries);
        assert_eq!(startup_profile(None, &entries, legacy), (None, ProfileSource::Chosen));
        assert_eq!(live_bindings(&entries, legacy, 1.0, None), ((*before).clone(), 0.20, true));
    }

    /// The store itself: a start with a stock `bindings.ini` under
    /// `XIAOHU_MNK_PRESET`, the save of the first edit, and the next starts
    /// with the file that left.
    #[test]
    fn a_preset_over_the_stock_bindings_ini_keeps_its_speed_after_an_edit() {
        const NAME: &str = "a_preset_over_the_stock_bindings_ini_keeps_its_speed_after_an_edit";
        const FILE: &str = "XIAOHU_TEST_BINDINGS_FILE";
        let Some(file) = std::env::var_os(FILE).map(std::path::PathBuf::from) else {
            let file =
                std::env::temp_dir().join(format!("xiaohu-stock-speed-{}.ini", std::process::id()));
            let start = |preset: &str| {
                let envs = [(FILE, file.as_os_str()), ("XIAOHU_MNK_PRESET", std::ffi::OsStr::new(preset))];
                assert!(!alone(NAME, &envs));
            };
            for preset in ["modern", "classic", "suggested"] {
                std::fs::write(&file, DEFAULT_BINDINGS_INI).unwrap();
                start(preset);
                let saved = parse_ini_text(&std::fs::read_to_string(&file).unwrap());
                assert_eq!(saved.get("profile").map(String::as_str), Some(preset));
                assert_eq!(saved.get("invert_y").map(String::as_str), Some("1"));
                start(preset);
                start("");
            }
            // The file an older version left: a preset's, with the stock speed.
            let mut text = DEFAULT_BINDINGS_INI.to_owned();
            let mut entries = parse_ini_text(&text);
            apply_profile_to(&mut text, &mut entries, Profile::Classic);
            assert_eq!(
                parse_ini_text(&text).get("sensitivity").map(String::as_str),
                Some("0.135")
            );
            std::fs::write(&file, text).unwrap();
            start("");
            let _ = std::fs::remove_file(&file);
            return;
        };
        let home = xiaohu_core::test_home::TestHome::new("stock-speed");
        let bindings = home.path().join("bindings.ini");
        std::fs::copy(&file, &bindings).unwrap();
        {
            let live = store().lock().unwrap();
            assert_eq!((live.sens, live.use_bindings_scale), (1.0, false));
        }
        assert_eq!(set_invert_y(true), Ok(bindings.clone()));
        std::fs::copy(&bindings, &file).unwrap();
    }

    #[test]
    fn a_stock_sensitivity_left_in_a_presets_file_is_not_used() {
        let healed = |text: &str| {
            let mut text = text.to_owned();
            let mut entries = parse_ini_text(&text);
            let healed = drop_left_over_sensitivity(&mut text, &mut entries, false);
            assert_eq!(parse_ini_text(&text), entries);
            (healed, entries.contains_key("sensitivity") || entries.contains_key("mouse_sensitivity"))
        };
        assert_eq!(healed("Sensitivity = 0.135\nprofile = classic\n"), (true, false));
        // A player's own values, and files that name no preset.
        assert_eq!(healed("sensitivity = 0.14\nprofile = classic\n"), (false, true));
        assert_eq!(healed("sensitivity = 0.86\nprofile = modern\n"), (false, true));
        assert_eq!(healed("sensitivity = 0.135\njump = SPACE\n"), (false, true));
        assert_eq!(healed("profile = modern\n"), (false, false));
    }

    #[test]
    fn chosen_presets_and_custom_bindings_are_kept() {
        let kept = (None, ProfileSource::Chosen);
        // A saved choice (F1 -> Controls writes `profile = <name>`).
        for p in Profile::ALL {
            let entries = parse_ini_text(&format!("profile = {}\n", p.as_str()));
            assert_eq!(startup_profile(None, &entries, false), kept, "{p:?}");
        }
        // Modern PC picked in F1 -> Controls: kept and loads as Modern.
        let mut text = String::new();
        let mut entries = HashMap::new();
        apply_profile_to(&mut text, &mut entries, Profile::Modern);
        let modern = parse_ini_text(&text);
        assert_eq!(modern.get("profile").map(String::as_str), Some("modern"));
        assert_eq!(startup_profile(None, &modern, false), kept);
        assert_eq!(infer_profile(&modern, false), Profile::Modern);
        // Edited bindings with no `profile` entry: Custom, kept.
        let edited = parse_ini_text("jump = J\n");
        assert_eq!(startup_profile(None, &edited, false), kept);
        assert_eq!(infer_profile(&edited, false), Profile::Custom);
        // An edited bindings.ini: Custom, kept.
        let mut seeded_edit = parse_ini_text(DEFAULT_BINDINGS_INI);
        seeded_edit.insert("x".to_owned(), "G".to_owned());
        assert_eq!(startup_profile(None, &seeded_edit, true), kept);
        assert_eq!(infer_profile(&seeded_edit, true), Profile::Custom);
        // Stock Classic PC / Suggested layouts from older files (no `profile`).
        for p in [Profile::Classic, Profile::Suggested] {
            let entries = preset_entries(p);
            assert_eq!(startup_profile(None, &entries, false), kept, "{p:?}");
            assert_eq!(infer_profile(&entries, false), p);
        }
    }

    #[test]
    fn env_preset_wins_over_the_file_and_the_default() {
        let modern_file = parse_ini_text("profile = modern\n");
        let custom_file = parse_ini_text("jump = J\n");
        for p in [Profile::Modern, Profile::Suggested, Profile::Classic] {
            let want = (Some(p), ProfileSource::Env);
            assert_eq!(startup_profile(Some(p), &HashMap::new(), false), want);
            assert_eq!(startup_profile(Some(p), &modern_file, false), want);
            assert_eq!(startup_profile(Some(p), &custom_file, false), want);
            assert_eq!(startup_profile(Some(p), &parse_ini_text(DEFAULT_BINDINGS_INI), true), want);
        }
        // `XIAOHU_MNK_PRESET=modern` pins Modern PC even on an untouched file.
        assert_eq!(
            startup_profile(parse_preset_override(Some("modern")), &HashMap::new(), false),
            (Some(Profile::Modern), ProfileSource::Env)
        );
        // `default` (or empty) is no override: the file decides.
        assert_eq!(
            startup_profile(parse_preset_override(Some("default")), &HashMap::new(), false),
            (Some(Profile::Suggested), ProfileSource::Default)
        );
        assert_eq!(
            startup_profile(parse_preset_override(Some("")), &modern_file, false),
            (None, ProfileSource::Chosen)
        );
    }

    #[test]
    fn reset_defaults_writes_the_suggested_preset() {
        let (text, entries) = reset_controls_text();
        assert_eq!(entries.get("profile").map(String::as_str), Some("suggested"));
        let back = parse_ini_text(&text);
        assert_eq!(back.get("profile").map(String::as_str), Some("suggested"));
        assert_eq!(infer_profile(&back, false), Profile::Suggested);
        assert_eq!(back.get("sensitivity").map(String::as_str), Some("1.00"));
    }

    #[test]
    fn a_presets_letters_lie_where_they_do_on_a_us_keyboard_and_written_ones_stay() {
        use key_places::tests::{LETTERS, azerty, qwertz};
        let us = LETTERS.get();
        let live = |entries: &HashMap<String, String>| live_bindings(entries, false, 1.0, None).0;
        for p in [Profile::Suggested, Profile::Modern, Profile::Classic] {
            let mut text = String::new();
            let mut entries = HashMap::new();
            apply_profile_to(&mut text, &mut entries, p);
            let unmarked = entries.clone();
            let as_written = build_bindings(&unmarked, false, 1.0, None).0;
            key_places::mark(&mut text, &mut entries);
            assert_eq!(parse_ini_text(&text), entries, "{p:?}: the file reads back");
            assert_eq!(infer_profile(&entries, false), p, "the line is no edit");

            LETTERS.set(us);
            assert_eq!(live(&entries), as_written, "{p:?}: a US keyboard changes nothing");
            LETTERS.set(azerty());
            let b = live(&entries);
            let walk = [&b.move_up, &b.move_left, &b.move_down, &b.move_right].map(|keys| keys[0]);
            assert_eq!(walk, *b"ZQSD", "{p:?}");
            assert!(b.buttons.contains(&(b'A', RIGHT_SHOULDER)), "{p:?}: cover, left of Z");
            assert!(b.left_trigger_vks.contains(&b'W'), "{p:?}: aim, left of X");
            assert!(!b.left_trigger_vks.contains(&b'Z'));
            assert_eq!(live(&unmarked), as_written, "{p:?}: a file without the line is as written");
            LETTERS.set(qwertz());
            let b = live(&entries);
            assert_eq!([b.move_up[0], b.move_left[0]], *b"WA");
            assert!(b.left_trigger_vks.contains(&b'Y') && !b.left_trigger_vks.contains(&b'Z'));

            // Written out, the same keys without the line, whatever comes after.
            for letters in [azerty(), qwertz(), us] {
                LETTERS.set(letters);
                let (mut text, mut entries) = (text.clone(), entries.clone());
                let before = live(&entries);
                write_letters_out(&mut text, &mut entries);
                assert_eq!(parse_ini_text(&text), entries);
                assert!(!key_places::marked(&entries));
                LETTERS.set(us);
                assert_eq!(live(&entries), before, "{p:?}");
            }
        }
        LETTERS.set(us);
    }

    /// The store itself, on an AZERTY keyboard and without a controls file: the
    /// keys, their names, the file a first change saves and the one the first
    /// own key does.
    #[test]
    fn the_first_own_key_on_azerty_keeps_the_others_where_they_were() {
        if !alone("the_first_own_key_on_azerty_keeps_the_others_where_they_were", &[]) {
            return;
        }
        use xiaohu_core::pad::PadControl;
        let _home = xiaohu_core::test_home::TestHome::new("azerty");
        key_places::tests::LETTERS.set(key_places::tests::azerty());
        let walks = || {
            let bound = bound_keys_of(&load_config());
            [PadControl::LeftStickUp, PadControl::LeftStickLeft].map(|control| {
                bound.iter().find(|(c, _)| *c == control).expect("a walk control").1.clone()
            })
        };
        assert_eq!(walks(), [vec![b'Z'], vec![b'Q']], "what the button prompts show");
        let name = |vk: u8| binding_display_name(vk);
        assert_eq!(format_binding("move_up"), name(b'Z'), "and the F1 menu");
        assert_eq!(format_binding("cover"), name(b'A'));

        let file = set_invert_y(true).unwrap();
        let read = || parse_ini_text(&std::fs::read_to_string(&file).unwrap());
        let saved = read();
        assert_eq!(saved.get("letters").map(String::as_str), Some("place"));
        assert_eq!(saved.get("move_up").map(String::as_str), Some("W"));

        rebind_control("jump", b'J').unwrap();
        let saved = read();
        assert_eq!(saved.get("letters"), None);
        for (key, value) in [("jump", "J"), ("move_up", "Z"), ("move_left", "Q"), ("cover", "A"), ("aim_key", "MOUSE2, W")] {
            assert_eq!(saved.get(key).map(String::as_str), Some(value), "{key}");
        }
        assert_eq!(walks(), [vec![b'Z'], vec![b'Q']]);
        assert_eq!(format_binding("move_up"), name(b'Z'));
        // A preset picked afterwards lies by place again.
        set_profile(Profile::Modern).unwrap();
        assert_eq!(format_binding("move_up"), name(b'Z'));
        assert_eq!(format_binding("aim_key"), name(b'W'));
    }

    #[test]
    fn zero_mouse_stick_floor_disables_the_lift() {
        use std::ffi::OsStr;
        let envs = [
            ("XIAOHU_MOUSE_LOOK_MODE", OsStr::new("ema")),
            ("XIAOHU_MOUSE_STICK_SENS", OsStr::new("0.1")),
            ("XIAOHU_MOUSE_STICK_EMA", OsStr::new("1")),
            ("XIAOHU_MOUSE_STICK_FLOOR", OsStr::new("0")),
        ];
        if !alone("zero_mouse_stick_floor_disables_the_lift", &envs) {
            return;
        }
        let _home = xiaohu_core::test_home::TestHome::new("stick-floor");
        let default = MOUSE_STICK_FLOOR_BITS.load(Ordering::Relaxed);
        ensure_store_init();
        let step = || mouse_stick_for_mode(1.0, 0.0, 1.0, false, false).0;
        assert!((step() - 0.1).abs() < 1e-6);
        MOUSE_STICK_FLOOR_BITS.store(default, Ordering::Relaxed);
        assert!((step() - 0.325).abs() < 1e-6);
    }

    #[test]
    fn mouse_look_ema_math_handles_zero_tiny_steady_and_fast_flick() {
        let p = EmaLookParams {
            sens: DEFAULT_EMA_STICK_SENS,
            floor: DEFAULT_EMA_STICK_FLOOR,
            alpha: DEFAULT_EMA_STICK_ALPHA,
            invert_y: false,
        };
        let mut state = (0.0, 0.0);

        // 1. Zero movement produces exact (0, 0).
        assert_eq!(ema_mouse_stick_step(&mut state, 0.0, 0.0, p), (0.0, 0.0));

        // 2. Tiny movement (1 count right, 0 down): wanted = 0.06, eased = 0.024 >= 0.01 -> clears floor 0.25.
        let (rx, ry) = ema_mouse_stick_step(&mut state, 1.0, 0.0, p);
        let expected_tiny = 0.25 + 0.75 * (1.0 * 0.06 * 0.40);
        assert!((rx - expected_tiny).abs() < 1e-5, "rx={rx} expected={expected_tiny}");
        assert_eq!(ry, 0.0);

        // 3. Mouse up (-dy) produces positive stick Y; invert_y flips it.
        let mut s_up = (0.0, 0.0);
        let (_, up_y) = ema_mouse_stick_step(&mut s_up, 0.0, -5.0, p);
        assert!(up_y > 0.25, "mouse up must push right stick +Y, got {up_y}");
        let mut s_inv = (0.0, 0.0);
        let (_, inv_y) = ema_mouse_stick_step(&mut s_inv, 0.0, -5.0, EmaLookParams { invert_y: true, ..p });
        assert!((inv_y + up_y).abs() < 1e-6, "invert_y must negate Y");

        // 4. Fast flick (500 counts right, -500 up): clamps cleanly to (+1.0, +1.0).
        let mut s_flick = (0.0, 0.0);
        let (fx, fy) = ema_mouse_stick_step(&mut s_flick, 500.0, -500.0, p);
        assert_eq!((fx, fy), (1.0, 1.0));

        // 5. Stopping motion decays smoothly back to (0.0, 0.0).
        let mut s_decay = (0.5, -0.5);
        for _ in 0..20 {
            let _ = ema_mouse_stick_step(&mut s_decay, 0.0, 0.0, p);
        }
        assert_eq!(ema_mouse_stick_step(&mut s_decay, 0.0, 0.0, p), (0.0, 0.0));
    }

    #[test]
    fn binocular_zoom_routes_only_bound_inputs_in_view() {
        let mut entries = preset_entries(Profile::Suggested);
        let stock = build_bindings(&entries, false, 1.0, None).0.binocular_zoom;
        let mut pulse = ZoomPulse::default();
        assert_eq!(pulse.sample(stock, 120, &[], 0, 0, || false), (0.0, false));
        assert_eq!(pulse.sample(stock, 120, &[], 0, 1, || true), (1.0, true));
        assert_eq!(pulse.sample(stock, 0, &[], 0, 50_000, || true), (1.0, false));
        assert_eq!(pulse.sample(stock, -120, &[], 0, 60_000, || true), (-1.0, true));
        assert_eq!(pulse.sample(stock, 0, &[], 0, 160_000, || unreachable!()), (0.0, false));
        pulse.sample(stock, -120, &[], 0, 200_000, || true);
        assert_eq!(pulse.sample(stock, 0, &[], 0, 200_001, || false), (0.0, false));
        assert_eq!(pulse.sample(stock, 0, &[], 0, 200_002, || unreachable!()), (0.0, false));
        entries.insert("binocular_zoom_in".into(), "K".into());
        entries.insert("binocular_zoom_out".into(), "none".into());
        let edited = build_bindings(&entries, false, 1.0, None).0.binocular_zoom;
        assert_eq!(pulse.sample(edited, 120, &[ks(b'K')], 0, 300_000, || true), (1.0, false));
        assert_eq!(pulse.sample(edited, -120, &[], 0, 300_001, || unreachable!()), (0.0, false));
    }

    #[test]
    fn radial_wheel_cursor_holds_sector_and_scroll_cycles_triggers() {
        let mut rw = RadialWheelState::default();

        // First poll on open initializes cursor at center (0, 0).
        let out0 = step_radial_wheel(&mut rw, true, 50.0, 0.0, 0, 0.008, true, 100_000, 0.0, 0.0);
        assert_eq!((out0.right_x, out0.right_y), (0.0, 0.0));

        // Tiny motion inside deadzone (0.28): stays centered.
        let out_tiny = step_radial_wheel(&mut rw, true, 10.0, 0.0, 0, 0.008, true, 108_000, 0.0, 0.0);
        assert_eq!((out_tiny.right_x, out_tiny.right_y), (0.0, 0.0));

        // Move past deadzone to the right: snaps to >= 0.90 and HOLDS when mouse stops!
        let out_move = step_radial_wheel(&mut rw, true, 40.0, 0.0, 0, 0.008, true, 116_000, 0.0, 0.0);
        assert!((out_move.right_x - 0.90).abs() < 1e-5 && out_move.right_y == 0.0);
        let out_hold = step_radial_wheel(&mut rw, true, 0.0, 0.0, 0, 0.008, true, 500_000, 0.0, 0.0);
        assert_eq!((out_hold.right_x, out_hold.right_y), (out_move.right_x, 0.0));

        // Fast flick clamps to unit circle rim.
        let out_flick = step_radial_wheel(&mut rw, true, 0.0, -1000.0, 0, 0.008, true, 510_000, 0.0, 0.0);
        let len = out_flick.right_x.hypot(out_flick.right_y);
        assert!((len - 1.0).abs() < 1e-5 && out_flick.right_y > 0.9);

        // Scroll up (+120) pulses LT for 45 ms then gaps for 45 ms; scroll down (-120) with RT held pre-releases first.
        let p1 = step_radial_wheel(&mut rw, true, 0.0, 0.0, 120, 0.008, true, 600_000, 0.0, 0.0);
        assert_eq!(p1.lt_override, Some(1.0));
        let g1 = step_radial_wheel(&mut rw, true, 0.0, 0.0, 0, 0.008, true, 650_000, 0.0, 0.0);
        assert_eq!(g1.lt_override, Some(0.0));
        let idle = step_radial_wheel(&mut rw, true, 0.0, 0.0, 0, 0.008, true, 700_000, 0.0, 0.0);
        assert_eq!((idle.lt_override, idle.rt_override), (None, None));

        let pre = step_radial_wheel(&mut rw, true, 0.0, 0.0, -120, 0.008, true, 800_000, 0.0, 1.0);
        assert_eq!(pre.rt_override, Some(0.0), "pre-releases held RT before pulsing");
        let pulse = step_radial_wheel(&mut rw, true, 0.0, 0.0, 0, 0.008, true, 850_000, 0.0, 1.0);
        assert_eq!(pulse.rt_override, Some(1.0));

        // Closing the wheel resets cursor and trigger state.
        let closed = step_radial_wheel(&mut rw, false, 0.0, 0.0, 0, 0.008, true, 900_000, 0.0, 0.0);
        assert_eq!(closed, RadialWheelOut::default());
        assert!(!rw.active);

        // Menu/map keyboard stick scaling: 0.5 in menu/map, 1.0 on foot.
        assert_eq!(scale_menu_stick(1.0, -1.0, 0.5, true), (0.5, -0.5));
        assert_eq!(scale_menu_stick(1.0, -1.0, 0.5, false), (1.0, -1.0));
        assert_eq!(scale_menu_stick(1.0, -1.0, 1.0, true), (1.0, -1.0));
    }

    #[test]
    fn picture_center_in_client_tracks_picture_rectangle() {
        assert_eq!(picture_center_in_client(1920, 1080, [0.0, 0.0, 1.0, 1.0]), (960, 540));
        // Centred 2560x1440 inside 3440x1440 monitor.
        let cover_uw = [440.0 / 3440.0, 0.0, 2560.0 / 3440.0, 1.0];
        assert_eq!(picture_center_in_client(3440, 1440, cover_uw), (1720, 720));
        // Asymmetric rect verifies picture centre (not full client centre) is used.
        assert_eq!(picture_center_in_client(1000, 1000, [0.1, 0.2, 0.4, 0.6]), (300, 500));
        // Zero/invalid client size never panics.
        assert_eq!(picture_center_in_client(0, 0, [0.0, 0.0, 1.0, 1.0]), (0, 0));
    }

    #[cfg(windows)]
    fn suggested_bindings_for_test() -> Bindings {
        let mut entries: HashMap<String, String> = Profile::Suggested
            .preset()
            .iter()
            .chain(Profile::Suggested.behavior().iter())
            .map(|&(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        entries.insert("profile".to_owned(), "suggested".to_owned());
        build_bindings(&entries, false, 1.0, None).0
    }

    #[cfg(windows)]
    #[test]
    fn key_latch_short_tap_registers_once_without_double_press() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _kguard = KEY_LATCH_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        let hwnd = 0x4100usize as windows_sys::Win32::Foundation::HWND;
        assert!(set_capture(hwnd, true));

        let cfg = suggested_bindings_for_test();
        let lshift_lparam: isize = (0x2A << 16) | 1;
        let rshift_lparam: isize = (0x36 << 16) | 1;

        // Short Left Shift tap: WM_KEYDOWN + WM_KEYUP both happen before the poll.
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x10, lshift_lparam));
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYUP, 0x10, lshift_lparam));

        // Poll 1 sees A even though host::keys() is already empty.
        let p1 = poll_keys_with_latch(&[]);
        assert_eq!(eval_buttons(&cfg, &p1, 0, Seat::None, false, false), A);
        assert!(key_held(&p1, 0x10));
        assert!(key_held(&p1, 0xA0));
        assert!(!key_held(&p1, 0xA1));

        // Poll 2 sees neutral: exactly one A press, no double press.
        let p2 = poll_keys_with_latch(&[]);
        assert_eq!(eval_buttons(&cfg, &p2, 0, Seat::None, false, false), 0);

        // Short Right Shift tap via WM_SYSKEYDOWN (e.g. Shift+Alt) latches 0xA1 -> A once.
        assert!(!handle_presenter_message(hwnd, wm::WM_SYSKEYDOWN, 0x10, rshift_lparam));
        assert!(!handle_presenter_message(hwnd, wm::WM_SYSKEYUP, 0x10, rshift_lparam));
        let p3 = poll_keys_with_latch(&[]);
        assert_eq!(eval_buttons(&cfg, &p3, 0, Seat::None, false, false), A);
        assert!(key_held(&p3, 0xA1));
        assert!(!key_held(&p3, 0xA0));
        let p4 = poll_keys_with_latch(&[]);
        assert_eq!(eval_buttons(&cfg, &p4, 0, Seat::None, false, false), 0);

        // End-to-end with gameinput::taps::Taps at 20 fps (50 ms title frame):
        // tap shorter than a 4 ms poll still reaches one GetCurrentReading and never two.
        let mut taps = super::super::taps::Taps::default();
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x10, lshift_lparam));
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYUP, 0x10, lshift_lparam));
        let k_poll1 = poll_keys_with_latch(&[]);
        let pad1 = PadState {
            buttons: eval_buttons(&cfg, &k_poll1, 0, Seat::None, false, false),
            ..Default::default()
        };
        let t1 = taps.poll(pad1, true, 4_000);
        assert_eq!(t1.buttons, A);
        let k_poll2 = poll_keys_with_latch(&[]);
        let pad2 = PadState {
            buttons: eval_buttons(&cfg, &k_poll2, 0, Seat::None, false, false),
            ..Default::default()
        };
        assert_eq!(pad2.buttons, 0);
        // Title reads at 50 ms (20 fps): sees A once, marks read, next frame sees 0.
        let frame1 = taps.poll(pad2, true, 50_000);
        assert_eq!(frame1.buttons, A);
        taps.read(frame1);
        let frame2 = taps.poll(PadState::default(), true, 100_000);
        assert_eq!(frame2.buttons, 0);
    }

    #[cfg(windows)]
    #[test]
    fn key_latch_held_key_and_auto_repeat_behave_unchanged() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _kguard = KEY_LATCH_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        let hwnd = 0x4101usize as windows_sys::Win32::Foundation::HWND;
        assert!(set_capture(hwnd, true));

        let cfg = suggested_bindings_for_test();
        let lshift_down: isize = (0x2A << 16) | 1;
        let lshift_repeat: isize = (1 << 30) | (0x2A << 16) | 1;

        let held_lshift = [ks(0xA0)];

        // Initial keydown while Shift stays held across polls.
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x10, lshift_down));
        let p1 = poll_keys_with_latch(&held_lshift);
        assert_eq!(eval_buttons(&cfg, &p1, 0, Seat::None, false, false), A);

        // OS auto-repeat arrives while held: must not re-arm the latch.
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x10, lshift_repeat));
        let p2 = poll_keys_with_latch(&held_lshift);
        assert_eq!(eval_buttons(&cfg, &p2, 0, Seat::None, false, false), A);

        // Release Shift right after an auto-repeat: next poll is immediately neutral.
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x10, lshift_repeat));
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYUP, 0x10, lshift_down));
        let p3 = poll_keys_with_latch(&[]);
        assert_eq!(eval_buttons(&cfg, &p3, 0, Seat::None, false, false), 0);

        // Normal tap still held during Poll 1, released before Poll 2: no double press.
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x10, lshift_down));
        let p4 = poll_keys_with_latch(&held_lshift);
        assert_eq!(eval_buttons(&cfg, &p4, 0, Seat::None, false, false), A);
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYUP, 0x10, lshift_down));
        let p5 = poll_keys_with_latch(&[]);
        assert_eq!(eval_buttons(&cfg, &p5, 0, Seat::None, false, false), 0);
    }

    #[cfg(windows)]
    #[test]
    fn key_latch_release_before_poll_then_press_again_across_polls() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _kguard = KEY_LATCH_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        let hwnd = 0x4102usize as windows_sys::Win32::Foundation::HWND;
        assert!(set_capture(hwnd, true));

        let cfg = suggested_bindings_for_test();
        let lshift_lparam: isize = (0x2A << 16) | 1;

        // First quick tap (down + up before Poll 1).
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x10, lshift_lparam));
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYUP, 0x10, lshift_lparam));
        let p1 = poll_keys_with_latch(&[]);
        assert_eq!(eval_buttons(&cfg, &p1, 0, Seat::None, false, false), A);

        // Second quick tap (down + up before Poll 2) registers again.
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x10, lshift_lparam));
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYUP, 0x10, lshift_lparam));
        let p2 = poll_keys_with_latch(&[]);
        assert_eq!(eval_buttons(&cfg, &p2, 0, Seat::None, false, false), A);

        // No tap before Poll 3 -> neutral.
        let p3 = poll_keys_with_latch(&[]);
        assert_eq!(eval_buttons(&cfg, &p3, 0, Seat::None, false, false), 0);

        // Two distinct bound keys tapped before one poll (Shift -> A, Space -> X) both latch.
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x10, lshift_lparam));
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x20, 0));
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYUP, 0x10, lshift_lparam));
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYUP, 0x20, 0));
        let p4 = poll_keys_with_latch(&[]);
        assert_eq!(eval_buttons(&cfg, &p4, 0, Seat::None, false, false), A | X);
        let p5 = poll_keys_with_latch(&[]);
        assert_eq!(eval_buttons(&cfg, &p5, 0, Seat::None, false, false), 0);
    }

    #[cfg(windows)]
    #[test]
    fn key_latch_cleared_on_focus_loss_menu_open_and_capture_release() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _kguard = KEY_LATCH_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        let hwnd = 0x4103usize as windows_sys::Win32::Foundation::HWND;
        let other = 0x4104usize as windows_sys::Win32::Foundation::HWND;
        let cfg = suggested_bindings_for_test();
        let lshift_lparam: isize = (0x2A << 16) | 1;

        // 1. WM_KILLFOCUS clears latched keys.
        assert!(set_capture(hwnd, true));
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x10, lshift_lparam));
        assert!(!handle_presenter_message(hwnd, wm::WM_KILLFOCUS, 0, 0));
        assert_eq!(eval_buttons(&cfg, &poll_keys_with_latch(&[]), 0, Seat::None, false, false), 0);

        // 2. WM_ACTIVATE deactivate clears latched keys.
        assert!(!handle_presenter_message(hwnd, wm::WM_SETFOCUS, 0, 0));
        assert!(set_capture(hwnd, true));
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x10, lshift_lparam));
        assert!(!handle_presenter_message(hwnd, wm::WM_ACTIVATE, 0, 0));
        assert_eq!(eval_buttons(&cfg, &poll_keys_with_latch(&[]), 0, Seat::None, false, false), 0);

        // 3. F1 / F10 menu open clears latched keys and suppresses latching while menu is open.
        assert!(!handle_presenter_message(hwnd, wm::WM_ACTIVATE, 1, 0));
        assert!(set_capture(hwnd, true));
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x10, lshift_lparam));
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x70, 0));
        assert_eq!(eval_buttons(&cfg, &poll_keys_with_latch(&[]), 0, Seat::None, false, false), 0);

        crate::settings::set_menu_open_for_test(true);
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x10, lshift_lparam));
        assert_eq!(eval_buttons(&cfg, &poll_keys_with_latch(&[]), 0, Seat::None, false, false), 0);
        crate::settings::set_menu_open_for_test(false);
        MENU_CAPTURE.store(MENU_CAP_IDLE, Ordering::Relaxed);

        // 4. Explicit capture release clears latched keys.
        assert!(set_capture(hwnd, true));
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x10, lshift_lparam));
        assert!(!set_capture(hwnd, false));
        assert_eq!(eval_buttons(&cfg, &poll_keys_with_latch(&[]), 0, Seat::None, false, false), 0);

        // 5. Stray WM_KEYDOWN on non-owning window does not latch while hwnd owns capture.
        assert!(set_capture(hwnd, true));
        assert!(!handle_presenter_message(other, wm::WM_KEYDOWN, 0x10, lshift_lparam));
        assert_eq!(eval_buttons(&cfg, &poll_keys_with_latch(&[]), 0, Seat::None, false, false), 0);

        // 6. Focus loss clears latched keys even when mouse capture was off (e.g. F6 / map).
        assert!(!set_capture(hwnd, false));
        assert!(!handle_presenter_message(hwnd, wm::WM_KEYDOWN, 0x10, lshift_lparam));
        assert!(!handle_presenter_message(hwnd, wm::WM_KILLFOCUS, 0, 0));
        assert_eq!(eval_buttons(&cfg, &poll_keys_with_latch(&[]), 0, Seat::None, false, false), 0);
    }

    #[cfg(windows)]
    #[test]
    fn resolve_keydown_vk_and_seen_tick_dedup() {
        // Modifier side resolution + generic fallback + IME VK_PROCESSKEY recovery.
        assert_eq!(resolve_keydown_vk(0x10, (0x2A << 16) | 1), Some(0xA0));
        assert_eq!(resolve_keydown_vk(0x10, (0x36 << 16) | 1), Some(0xA1));
        assert_eq!(resolve_keydown_vk(0x10, 0), Some(0x10));
        assert_eq!(resolve_keydown_vk(0x11, (0x1D << 16) | 1), Some(0xA2));
        assert_eq!(resolve_keydown_vk(0x11, (1 << 24) | (0x1D << 16) | 1), Some(0xA3));
        assert_eq!(resolve_keydown_vk(0x12, (0x38 << 16) | 1), Some(0xA4));
        assert_eq!(resolve_keydown_vk(0x12, (1 << 24) | (0x38 << 16) | 1), Some(0xA5));
        assert_eq!(resolve_keydown_vk(0xE5, (0x2A << 16) | 1), Some(0xA0));
        assert_eq!(resolve_keydown_vk(0xE5, 0), None);
        assert_eq!(resolve_keydown_vk(0x01, 0), None);
        assert_eq!(resolve_keydown_vk(0x0D, 0), Some(0x0D));

        // Delayed WM_KEYDOWN deduplication against polled rising-edge GetTickCount().
        assert!(!is_keydown_already_seen(0, 1000));
        assert!(is_keydown_already_seen(encode_seen_tick(1000), 1000));
        assert!(is_keydown_already_seen(encode_seen_tick(1016), 1000));
        assert!(!is_keydown_already_seen(encode_seen_tick(1000), 1016));
        // 32-bit wraparound across u32::MAX.
        assert!(is_keydown_already_seen(encode_seen_tick(5), u32::MAX - 10));
        assert!(!is_keydown_already_seen(encode_seen_tick(u32::MAX - 10), 5));
        // Expired entries outside the 5 s window do not suppress new presses.
        assert!(!is_keydown_already_seen(encode_seen_tick(10_000), 1_000));
    }

    #[test]
    fn example_controls_ini_leaves_the_variables_their_options() {
        // Lines in controls.ini override environment variables (such as
        // XIAOHU_MOUSE_SENS, XIAOHU_MOUSE_INVERT_Y, XIAOHU_WHEEL_SCROLL_INVERT)
        // and profile defaults: a copy of the example must not silently pin them.
        let example = parse_ini_text(include_str!("../../../../../docs/controls.example.ini"));
        for key in [
            "sensitivity",
            "mouse_sensitivity",
            "invert_y",
            "wheel_invert",
            "vehicle_auto_center",
            "keyboard_driving",
        ] {
            assert_eq!(example.get(key), None, "{key}");
        }
    }

    #[test]
    fn smooth_steering_ramps_progressively_and_reaches_full_lock() {
        let mut s = SteerState::default();
        // First 16 ms tick clears dead zone with a gentle nudge, not instant full lock.
        let first = step_smooth_steering(&mut s, 1.0, 1_000_000, 120.0);
        assert!(first > DRAG_DEAD_ZONE && first < 0.45, "first tick should be gentle: {first}");

        // Stepping in 16 ms increments monotonically increases toward full lock.
        let mut prev = first;
        let mut t = 1_000_000;
        for _ in 0..35 {
            t += 16_000;
            let cur = step_smooth_steering(&mut s, 1.0, t, 120.0);
            assert!(cur >= prev && cur <= 1.0);
            prev = cur;
        }
        assert!(prev > 0.98, "holding key should reach near full lock: {prev}");
    }

    #[test]
    fn smooth_steering_releases_faster_than_attack_and_snaps_to_zero() {
        let mut attack = SteerState::default();
        let _ = step_smooth_steering(&mut attack, 1.0, 1_000_000, 120.0);
        let _ = step_smooth_steering(&mut attack, 1.0, 1_066_000, 120.0);
        let attack_delta = attack.raw;

        let mut release = SteerState { raw: 1.0, last_us: 1_000_000 };
        let _ = step_smooth_steering(&mut release, 0.0, 1_066_000, 120.0);
        let release_delta = 1.0 - release.raw;
        assert!(release_delta > attack_delta, "release ({release_delta}) should outpace attack ({attack_delta})");

        let mut t = 1_066_000;
        let mut out = 1.0;
        for _ in 0..30 {
            t += 16_000;
            out = step_smooth_steering(&mut release, 0.0, t, 120.0);
        }
        assert_eq!(out, 0.0);
        assert_eq!(release.raw, 0.0);
    }

    #[test]
    fn smooth_steering_counter_steer_crosses_zero_quickly() {
        let mut s = SteerState { raw: 0.85, last_us: 1_000_000 };
        // At tau=120 ms, target=-1.0 from +0.85 crosses zero in ~74 ms.
        let mut t = 1_000_000;
        let mut out = 1.0;
        for _ in 0..5 {
            t += 16_000;
            out = step_smooth_steering(&mut s, -1.0, t, 120.0);
        }
        assert!(out < 0.0, "counter-steer should cross zero within 80 ms: {out}");
    }

    #[test]
    fn smooth_steering_resets_after_idle_gap_and_preserves_profile() {
        let mut s = SteerState { raw: 0.9, last_us: 1_000_000 };
        // Gap > 250 ms resets stale steering rather than decaying from old state.
        let out = step_smooth_steering(&mut s, 0.0, 1_500_000, 120.0);
        assert_eq!(out, 0.0);
        assert_eq!(s.raw, 0.0);

        // Adding smooth_steering (off, on, or custom ms) to any preset file
        // preserves both profile recognition and the exact parsed bindings
        // (including default `1` -> D-pad Up in Classic / Modern).
        for p in [Profile::Classic, Profile::Suggested, Profile::Modern] {
            let without = preset_entries(p);
            assert_eq!(infer_profile(&without, false), p, "{p:?} base");
            let base_bindings = build_bindings(&without, false, 1.0, None).0;
            for val in ["0", "1", "160"] {
                let mut with = without.clone();
                with.insert("smooth_steering".to_owned(), val.to_owned());
                assert_eq!(infer_profile(&with, false), p, "{p:?} smooth_steering={val}");
                assert_eq!(
                    build_bindings(&with, false, 1.0, None).0,
                    base_bindings,
                    "{p:?} bindings with smooth_steering={val}"
                );
            }
        }
        // An untouched controls file with only smooth_steering still takes the
        // default startup profile (Suggested), whether off or on.
        for val in ["0", "1"] {
            let entries = parse_ini_text(&format!("smooth_steering = {val}\n"));
            assert_eq!(
                startup_profile(None, &entries, false),
                (Some(DEFAULT_PROFILE), ProfileSource::Default),
                "startup_profile smooth_steering={val}"
            );
        }

        // Blanks explicitly disable; quoted words stay unstripped (matching `switch::on_off`).
        for blank in ["", "   ", "\t\r\n"] {
            assert_eq!(parse_smooth_steering_ms(blank), None, "{blank:?}");
        }
        for quoted in ["\"1\"", "\"on\"", "\"0\"", "\"off\"", "\"160\"", "\"\""] {
            assert_eq!(parse_smooth_steering_ms(quoted), None, "{quoted:?}");
        }
        assert_eq!(parse_smooth_steering_ms(" 0 "), None);
        assert_eq!(parse_smooth_steering_ms("0\r"), None);
        assert_eq!(parse_smooth_steering_ms("OFF"), None);
        assert_eq!(parse_smooth_steering_ms("false"), None);
        assert_eq!(parse_smooth_steering_ms("no"), None);
        assert_eq!(parse_smooth_steering_ms(" 1 "), Some(DEFAULT_STEERING_RAMP_MS));
        assert_eq!(parse_smooth_steering_ms("1\r"), Some(DEFAULT_STEERING_RAMP_MS));
        assert_eq!(parse_smooth_steering_ms("on"), Some(DEFAULT_STEERING_RAMP_MS));
        assert_eq!(parse_smooth_steering_ms("YES"), Some(DEFAULT_STEERING_RAMP_MS));
        assert_eq!(parse_smooth_steering_ms("true"), Some(DEFAULT_STEERING_RAMP_MS));
        assert_eq!(parse_smooth_steering_ms("160"), Some(160.0));
        assert_eq!(parse_smooth_steering_ms("10"), Some(MIN_STEERING_RAMP_MS));
        assert_eq!(parse_smooth_steering_ms("0.5"), Some(MIN_STEERING_RAMP_MS));
        assert_eq!(parse_smooth_steering_ms("900"), Some(MAX_STEERING_RAMP_MS));
        assert_eq!(parse_smooth_steering_ms("-5"), None);
        assert_eq!(parse_smooth_steering_ms("garbage"), None);
    }

    #[test]
    fn smooth_throttle_in_the_controls_file_changes_no_preset_and_no_key() {
        for p in [Profile::Classic, Profile::Suggested, Profile::Modern] {
            let without = preset_entries(p);
            let base = build_bindings(&without, false, 1.0, None).0;
            for val in ["0", "1", "400"] {
                let mut with = without.clone();
                with.insert("smooth_throttle".to_owned(), val.to_owned());
                assert_eq!(infer_profile(&with, false), p, "{p:?} smooth_throttle={val}");
                assert_eq!(
                    build_bindings(&with, false, 1.0, None).0,
                    base,
                    "{p:?} bindings with smooth_throttle={val}"
                );
            }
        }
    }

    #[test]
    fn smooth_steering_gate_applies_only_while_driving_and_resets_otherwise() {
        // Active only in driver seat without wheel/map/left-drag.
        let mut s = SteerState::default();
        let out = apply_smooth_steering_gate(&mut s, 1.0, 1_000_000, 120.0, true, false, false, false);
        assert!(out > DRAG_DEAD_ZONE && out < 1.0, "expected ramped output, got {out}");
        assert!(s.raw > 0.0);

        // Leaving driver seat passes binary input through and clears filter state.
        let out = apply_smooth_steering_gate(&mut s, 1.0, 1_016_000, 120.0, false, false, false, false);
        assert_eq!(out, 1.0);
        assert_eq!(s.raw, 0.0);
        assert_eq!(s.last_us, 0);

        // Weapon wheel, map overlay, and mouse left-drag each bypass and reset state.
        for (wheel, map, drag) in [(true, false, false), (false, true, false), (false, false, true)] {
            s = SteerState { raw: 0.75, last_us: 1_000_000 };
            let out = apply_smooth_steering_gate(&mut s, -1.0, 1_016_000, 120.0, true, wheel, map, drag);
            assert_eq!(out, -1.0);
            assert_eq!(s.raw, 0.0);
            assert_eq!(s.last_us, 0);
        }

        // Disabled by default: smooth_steering_ms() returns None when bits are 0
        // and skips evaluating the clock callback.
        let _guard = test_lock();
        let prev = SMOOTH_STEERING_MS_BITS.swap(0, Ordering::Relaxed);
        assert_eq!(smooth_steering_ms(), None);
        let mut clock_called = false;
        let out = poll_smooth_steering_with_hook(
            0.75,
            || {
                clock_called = true;
                1_000_000
            },
            true,
            false,
            false,
            false,
            || {},
        );
        assert_eq!(out, 0.75);
        assert!(!clock_called);
        SMOOTH_STEERING_MS_BITS.store(prev, Ordering::Relaxed);
    }

    #[test]
    fn smooth_steering_disable_clears_stale_filter_state() {
        let _guard = test_lock();
        let prev_bits = SMOOTH_STEERING_MS_BITS.load(Ordering::Relaxed);
        let prev_steer = *STEER.lock().unwrap_or_else(|e| e.into_inner());

        set_smooth_steering_ms(Some(DEFAULT_STEERING_RAMP_MS));
        *STEER.lock().unwrap_or_else(|e| e.into_inner()) = SteerState { raw: 0.85, last_us: 1_000_000 };

        // Disabling on config reload clears STEER so re-enabling within STEER_GAP_RESET_US starts fresh.
        set_smooth_steering_ms(None);
        assert_eq!(smooth_steering_ms(), None);
        assert_eq!(*STEER.lock().unwrap_or_else(|e| e.into_inner()), SteerState::default());

        set_smooth_steering_ms(Some(DEFAULT_STEERING_RAMP_MS));
        let mut s = STEER.lock().unwrap_or_else(|e| e.into_inner());
        let out = apply_smooth_steering_gate(&mut s, 0.0, 1_016_000, DEFAULT_STEERING_RAMP_MS, true, false, false, false);
        assert_eq!(out, 0.0);
        assert_eq!(s.raw, 0.0);

        *s = prev_steer;
        drop(s);
        SMOOTH_STEERING_MS_BITS.store(prev_bits, Ordering::Release);
    }

    #[test]
    fn smooth_steering_concurrent_disable_during_poll_keeps_state_reset() {
        let _guard = test_lock();
        let prev_bits = SMOOTH_STEERING_MS_BITS.load(Ordering::Relaxed);
        let prev_steer = *STEER.lock().unwrap_or_else(|e| e.into_inner());

        set_smooth_steering_ms(Some(DEFAULT_STEERING_RAMP_MS));
        *STEER.lock().unwrap_or_else(|e| e.into_inner()) = SteerState { raw: 0.85, last_us: 1_000_000 };

        let paused = Arc::new(std::sync::Barrier::new(2));
        let resume = Arc::new(std::sync::Barrier::new(2));
        let paused_worker = Arc::clone(&paused);
        let resume_worker = Arc::clone(&resume);

        let handle = std::thread::spawn(move || {
            poll_smooth_steering_with_hook(1.0, || 1_016_000, true, false, false, false, move || {
                paused_worker.wait();
                resume_worker.wait();
            })
        });

        // Wait until the poll thread passed its outer enabled check, then disable before it locks STEER.
        paused.wait();
        set_smooth_steering_ms(None);
        resume.wait();

        let out = handle.join().expect("poll worker should not panic");
        assert_eq!(out, 1.0);
        assert_eq!(*STEER.lock().unwrap_or_else(|e| e.into_inner()), SteerState::default());

        *STEER.lock().unwrap_or_else(|e| e.into_inner()) = prev_steer;
        SMOOTH_STEERING_MS_BITS.store(prev_bits, Ordering::Release);
    }

    #[test]
    fn wheel_scroll_steps_radial_panels_when_enabled_and_wheel_open() {
        // Default off: always D-pad Left / Right regardless of wheel_open.
        assert_eq!(wheel_scroll_buttons(1, false, false), LEFT);
        assert_eq!(wheel_scroll_buttons(-1, false, false), RIGHT);
        assert_eq!(wheel_scroll_buttons(1, true, false), LEFT);
        assert_eq!(wheel_scroll_buttons(-1, true, false), RIGHT);
        assert_eq!(wheel_scroll_buttons(0, true, true), 0);

        // Enabled: D-pad outside radial wheel, LB/RB while radial wheel is open.
        assert_eq!(wheel_scroll_buttons(1, false, true), LEFT);
        assert_eq!(wheel_scroll_buttons(-1, false, true), RIGHT);
        assert_eq!(wheel_scroll_buttons(1, true, true), LEFT_SHOULDER);
        assert_eq!(wheel_scroll_buttons(-1, true, true), RIGHT_SHOULDER);
    }


    #[test]
    fn soft_trigger_modifier_scales_active_triggers_and_parses_config() {
        let mut lt = 1.0_f32;
        let mut rt = 1.0_f32;
        apply_soft_trigger(false, 0.45, &mut lt, &mut rt);
        assert_eq!((lt, rt), (1.0, 1.0));
        assert!(is_armed_aiming(true, false, Some(false), lt));

        apply_soft_trigger(true, 0.45, &mut lt, &mut rt);
        assert!((lt - 0.45).abs() < 1e-6);
        assert!((rt - 0.45).abs() < 1e-6);
        // Scale <= 0.5 stays below the 0.5 ADS threshold (ordinary look sensitivity).
        assert!(!is_armed_aiming(true, false, Some(false), lt));

        // Scale > 0.5 keeps ADS sensitivity active.
        let (mut lt_hi, mut rt_hi) = (1.0_f32, 0.0_f32);
        apply_soft_trigger(true, 0.60, &mut lt_hi, &mut rt_hi);
        assert!(is_armed_aiming(true, false, Some(false), lt_hi));

        let mut zero_lt = 0.0_f32;
        let mut one_rt = 1.0_f32;
        apply_soft_trigger(true, 0.01, &mut zero_lt, &mut one_rt);
        assert_eq!(zero_lt, 0.0);
        assert!((one_rt - 0.05).abs() < 1e-6);

        // Exposed in F10 -> Controls catalog, unbound by default.
        assert!(
            CONTROLS.iter().any(|m| m.key == "soft_trigger" && m.default_text == "none"),
            "soft_trigger must have a ControlMeta row"
        );

        let map = parse_ini_text("soft_trigger = V, MOUSE5\nsoft_trigger_scale = 0.65\n");
        let (cfg, _, _) = build_bindings(&map, false, 1.0, None);
        assert_eq!(cfg.soft_trigger_vks, vec![b'V', 0x06]);
        assert!((parse_soft_trigger_scale(&map) - 0.65).abs() < 1e-6);
        // Claiming MOUSE5 prevents MB_X2 from also firing RIGHT_SHOULDER (RB).
        assert_eq!(eval_buttons(&cfg, &[], MB_X2, Seat::None, false, false) & RIGHT_SHOULDER, 0);

        let (off, _, _) = build_bindings(&parse_ini_text("soft_trigger = none\n"), false, 1.0, None);
        assert!(off.soft_trigger_vks.is_empty());
    }

    #[test]
    fn radial_wheel_holds_sector_when_mouse_rests_and_never_snaps_to_center() {
        let mut slot = None;
        let range = radial_wheel_range(1.0);

        // Opening the wheel with no motion stays centered inside deadzone.
        let (out, closed) = advance_radial_wheel(&mut slot, true, 0.0, 0.0, range);
        assert_eq!(out, Some((0.0, 0.0)));
        assert!(!closed);

        // Micro-jitter inside RADIAL_WHEEL_DEADZONE stays centered.
        let (out, _) = advance_radial_wheel(&mut slot, true, 10.0, -5.0, range);
        assert_eq!(out, Some((0.0, 0.0)));

        // Flicking up-right selects the NE sector (mouse up = -dy -> +ry).
        let (out, _) = advance_radial_wheel(&mut slot, true, 120.0, -120.0, range);
        let (rx, ry) = out.expect("active wheel stick");
        assert!(rx > 0.5 && ry > 0.5, "expected NE sector, got ({rx}, {ry})");
        let len = rx.hypot(ry);
        assert!(len >= RADIAL_WHEEL_STICK_MIN && len <= 1.001, "len={len}");

        // Resting the mouse across many polls keeps the exact sector (no 40 ms snap-back).
        for _ in 0..50 {
            let (held, closed) = advance_radial_wheel(&mut slot, true, 0.0, 0.0, range);
            assert_eq!(held, Some((rx, ry)));
            assert!(!closed);
        }

        // Closing the wheel resets cleanly and signals `just_closed` once.
        let (out, closed) = advance_radial_wheel(&mut slot, false, 0.0, 0.0, range);
        assert_eq!(out, None);
        assert!(closed);
        assert_eq!(slot, None);
        let (out, closed) = advance_radial_wheel(&mut slot, false, 0.0, 0.0, range);
        assert_eq!(out, None);
        assert!(!closed);
    }

    #[test]
    fn radial_wheel_circular_sweep_glides_through_all_four_quadrants() {
        let mut slot = None;
        let range = radial_wheel_range(1.0);

        // Start at East (+x, 0)
        let (out, _) = advance_radial_wheel(&mut slot, true, range, 0.0, range);
        let (rx, ry) = out.unwrap();
        assert!(rx > 0.95 && ry.abs() < 0.05, "East: ({rx}, {ry})");

        // Sweep counter-clockwise: up -> North (0, +y)
        let (out, _) = advance_radial_wheel(&mut slot, true, -range, -range, range);
        let (rx, ry) = out.unwrap();
        assert!(rx.abs() < 0.05 && ry > 0.95, "North: ({rx}, {ry})");

        // Sweep to West (-x, 0)
        let (out, _) = advance_radial_wheel(&mut slot, true, -range, range, range);
        let (rx, ry) = out.unwrap();
        assert!(rx < -0.95 && ry.abs() < 0.05, "West: ({rx}, {ry})");

        // Sweep to South (0, -y)
        let (out, _) = advance_radial_wheel(&mut slot, true, range, range, range);
        let (rx, ry) = out.unwrap();
        assert!(rx.abs() < 0.05 && ry < -0.95, "South: ({rx}, {ry})");
    }

    #[test]
    fn radial_wheel_range_scales_inversely_with_sensitivity_and_clamps() {
        assert!((radial_wheel_range(1.0) - RADIAL_WHEEL_BASE_COUNTS).abs() < 0.01);
        assert!(radial_wheel_range(2.0) < radial_wheel_range(1.0));
        assert!(radial_wheel_range(0.5) > radial_wheel_range(1.0));
        assert!(radial_wheel_range(100.0) >= 35.0);
        assert!(radial_wheel_range(0.01) <= 500.0);
    }

    #[test]
    fn radial_wheel_selector_yields_to_flight_mouse_and_rs_mouse_override() {
        assert!(radial_wheel_selector_active(true, true, false, false, false, false, false));
        assert!(!radial_wheel_selector_active(true, true, false, false, false, true, false));
        assert!(!radial_wheel_selector_active(true, true, false, false, false, false, true));
        assert!(!radial_wheel_selector_active(false, true, false, false, false, false, false));
        assert!(!radial_wheel_selector_active(true, false, false, false, false, false, false));
        assert!(!radial_wheel_selector_active(true, true, true, false, false, false, false));
    }

    static RADIAL_WHEEL_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn radial_wheel_inactive_fast_path_skips_mutex_and_clears_once_on_close() {
        let _test_guard = RADIAL_WHEEL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_radial_wheel();
        assert!(!RADIAL_WHEEL_ACTIVE.load(Ordering::Acquire));

        // Hold the mutex on this thread: if the inactive fast path attempted to
        // lock `RADIAL_DISC`, this call would deadlock.
        let clear_gen = RADIAL_WHEEL_GEN.load(Ordering::Acquire);
        {
            let _held = RADIAL_DISC.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(poll_radial_wheel(false, clear_gen, 12.0, -8.0), (None, false));
        }

        // Activating with a current generation acquires the mutex and sets the active flag.
        let (stick, closed) = poll_radial_wheel(true, clear_gen, 100.0, 0.0);
        assert!(stick.is_some());
        assert!(!closed);
        assert!(RADIAL_WHEEL_ACTIVE.load(Ordering::Acquire));

        // First inactive poll clears state once, reports `just_closed`, and resets the flag.
        assert_eq!(poll_radial_wheel(false, clear_gen, 0.0, 0.0), (None, true));
        assert!(!RADIAL_WHEEL_ACTIVE.load(Ordering::Acquire));

        // Subsequent inactive polls stay lock-free again.
        {
            let _held = RADIAL_DISC.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(poll_radial_wheel(false, clear_gen, 0.0, 0.0), (None, false));
        }
    }

    #[test]
    fn radial_wheel_concurrent_clear_prevents_stale_poll_resurrection() {
        use std::sync::{Arc, Barrier};

        let _test_guard = RADIAL_WHEEL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_radial_wheel();
        let stale_gen = RADIAL_WHEEL_GEN.load(Ordering::Acquire);

        let paused_before_lock = Arc::new(Barrier::new(2));
        let cleared = Arc::new(Barrier::new(2));
        let paused_worker = Arc::clone(&paused_before_lock);
        let cleared_worker = Arc::clone(&cleared);

        let worker = std::thread::spawn(move || {
            poll_radial_wheel_with_hook(true, stale_gen, 120.0, 0.0, || {
                // Simulate `mnk_pad` having snapshotted `active = true` and `stale_gen`,
                // then pausing before acquiring `RADIAL_DISC`.
                paused_worker.wait();
                cleared_worker.wait();
            })
        });

        // Wait until the poller has passed the fast path and is paused before locking,
        // then run a concurrent `clear_radial_wheel()` from another thread.
        paused_before_lock.wait();
        clear_radial_wheel();
        cleared.wait();

        let (stick, just_closed) = worker.join().expect("poller thread panicked");
        assert_eq!((stick, just_closed), (None, false));
        assert!(!RADIAL_WHEEL_ACTIVE.load(Ordering::Acquire));
        assert!(RADIAL_DISC.lock().unwrap_or_else(|e| e.into_inner()).is_none());

        // A subsequent poll with the post-clear generation still activates normally.
        let fresh_gen = RADIAL_WHEEL_GEN.load(Ordering::Acquire);
        let (stick, closed) = poll_radial_wheel(true, fresh_gen, 120.0, 0.0);
        assert!(stick.is_some());
        assert!(!closed);
        assert!(RADIAL_WHEEL_ACTIVE.load(Ordering::Acquire));
        clear_radial_wheel();
    }

    #[test]
    #[ignore = "microbenchmark: run in --release with -- --ignored --nocapture"]
    fn bench_radial_wheel_inactive_path() {
        use std::hint::black_box;
        use std::time::Instant;

        let _test_guard = RADIAL_WHEEL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_radial_wheel();
        const ITERS: u64 = 10_000_000;

        let t0 = Instant::now();
        let mut acc_before = 0usize;
        for _ in 0..ITERS {
            let mut w = RADIAL_DISC.lock().unwrap_or_else(|e| e.into_inner());
            let (stick, closed) = advance_radial_wheel(
                &mut w,
                black_box(false),
                black_box(0.0),
                black_box(0.0),
                radial_wheel_range(look_sensitivity()),
            );
            acc_before += usize::from(stick.is_some()) + usize::from(closed);
        }
        let before_ns = t0.elapsed().as_nanos() as f64 / ITERS as f64;

        let t1 = Instant::now();
        let mut acc_after = 0usize;
        for _ in 0..ITERS {
            let clear_gen = RADIAL_WHEEL_GEN.load(Ordering::Acquire);
            let (stick, closed) = poll_radial_wheel(
                black_box(false),
                black_box(clear_gen),
                black_box(0.0),
                black_box(0.0),
            );
            acc_after += usize::from(stick.is_some()) + usize::from(closed);
        }
        let after_ns = t1.elapsed().as_nanos() as f64 / ITERS as f64;

        assert_eq!(acc_before, 0);
        assert_eq!(acc_after, 0);
        println!(
            "radial_wheel inactive path ({ITERS} iters): before={before_ns:.2} ns/poll (mutex+sensitivity), after={after_ns:.2} ns/poll (atomic fast path), speedup={:.1}x",
            before_ns / after_ns.max(0.001)
        );
    }

    #[test]
    fn shift_and_wheel_buttons_work_while_driving_with_weapon_wheel_open() {
        let mut suggested: HashMap<String, String> = SUGGESTED_PRESET
            .iter()
            .map(|&(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        suggested.insert("handbrake".into(), "SPACE".into());
        suggested.insert("horn".into(), "E".into());
        suggested.insert("radio_wheel".into(), "Q".into());
        suggested.insert("headlights".into(), "H".into());
        let (cfg, _, _) = build_bindings(&suggested, false, 1.0, None);

        // Normal driving (wheel closed): Shift is suppressed for vehicle lean,
        // Space is remapped to handbrake A, and Q is remapped to radio LEFT.
        assert_eq!(eval_buttons_with_wheel(&cfg, &[ks(0xA0)], 0, Seat::Driver, false, true, false), 0);
        assert_eq!(eval_buttons_with_wheel(&cfg, &[ks(0x20)], 0, Seat::Driver, false, true, false), A);
        assert_eq!(eval_buttons_with_wheel(&cfg, &[ks(b'Q')], 0, Seat::Driver, false, true, false), LEFT);

        // Holding Tab (LB) while driving: Shift must fire A (Change Ammo / Modify /
        // Quick Use), Space must fire X (Suppressor / Stow), Q must fire RB.
        assert_eq!(
            eval_buttons_with_wheel(&cfg, &[ks(0x09), ks(0xA0)], 0, Seat::Driver, false, true, false),
            LEFT_SHOULDER | A
        );
        assert_eq!(
            eval_buttons_with_wheel(&cfg, &[ks(0x09), ks(0x20)], 0, Seat::Driver, false, true, false),
            LEFT_SHOULDER | X
        );
        assert_eq!(
            eval_buttons_with_wheel(&cfg, &[ks(0x09), ks(b'Q')], 0, Seat::Driver, false, true, false),
            LEFT_SHOULDER | RIGHT_SHOULDER
        );

        // Wheel open in modify mode (Tab already released, HUD still visible):
        // Shift (A), Ctrl (LS), Space (X), and Q (RB) must all stay active.
        assert_eq!(eval_buttons_with_wheel(&cfg, &[ks(0xA0)], 0, Seat::Driver, false, true, true), A);
        assert_eq!(eval_buttons_with_wheel(&cfg, &[ks(0xA2)], 0, Seat::Driver, false, true, true), LEFT_STICK);
        assert_eq!(eval_buttons_with_wheel(&cfg, &[ks(0x20)], 0, Seat::Driver, false, true, true), X);
        assert_eq!(eval_buttons_with_wheel(&cfg, &[ks(b'Q')], 0, Seat::Driver, false, true, true), RIGHT_SHOULDER);

        // Non-explicit profile (Modern PC): implicit Mouse4 (MB_X1 -> LB) also
        // unlocks Shift (A) on the weapon wheel while driving.
        let modern = default_bindings();
        assert_eq!(
            eval_buttons_with_wheel(&modern, &[ks(0xA0)], MB_X1, Seat::Driver, false, true, false),
            LEFT_SHOULDER | A
        );

        // Classic PC profile: holding Tab (LB) unlocks Shift (LS) while driving.
        let classic_map: HashMap<String, String> = CLASSIC_PRESET
            .iter()
            .map(|&(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        let (classic, _, _) = build_bindings(&classic_map, false, 1.0, None);
        assert_eq!(
            eval_buttons_with_wheel(&classic, &[ks(0x09), ks(0xA0)], 0, Seat::Driver, false, true, false),
            LEFT_SHOULDER | LEFT_STICK
        );

        // Driving overrides must not hijack Shift / Ctrl into left_y while the
        // radial wheel is open.
        let (mut buttons, mut lt, mut rt, mut ly) = (0u32, 0.0f32, 0.0f32, 0.0f32);
        apply_driving_overrides(
            &cfg,
            &[ks(0xA0)],
            0,
            true,
            false,
            true,
            &mut buttons,
            &mut lt,
            &mut rt,
            &mut ly,
        );
        assert_eq!(ly, 0.0, "Shift must not lean left_y while weapon wheel is open");
    }

    /// The left stick at the wheel, as `mnk_pad` hands it in from the move keys
    /// (W up, S down). Wheel closed: the gameplay camera leans with Shift /
    /// Ctrl (W / S are gas / brake, not the stick). Wheel open: nothing moves
    /// the stick, neither the lean keys nor W / S. A non-gameplay camera keeps
    /// the move keys' stick (menu up / down), wheel open or not.
    #[test]
    fn the_radial_wheel_stops_the_lean_and_the_move_keys_on_the_stick() {
        let (b, _, _) = build_bindings(&preset_entries(Profile::Classic), false, 1.0, None);
        for (keys, stick, lean) in [
            ([ks(b'W'), ks(0xA2)], 1.0f32, -1.0f32),
            ([ks(b'S'), ks(0xA0)], -1.0, 1.0),
            ([ks(b'W'), ks(b'D')], 1.0, 0.0),
        ] {
            for (wheel_open, cinematic, expected) in [
                (true, false, 0.0),
                (true, true, stick),
                (false, false, lean),
                (false, true, stick),
            ] {
                for driving_rmb_lb in [false, true] {
                    let (mut buttons, mut lt, mut rt, mut ly) = (0u32, 0.0f32, 0.0f32, stick);
                    apply_driving_overrides(
                        &b,
                        &keys,
                        0,
                        wheel_open,
                        cinematic,
                        driving_rmb_lb,
                        &mut buttons,
                        &mut lt,
                        &mut rt,
                        &mut ly,
                    );
                    assert_eq!(
                        ly, expected,
                        "{keys:?}, wheel open {wheel_open}, cinematic {cinematic}, driving_rmb_lb {driving_rmb_lb}"
                    );
                }
            }
        }
    }

    /// With the weapon / item wheel open at the wheel (`eval_buttons_with_wheel`),
    /// the lean keys and the handbrake key press what the profile binds them to,
    /// as the wheel's prompts name them: Modern PC (the built-in bindings) has
    /// Shift A (put an item on), Ctrl L3 and Space X (use an item); Classic PC
    /// has Shift L3, Ctrl B and Space A. A custom `sprint = RSHIFT` makes right
    /// Shift A and leaves left Shift unbound. Closed, Shift / Ctrl only lean and
    /// Space is the handbrake (A). The Cinematic Camera gives them their
    /// bindings with the wheel open or not.
    #[test]
    fn an_open_wheel_gives_the_lean_and_handbrake_keys_their_bindings() {
        let (modern, _, _) = build_bindings(&HashMap::new(), false, 1.0, None);
        let (classic, _, _) = build_bindings(&preset_entries(Profile::Classic), false, 1.0, None);
        let (custom, _, _) = build_bindings(&parse_ini_text("sprint = RSHIFT\n"), false, 1.0, None);
        for (b, vk, open, closed) in [
            (&modern, 0xA0u8, A, 0),
            (&modern, 0xA1, A, 0),
            (&modern, 0xA2, LEFT_STICK, 0),
            (&modern, 0x20, X, A),
            (&classic, 0xA0, LEFT_STICK, 0),
            (&classic, 0xA3, B, 0),
            (&classic, 0x20, A, A),
            (&custom, 0xA1, A, 0),
            (&custom, 0xA0, 0, 0),
        ] {
            for (cinematic, wheel_open, expected) in [
                (false, true, open),
                (false, false, closed),
                (true, true, open),
                (true, false, open),
            ] {
                assert_eq!(
                    eval_buttons_with_wheel(
                        b,
                        &[ks(vk)],
                        0,
                        Seat::Driver,
                        cinematic,
                        false,
                        wheel_open,
                    ),
                    expected,
                    "{vk:#x}, cinematic {cinematic}, wheel open {wheel_open}"
                );
            }
        }
    }

    #[test]
    fn menu_wheel_pulses_dpad_up_and_down_per_notch_and_resets_on_close() {
        let mut st = ListMenuWheelState::default();

        // Sub-notch accumulation (60 + 60 = 120 -> 1 UP notch).
        assert_eq!(step_menu_wheel(&mut st, true, 60, 0), 0);
        assert_eq!(step_menu_wheel(&mut st, true, 60, 10_000), UP);
        assert_eq!(step_menu_wheel(&mut st, true, 0, 30_000), UP);
        // After 40 ms pulse, enters 40 ms gap (released).
        assert_eq!(step_menu_wheel(&mut st, true, 0, 50_000), 0);
        assert_eq!(step_menu_wheel(&mut st, true, 0, 70_000), 0);
        // After gap finishes, returns to idle.
        assert_eq!(step_menu_wheel(&mut st, true, 0, 95_000), 0);

        // Multi-notch scroll down (-360 = 3 notches) emits 3 distinct DOWN pulses
        // separated by gaps (not coalesced into a single press).
        let mut t = 100_000u64;
        assert_eq!(step_menu_wheel(&mut st, true, -360, t), DOWN);
        t += MENU_WHEEL_PHASE_US;
        assert_eq!(step_menu_wheel(&mut st, true, 0, t), 0); // gap 1
        t += MENU_WHEEL_PHASE_US;
        assert_eq!(step_menu_wheel(&mut st, true, 0, t), DOWN); // pulse 2
        t += MENU_WHEEL_PHASE_US;
        assert_eq!(step_menu_wheel(&mut st, true, 0, t), 0); // gap 2
        t += MENU_WHEEL_PHASE_US;
        assert_eq!(step_menu_wheel(&mut st, true, 0, t), DOWN); // pulse 3
        t += MENU_WHEEL_PHASE_US;
        assert_eq!(step_menu_wheel(&mut st, true, 0, t), 0); // gap 3
        t += MENU_WHEEL_PHASE_US;
        assert_eq!(step_menu_wheel(&mut st, true, 0, t), 0); // idle

        // Reversing direction cancels queued opposite steps immediately.
        assert_eq!(step_menu_wheel(&mut st, true, -360, t), DOWN);
        // Reverse by +120 while pulse 1 is active: next pulse after gap must be UP.
        assert_eq!(step_menu_wheel(&mut st, true, 120, t + 10_000), DOWN);
        t += MENU_WHEEL_PHASE_US;
        assert_eq!(step_menu_wheel(&mut st, true, 0, t), 0);
        t += MENU_WHEEL_PHASE_US;
        assert_eq!(step_menu_wheel(&mut st, true, 0, t), UP);

        // Closing the menu immediately clears pending steps and active pulse.
        assert_eq!(step_menu_wheel(&mut st, false, 0, t + 5_000), 0);
        assert_eq!(step_menu_wheel(&mut st, true, 0, t + 10_000), 0);
    }

    #[test]
    fn pool_aim_routes_wasd_arrows_and_mouse_to_right_stick_without_clashing() {
        let suggested: HashMap<String, String> = SUGGESTED_PRESET
            .iter()
            .map(|&(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        let (cfg, _, _) = build_bindings(&suggested, false, 1.0, None);

        // Outside pool aim: completely untouched.
        let (mut lx, mut rx, mut btns) = (-1.0f32, 0.0f32, LEFT);
        apply_pool_aim_inputs(false, 0.0, &[ks(b'A'), ks(0x25)], 0, &cfg, &mut lx, &mut rx, &mut btns);
        assert_eq!((lx, rx, btns), (-1.0, 0.0, LEFT));

        // During pool aim without LT: A / D adjust cue (right_x) and zero left_x.
        let (mut lx, mut rx, mut btns) = (-1.0f32, 0.0f32, 0u32);
        apply_pool_aim_inputs(true, 0.0, &[ks(b'A')], 0, &cfg, &mut lx, &mut rx, &mut btns);
        assert_eq!((lx, rx, btns), (0.0, -1.0, 0));

        let (mut lx, mut rx, mut btns) = (1.0f32, 0.0f32, 0u32);
        apply_pool_aim_inputs(true, 0.0, &[ks(b'D')], 0, &cfg, &mut lx, &mut rx, &mut btns);
        assert_eq!((lx, rx, btns), (0.0, 1.0, 0));

        // Left / Right arrows drive right_x and suppress their own D-pad bits.
        let (mut lx, mut rx, mut btns) = (0.0f32, 0.0f32, LEFT);
        apply_pool_aim_inputs(true, 0.0, &[ks(0x25)], 0, &cfg, &mut lx, &mut rx, &mut btns);
        assert_eq!((lx, rx, btns), (0.0, -1.0, 0));

        // If another key bound to RIGHT (e.g. E = interact in Modern/Classic) is
        // held alongside Right arrow, RIGHT button stays set while Right arrow still aims.
        let modern = default_bindings();
        let (mut lx, mut rx, mut btns) = (0.0f32, 0.0f32, RIGHT);
        apply_pool_aim_inputs(true, 0.0, &[ks(0x27), ks(b'E')], 0, &modern, &mut lx, &mut rx, &mut btns);
        assert_eq!((lx, rx, btns), (0.0, 1.0, RIGHT));

        // Mouse right_x is preserved when no aim key is held.
        let (mut lx, mut rx, mut btns) = (0.0f32, 0.42f32, 0u32);
        apply_pool_aim_inputs(true, 0.0, &[], 0, &cfg, &mut lx, &mut rx, &mut btns);
        assert_eq!((lx, rx, btns), (0.0, 0.42, 0));

        // While holding LT (RMB, e.g. cue-ball spin/English): A / D stay on left_x,
        // while Left / Right arrows and mouse still adjust right_x.
        let (mut lx, mut rx, mut btns) = (-1.0f32, 0.35f32, 0u32);
        apply_pool_aim_inputs(true, 1.0, &[ks(b'A')], MB_RIGHT, &cfg, &mut lx, &mut rx, &mut btns);
        assert_eq!((lx, rx, btns), (-1.0, 0.35, 0));

        let (mut lx, mut rx, mut btns) = (-1.0f32, 0.0f32, RIGHT);
        apply_pool_aim_inputs(
            true,
            1.0,
            &[ks(b'A'), ks(0x27)],
            MB_RIGHT,
            &cfg,
            &mut lx,
            &mut rx,
            &mut btns,
        );
        assert_eq!((lx, rx, btns), (-1.0, 1.0, 0));
    }

    #[test]
    fn mouse_look_yield_reason_classifies_normal_and_yield_paths() {
        // Normal active direct camera and normal emulated stick do not yield.
        assert_eq!(
            mouse_look_yield_reason(true, true, true, false, false, false, false, false, false, false, false, false, false),
            None
        );
        assert_eq!(
            mouse_look_yield_reason(false, false, true, false, false, false, false, false, false, false, false, false, false),
            None
        );

        // Stale direct camera (look_pull stopped for >= 100 ms) reports CameraStale.
        assert_eq!(
            mouse_look_yield_reason(true, false, true, false, false, false, false, false, false, false, false, false, false),
            Some(MouseLookYield::CameraStale)
        );
        // Explicit yield contexts report their specific reason before CameraStale.
        assert_eq!(
            mouse_look_yield_reason(true, false, true, false, false, false, false, false, false, false, false, false, true),
            Some(MouseLookYield::RightStickMouse)
        );
        assert_eq!(
            mouse_look_yield_reason(true, false, true, false, false, false, false, false, true, false, false, false, false),
            Some(MouseLookYield::PoolAim)
        );
        assert_eq!(
            mouse_look_yield_reason(true, false, false, false, false, false, false, false, false, false, false, false, false),
            Some(MouseLookYield::Uncaptured)
        );
        assert_eq!(
            mouse_look_yield_reason(true, false, false, true, false, false, false, false, false, false, false, false, false),
            Some(MouseLookYield::MapOpen)
        );
        assert_eq!(
            mouse_look_yield_reason(true, true, true, false, true, false, false, false, false, false, false, false, false),
            Some(MouseLookYield::MapOpen)
        );
        assert_eq!(
            mouse_look_yield_reason(true, false, true, false, false, false, false, false, false, false, false, true, false),
            Some(MouseLookYield::FlightMouse)
        );
        assert_eq!(
            mouse_look_yield_reason(true, false, true, false, false, true, true, false, false, false, false, false, false),
            Some(MouseLookYield::RadialWheel)
        );
        assert_eq!(
            mouse_look_yield_reason(true, false, true, false, false, true, false, true, false, false, false, false, false),
            Some(MouseLookYield::RadialWheel)
        );
        assert_eq!(
            mouse_look_yield_reason(true, false, true, false, false, false, false, false, false, true, false, false, false),
            Some(MouseLookYield::LeftDrag)
        );
        assert_eq!(
            mouse_look_yield_reason(true, false, true, false, false, false, false, false, false, true, true, false, false),
            Some(MouseLookYield::RightDrag)
        );
    }

    #[test]
    fn yield_log_rate_limits_independently_per_reason_per_second() {
        let slots: [AtomicU64; MouseLookYield::COUNT] =
            [const { AtomicU64::new(0) }; MouseLookYield::COUNT];

        // First call fires even at t = 0, then suppresses repeats within 1 s.
        assert!(yield_log_due(&slots, MouseLookYield::CameraStale, 0));
        assert!(!yield_log_due(&slots, MouseLookYield::CameraStale, 500_000));
        assert!(!yield_log_due(&slots, MouseLookYield::CameraStale, 1_000_000));

        // A different reason fires independently inside the same second.
        assert!(yield_log_due(&slots, MouseLookYield::RadialWheel, 500_000));
        assert!(!yield_log_due(&slots, MouseLookYield::RadialWheel, 1_499_999));

        // Once 1 s has elapsed from stamp=1 (at 1_000_001), CameraStale fires again.
        assert!(yield_log_due(&slots, MouseLookYield::CameraStale, 1_000_001));
        assert!(!yield_log_due(&slots, MouseLookYield::CameraStale, 2_000_000));
        assert!(yield_log_due(&slots, MouseLookYield::RadialWheel, 1_500_000));
    }

    #[test]
    fn switch_values_take_1_on_true_and_yes_as_on() {
        // The environment and `controls.ini` readers for invert_y, wheel_invert,
        // keyboard_driving, lmb_melee, flight_mouse and wheel_radial_panels all
        // take these words through the shared `xiaohu_core::switch` parser.
        for word in ["1", "on", "ON", "true", "True", "yes", "YES", " on ", "1 ", "\"yes\""] {
            assert!(switch_on("XIAOHU_TEST", word), "{word:?} should be on");
        }
        for word in ["0", "off", "OFF", "false", "no", "", " off ", "\"0\""] {
            assert!(!switch_on("XIAOHU_TEST", word), "{word:?} should be off");
        }
        // The shared contract: an unknown word is on (with a warning), not
        // silently off, so a typo such as `XIAOHU_KEYBOARD_DRIVING=maybe`
        // fails visibly here as it does for other switches.
        for word in ["2", "garbage", "maybe"] {
            assert!(
                switch_on("XIAOHU_TEST", word),
                "{word:?} (unknown) should read as on under the shared switch policy"
            );
        }
    }

    #[test]
    fn an_explicit_xiaohu_value_wins_over_victory_while_unset_xiaohu_falls_back() {
        use std::ffi::OsStr;
        // The selection contract `env_switch_on` applies: an explicitly set
        // `XIAOHU_*` -- even empty, off, or not text at all -- wins over
        // `VICTORY_*`; only an unset `XIAOHU_*` falls back to it.
        for primary in ["", "0", "off"] {
            assert!(
                !env_switch_on_values(
                    "XIAOHU_X",
                    Some(OsStr::new(primary)),
                    "VICTORY_X",
                    Some(OsStr::new("1"))
                ),
                "set XIAOHU_X={primary:?} must win over VICTORY_X=1"
            );
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            let non_text = std::ffi::OsString::from_wide(&[0xD800]);
            assert!(
                !env_switch_on_values(
                    "XIAOHU_X",
                    Some(non_text.as_os_str()),
                    "VICTORY_X",
                    Some(OsStr::new("1"))
                ),
                "non-text XIAOHU_X must win over VICTORY_X=1"
            );
        }
        assert!(env_switch_on_values(
            "XIAOHU_X",
            None,
            "VICTORY_X",
            Some(OsStr::new("1"))
        ));
        assert!(!env_switch_on_values(
            "XIAOHU_X",
            None,
            "VICTORY_X",
            Some(OsStr::new("0"))
        ));
        assert!(!env_switch_on_values("XIAOHU_X", None, "VICTORY_X", None));

        // Optional profile-defaulted override (`XIAOHU_KEYBOARD_DRIVING`):
        // unset or blank yields `None` (keeps profile / controls.ini default).
        assert_eq!(env_switch_opt_values("XIAOHU_K", None, "VICTORY_K", None), None);
        assert_eq!(
            env_switch_opt_values("XIAOHU_K", Some(OsStr::new("  ")), "VICTORY_K", Some(OsStr::new(""))),
            None
        );
        assert_eq!(
            env_switch_opt_values("XIAOHU_K", Some(OsStr::new("0")), "VICTORY_K", Some(OsStr::new("1"))),
            Some(false)
        );
        assert_eq!(
            env_switch_opt_values("XIAOHU_K", None, "VICTORY_K", Some(OsStr::new("yes"))),
            Some(true)
        );
    }

    #[test]
    fn a_trigger_level_moves_at_the_swing_rate_and_stays_where_it_is_left() {
        // An 800 ms swing: a key held 0.4 s takes a released trigger half way.
        assert!((move_trigger_level(0.0, 1, 0.4, 800.0) - 0.5).abs() < 1e-6);
        assert!((move_trigger_level(0.5, -1, 0.2, 800.0) - 0.25).abs() < 1e-6);
        // Never past fully pressed, never below released.
        assert_eq!(move_trigger_level(0.9, 1, 0.4, 800.0), 1.0);
        assert_eq!(move_trigger_level(0.1, -1, 0.4, 800.0), 0.0);
        // No key held: the level stays where it was left.
        assert_eq!(move_trigger_level(0.37, 0, 0.5, 800.0), 0.37);
    }

    #[test]
    fn analog_trigger_keys_follow_the_move_and_dpad_bindings() {
        let build = |entries: &HashMap<String, String>| build_bindings(entries, false, 1.0, None).0;
        let dirs = |cfg: &Bindings, held: &[u8]| {
            let keys: Vec<KeyState> = held.iter().map(|&vk| ks(vk)).collect();
            analog_trigger_dirs(cfg, &keys, 0)
        };
        let cfg = build(&HashMap::new());
        assert_eq!(dirs(&cfg, &[b'D']), (1, 0));
        assert_eq!(dirs(&cfg, &[b'A']), (-1, 0));
        assert_eq!(dirs(&cfg, &[0x26]), (0, 1)); // Up
        assert_eq!(dirs(&cfg, &[0x28]), (0, -1)); // Down
        // Both keys of a pair cancel out; other keys move nothing.
        assert_eq!(dirs(&cfg, &[b'A', b'D']), (0, 0));
        assert_eq!(dirs(&cfg, &[b'W', b'S', 0x25, 0x27]), (0, 0));
        // No key: nothing moves (and none is reported while the window lacks
        // the focus: `keys()` is empty then).
        assert_eq!(dirs(&cfg, &[]), (0, 0));
        // The two pairs at once, each its own way; one pair cancelled while
        // the other moves.
        assert_eq!(dirs(&cfg, &[b'D', 0x26]), (1, 1));
        assert_eq!(dirs(&cfg, &[b'A', 0x28]), (-1, -1));
        assert_eq!(dirs(&cfg, &[b'D', 0x28]), (1, -1));
        assert_eq!(dirs(&cfg, &[b'A', b'D', 0x26]), (0, 1));
        assert_eq!(dirs(&cfg, &[b'D', 0x26, 0x28]), (1, 0));
        // Rebound keys move the levels instead.
        let rebound = "move_left = J\nmove_right = L\ndpad_up = I\ndpad_down = K\n";
        let cfg = build(&parse_ini_text(rebound));
        assert_eq!(dirs(&cfg, &[b'L', b'I']), (1, 1));
        assert_eq!(dirs(&cfg, &[b'J', b'K']), (-1, -1));
        assert_eq!(dirs(&cfg, &[b'D', 0x26]), (0, 0));
        // A D-pad direction bound to a mouse button: that button moves the
        // right level.
        let cfg = build(&parse_ini_text("dpad_up = Mouse4\n"));
        assert_eq!(analog_trigger_dirs(&cfg, &[], MB_X1), (0, 1));
        assert_eq!(analog_trigger_dirs(&cfg, &[], 0), (0, 0));
        // A movement direction bound to a mouse button: that button moves the
        // left level, as on the D-pad side.
        let cfg = build(&parse_ini_text("move_right = Mouse4\n"));
        assert_eq!(analog_trigger_dirs(&cfg, &[], MB_X1), (1, 0));
        assert_eq!(analog_trigger_dirs(&cfg, &[], 0), (0, 0));
        assert_eq!(dirs(&cfg, &[b'D']), (0, 0));
        assert_eq!(analog_trigger_dirs(&cfg, &[ks(b'A')], MB_X1), (0, 0));
        // Every key listed for a direction moves it; an unbound one, nothing.
        let cfg = build(&parse_ini_text("move_left = A, NUM4\nmove_right = none\n"));
        assert_eq!(dirs(&cfg, &[0x64]), (-1, 0)); // NUM4
        assert_eq!(dirs(&cfg, &[b'A']), (-1, 0));
        assert_eq!(dirs(&cfg, &[b'D']), (0, 0));
    }

    #[test]
    fn trigger_levels_ramp_on_their_own_and_stay_while_no_key_moves_them() {
        let close = |got: f32, want: f32| assert!((got - want).abs() < 1e-4, "{got} != {want}");
        let t0 = Instant::now();
        let at = |ms: u64| t0 + std::time::Duration::from_millis(ms);
        let mut s = TRIGGERS_RELEASED;
        // The first poll only starts the clock.
        assert_eq!(step_trigger_levels(&mut s, (1, 1), at(0), 800.0), (0.0, 0.0));
        // Both pairs held: each level rises at the swing rate (an 800 ms
        // swing, 100 ms polls: an eighth a poll).
        for ms in [100, 200, 300, 400] {
            step_trigger_levels(&mut s, (1, 1), at(ms), 800.0);
        }
        close(s.left, 0.5);
        close(s.right, 0.5);
        // Both keys of the left pair held: it stays, the right one goes on.
        step_trigger_levels(&mut s, (0, 1), at(500), 800.0);
        close(s.left, 0.5);
        close(s.right, 0.625);
        // Opposite ways at once.
        step_trigger_levels(&mut s, (1, -1), at(600), 800.0);
        close(s.left, 0.625);
        close(s.right, 0.5);
        // No key (as while the window lacks the focus): both stay where they
        // were left, however long that lasts.
        step_trigger_levels(&mut s, (0, 0), at(60_600), 800.0);
        close(s.left, 0.625);
        close(s.right, 0.5);
        // A key held again after such a gap moves its level 0.1 s worth at
        // most.
        step_trigger_levels(&mut s, (1, 0), at(120_600), 800.0);
        close(s.left, 0.75);
        close(s.right, 0.5);
        // Released and fully pressed are the ends.
        for ms in (120_700..=122_000).step_by(100) {
            step_trigger_levels(&mut s, (1, -1), at(ms), 800.0);
        }
        assert_eq!((s.left, s.right), (1.0, 0.0));
    }

    #[test]
    fn reset_trigger_levels_releases_both_and_clears_clock() {
        let now = Instant::now();
        let mut levels = TriggerLevels {
            left: 0.625,
            right: 0.5,
            last: Some(now),
        };

        reset_trigger_levels(&mut levels);
        assert_eq!((levels.left, levels.right), (0.0, 0.0));
        assert_eq!(levels.last, None);
        // The next neutral poll starts a fresh clock and cannot restore a held level.
        assert_eq!(
            step_trigger_levels(
                &mut levels,
                (0, 0),
                now + std::time::Duration::from_secs(5),
                800.0
            ),
            (0.0, 0.0)
        );
    }

    #[cfg(windows)]
    #[test]
    fn owning_window_focus_and_teardown_messages_reset_analog_trigger_levels() {
        use windows_sys::Win32::UI::WindowsAndMessaging as wm;

        let _guard = MOUSE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _mock = MockOsGuard::install();
        let _reset = CaptureStateReset::save_and_reset(false);

        const OWNER: usize = 0x5A01;
        const OTHER: usize = 0x5A02;
        let owner = OWNER as windows_sys::Win32::Foundation::HWND;
        let other = OTHER as windows_sys::Win32::Foundation::HWND;
        let seed_levels = || {
            ANALOG_TRIGGERS.store(true, Ordering::Relaxed);
            let mut levels = TRIGGER_LEVELS.lock().unwrap_or_else(|e| e.into_inner());
            levels.left = 0.625;
            levels.right = 0.5;
            levels.last = Some(Instant::now());
        };
        let assert_released = || {
            let levels = TRIGGER_LEVELS.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!((levels.left, levels.right), (0.0, 0.0));
            assert_eq!(levels.last, None);
            assert!(ANALOG_TRIGGERS.load(Ordering::Relaxed));
        };

        assert!(set_capture(owner, true));
        seed_levels();
        // A background window losing focus must not reset the presenter's levels.
        assert!(!handle_presenter_message(other, wm::WM_KILLFOCUS, 0, 0));
        {
            let levels = TRIGGER_LEVELS.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!((levels.left, levels.right), (0.625, 0.5));
            assert!(levels.last.is_some());
        }
        assert!(!handle_presenter_message(owner, wm::WM_KILLFOCUS, 0, 0));
        assert_released();

        assert!(!handle_presenter_message(owner, wm::WM_SETFOCUS, 0, 0));
        assert!(set_capture(owner, true));
        seed_levels();
        assert!(!handle_presenter_message(
            owner,
            wm::WM_ACTIVATE,
            wm::WA_INACTIVE as usize,
            0
        ));
        assert_released();

        // The disabled-KB+M fast path must not bypass the trigger reset.
        assert!(!handle_presenter_message(owner, wm::WM_ACTIVATE, 1, 0));
        assert!(set_capture(owner, true));
        seed_levels();
        MNK_TEST_OVERRIDE.store(1, Ordering::Relaxed);
        assert!(!handle_presenter_message(owner, wm::WM_KILLFOCUS, 0, 0));
        assert_released();
        MNK_TEST_OVERRIDE.store(2, Ordering::Relaxed);

        assert!(set_capture(owner, true));
        seed_levels();
        assert!(!handle_presenter_message(owner, wm::WM_DESTROY, 0, 0));
        assert_released();
    }

    #[test]
    fn analog_trigger_poll_rechecks_enabled_before_overriding_pad_input() {
        let now = Instant::now();
        let state = Mutex::new(TriggerLevels {
            left: 0.625,
            right: 0.5,
            last: Some(now),
        });
        let enabled = AtomicBool::new(true);

        // Model the stale fast-path read, then F11 taking TRIGGER_LEVELS first.
        let enabled_before_lock = enabled.load(Ordering::Relaxed);
        assert!(enabled_before_lock);
        {
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            assert!(!toggle_analog_trigger_state(&mut s, &enabled));
            assert_eq!((s.left, s.right), (0.0, 0.0));
            assert_eq!(s.last, None);
        }

        let mut buttons = UP | DOWN | A;
        let mut left_x = 0.5;
        let mut left_trigger = 0.25;
        let mut right_trigger = 0.75;
        {
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            let enabled_after_lock = enabled.load(Ordering::Relaxed);
            apply_analog_trigger_override(
                &mut s,
                enabled_after_lock,
                (1, -1),
                now + std::time::Duration::from_millis(100),
                &mut buttons,
                &mut left_x,
                &mut left_trigger,
                &mut right_trigger,
            );
        }
        assert_eq!(buttons, UP | DOWN | A);
        assert_eq!(left_x, 0.5);
        assert_eq!((left_trigger, right_trigger), (0.25, 0.75));

        // Positive control: toggling back on restores the analog mapping.
        {
            let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
            assert!(toggle_analog_trigger_state(&mut s, &enabled));
            s.last = Some(now);
            apply_analog_trigger_override(
                &mut s,
                enabled.load(Ordering::Relaxed),
                (1, -1),
                now + std::time::Duration::from_millis(100),
                &mut buttons,
                &mut left_x,
                &mut left_trigger,
                &mut right_trigger,
            );
        }
        assert_eq!(buttons, A);
        assert_eq!(left_x, 0.0);
        assert!((left_trigger - 0.125).abs() < 1e-4);
        assert_eq!(right_trigger, 0.0);
    }

    /// The menu gate where `mnk_pad` applies it: at the wheel Classic PC's right
    /// Ctrl only leans and Modern PC's Space is the handbrake (A). With a pause or
    /// shop menu open, or the HUD unreadable, they press their bindings (Ctrl B,
    /// back; Space X). Without the HUD probe they stay vehicle keys.
    #[test]
    fn an_open_menu_gives_the_vehicle_keys_their_bindings() {
        use crate::mousehook::HudMenuState;

        let (modern, _, _) = build_bindings(&HashMap::new(), false, 1.0, None);
        let (classic, _, _) = build_bindings(&preset_entries(Profile::Classic), false, 1.0, None);
        for (hud, menu) in [
            (HudMenuState::Closed, false),
            (HudMenuState::Unavailable, false),
            (HudMenuState::Open, true),
            (HudMenuState::Unknown, true),
        ] {
            let driving = driving_active(true, Seat::Driver, hud);
            let press = |b: &Bindings, vk: u8| {
                eval_buttons_latched(
                    b,
                    &[ks(vk)],
                    0,
                    Seat::Driver,
                    driving,
                    false,
                    false,
                    false,
                    false,
                )
            };
            assert_eq!(
                press(&classic, 0xA3),
                if menu { B } else { 0 },
                "Classic Ctrl, {hud:?}"
            );
            assert_eq!(
                press(&modern, 0x20),
                if menu { X } else { A },
                "Modern Space, {hud:?}"
            );
        }
    }

    #[test]
    fn driving_active_yields_when_menu_or_shop_is_open() {
        use crate::mousehook::HudMenuState;
        use crate::vehicle::Seat;

        assert!(driving_active(true, Seat::Driver, HudMenuState::Closed));
        assert!(driving_active(
            true,
            Seat::Driver,
            HudMenuState::Unavailable
        ));
        assert!(!driving_active(true, Seat::Driver, HudMenuState::Open));
        assert!(!driving_active(true, Seat::Driver, HudMenuState::Unknown));
        assert!(driving_active(true, Seat::BoatDriver, HudMenuState::Closed));
        assert!(driving_active(
            true,
            Seat::BoatDriver,
            HudMenuState::Unavailable
        ));
        assert!(!driving_active(true, Seat::BoatDriver, HudMenuState::Open));
        assert!(!driving_active(
            true,
            Seat::BoatDriver,
            HudMenuState::Unknown
        ));
        assert!(!driving_active(false, Seat::Driver, HudMenuState::Closed));
        assert!(!driving_active(
            false,
            Seat::BoatDriver,
            HudMenuState::Closed
        ));
        assert!(!driving_active(true, Seat::None, HudMenuState::Closed));
    }

    #[test]
    fn radio_latch_composes_with_lb_gate_and_drops_on_unknown_hud_mid_hold() {
        use crate::mousehook::HudMenuState;
        use crate::vehicle::Seat;

        let _guard = MOUSE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (b, _, _) = build_bindings(&preset_entries(Profile::Classic), false, 1.0, None);
        let mut state = RadioLatchState::Idle;
        let driving = driving_active(true, Seat::Driver, HudMenuState::Closed);

        // 1. Q pressed first while driving -> arms Radio, emits D-pad Left.
        let r1 = advance_radio_latch(&mut state, driving, true, false);
        assert_eq!(state, RadioLatchState::Radio);
        assert!(r1);
        assert_eq!(
            eval_buttons_latched(&b, &[ks(b'Q')], 0, Seat::Driver, true, false, false, false, r1),
            LEFT,
        );

        // 2. Pressing Tab (LB) while Q stays held keeps D-pad Left latched so Tab + Q steps the wheel
        //    (both before and after the radio wheel HUD reports `wheel_open = true`).
        let r2 = advance_radio_latch(&mut state, driving, true, true);
        assert_eq!(state, RadioLatchState::Radio);
        assert!(r2);
        for wheel_open in [false, true] {
            assert_eq!(
                eval_buttons_latched(
                    &b,
                    &[ks(0x09), ks(b'Q')],
                    0,
                    Seat::Driver,
                    true,
                    false,
                    false,
                    wheel_open,
                    r2,
                ),
                LEFT | LEFT_SHOULDER,
                "wheel_open={wheel_open}"
            );
        }

        // 3. Releasing Q resets state to Idle.
        let r3 = advance_radio_latch(&mut state, driving, false, true);
        assert_eq!(state, RadioLatchState::Idle);
        assert!(!r3);

        // 4. Holding Tab (LB) first, pressing Q (Tab+Q), releasing ONLY Tab for one poll while Q stays
        //    held, then pressing Tab again: TabFirst sticks across the 1-poll LB gap so the second chord
        //    still emits LB + RB without Radio taking over.
        assert!(!advance_radio_latch(&mut state, driving, false, true));
        assert_eq!(state, RadioLatchState::Idle);
        let r4_chord = advance_radio_latch(&mut state, driving, true, true);
        assert_eq!(state, RadioLatchState::TabFirst);
        assert!(!r4_chord);
        assert_eq!(
            eval_buttons_latched(
                &b,
                &[ks(0x09), ks(b'Q')],
                0,
                Seat::Driver,
                true,
                false,
                false,
                false,
                r4_chord,
            ),
            LEFT_SHOULDER | RIGHT_SHOULDER,
        );
        let r4_gap = advance_radio_latch(&mut state, driving, true, false);
        assert_eq!(state, RadioLatchState::TabFirst);
        assert!(!r4_gap);
        let r4_second = advance_radio_latch(&mut state, driving, true, true);
        assert_eq!(state, RadioLatchState::TabFirst);
        assert!(!r4_second);
        assert_eq!(
            eval_buttons_latched(
                &b,
                &[ks(0x09), ks(b'Q')],
                0,
                Seat::Driver,
                true,
                false,
                false,
                false,
                r4_second,
            ),
            LEFT_SHOULDER | RIGHT_SHOULDER,
        );
        assert!(!advance_radio_latch(&mut state, driving, false, false));
        assert_eq!(state, RadioLatchState::Idle);

        // 5. Q-first hold gets interrupted mid-hold by HudMenuState::Unknown (e.g. pause/loading transition):
        //    transitions to TabFirst immediately and yields vehicle override.
        assert!(advance_radio_latch(&mut state, driving, true, false));
        let d_unknown = driving_active(true, Seat::Driver, HudMenuState::Unknown);
        assert!(!d_unknown);
        let r5 = advance_radio_latch(&mut state, d_unknown, true, true);
        assert_eq!(state, RadioLatchState::TabFirst);
        assert!(!r5);

        // 6. Returning to HudMenuState::Closed while Tab + Q (or Q alone) are still held must NOT re-arm Radio.
        let r6 = advance_radio_latch(&mut state, driving, true, true);
        assert_eq!(state, RadioLatchState::TabFirst);
        assert!(!r6);
        assert_eq!(
            eval_buttons_latched(
                &b,
                &[ks(0x09), ks(b'Q')],
                0,
                Seat::Driver,
                true,
                false,
                false,
                false,
                r6,
            ),
            LEFT_SHOULDER | RIGHT_SHOULDER,
        );

        // 7. clear_motion clears RADIO_WHEEL_LATCH back to Idle.
        RADIO_WHEEL_LATCH.store(RadioLatchState::Radio as u8, Ordering::Relaxed);
        clear_motion();
        assert_eq!(
            RADIO_WHEEL_LATCH.load(Ordering::Relaxed),
            RadioLatchState::Idle as u8
        );
    }
}
