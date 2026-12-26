//! `gameinput.dll`: input devices from the host. Gamepads (host slots 0-3)
//! come from SDL3 when its DLL is there and starts (`sdl`: XInput's pads
//! and the DualShock 4 and DualSense too), else from XInput (`host`);
//! while none is connected, the keyboard drives one
//! stand-in gamepad (`FALLBACK_BUTTONS`), and a pad that connects then goes
//! on the stand-in's device (`takeover`). The keyboard is a device of its own
//! too. A poll thread turns host state into readings (a new one per change)
//! and runs device callbacks on connect and disconnect. `XIAOHU_INPUT_SCRIPT`
//! plays a script of presses on host slot 0 (`script`).
#![allow(non_snake_case)]
// Title code calls these through the objects, passing pointers the real API
// would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ops::Deref;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use super::xasync::{E_INVALIDARG, E_NOTIMPL};
use super::xgameruntime::{HRESULT, S_OK};
use crate::HleModule;

pub mod bindings;
pub mod foxhound;
pub(crate) mod fox_input;
pub(crate) mod feel;
mod front_only;
mod generic;
pub mod hook_keys;
mod idle_pad;
mod key_places;
pub mod mouse;
mod pedals;
mod drop_pause;
mod playstation;
pub(crate) mod prompted;
mod script;
mod sdl;
mod stats;
mod takeover;
mod taps;
pub(crate) mod text_entry;

/// Whether PlayStation button prompts should be shown: honors
/// `VICTORY_DUALSENSE_ICONS` / `VICTORY_DS5_ICONS` (`1`/`on`/`playstation`
/// force on, `0`/`off`/`xbox` force off, `auto`/unset auto-detect a connected
/// DualSense, DualSense Edge, or DualShock 4 over HID).
pub fn playstation_pad_present() -> bool {
    playstation::icons_selected_from_env()
}

/// Whether a PlayStation pad (DualSense, DualSense Edge, or DualShock 4) is
/// connected over native HID right now (ignores `VICTORY_DUALSENSE_ICONS`).
pub fn playstation_connected() -> bool {
    playstation::present()
}

/// Whether an XInput pad is connected in any of the four slots right now.
/// Asked once at start for auto prompt selection when needed.
#[cfg(windows)]
pub fn xinput_pad_present() -> bool {
    use windows_sys::Win32::UI::Input::XboxController::{XINPUT_STATE, XInputGetState};
    (0..4u32).any(|slot| {
        let mut state = XINPUT_STATE::default();
        // SAFETY: room for the state.
        unsafe { XInputGetState(slot, &mut state) == 0 }
    })
}

#[cfg(not(windows))]
pub fn xinput_pad_present() -> bool {
    false
}

/// Summarises connected gamepads by kind (`Xbox`, `DualSense`, `DualShock 4`, `other`)
/// without opening HID handles or touching DualSense output reports. Returns `"none"`
/// when no gamepad is connected.
#[cfg(windows)]
pub fn connected_pads_summary() -> String {
    use windows_sys::Win32::UI::Input::XboxController::{XINPUT_STATE, XInputGetState};
    use windows_sys::Win32::UI::Input::{
        GetRawInputDeviceInfoW, GetRawInputDeviceList, RAWINPUTDEVICELIST, RID_DEVICE_INFO,
        RIDI_DEVICEINFO, RIDI_DEVICENAME, RIM_TYPEHID,
    };

    let mut xbox: u32 = 0;
    for slot in 0..4u32 {
        let mut state = XINPUT_STATE::default();
        // SAFETY: room for the state.
        if unsafe { XInputGetState(slot, &mut state) == 0 } {
            xbox += 1;
        }
    }

    let mut dualsense: u32 = 0;
    let mut dualshock4: u32 = 0;
    let mut other: u32 = 0;
    let mut count: u32 = 0;
    let elem_size = std::mem::size_of::<RAWINPUTDEVICELIST>() as u32;
    // SAFETY: standard two-call Raw Input enumeration; never opens device handles.
    let rc = unsafe { GetRawInputDeviceList(std::ptr::null_mut(), &mut count, elem_size) };
    if rc != u32::MAX && count > 0 {
        let mut list = vec![
            RAWINPUTDEVICELIST {
                hDevice: std::ptr::null_mut(),
                dwType: 0,
            };
            count as usize
        ];
        let got = unsafe { GetRawInputDeviceList(list.as_mut_ptr(), &mut count, elem_size) };
        if got != u32::MAX {
            for dev in list.iter().take(got as usize) {
                if dev.dwType != RIM_TYPEHID {
                    continue;
                }
                let mut info: RID_DEVICE_INFO = unsafe { std::mem::zeroed() };
                info.cbSize = std::mem::size_of::<RID_DEVICE_INFO>() as u32;
                let mut sz = info.cbSize;
                let ok = unsafe {
                    GetRawInputDeviceInfoW(
                        dev.hDevice,
                        RIDI_DEVICEINFO,
                        (&raw mut info).cast(),
                        &mut sz,
                    )
                };
                if ok == u32::MAX {
                    continue;
                }
                // SAFETY: `dwType == RIM_TYPEHID` guarantees the `hid` union variant.
                let hid = unsafe { info.Anonymous.hid };
                // Generic Desktop (0x01): Joystick (0x04) or Gamepad (0x05).
                if hid.usUsagePage != 0x01 || !matches!(hid.usUsage, 0x04 | 0x05) {
                    continue;
                }
                let vid = hid.dwVendorId as u16;
                let pid = hid.dwProductId as u16;
                match (vid, pid) {
                    (0x054C, 0x0CE6 | 0x0DF2) => dualsense += 1,
                    (0x054C, 0x05C4 | 0x09CC | 0x0BA0) => dualshock4 += 1,
                    _ => {
                        // Exclude XInput HID interfaces (`IG_`) already counted via XInputGetState.
                        let mut name_len: u32 = 0;
                        let nrc = unsafe {
                            GetRawInputDeviceInfoW(
                                dev.hDevice,
                                RIDI_DEVICENAME,
                                std::ptr::null_mut(),
                                &mut name_len,
                            )
                        };
                        let is_xinput = if nrc != u32::MAX && name_len > 0 && name_len < 1024 {
                            let mut buf = vec![0u16; name_len as usize];
                            let got_n = unsafe {
                                GetRawInputDeviceInfoW(
                                    dev.hDevice,
                                    RIDI_DEVICENAME,
                                    buf.as_mut_ptr().cast(),
                                    &mut name_len,
                                )
                            };
                            got_n != u32::MAX
                                && String::from_utf16_lossy(&buf)
                                    .to_ascii_uppercase()
                                    .contains("IG_")
                        } else {
                            false
                        };
                        if !is_xinput {
                            other += 1;
                        }
                    }
                }
            }
        }
    }

    format_pad_counts(xbox, dualsense, dualshock4, other)
}

#[cfg(not(windows))]
pub fn connected_pads_summary() -> String {
    "none".to_owned()
}

fn format_pad_counts(xbox: u32, dualsense: u32, dualshock4: u32, other: u32) -> String {
    let mut parts = Vec::new();
    for (name, n) in [
        ("Xbox", xbox),
        ("DualSense", dualsense),
        ("DualShock 4", dualshock4),
        ("other", other),
    ] {
        match n {
            0 => {}
            1 => parts.push(name.to_owned()),
            k => parts.push(format!("{name} x{k}")),
        }
    }
    if parts.is_empty() {
        "none".to_owned()
    } else {
        parts.join(", ")
    }
}

/// Installs the DualSense adaptive-trigger hook when `VICTORY_DUALSENSE_TRIGGERS`
/// (`VICTORY_DS5_TRIGGERS` / `XIAOHU_DS_TRIGGERS`) is enabled, plus a console
/// control handler so Ctrl+C / Ctrl+Break / console close runs the
/// orderly-shutdown hooks and releases active triggers and rumble cleanly.
pub fn install_dualsense_triggers() {
    playstation::install_hook();
    #[cfg(windows)]
    install_console_ctrl_handler();
}

/// What a console control event does before Windows' default handler ends
/// the process: for Ctrl+C (0), Ctrl+Break (1) and closing the console
/// window (2) it runs `orderly` (the orderly-shutdown hooks, so a run the
/// player ended is not taken for a crash at the next start), then `release`
/// (the pads). Other events (log-off, shut-down) do neither. Runs on the
/// thread Windows makes for the event: a panic in either step is caught
/// here, so the other step still runs and nothing unwinds into Windows.
#[cfg(any(windows, test))]
fn on_console_ctrl(ctrl_type: u32, orderly: impl FnOnce(), release: impl FnOnce()) {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    if ctrl_type > 2 {
        return;
    }
    if catch_unwind(AssertUnwindSafe(orderly)).is_err() {
        tracing::warn!(
            "console control: an orderly-shutdown step panicked; the pads are still released"
        );
    }
    if catch_unwind(AssertUnwindSafe(release)).is_err() {
        tracing::warn!("console control: releasing the pads panicked");
    }
}

#[cfg(test)]
mod console_ctrl_tests {
    use super::on_console_ctrl;
    use std::cell::{Cell, RefCell};

    #[test]
    fn ctrl_c_break_and_close_run_the_orderly_shutdown_then_release_the_pads() {
        // Win32 CTRL_C_EVENT, CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT.
        for ctrl_type in [0, 1, 2] {
            let order = RefCell::new(Vec::new());
            on_console_ctrl(
                ctrl_type,
                || order.borrow_mut().push("orderly"),
                || order.borrow_mut().push("release"),
            );
            assert_eq!(*order.borrow(), ["orderly", "release"], "event {ctrl_type}");
        }
        // Decoys: CTRL_LOGOFF_EVENT (5) and CTRL_SHUTDOWN_EVENT (6) run neither.
        for ctrl_type in [5, 6] {
            let (orderly, release) = (Cell::new(0), Cell::new(0));
            on_console_ctrl(
                ctrl_type,
                || orderly.set(orderly.get() + 1),
                || release.set(release.get() + 1),
            );
            assert_eq!((orderly.get(), release.get()), (0, 0), "event {ctrl_type}");
        }
    }

    #[test]
    fn a_panicking_shutdown_hook_still_releases_the_pads_and_does_not_unwind() {
        let released = Cell::new(false);
        on_console_ctrl(
            0,
            || panic!("a shutdown hook failed"),
            || released.set(true),
        );
        assert!(
            released.get(),
            "the pads are released after a hook panicked"
        );
    }
}

#[cfg(windows)]
pub(crate) fn install_console_ctrl_handler() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(
            handler: Option<unsafe extern "system" fn(u32) -> i32>,
            add: i32,
        ) -> i32;
    }
    unsafe extern "system" fn on_ctrl(ctrl_type: u32) -> i32 {
        let started = std::time::Instant::now();
        let budget = super::lifecycle::SAVES_DEADLINE_CONSOLE;
        // Windows may still pass the event to another handler. Keep the
        // door open for saves and share one deadline across both waits.
        let _ = std::panic::catch_unwind(|| super::lifecycle::finish_saves_within(budget));
        on_console_ctrl(ctrl_type, super::lifecycle::run_orderly_shutdown_hooks, stop_rumble);
        if ctrl_type <= 2 && let Some(left) = budget.checked_sub(started.elapsed()) {
            let _ = std::panic::catch_unwind(|| super::lifecycle::finish_saves_within(left));
        }
        0 // FALSE: Windows' default handler then ends the process.
    }
    INSTALLED.call_once(|| {
        // SAFETY: valid static process-lifetime console control handler.
        unsafe {
            SetConsoleCtrlHandler(Some(on_ctrl), 1);
        }
    });
}

/// The light bar's choice in the settings menu, at the start and when it is changed.
pub(crate) fn ask_light(choice: &str) {
    playstation::ask_light(choice);
}

/// Whether DualSense adaptive triggers or `XIAOHU_TRIGGER_TRACE=1` are enabled.
pub fn dualsense_triggers_or_trace_enabled() -> bool {
    playstation::enabled() || playstation::trace_enabled()
}

/// Stops motors and cleanly releases any active DualSense adaptive-trigger
/// effects on all open PlayStation HID pads (waiting briefly for `effect_off()`
/// `0x05` reports to flush before exit or restart) and hard-zeroes Xbox impulse
/// triggers when enabled. Every other pad's motors are stopped for good
/// ([`Hub::motors_off`]): Windows lets a pad go on as it was told last, with
/// nobody left to stop it. Every way the process ends comes through here, so Windows' keyboard shortcuts that
/// [`super::front`] set aside are put back here too.
pub fn stop_rumble() {
    stop_pads(u64::MAX);
}

/// [`stop_rumble`] for a panic, which the process may outlive: the motors rest
/// for a second, then do again what the title asks for, the PlayStation pads
/// are read on, and Windows' keyboard shortcuts wait again.
pub fn stop_rumble_after_panic() {
    stop_pads(now() + PANIC_REST_US);
}

/// How long the motors rest after a panic, in microseconds.
const PANIC_REST_US: u64 = 1_000_000;
/// The longest an end of the process waits for the motors to be stopped.
const MOTORS_OFF_WAIT: Duration = Duration::from_millis(200);

fn stop_pads(until: u64) {
    let for_good = until == u64::MAX;
    if for_good {
        super::front::ends();
        crate::xbox_triggers::stop();
    } else {
        let rest = Duration::from_micros(PANIC_REST_US);
        super::front::rests(rest);
        crate::xbox_triggers::rest(rest);
    }
    // Never makes the hub: without one no motor was ever set.
    if let Some(hub) = STARTED.get().filter(|_| rumble_stops_at_exit()) {
        hub.motors_off(until, MOTORS_OFF_WAIT);
    }
    if for_good {
        playstation::stop_rumble_and_wait();
    } else {
        playstation::rest();
    }
}

/// `XIAOHU_RUMBLE_STOP_AT_EXIT` (alias `VICTORY_RUMBLE_STOP_AT_EXIT`, default
/// on): every pad's motors are stopped when the process ends.
fn rumble_stops_at_exit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_RUMBLE_STOP_AT_EXIT", "VICTORY_RUMBLE_STOP_AT_EXIT").unwrap_or(true)
    })
}

/// Whether host pad slot 0 is currently occupied by a PlayStation HID pad.
pub(crate) fn host_slot0_is_playstation() -> bool {
    host::slot0_is_playstation()
}

/// Clears active DualSense adaptive-trigger effects without locking shutdown.
pub fn reset_dualsense_triggers() {
    playstation::reset_triggers();
}

/// The documented errors.
pub const DEVICE_DISCONNECTED: HRESULT = 0x838A_0001_u32 as i32;
pub const DEVICE_NOT_FOUND: HRESULT = 0x838A_0002_u32 as i32;
pub const READING_NOT_FOUND: HRESULT = 0x838A_0003_u32 as i32;
pub const REFERENCE_TOO_OLD: HRESULT = 0x838A_0004_u32 as i32;
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;

/// Input kinds (bits) our devices have.
const KEYBOARD_KIND: u32 = 0x10;
const GAMEPAD_KIND: u32 = 0x4_0000;
/// Device status of a connected device: connected, input enabled.
const STATUS_CONNECTED: u32 = 0x3;
const ASYNC_ENUMERATION: u32 = 1;

/// Gamepad buttons; the title maps each bit to one of its pad buttons.
const MENU: u32 = 0x1;
const VIEW: u32 = 0x2;
const A: u32 = 0x4;
const B: u32 = 0x8;
const X: u32 = 0x10;
const Y: u32 = 0x20;
const UP: u32 = 0x40;
const DOWN: u32 = 0x80;
const LEFT: u32 = 0x100;
const RIGHT: u32 = 0x200;
const LEFT_SHOULDER: u32 = 0x400;
const RIGHT_SHOULDER: u32 = 0x800;
const LEFT_STICK: u32 = 0x1000;
const RIGHT_STICK: u32 = 0x2000;

/// Devices: host pad slots, the keyboard's stand-in pad, the keyboard.
const PADS: usize = 4;
const FALLBACK: usize = PADS;
const KEYBOARD: usize = PADS + 1;
const DEVICES: usize = PADS + 2;

/// Readings kept per device for next/previous lookups.
const HISTORY: usize = 256;
const POLL: Duration = Duration::from_millis(8);
const FAST_POLL: Duration = Duration::from_millis(4);
/// Minimum spacing between on-demand `GetCurrentReading` fallback refreshes
/// so intra-frame duplicate reads do not double-drain raw mouse deltas.
const FRESH_FALLBACK_MIN_US: u64 = 4_000;

fn default_on_zero_off(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> bool {
    // The names are only for the warning about a word that is none.
    xiaohu_core::switch::asked_either_in("XIAOHU input switch", primary, "VICTORY input switch", alias)
        .unwrap_or(true)
}

/// Fast input mode (default ON; `XIAOHU_INPUT_FAST=0` / `VICTORY_INPUT_FAST=0`
/// reverts to 8 ms polling and 25 ms FoxHound smoothing): 4 ms poll cadence,
/// on-demand `GetCurrentReading` refresh, dedicated `victory-rawinput` thread,
/// and 8 ms/12 ms FoxHound smoothing.
pub(super) fn fast_input() -> bool {
    static FAST: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FAST.get_or_init(|| {
        default_on_zero_off(
            std::env::var_os("XIAOHU_INPUT_FAST").as_deref(),
            std::env::var_os("VICTORY_INPUT_FAST").as_deref(),
        )
    })
}

fn poll_interval_for(fast: bool) -> Duration {
    if fast { FAST_POLL } else { POLL }
}

/// How often the rumble thread looks while no pad is connected on a PC with
/// few cores: nobody can feel a motor then ([`set_rumble`] drops what the title
/// asks for), and a pad that comes gets its stop within this time.
const NO_PAD_POLL: Duration = Duration::from_millis(100);

/// The rumble thread's sleep between two looks (`few`: `XIAOHU_FEW_CORES_QUIET`
/// on a PC with few cores; `pads`: the connected ones, a bit each).
fn rumble_interval(few: bool, pads: u8) -> Duration {
    if few && pads == 0 { NO_PAD_POLL } else { POLL }
}

#[cfg(test)]
#[test]
fn the_rumble_thread_rests_only_without_a_pad_and_only_on_a_pc_with_few_cores() {
    for pads in [0b0000, 0b0001, 0b1000] {
        assert_eq!(rumble_interval(false, pads), POLL, "{pads:#b}");
    }
    assert_eq!(rumble_interval(true, 0b0000), NO_PAD_POLL);
    assert_eq!([rumble_interval(true, 0b0001), rumble_interval(true, 0b1000)], [POLL; 2]);
}

/// Whether the title sees one pad that is always connected (`FALLBACK`),
/// merging every host pad and M&K/keyboard input via max-abs [`merged`]
/// (default ON; `XIAOHU_ONE_PAD=0` / `VICTORY_ONE_PAD=0` exposes each host
/// pad slot separately).
fn one_pad() -> bool {
    default_on_zero_off(
        std::env::var_os("XIAOHU_ONE_PAD").as_deref(),
        std::env::var_os("VICTORY_ONE_PAD").as_deref(),
    )
}

/// The keyboard's stand-in gamepad (virtual key, button); README lists it.
/// Sticks: W/A/S/D left, I/J/K/L right; triggers Z and C.
const FALLBACK_BUTTONS: [(u8, u32); 14] = [
    (0x1B, MENU), // Esc
    (0x09, VIEW), // Tab
    (0x0D, A),    // Enter
    (0x08, B),    // Backspace
    (b'X', X),
    (b'Y', Y),
    (0x26, UP), // arrows
    (0x28, DOWN),
    (0x25, LEFT),
    (0x27, RIGHT),
    (b'Q', LEFT_SHOULDER),
    (b'E', RIGHT_SHOULDER),
    (b'F', LEFT_STICK),
    (b'H', RIGHT_STICK),
];

/// A gamepad reading: triggers 0 to 1, sticks -1 to 1 (up positive).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PadState {
    buttons: u32,
    left_trigger: f32,
    right_trigger: f32,
    left_x: f32,
    left_y: f32,
    right_x: f32,
    right_y: f32,
}

/// A trigger or stick axis past this may be in use ([`PadState::pressed`]).
const AXIS_OFF_REST: f32 = 0.25;
/// An axis past this is held there by a hand. Worn sticks rest short of it.
const AXIS_HELD: f32 = 0.5;
/// An axis between the two is in use while it moves. Its rest has this much
/// play either way and is pulled along past it, which is movement: noise back
/// and forth in twice this stops counting, and a slow push counts at each step.
const AXIS_MOVE: f32 = 0.05;

impl PadState {
    /// Whether anything on the pad is pressed or held off its rest.
    fn pressed(&self) -> bool {
        self.buttons != 0 || self.axes().iter().any(|v| v.abs() > AXIS_OFF_REST)
    }

    /// Triggers and stick axes in one [`PadState`].
    const AXES: usize = 6;

    fn axes(&self) -> [f32; Self::AXES] {
        [self.left_trigger, self.right_trigger, self.left_x, self.left_y, self.right_x, self.right_y]
    }
}

/// Per slot, the rest of each axis ([`AXIS_MOVE`]); `None` before the pad's
/// first reading.
#[derive(Default)]
struct PadRests([Option<[f32; PadState::AXES]>; PADS]);

impl PadRests {
    /// Whether a hand is on the pad, to be asked once per reading. A button
    /// down counts, and an axis that is held or moves; one that rests off
    /// centre does not, or a worn stick would keep the keyboard and mouse out
    /// for good. The first reading of a pad is its rest.
    fn in_hand(&mut self, slot: usize, pad: &PadState) -> bool {
        let axes = pad.axes();
        let rest = self.0[slot].get_or_insert(axes);
        let mut used = pad.buttons != 0;
        for (rest, axis) in rest.iter_mut().zip(axes) {
            let pulled = rest.clamp(axis - AXIS_MOVE, axis + AXIS_MOVE);
            let moved = pulled != *rest;
            *rest = pulled;
            used |= axis.abs() > AXIS_HELD || (moved && axis.abs() > AXIS_OFF_REST);
        }
        used
    }

    fn gone(&mut self, slot: usize) {
        self.0[slot] = None;
    }
}

/// The kind of device the player used last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastInput {
    /// A key, a mouse button or a mouse movement.
    KeyboardMouse,
    /// A host pad read through XInput or an unclassified SDL pad.
    Pad,
    /// A DualSense or DualShock 4 read over native HID or SDL.
    PlayStationPad,
    /// A Switch Pro or paired Joy-Con identified by SDL.
    NintendoPad,
}

/// [`LastInput`] as a number; 0 until anything is used.
static LAST_INPUT: AtomicU8 = AtomicU8::new(0);

impl LastInput {
    const fn code(self) -> u8 {
        match self {
            Self::KeyboardMouse => 1,
            Self::Pad => 2,
            Self::PlayStationPad => 3,
            Self::NintendoPad => 4,
        }
    }

    const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::KeyboardMouse),
            2 => Some(Self::Pad),
            3 => Some(Self::PlayStationPad),
            4 => Some(Self::NintendoPad),
            _ => None,
        }
    }
}

/// The device that last moved the camera or pressed something, as a number.
/// Unlike [`LAST_INPUT`], which button prompts follow, any mouse motion
/// counts: the camera turns with the least of it.
static CAMERA_INPUT: AtomicU8 = AtomicU8::new(0);

fn note_input(input: LastInput) {
    LAST_INPUT.store(input.code(), Ordering::Relaxed);
    CAMERA_INPUT.store(input.code(), Ordering::Relaxed);
}

/// The mouse moved the camera, by however little: the prompts stay as they are.
#[cfg(windows)]
fn note_camera_motion() {
    CAMERA_INPUT.store(LastInput::KeyboardMouse.code(), Ordering::Relaxed);
}

/// The kind of device that controls the camera; `None` until any is used.
pub(crate) fn camera_input() -> Option<LastInput> {
    LastInput::from_code(CAMERA_INPUT.load(Ordering::Relaxed))
}

/// Latest host gamepad right-stick axes `[right_x, right_y]` stored as `f32` bits
/// for Frame Warp's pad turn extrapolation (`crate::mousehook`).
static LAST_PAD_RIGHT: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];

/// Returns the most recently polled host gamepad right-stick deflection
/// `[right_x, right_y]` in `[-1.0, 1.0]`.
pub fn pad_right_stick() -> [f32; 2] {
    [
        f32::from_bits(LAST_PAD_RIGHT[0].load(Ordering::Relaxed)),
        f32::from_bits(LAST_PAD_RIGHT[1].load(Ordering::Relaxed)),
    ]
}

fn note_pad_right_stick(pads: &[Option<PadState>; PADS]) {
    let mut rx = 0.0f32;
    let mut ry = 0.0f32;
    for pad in pads.iter().flatten() {
        if pad.right_x.abs() > rx.abs() {
            rx = pad.right_x;
        }
        if pad.right_y.abs() > ry.abs() {
            ry = pad.right_y;
        }
    }
    LAST_PAD_RIGHT[0].store(rx.to_bits(), Ordering::Relaxed);
    LAST_PAD_RIGHT[1].store(ry.to_bits(), Ordering::Relaxed);
}

/// The kind of device the player used last; `None` until any is used.
pub fn last_input() -> Option<LastInput> {
    LastInput::from_code(LAST_INPUT.load(Ordering::Relaxed))
}

#[cfg(test)]
#[test]
fn each_last_device_kind_reads_back_and_nothing_used_reads_as_none() {
    for input in [
        LastInput::Pad,
        LastInput::KeyboardMouse,
        LastInput::PlayStationPad,
        LastInput::NintendoPad,
    ] {
        assert_eq!(LastInput::from_code(input.code()), Some(input));
    }
    assert_eq!(LastInput::from_code(0), None);
}

/// A pad of the host's (not the script, not the keyboard) has pressed
/// something since the start.
static HOST_PAD_USED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Per host slot: the times the host's state for it changed (its packet
/// number), since the last report.
static HOST_PACKETS: [AtomicU64; PADS] = [const { AtomicU64::new(0) }; PADS];
/// Per host slot: by how much its packet number rose, since the last
/// report (above [`HOST_PACKETS`]: the host's state changed more than once
/// between two polls).
static HOST_PACKET_STEPS: [AtomicU64; PADS] = [const { AtomicU64::new(0) }; PADS];

/// What a read of a host slot with a pad feeds besides its state, for
/// either host source: the counts of its packet number ([`HOST_PACKETS`],
/// [`HOST_PACKET_STEPS`]), a debug line per press and release, and
/// [`HOST_PAD_USED`].
#[derive(Default)]
struct Packets {
    /// The packet number last seen per slot.
    packet: [Option<u32>; PADS],
    /// Per slot, what was down when last read: XInput's button bits, and
    /// above them the two triggers past half way.
    down: [u32; PADS],
    /// Where each host slot's sticks and triggers rest.
    rests: PadRests,
    /// With `XIAOHU_PAD_FOCUS_ONLY`: what was held while another window was in front.
    /// (The poll has its own for the pads as the title gets them: those have the
    /// script's presses in them, which are no use of a host pad.)
    front_only: front_only::FrontOnly,
}

impl Packets {
    /// A read of `slot`: its packet number (a count of the host state's
    /// changes), what is down (in [`Packets::down`]'s layout), its state.
    fn read(&mut self, slot: usize, packet: u32, down: u32, pad: &PadState) {
        self.read_pad(slot, packet, down, pad, false);
    }

    /// Like [`Self::read`], tagging whether `slot` is a PlayStation controller
    /// so live button prompts (`XIAOHU_LIVE_PROMPTS=1`) pick the matching symbols.
    fn read_pad(
        &mut self,
        slot: usize,
        packet: u32,
        down: u32,
        pad: &PadState,
        playstation: bool,
    ) {
        let steps = self.packet[slot].map_or(0, |before| packet.wrapping_sub(before));
        if self.packet[slot] != Some(packet) {
            self.packet[slot] = Some(packet);
            stats::host_packet(slot, steps);
        }
        // A line per press and release, with the log's own time: beside
        // the kernel's time for the same event (`evtest` on the pad) it
        // gives the delay below this read.
        if down != self.down[slot] {
            tracing::debug!(
                "input edge: host slot {slot} buttons {:#06x} -> {:#06x}, triggers down (left, right) {:?} -> {:?}, \
                 packet number up {steps}",
                self.down[slot] & 0xffff,
                down & 0xffff,
                (self.down[slot] >> 16 & 1, self.down[slot] >> 17 & 1),
                (down >> 16 & 1, down >> 17 & 1),
            );
            self.down[slot] = down;
        }
        let in_hand = if front_only::on() {
            self.in_hand_in_front(slot, pad, host::focused())
        } else {
            self.rests.in_hand(slot, pad)
        };
        if in_hand {
            note_input(if playstation {
                LastInput::PlayStationPad
            } else {
                LastInput::Pad
            });
            mouse::note_pad_activity();
            if !crate::settings::is_open() && !xiaohu_gpu::pipeline::holding_input() {
                xiaohu_game::prompts::note_pad_input(playstation);
            }
        }
        if in_hand && !HOST_PAD_USED.swap(true, Ordering::Relaxed) {
            tracing::debug!(slot, "input: a host pad is in use, the keyboard no longer presses the pads");
        }
    }

    /// [`PadRests::in_hand`] with `XIAOHU_PAD_FOCUS_ONLY`: what is done on a pad behind
    /// another window (not in `front`) is no use of it, not for the button prompts, the
    /// mouse or the vibration, nor is what was held there until it is let go, as it is no
    /// press for the title either ([`front_only::FrontOnly`]).
    fn in_hand_in_front(&mut self, slot: usize, pad: &PadState, front: bool) -> bool {
        let mut seen = *pad;
        self.front_only.one(slot, &mut seen, front);
        // (Where a stick rests is followed there too, or it would count as moved after.)
        self.rests.in_hand(slot, if front { &seen } else { pad }) && front
    }

    /// `slot` was found empty: the next pad there starts a count of its own.
    fn gone(&mut self, slot: usize) {
        self.front_only.gone(slot);
        self.packet[slot] = None;
        self.rests.gone(slot);
    }
}

#[cfg(test)]
mod pad_rest_tests {
    use super::*;

    fn in_hand(rests: &mut PadRests, pad: PadState) -> bool {
        rests.in_hand(0, &pad)
    }

    /// The stick of a worn pad, and its noise, for ten seconds of polls.
    #[test]
    fn a_stick_that_rests_off_centre_is_not_in_use() {
        let mut rests = PadRests::default();
        let worn = PadState { left_x: -0.28, right_y: 0.44, left_trigger: 0.3, ..Default::default() };
        assert!(worn.pressed(), "by its position alone it is pressed for good");
        for poll in 0..1250_u16 {
            let noise = f32::from(poll % 5) * 0.01 - 0.02;
            let pad = PadState { left_x: worn.left_x + noise, right_y: worn.right_y - noise, ..worn };
            assert!(!in_hand(&mut rests, pad), "poll {poll}");
        }
        // Another axis moving below the limit does not make the worn one count.
        assert!(!in_hand(&mut rests, PadState { left_y: 0.2, ..worn }));
        // A hand moves the same stick, and it falls back to where it rests.
        assert!(in_hand(&mut rests, PadState { right_y: 0.9, ..worn }));
        assert!(in_hand(&mut rests, worn), "the way back is movement");
        assert!(!in_hand(&mut rests, worn));
    }

    /// Noise wider than the play one way is taken for a move once, not at every poll.
    #[test]
    fn a_worn_stick_that_jitters_between_two_values_is_not_in_use() {
        for (low, high) in [(0.41, 0.47), (0.36, 0.45), (-0.47, -0.41)] {
            let mut rests = PadRests::default();
            let used = (0..1250_u16)
                .filter(|poll| {
                    let left_x = if poll % 2 == 0 { low } else { high };
                    in_hand(&mut rests, PadState { left_x, ..Default::default() })
                })
                .count();
            assert!(used <= 1, "{low} to {high}: in use at {used} polls");
            // A hand is still noticed from there.
            assert!(in_hand(&mut rests, PadState { left_x: 0.8, ..Default::default() }));
        }
    }

    #[test]
    fn a_deliberate_push_is_in_use_until_the_release() {
        let mut rests = PadRests::default();
        let stick = |left_y: f32| PadState { left_y, ..Default::default() };
        assert!(!in_hand(&mut rests, stick(0.0)));
        // One percent of the way a poll: each step is less than the noise limit.
        let first = (1..=100_u8).find(|&step| in_hand(&mut rests, stick(f32::from(step) / 100.0)));
        let first = f32::from(first.expect("a slow push counts")) / 100.0;
        assert!(first <= AXIS_OFF_REST + 2.0 * AXIS_MOVE, "{first}");
        // Held still past half way it stays in use, either way.
        for value in [0.6, 1.0, -0.6, -1.0] {
            for _ in 0..200 {
                assert!(in_hand(&mut rests, stick(value)), "{value}");
            }
        }
        assert!(!in_hand(&mut rests, stick(0.0)), "let go");
        assert!(!in_hand(&mut rests, stick(0.02)));
    }

    #[test]
    fn triggers_and_buttons_are_in_use_while_down() {
        let mut rests = PadRests::default();
        let idle = PadState::default();
        assert!(!in_hand(&mut rests, idle));
        for down in [
            PadState { left_trigger: 1.0, ..idle },
            PadState { right_trigger: 0.55, ..idle },
            PadState { buttons: A, ..idle },
            // Beside a stick that rests off centre too.
            PadState { buttons: B, right_x: 0.3, ..idle },
        ] {
            for _ in 0..200 {
                assert!(in_hand(&mut rests, down), "{down:?}");
            }
            assert!(!in_hand(&mut rests, idle), "let go of {down:?}");
        }
        // A light pull counts as it is made.
        assert!(in_hand(&mut rests, PadState { right_trigger: 0.35, ..idle }));
    }

    /// A pad already in use at its first reading counts; one that only rests off
    /// centre does not, also after another pad was in its slot.
    #[test]
    fn the_first_reading_of_a_pad_is_its_rest() {
        let mut rests = PadRests::default();
        let worn = PadState { right_x: 0.4, ..Default::default() };
        assert!(!in_hand(&mut rests, worn));
        rests.gone(0);
        assert!(!in_hand(&mut rests, PadState { right_x: -0.4, ..worn }));
        rests.gone(0);
        assert!(in_hand(&mut rests, PadState { left_y: 1.0, ..worn }));
        assert!(!rests.in_hand(1, &worn), "each slot has its own");
    }

    /// A worn stick must not steal the active input device (and with it the
    /// prompts and mouse priority) from the keyboard and mouse at every poll.
    #[test]
    fn a_worn_stick_does_not_steal_last_input_from_keyboard_and_mouse() {
        let _guard = mouse::test_lock();
        note_input(LastInput::KeyboardMouse);
        let mut packets = Packets::default();
        for poll in 0..100_u32 {
            let noise = f32::from((poll % 5) as u8) * 0.01 - 0.02;
            let worn = PadState { left_x: 0.4 + noise, ..Default::default() };
            packets.read(0, poll, 0, &worn);
            assert_eq!(last_input(), Some(LastInput::KeyboardMouse), "poll {poll}");
        }
        let pushed = PadState { left_x: 0.9, ..Default::default() };
        packets.read(0, 100, 0, &pushed);
        assert_eq!(last_input(), Some(LastInput::Pad));
    }
}

/// One key held down: scan code (0xE0xx when extended), character, key.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct KeyState {
    scan_code: u32,
    code_point: u32,
    virtual_key: u8,
    dead_key: bool,
}

const _: () = assert!(size_of::<KeyState>() == 12 && size_of::<PadState>() == 28);

/// The host's input.
trait Source: Send {
    /// The pad in host slot `slot`, `None` when the slot is empty.
    fn pad(&mut self, slot: usize) -> Option<PadState>;
    /// Steam Input families in the slots just read. XInput has no such metadata.
    fn steam_pads(&self) -> [Option<playstation::Sony>; PADS] {
        [None; PADS]
    }
    /// The ids of the pads in the slots just read, by which one is known again on
    /// another slot; [`idle_pad::OF_THE_SLOT`] for one that never changes it.
    fn owners(&self) -> [u64; PADS] {
        [idle_pad::OF_THE_SLOT; PADS]
    }
    /// Keys held down; none while the title's window lacks focus.
    fn keys(&mut self) -> Vec<KeyState>;
    /// What sets a pad's motor speeds on the host (slot; low frequency,
    /// left; high frequency, right). Apart from the source: the host's call
    /// can block, and must not hold up the readings.
    fn rumbler(&self) -> Rumbler;
}

type Rumbler = Box<dyn FnMut(usize, u16, u16) + Send>;

fn fallback(keys: &[KeyState]) -> PadState {
    match mouse::mnk_backend() {
        mouse::MnkBackend::FoxHound | mouse::MnkBackend::Mapper => fox_input::sample(keys),
        mouse::MnkBackend::Standard => mouse::mnk_pad(keys),
        mouse::MnkBackend::Off => fixed_fallback(keys),
    }
}

fn fixed_fallback(keys: &[KeyState]) -> PadState {
    // The letters by their place on the keyboard in use, as a preset's.
    let on = |vk: u8| {
        let vk = key_places::stand_in(vk);
        if keys.iter().any(|k| k.virtual_key == vk) {
            1.0
        } else {
            0.0
        }
    };
    PadState {
        buttons: FALLBACK_BUTTONS
            .iter()
            .filter(|(vk, _)| on(*vk) != 0.0)
            .fold(0, |all, (_, bit)| all | bit),
        left_trigger: on(b'Z'),
        right_trigger: on(b'C'),
        left_x: on(b'D') - on(b'A'),
        left_y: on(b'W') - on(b'S'),
        right_x: on(b'L') - on(b'J'),
        right_y: on(b'I') - on(b'K'),
    }
}

/// The keys the button prompts show while nothing else binds any
/// (`XIAOHU_MNK=0`): those of [`fixed_fallback`], the letters by their place.
/// For `xiaohu_game::prompts::use_bound_keys`.
pub fn stand_in_prompt_keys(_revision: u64) -> Vec<(xiaohu_core::pad::PadControl, Vec<xiaohu_game::prompts::PromptKey>)> {
    use xiaohu_core::pad::{PadControl, fallback_key};
    use xiaohu_game::prompts::PromptKey;
    PadControl::ALL
        .iter()
        .map(|&control| (control, vec![PromptKey::Virtual(key_places::stand_in(fallback_key(control)))]))
        .collect()
}

/// Looks the keyboard's layout up for [`stand_in_prompt_keys`]: nobody else does
/// with `XIAOHU_MNK=0` before the window first comes to the front.
pub fn stand_in_prompts_begin() {
    let _ = key_places::look_up();
}

/// Another number once the keyboard's layout has other letters at the places
/// of [`stand_in_prompt_keys`].
pub fn stand_in_prompt_revision() -> u64 {
    use xiaohu_core::pad::{PadControl, fallback_key};
    PadControl::ALL
        .iter()
        .fold(0u64, |all, &control| all.wrapping_mul(31).wrapping_add(u64::from(key_places::stand_in(fallback_key(control)))))
}

/// Two pads merged as one: buttons ORed, each trigger and stick axis taking
/// whichever side is pushed further from rest (max-abs).
fn merged(a: PadState, b: PadState) -> PadState {
    let further = |x: f32, y: f32| if y.abs() > x.abs() { y } else { x };
    PadState {
        buttons: a.buttons | b.buttons,
        left_trigger: further(a.left_trigger, b.left_trigger),
        right_trigger: further(a.right_trigger, b.right_trigger),
        left_x: further(a.left_x, b.left_x),
        left_y: further(a.left_y, b.left_y),
        right_x: further(a.right_x, b.right_x),
        right_y: further(a.right_y, b.right_y),
    }
}

/// The performance panel's key, F9 (`xiaohu_gpu::overlay::perf`): each
/// press shows or hides the panel. The title is not given the key.
fn perf_key(mut keys: Vec<KeyState>) -> Vec<KeyState> {
    const F9: u8 = 0x78;
    static HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let held = keys.iter().any(|k| k.virtual_key == F9);
    if HELD.swap(held, Ordering::Relaxed) != held && held {
        xiaohu_gpu::overlay::perf::toggle();
    }
    keys.retain(|k| k.virtual_key != F9);
    keys
}

/// The diagnostics keys: F7 (frame capture), F8 (pass recorder).
#[cfg(any(test, feature = "diagnostics"))]
const RECORD_KEYS: [u8; 2] = [0x76, 0x77];

/// The keys left once the diagnostics keys in use (`taken`, in the order
/// of [`RECORD_KEYS`]) are taken out.
#[cfg(any(test, feature = "diagnostics"))]
fn without_record_keys(mut keys: Vec<KeyState>, taken: [bool; 2]) -> Vec<KeyState> {
    keys.retain(|k| !RECORD_KEYS.iter().zip(taken).any(|(&key, taken)| taken && k.virtual_key == key));
    keys
}

/// Which diagnostics keys are in use, in the order of [`RECORD_KEYS`]:
/// F7 while frames are captured, F8 while the pass recorder is on.
#[cfg(any(test, feature = "diagnostics"))]
fn record_keys_taken() -> [bool; 2] {
    #[cfg(feature = "diagnostics")]
    let recorder = xiaohu_gpu::passrec::on();
    #[cfg(not(feature = "diagnostics"))]
    let recorder = false;
    [xiaohu_gpu::capture::on(), recorder]
}

/// Diagnostics: F7, while frames are captured (`XIAOHU_CAPTURE`,
/// `xiaohu_gpu::capture::on`), captures the next frame with its targets
/// (`xiaohu_gpu::capture::key`); F8, while the pass recorder is on
/// (`xiaohu_gpu::passrec`), starts or stops its continuous recording. The
/// title and the settings menu are not given a key taken here; a key not
/// in use stays theirs (F7 also switches the first-person view).
#[cfg(feature = "diagnostics")]
fn record_keys(keys: Vec<KeyState>) -> Vec<KeyState> {
    static HELD: [std::sync::atomic::AtomicBool; 2] = [const { std::sync::atomic::AtomicBool::new(false) }; 2];
    let taken = record_keys_taken();
    for (i, key) in RECORD_KEYS.into_iter().enumerate() {
        if !taken[i] {
            continue;
        }
        let held = keys.iter().any(|k| k.virtual_key == key);
        if HELD[i].swap(held, Ordering::Relaxed) != held && held {
            if i == 0 {
                xiaohu_gpu::capture::key();
            } else {
                xiaohu_gpu::passrec::key();
            }
        }
    }
    without_record_keys(keys, taken)
}

/// Extracts the settings-menu action bitmask, digital gamepad button bitmask
/// (excluding analog stick/trigger axes), and raw keyboard virtual keys for
/// a single poll.
fn menu_poll_state(pads: &[Option<PadState>; PADS], keys: &[KeyState]) -> (u32, u32, Vec<u8>) {
    use crate::settings as menu;
    // Virtual keys: F1, F10, F7, F3, the arrows, Enter, Escape, Page Up, Page Down
    // (Tab is handled below so Shift+Tab goes to PREV_PAGE and Tab to NEXT_PAGE).
    const KEYS: [(u8, u32); 12] = [
        (0x70, menu::TOGGLE),
        (0x79, menu::TOGGLE),
        (0x76, menu::FIRST_PERSON),
        (0x72, menu::AUTOSAVE),
        (0x26, menu::UP),
        (0x28, menu::DOWN),
        (0x25, menu::LEFT),
        (0x27, menu::RIGHT),
        (0x0D, menu::CONFIRM),
        (0x1B, menu::BACK),
        (0x21, menu::PREV_PAGE),
        (0x22, menu::NEXT_PAGE),
    ];
    const BUTTONS: [(u32, u32); 8] = [
        (UP, menu::UP),
        (DOWN, menu::DOWN),
        (LEFT, menu::LEFT),
        (RIGHT, menu::RIGHT),
        (A, menu::CONFIRM),
        (B, menu::BACK),
        (LEFT_SHOULDER, menu::PREV_PAGE),
        (RIGHT_SHOULDER, menu::NEXT_PAGE),
    ];
    let mut held = KEYS
        .iter()
        .filter(|(vk, _)| keys.iter().any(|k| k.virtual_key == *vk))
        .filter(|(_, action)| !matches!(*action, menu::FIRST_PERSON | menu::AUTOSAVE) || !hook_keys::theirs())
        .fold(0, |all, (_, action)| all | action);
    if keys.iter().any(|k| k.virtual_key == 0x09) {
        let shift = keys
            .iter()
            .any(|k| matches!(k.virtual_key, 0x10 | 0xA0 | 0xA1));
        held |= if shift { menu::PREV_PAGE } else { menu::NEXT_PAGE };
    }
    for pad in pads.iter().flatten() {
        // Controller toggle for the settings menu:
        // View + Menu (Back+Start / Create+Options) or LB + RB + View.
        const CHORD_VIEW_MENU: u32 = VIEW | MENU;
        const CHORD_BUMPERS_VIEW: u32 = LEFT_SHOULDER | RIGHT_SHOULDER | VIEW;
        if (pad.buttons & CHORD_VIEW_MENU) == CHORD_VIEW_MENU
            || (pad.buttons & CHORD_BUMPERS_VIEW) == CHORD_BUMPERS_VIEW
        {
            held |= menu::TOGGLE;
        }
        held |= BUTTONS.iter().filter(|(bit, _)| pad.buttons & bit != 0).fold(0, |all, (_, action)| all | action);
        // The left stick as a d-pad.
        for (on, action) in [(pad.left_y > 0.5, menu::UP), (pad.left_y < -0.5, menu::DOWN), (pad.left_x < -0.5, menu::LEFT), (pad.left_x > 0.5, menu::RIGHT)] {
            if on {
                held |= action;
            }
        }
    }
    let raw_vks: Vec<u8> = keys.iter().map(|k| k.virtual_key).collect();
    let pad_buttons = pads.iter().flatten().fold(0u32, |all, p| all | p.buttons);
    (held, pad_buttons, raw_vks)
}

/// Applies the settings menu's [`crate::settings::InputTake`] to a poll's pads
/// and keys: while the menu is open (`All`), the title gets pads at rest and no
/// keys; during post-close swallow (`Swallow`), only the still-held closing menu
/// keys/buttons are stripped so movement, camera, triggers, mouse, and all other
/// inputs reach the title immediately.
fn apply_menu_take(
    mut pads: [Option<PadState>; PADS],
    mut keys: Vec<KeyState>,
    take: &crate::settings::InputTake,
) -> ([Option<PadState>; PADS], Vec<KeyState>) {
    match take {
        crate::settings::InputTake::All => {
            (pads.map(|p| p.map(|_| PadState::default())), Vec::new())
        }
        crate::settings::InputTake::Swallow(mask) => {
            if mask.pad_buttons != 0 {
                for pad in pads.iter_mut().flatten() {
                    pad.buttons &= !mask.pad_buttons;
                }
            }
            if !mask.vks.is_empty() {
                keys.retain(|k| !mask.swallows_vk(k.virtual_key));
            }
            (pads, keys)
        }
        crate::settings::InputTake::None => (pads, keys),
    }
}

/// The settings menu's share of a poll (`crate::settings`): the actions
/// held on the host's pads and keyboard. While the menu is open the title gets
/// pads at rest and no keys; after closing, only the menu's own still-held
/// keys/buttons are stripped.
fn menu_input(
    pads: [Option<PadState>; PADS],
    keys: Vec<KeyState>,
    extra_actions: u32,
) -> ([Option<PadState>; PADS], Vec<KeyState>) {
    use crate::settings as menu;
    let (held, pad_buttons, raw_vks) = menu_poll_state(&pads, &keys);
    let take = menu::input_take(held | extra_actions, pad_buttons, &raw_vks);
    // The mouse wheel turned over the open menu since the last poll: it
    // scrolls the menu (and never reaches the title while the menu is open).
    menu::wheel(mouse::take_menu_wheel_steps());
    // And what it pressed and dragged there: a row's slider.
    if let Some(did) = mouse::take_menu_pointer() {
        menu::pointer(did);
    }
    match &take {
        menu::InputTake::All => mouse::clear_key_latch(),
        menu::InputTake::Swallow(mask) => mouse::clear_latched_vks(&mask.vks),
        menu::InputTake::None => {}
    }
    apply_menu_take(pads, keys, &take)
}

#[cfg(test)]
#[test]
fn menu_poll_state_boundary_between_analog_drift_and_digital_close_button() {
    use crate::settings as menu;
    use std::time::{Duration, Instant};

    let t0 = Instant::now();
    let t1 = t0 + Duration::from_millis(20);

    // Analog drift above the old 0.25 PadState::pressed() threshold (and up to
    // the 0.5 stick-to-direction boundary) must not hold title input after the
    // digital close button releases, while the held digital close button itself
    // remains swallowed until release.
    let drifting_close = PadState {
        buttons: B,
        left_x: 0.35,
        right_y: -0.35,
        left_trigger: 0.35,
        ..Default::default()
    };
    assert!(drifting_close.pressed());
    let pads_closing = [Some(drifting_close), None, None, None];
    let (held_close, btns_close, vks_close) = menu_poll_state(&pads_closing, &[]);
    assert_eq!(held_close, menu::BACK);
    assert_eq!(btns_close, B);
    let sw = menu::Swallow::start(held_close, btns_close, &vks_close, t0);
    // Digital close button still held: stays swallowed.
    assert!(sw.active(held_close, btns_close, &vks_close, t1));

    // Release B while keeping analog drift above 0.25: PadState::pressed() is
    // still true, but menu_poll_state emits no action or digital button, so
    // swallow ends immediately.
    let drifting_idle = PadState {
        buttons: 0,
        ..drifting_close
    };
    assert!(drifting_idle.pressed());
    let (held_drift, btns_drift, vks_drift) = menu_poll_state(&[Some(drifting_idle), None, None, None], &[]);
    assert_eq!((held_drift, btns_drift), (0, 0));
    assert!(!sw.active(held_drift, btns_drift, &vks_drift, t1));

    // Exact 0.5 boundary still emits no direction; above 0.5 maps to RIGHT
    // without setting pad_buttons, and does not keep a B-close swallow active.
    let at_half = PadState { left_x: 0.5, ..Default::default() };
    assert!(at_half.pressed());
    assert_eq!(menu_poll_state(&[Some(at_half), None, None, None], &[]).0, 0);

    let past_half = PadState { left_x: 0.55, ..Default::default() };
    let (held_past, btns_past, vks_past) = menu_poll_state(&[Some(past_half), None, None, None], &[]);
    assert_eq!((held_past, btns_past), (menu::RIGHT, 0));
    assert!(!sw.active(held_past, btns_past, &vks_past, t1));

    // The same stick direction on both sides of closing the menu must not
    // extend the block once the digital closer releases.
    let held_left = PadState { left_x: -0.55, ..Default::default() };
    let pads_left = [Some(held_left), None, None, None];
    let (left, buttons, keys) = menu_poll_state(&pads_left, &[]);
    assert_eq!((left, buttons), (menu::LEFT, 0));
    let closing = PadState { buttons: B, ..held_left };
    let (h, b, v) = menu_poll_state(&[Some(closing), None, None, None], &[]);
    let sw_deflected = menu::Swallow::start(h, b, &v, t0);
    assert!(sw_deflected.active(h, b, &v, t1));
    assert!(!sw_deflected.active(left, buttons, &keys, t1));

    // A real D-pad or keyboard Left still blocks until it releases, even
    // when the stick keeps producing that same menu action.
    let dpad = menu::Swallow::start(menu::LEFT, LEFT, &[], t0);
    assert!(dpad.active(left, LEFT, &[], t1));
    assert!(!dpad.active(left, 0, &[], t1));
    let arrow = menu::Swallow::start(menu::LEFT, 0, &[0x25], t0);
    assert!(arrow.active(left, 0, &[0x25], t1));
    assert!(!arrow.active(left, 0, &[], t1));

    // Controller close chord (View+Menu) with analog drift stays swallowed
    // across a slow (~1 s) hold while either chord button is held, then
    // releases despite ongoing drift (or at SWALLOW_MAX if held past the cap).
    let chord_close = PadState { buttons: VIEW | MENU, left_x: 0.35, ..Default::default() };
    let (ch, cb, cv) = menu_poll_state(&[Some(chord_close), None, None, None], &[]);
    assert_eq!((ch, cb), (menu::TOGGLE, VIEW | MENU));
    let sw_chord = menu::Swallow::start(ch, cb, &cv, t0);
    let at_1s = t0 + Duration::from_secs(1);
    assert!(sw_chord.active(ch, cb, &cv, at_1s));
    let view_only = PadState { buttons: VIEW, left_x: 0.35, ..Default::default() };
    let (vh, vb, vv) = menu_poll_state(&[Some(view_only), None, None, None], &[]);
    assert!(sw_chord.active(vh, vb, &vv, at_1s));
    let menu_only = PadState { buttons: MENU, left_x: 0.35, ..Default::default() };
    let (mh, mb, mv) = menu_poll_state(&[Some(menu_only), None, None, None], &[]);
    assert!(sw_chord.active(mh, mb, &mv, at_1s));
    assert!(!sw_chord.active(held_drift, btns_drift, &vks_drift, at_1s + Duration::from_millis(50)));
    assert!(!sw_chord.active(ch, cb, &cv, t0 + menu::SWALLOW_MAX));
}

#[cfg(test)]
#[test]
fn apply_menu_take_swallows_only_closing_inputs_leaving_movement_and_camera_live() {
    use crate::settings as menu;

    let key = |virtual_key| KeyState { virtual_key, ..Default::default() };
    let active_pad = PadState {
        buttons: MENU | VIEW | X | A,
        left_x: -0.75,
        left_y: 0.85,
        right_x: 0.6,
        right_y: -0.4,
        left_trigger: 0.5,
        right_trigger: 1.0,
    };
    let pads = [Some(active_pad), None, None, None];
    let keys = vec![key(0x1B), key(b'W'), key(b'D')];

    // While the menu is open (`All`), all pad axes/buttons and keys are cleared.
    let (all_pads, all_keys) = apply_menu_take(pads, keys.clone(), &menu::InputTake::All);
    assert_eq!(all_pads[0], Some(PadState::default()));
    assert!(all_keys.is_empty());

    // After closing (`Swallow`), only the still-held closing menu key (`Esc`) and
    // closing button (`MENU`) are stripped: walking (`W`/`D`), left stick movement,
    // right stick camera, triggers, and other buttons (`VIEW`, `X`, `A`) pass at once.
    let swallow = menu::InputTake::Swallow(menu::SwallowMask {
        pad_buttons: MENU,
        vks: vec![0x1B],
    });
    let (sw_pads, sw_keys) = apply_menu_take(pads, keys, &swallow);
    let out_pad = sw_pads[0].expect("pad stays connected");
    assert_eq!(out_pad.buttons, VIEW | X | A);
    assert_eq!(out_pad.left_x, active_pad.left_x);
    assert_eq!(out_pad.left_y, active_pad.left_y);
    assert_eq!(out_pad.right_x, active_pad.right_x);
    assert_eq!(out_pad.right_y, active_pad.right_y);
    assert_eq!(out_pad.left_trigger, active_pad.left_trigger);
    assert_eq!(out_pad.right_trigger, active_pad.right_trigger);
    assert_eq!(
        sw_keys.iter().map(|k| k.virtual_key).collect::<Vec<_>>(),
        vec![b'W', b'D']
    );
}

/// While the layer makes the title's pipelines the title gets pads at
/// rest and no keys (`xiaohu_gpu::pipeline::holding_input`): it stands at
/// its menu, and its world starts with a press made after the last
/// pipeline. The layer's own menu and keys are served before this. As much
/// goes for the time in which the player types a text ([`text_entry`]).
fn held_at_menu((pads, keys): ([Option<PadState>; PADS], Vec<KeyState>)) -> ([Option<PadState>; PADS], Vec<KeyState>) {
    if xiaohu_gpu::pipeline::holding_input() || text_entry::poll(&pads, &keys) {
        mouse::clear_key_latch();
        (pads.map(|p| p.map(|_| PadState::default())), Vec::new())
    } else {
        (pads, keys)
    }
}

#[cfg(test)]
#[test]
fn f7_switches_first_person_unless_frame_capture_is_on() {
    use crate::settings as menu;
    let key = |virtual_key| KeyState { virtual_key, ..Default::default() };
    let first_person = |keys: Vec<KeyState>| menu_poll_state(&[None; PADS], &keys).0 & menu::FIRST_PERSON;
    // No capture folder, recorder off: F7 and F8 are left alone, and F7
    // reaches the first-person switch.
    let kept = without_record_keys(vec![key(0x76), key(0x77), key(b'W')], [false, false]);
    assert_eq!(kept.iter().map(|k| k.virtual_key).collect::<Vec<_>>(), [0x76, 0x77, b'W']);
    assert_eq!(first_person(kept), menu::FIRST_PERSON);
    // Capturing: F7 is the capture key's alone.
    let kept = without_record_keys(vec![key(0x76), key(0x77), key(b'W')], [true, false]);
    assert_eq!(kept.iter().map(|k| k.virtual_key).collect::<Vec<_>>(), [0x77, b'W']);
    assert_eq!(first_person(kept), 0);
    // Recorder on: only F8 is taken.
    let kept = without_record_keys(vec![key(0x76), key(0x77)], [false, true]);
    assert_eq!(kept.iter().map(|k| k.virtual_key).collect::<Vec<_>>(), [0x76]);
    // What record_keys takes: F7 only with a capture folder, so with
    // XIAOHU_CAPTURE unset (as in CI) F7 reaches the first-person switch.
    let capturing = std::env::var_os("XIAOHU_CAPTURE").is_some();
    assert_eq!(record_keys_taken()[0], capturing);
    if !capturing {
        assert_eq!(first_person(without_record_keys(vec![key(0x76)], record_keys_taken())), menu::FIRST_PERSON);
    }
}
#[cfg(test)]
#[test]
fn f7_is_a_script_hook_mods_key_when_one_is_loaded() {
    use crate::settings as menu;
    let keys = [0x76, 0x70].map(|virtual_key| KeyState { virtual_key, ..Default::default() });
    let held = || menu_poll_state(&[None; PADS], &keys).0;
    assert_eq!(held(), menu::FIRST_PERSON | menu::TOGGLE);
    hook_keys::tests::THEIRS.set(Some(true));
    let with_a_mod = held();
    hook_keys::tests::THEIRS.set(None);
    assert_eq!(with_a_mod, menu::TOGGLE, "the menu's own key stays");
}
#[cfg(test)]
#[test]
fn f3_asks_for_an_autosave_and_is_a_script_hook_mods_key_too() {
    let held = || menu_poll_state(&[None; PADS], &[KeyState { virtual_key: 0x72, ..Default::default() }]).0;
    assert_eq!(held(), crate::settings::AUTOSAVE);
    hook_keys::tests::THEIRS.set(Some(true));
    let with_a_mod = held();
    hook_keys::tests::THEIRS.set(None);
    assert_eq!(with_a_mod, 0);
}
#[repr(C)]
struct Table<const N: usize>([*const (); N]);
// SAFETY: function addresses only.
unsafe impl<const N: usize> Sync for Table<N> {}

/// The input object; one per hub.
#[repr(C)]
pub struct Object {
    vtable: &'static Table<22>,
    hub: *const Hub,
}

#[repr(C)]
pub struct Device {
    vtable: &'static Table<21>,
    hub: *const Hub,
    index: usize,
    info: DeviceInfo,
}

/// What a device says about itself. The title reads `id` (+0x20); the rest
/// follows the public layout and is zero where we have nothing to say.
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)] // read by title code
struct DeviceInfo {
    size: u32,
    vendor: u16,
    product: u16,
    revision: u16,
    interface: u8,
    collection: u8,
    usage: [u16; 2],
    versions: [u16; 8],
    id: [u8; 32],
    root_id: [u8; 32],
    family: i32,
    capabilities: u32,
    supported_input: u32,
    rumble_motors: u32,
    /// Counts and optional detail pointers.
    rest: [u64; 26],
}

const _: () = assert!(std::mem::offset_of!(DeviceInfo, id) == 0x20);

fn kind(index: usize) -> u32 {
    if index == KEYBOARD {
        KEYBOARD_KIND
    } else {
        GAMEPAD_KIND
    }
}

impl Device {
    fn new(index: usize) -> Device {
        let mut id = [0; 32];
        id[..6].copy_from_slice(b"xiaohu");
        id[31] = index as u8 + 1;
        let info = DeviceInfo {
            size: size_of::<DeviceInfo>() as u32,
            id,
            root_id: id,
            supported_input: kind(index),
            // Low and high frequency (plus trigger motors for PlayStation adaptive triggers
            // or Xbox impulse triggers). Include `FALLBACK` so both `VICTORY_ONE_PAD=1` and
            // a pad taking over the stand-in's device forward rumble/triggers to host pads.
            rumble_motors: if index <= FALLBACK {
                if playstation::enabled()
                    || playstation::trace_enabled()
                    || crate::xbox_triggers::enabled()
                {
                    0xF
                } else {
                    0x3
                }
            } else {
                0
            },
            ..Default::default()
        };
        Device {
            vtable: &DEVICE,
            hub: std::ptr::null(),
            index,
            info,
        }
    }

    fn hub(&self) -> &'static Hub {
        // SAFETY: set by `Hub::new`; hubs are never freed.
        unsafe { &*self.hub }
    }
}

#[derive(PartialEq)]
enum Value {
    Pad(PadState),
    Keys(Vec<KeyState>),
}

#[repr(C)]
pub struct Reading {
    vtable: &'static Table<25>,
    refs: AtomicU32,
    device: *const Device,
    sequence: u64,
    timestamp: u64,
    value: Value,
}

impl Reading {
    fn kind(&self) -> u32 {
        match self.value {
            Value::Pad(_) => GAMEPAD_KIND,
            Value::Keys(_) => KEYBOARD_KIND,
        }
    }
}

/// A counted reference to a reading.
struct Ref(NonNull<Reading>);

impl Ref {
    fn new(reading: Reading) -> Ref {
        Ref(NonNull::from(Box::leak(Box::new(reading))))
    }

    /// Another reference, for the title.
    fn share(&self) -> *const Reading {
        reading_add_ref(self.0.as_ptr());
        self.0.as_ptr()
    }
}

impl Deref for Ref {
    type Target = Reading;
    fn deref(&self) -> &Reading {
        // SAFETY: we hold a reference, so it is alive.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for Ref {
    fn drop(&mut self) {
        reading_release(self.0.as_ptr());
    }
}

type DeviceCallback = extern "system" fn(u64, *mut c_void, *const Device, u64, u32, u32);

#[derive(Clone, Copy)]
struct Registration {
    token: u64,
    /// One device's address, or 0 for any.
    device: usize,
    kind: u32,
    status: u32,
    context: usize,
    callback: DeviceCallback,
}

impl Registration {
    fn matches(&self, devices: &[Device; DEVICES], index: usize) -> bool {
        kind(index) & self.kind != 0
            && (self.device == 0 || self.device == &devices[index] as *const Device as usize)
    }

    fn event(&self, device: usize, timestamp: u64, current: u32, previous: u32) -> Event {
        Event {
            registration: *self,
            device,
            timestamp,
            current,
            previous,
        }
    }
}

struct Event {
    registration: Registration,
    device: usize,
    timestamp: u64,
    current: u32,
    previous: u32,
}

#[derive(Default)]
struct Slot {
    connected: bool,
    sequence: u64,
    history: VecDeque<Ref>,
}

struct State {
    drop_pause: drop_pause::DropPause,
    takeover: takeover::Takeover,
    slots: [Slot; DEVICES],
    taps: [taps::Taps; FALLBACK + 1],
    /// Per host slot, its pad's short presses the title has not read yet.
    pad_taps: [taps::PadTaps; PADS],
    /// The last poll gated the pads, also for an on-demand refresh.
    pads_away: bool,
    callbacks: Vec<Registration>,
    /// Asynchronous enumerations, delivered by the next poll.
    pending: Vec<Event>,
    /// Device callbacks running now: token and thread.
    running: Vec<(u64, ThreadId)>,
    /// Last polled host pad states, reused by on-demand `GetCurrentReading` refresh.
    last_pads: [Option<PadState>; PADS],
    /// Keys the pads' buttons are bound to and held at the last poll
    /// ([`bindings`]). The host's keyboard knows nothing of them, so the
    /// on-demand refresh adds them; they are no use of the keyboard.
    bound_keys: Vec<KeyState>,
    /// Timestamp (microseconds) of the last `FALLBACK` sample.
    last_fallback_us: u64,
}

pub struct Hub {
    object: Object,
    devices: [Device; DEVICES],
    /// Apart from the state: XInput can be slow, and the title reads
    /// readings every frame.
    source: Mutex<Box<dyn Source>>,
    /// Sets motor speeds on the host; taken by the rumble thread alone.
    rumbler: Mutex<Rumbler>,
    /// The motor levels the title asked for last on each pad and the rumble
    /// thread has not set yet: [`RUMBLE_SET`], the low motor's level << 16,
    /// the high's.
    rumble: [AtomicU64; PADS],
    /// Per pad, what the title asked for and what the host was told
    /// ([`idle_pad`]); taken by the rumble thread alone.
    motors: Mutex<[idle_pad::Motors; PADS]>,
    /// Bitmask of the host slots whose pad had something pressed or held at
    /// the last poll, before any remapping.
    held_pads: AtomicU8,
    /// When each pad was last played with ([`idle_pad`]); the poll's alone.
    used_pads: Mutex<idle_pad::Used>,
    /// What that said at the last poll: the pads left lying, a bit each.
    lying_pads: AtomicU8,
    /// The pads rest: another window is in front ([`front_only`]).
    away: std::sync::atomic::AtomicBool,
    /// The poll's alone; used with `XIAOHU_PAD_FOCUS_ONLY`.
    front_only: Mutex<front_only::FrontOnly>,
    /// Until this time (of [`now`]) every motor is kept still ([`Hub::motors_off`]).
    motors_off_until: AtomicU64,
    /// By which of the rumble thread's looks they stand for good; `u64::MAX`
    /// while the process does not end.
    motors_off_by: AtomicU64,
    /// The rumble thread's looks so far.
    rumble_looks: AtomicU64,
    /// The vibration's strength in per cent the host was told last: the levels
    /// are set again when the player changes it.
    rumble_percent: AtomicU32,
    /// Bitmask of currently connected host pad slots (`0..PADS`), for routing
    /// `FALLBACK` rumble in `VICTORY_ONE_PAD=1` mode without locking `source`.
    connected_pads: AtomicU8,
    /// Whether the title sees one unified always-connected pad (`VICTORY_ONE_PAD=1`).
    one_pad: bool,
    state: Mutex<State>,
    /// A device callback returned.
    returned: Condvar,
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// SAFETY: the back pointers are set before the hub is shared and never
// change; what changes sits behind the mutex or is atomic.
unsafe impl Send for Hub {}
// SAFETY: as above.
unsafe impl Sync for Hub {}

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Microseconds, the clock of every timestamp we hand out.
fn now() -> u64 {
    START.elapsed().as_micros() as u64
}

/// `XIAOHU_GAMEINPUT_FAST` (or `VICTORY_GAMEINPUT_FAST`, default ON): O(1)
/// pointer-arithmetic `Hub::index`, single device-index lookup per
/// `current_reading`, and zero-heap-alloc / zero-`MapVirtualKeyW` fallback key
/// sampling in `current_reading`. Pure waste removal; bit-identical readings.
#[inline]
fn gameinput_fast() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let val = std::env::var("XIAOHU_GAMEINPUT_FAST")
            .or_else(|_| std::env::var("VICTORY_GAMEINPUT_FAST"))
            .ok();
        !matches!(
            val.as_deref().map(str::trim),
            Some("0" | "false" | "off" | "no" | "FALSE" | "OFF" | "NO")
        )
    })
}

#[inline]
fn device_index_fast(devices: &[Device; DEVICES], device: *const Device) -> Option<usize> {
    let base = devices.as_ptr() as usize;
    let ptr = device as usize;
    let stride = size_of::<Device>();
    let diff = ptr.wrapping_sub(base);
    if diff < DEVICES * stride && diff % stride == 0 {
        Some(diff / stride)
    } else {
        None
    }
}

/// `XIAOHU_INPUT_PRIORITY` (alias `VICTORY_INPUT_PRIORITY`, default off): the
/// threads the host's input comes through run above the title's.
fn input_priority() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::asked_either("XIAOHU_INPUT_PRIORITY", "VICTORY_INPUT_PRIORITY").unwrap_or(false);
        tracing::info!(on, "input: the threads that read it run above normal priority (XIAOHU_INPUT_PRIORITY)");
        on
    })
}

/// Called first by each thread the host's input comes through. The title's
/// threads are some 160 of normal priority, and on a full processor a poll
/// due every 4 ms has waited 15 to 20 ms for its turn.
fn input_thread() {
    if input_priority() && !run_above_normal() {
        tracing::warn!(error = %std::io::Error::last_os_error(), "input: a thread that reads it keeps its priority");
    }
}

/// Lifts the calling thread one step above normal. Not two: those are the
/// frame's own threads with `XIAOHU_CRITICAL_THREADS`.
fn run_above_normal() -> bool {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
    // SAFETY: the calling thread's own pseudo handle.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) != 0 }
}

impl Hub {
    fn new(source: Box<dyn Source>, one_pad: bool) -> &'static Hub {
        let hub = Box::into_raw(Box::new(Hub {
            object: Object {
                vtable: &INPUT,
                hub: std::ptr::null(),
            },
            devices: std::array::from_fn(Device::new),
            rumbler: Mutex::new(source.rumbler()),
            rumble: [const { AtomicU64::new(0) }; PADS],
            motors: Mutex::default(),
            held_pads: AtomicU8::new(0),
            used_pads: Mutex::default(),
            lying_pads: AtomicU8::new(0),
            away: std::sync::atomic::AtomicBool::new(false),
            front_only: Mutex::default(),
            motors_off_until: AtomicU64::new(0),
            motors_off_by: AtomicU64::new(u64::MAX),
            rumble_looks: AtomicU64::new(0),
            rumble_percent: AtomicU32::new(100),
            connected_pads: AtomicU8::new(0),
            one_pad,
            source: Mutex::new(source),
            state: Mutex::new(State {
                drop_pause: Default::default(),
                takeover: Default::default(),
                slots: Default::default(),
                taps: Default::default(),
                pad_taps: Default::default(),
                pads_away: false,
                callbacks: Vec::new(),
                pending: Vec::new(),
                running: Vec::new(),
                last_pads: [None; PADS],
                bound_keys: Vec::new(),
                last_fallback_us: 0,
            }),
            returned: Condvar::new(),
        }));
        // SAFETY: just allocated and never freed; nothing else sees it yet.
        unsafe {
            (*hub).object.hub = hub;
            for device in &mut (*hub).devices {
                device.hub = hub;
            }
            &*hub
        }
    }

    /// A hub over the host's input, polled from now on.
    fn start(source: Box<dyn Source>) -> &'static Hub {
        let hub = Hub::new(source, one_pad());
        let _ = STARTED.set(hub);
        xiaohu_gpu::on_every_report(stats::report);
        xiaohu_gpu::queue::on_present(stats::presented);
        hub.poll();
        let interval = poll_interval_for(fast_input());
        std::thread::spawn(move || {
            xiaohu_tracy::thread_name("gameinput: poll");
            super::placement::title_thread();
            input_thread();
            loop {
                std::thread::sleep(interval);
                hub.poll();
            }
        });
        std::thread::spawn(move || {
            xiaohu_tracy::thread_name("gameinput: rumble");
            let few = xiaohu_core::few_cores::few(xiaohu_core::few_cores::Group::Quiet).is_some();
            let mut told = false;
            loop {
                let interval = rumble_interval(few, hub.connected_pads.load(Ordering::Relaxed));
                if interval == NO_PAD_POLL && !told {
                    told = true;
                    tracing::info!(
                        "input: no pad, the rumble thread looks ten times a second (XIAOHU_FEW_CORES_QUIET; said once)"
                    );
                }
                std::thread::sleep(interval);
                hub.rumble_look();
            }
        });
        hub
    }

    /// One look of the rumble thread.
    fn rumble_look(&self) {
        let still = now() < self.motors_off_until.load(Ordering::SeqCst) || self.away.load(Ordering::Relaxed);
        self.rumble(if still {
            idle_pad::ALL
        } else {
            idle_pad::now(self.held_pads.load(Ordering::Relaxed), self.lying_pads.load(Ordering::Relaxed))
        });
        self.rumble_looks.fetch_add(1, Ordering::SeqCst);
    }

    /// Has the rumble thread stop every motor and keep it still until `until`
    /// (of [`now`]), and waits for that, `most` at the longest. The thread does
    /// it, not the caller: a speed it is just setting could land after a stop
    /// from here, and the host's call may block, which a crash must not wait
    /// for. Returns whether it was done in time.
    fn motors_off(&self, until: u64, most: Duration) -> bool {
        self.motors_off_until.fetch_max(until, Ordering::SeqCst);
        if self.connected_pads.load(Ordering::Relaxed) == 0 {
            return true;
        }
        // The look under way may not know yet, the next one stops them, and one
        // more leaves SDL's own thread, which takes the speeds from there, its time.
        let mut by = self.rumble_looks.load(Ordering::SeqCst) + 3;
        if until == u64::MAX {
            // An end of the process passes here more than once, on several
            // threads at a time too: whoever comes later waits for the same look,
            // and not at all once that is done.
            by = by.min(self.motors_off_by.fetch_min(by, Ordering::SeqCst));
        }
        let deadline = Instant::now() + most;
        while self.rumble_looks.load(Ordering::SeqCst) < by {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }

    /// Sets on the host the motor levels the title asked for since the last
    /// time, the newest per pad, at the strength the player chose. The pads of
    /// `idle` (a bit each) are kept still ([`idle_pad`]).
    fn rumble(&self, idle: u8) {
        self.rumble_at(feel::vibration(), idle);
    }

    fn rumble_at(&self, percent: u32, idle: u8) {
        let changed = self.rumble_percent.swap(percent, Ordering::Relaxed) != percent;
        let mut motors = lock(&self.motors);
        for (slot, (wanted, motors)) in self.rumble.iter().zip(motors.iter_mut()).enumerate() {
            let wanted = wanted.swap(0, Ordering::Relaxed);
            let call = (wanted & RUMBLE_SET != 0).then_some(((wanted >> 16) as u16, wanted as u16));
            let again = motors.next(call, idle & (1 << slot) != 0).or_else(|| motors.running().filter(|_| changed));
            if let Some((low, high)) = again {
                (lock(&self.rumbler))(slot, feel::motor(low, percent), feel::motor(high, percent));
            }
        }
    }

    /// Stops the motors of the pads that came to the slots of `came` (a bit
    /// each), unless the title asked for speeds since: the title's stop is
    /// dropped while a slot has no pad ([`set_rumble`]), so one that was gone
    /// for a moment only would go on as it was.
    fn start_still(&self, came: u8) {
        for (slot, wanted) in self.rumble.iter().enumerate() {
            if came & (1 << slot) != 0 {
                let _ = wanted.compare_exchange(0, RUMBLE_SET, Ordering::Relaxed, Ordering::Relaxed);
            }
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Reads the host once; device callbacks run on the calling thread.
    fn poll(&self) {
        stats::poll_begins();
        let (pads, owners, keys) = {
            let asked = Instant::now();
            let mut source = lock(&self.source);
            let wait = asked.elapsed();
            let mut pads: [_; PADS] = std::array::from_fn(|slot| source.pad(slot));
            // Before anything looks at the buttons, the trainer's page too.
            if front_only::on() {
                let front = host::focused();
                lock(&self.front_only).poll(&mut pads, front);
                self.away.store(!front, Ordering::Relaxed);
            }
            // `XIAOHU_TRAINER=1`: publish host pad buttons to Z-ROX's shared page and hold menu buttons while open.
            let all_buttons = pads.iter().flatten().fold(0u32, |b, p| b | p.buttons) & !bindings::PRIVATE_BITS;
            let held_by_trainer = menu_share::exchange(all_buttons);
            if held_by_trainer != 0 {
                for pad in pads.iter_mut().flatten() {
                    pad.buttons &= !held_by_trainer;
                }
            }
            let typed = Instant::now();
            let keys = source.keys();
            stats::poll_host(wait, typed.elapsed());
            (pads, source.owners(), keys)
        };
        let (mut pads, mut keys) = (pads, keys);
        let mask = pads
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.is_some().then_some(1u8 << i))
            .fold(0u8, |a, b| a | b);
        let came = mask & !self.connected_pads.swap(mask, Ordering::Relaxed);
        let mut used = lock(&self.used_pads);
        // A pad hidden by the focus filter has no real rest sample yet.
        let held = if self.away.load(Ordering::Relaxed) { 0 } else { used.held(&pads, owners) };
        self.held_pads.store(held, Ordering::Relaxed);
        // Without `one_pad` the title sets each pad's motors for itself.
        let lying = if self.one_pad { used.poll(&pads, owners, now()) } else { 0 };
        drop(used);
        self.lying_pads.store(lying, Ordering::Relaxed);
        self.start_still(came);
        let from_host = keys.len();
        let pad_menu_actions = if bindings::enabled() {
            // The pad's own buttons for the menu, and until the one that
            // closed it is let go.
            let own_buttons = crate::settings::is_open() || crate::settings::swallows_pad();
            let outcome = bindings::apply(&mut pads, &mut keys, own_buttons);
            if outcome.toggle_perf_panel {
                xiaohu_gpu::overlay::perf::toggle();
            }
            outcome.menu_actions
        } else {
            bindings::pass(&mut pads, crate::settings::is_open());
            0
        };
        // `apply` adds only keys the keyboard does not hold itself.
        let bound: Vec<u8> = keys[from_host..].iter().map(|k| k.virtual_key).collect();
        #[cfg(feature = "diagnostics")]
        let keys = record_keys(keys);
        let (mut pads, keys) = held_at_menu(menu_input(pads, perf_key(keys), pad_menu_actions));
        // Our own menu has read the sticks as they are.
        feel::shape(&mut pads);
        if playstation::enabled() || playstation::trace_enabled() {
            let (lt, rt) = pads
                .iter()
                .flatten()
                .fold((0.0f32, 0.0f32), |(lt, rt), p| {
                    (lt.max(p.left_trigger), rt.max(p.right_trigger))
                });
            playstation::note_poll_context(
                lt,
                rt,
                host::focused(),
                crate::settings::is_open() || xiaohu_gpu::pipeline::holding_input(),
            );
        }
        if crate::xbox_triggers::enabled() {
            crate::xbox_triggers::note_context(
                host::focused(),
                crate::settings::is_open() || xiaohu_gpu::pipeline::holding_input(),
            );
        }
        // Those the menu and the window for a text have left.
        let bound_keys = keys.iter().copied().filter(|k| bound.contains(&k.virtual_key)).collect();
        let events = {
            let mut state = self.state();
            state.bound_keys = bound_keys;
            state.pads_away = self.away.load(Ordering::Relaxed);
            state.poll(&self.devices, self.one_pad, pads, keys)
        };
        stats::polled();
        self.deliver(events);
    }

    /// Runs callbacks, never under our lock: they call back into us. One
    /// unregistered since the event was taken does not run, and
    /// `UnregisterCallback` waits for one that runs.
    fn deliver(&self, events: Vec<Event>) {
        let me = std::thread::current().id();
        for e in events {
            let r = e.registration;
            {
                let mut state = self.state();
                if !state.callbacks.iter().any(|c| c.token == r.token) {
                    continue;
                }
                state.running.push((r.token, me));
            }
            (r.callback)(
                r.token,
                r.context as *mut c_void,
                &self.devices[e.device],
                e.timestamp,
                e.current,
                e.previous,
            );
            let mut state = self.state();
            if let Some(i) = state.running.iter().position(|&x| x == (r.token, me)) {
                state.running.swap_remove(i);
            }
            self.returned.notify_all();
        }
    }

    #[inline]
    fn index(&self, device: *const Device) -> Option<usize> {
        if gameinput_fast() {
            return device_index_fast(&self.devices, device);
        }
        self.devices.iter().position(|d| std::ptr::eq(d, device))
    }
}

impl State {
    fn poll(
        &mut self,
        devices: &[Device; DEVICES],
        one_pad: bool,
        pads: [Option<PadState>; PADS],
        keys: Vec<KeyState>,
    ) -> Vec<Event> {
        let now = now();
        let mut events = std::mem::take(&mut self.pending);
        #[cfg(windows)]
        mouse::retake_after_release();
        note_pad_right_stick(&pads);
        self.last_pads = pads;
        self.last_fallback_us = now;

        let blocked = crate::settings::is_open() || xiaohu_gpu::pipeline::holding_input();
        // The mouse is read below, not taken from `keys`: a click on the
        // window for a text is not the title's either.
        let muted = blocked || text_entry::takes_input();
        if muted {
            mouse::clear_motion();
        } else if keys.len() > self.bound_keys.len() {
            mouse::note_kbm_activity();
        }
        let any_pad = pads.iter().any(Option::is_some);
        // While the pad in use is gone, no stand-in: the title shows its own
        // "controller disconnected" screen.
        let held_back = self.drop_pause.poll(drop_pause::Seen {
            any_pad,
            last: last_input(),
            blocked,
        });
        let pads = self.with_pad_taps(pads, !muted && !held_back, now);
        // Until a host pad has pressed something: with a pad in the user's
        // hands the keyboard is a keyboard â€” unless M&K is explicitly enabled
        // (`VICTORY_MNK=1|foxhound|mapper` / `XIAOHU_CONTROLS=mnk`).
        let typed = if muted || (!mouse::mnk_enabled() && HOST_PAD_USED.load(Ordering::Relaxed)) {
            PadState::default()
        } else {
            fallback(&keys)
        };
        // Block raw keyboard pass-through when the M&K virtual pad is active so
        // the title never double-processes raw keyboard input alongside the pad.
        let title_keys = if mouse::mnk_enabled() {
            Vec::new()
        } else {
            keys
        };
        let capture = !muted
            && mouse::mnk_enabled()
            && (mouse::mouse_captured() || mouse::foreground_is_ours());
        if one_pad {
            let typed_tapped = self.taps[FALLBACK].poll(typed, capture && !held_back, now);
            for slot in 0..PADS {
                let _ = self.taps[slot].poll(PadState::default(), false, now);
                self.update(devices, slot, None, now, &mut events);
            }
            let fallback = (!held_back).then(|| {
                let pad = pads.into_iter().flatten().fold(typed_tapped, merged);
                Value::Pad(pad)
            });
            self.update(devices, FALLBACK, fallback, now, &mut events);
            self.update(devices, KEYBOARD, Some(Value::Keys(title_keys)), now, &mut events);
            return events;
        }
        // A pad that connected beside the stand-in is on its device, so the
        // device the title took as its gamepad stays.
        let own = std::array::from_fn(|slot| self.slots[slot].connected);
        let mut pads = pads;
        let taken_over = self.takeover.poll(&mut pads, own, self.slots[FALLBACK].connected);
        for (slot, pad) in pads.into_iter().enumerate() {
            let tapped = self.taps[slot].poll(typed, capture && pad.is_some(), now);
            let pad = pad.map(|p| merged(p, tapped));
            self.update(devices, slot, pad.map(Value::Pad), now, &mut events);
        }
        let fb_active = taken_over.is_some() || (!any_pad && !held_back);
        let fb_tapped = self.taps[FALLBACK].poll(typed, capture && fb_active, now);
        let fallback = taken_over
            .map(|p| merged(p, fb_tapped))
            .or_else(|| (!any_pad && !held_back).then_some(fb_tapped));
        self.update(devices, FALLBACK, fallback.map(Value::Pad), now, &mut events);
        self.update(devices, KEYBOARD, Some(Value::Keys(title_keys)), now, &mut events);
        events
    }

    /// The host's pads with the short presses the title has not read yet
    /// ([`taps::PadTaps`]). `titles`: the pads' input is the title's.
    fn with_pad_taps(
        &mut self,
        mut pads: [Option<PadState>; PADS],
        titles: bool,
        now: u64,
    ) -> [Option<PadState>; PADS] {
        if taps::pads() {
            for (taps, pad) in self.pad_taps.iter_mut().zip(&mut pads) {
                let kept = taps.poll(pad.unwrap_or_default(), titles && !self.pads_away && pad.is_some(), now);
                if let Some(pad) = pad {
                    *pad = kept;
                }
            }
        }
        pads
    }

    /// The title has read `pad` on device `index`: the short presses in it are
    /// done with, on the host slots whose pads that device carries.
    fn taps_read(&mut self, one_pad: bool, index: usize, pad: PadState) {
        self.taps[index].read(pad);
        let slots = match index {
            FALLBACK if one_pad => 0..PADS,
            FALLBACK => self.takeover.slot().map_or(0..0, |slot| slot..slot + 1),
            slot => slot..slot + 1,
        };
        for taps in &mut self.pad_taps[slots] {
            taps.read(pad);
        }
    }

    /// On-demand `FALLBACK` pad refresh on `GetCurrentReading`: drains freshly
    /// arrived raw mouse/keyboard state without touching XInput, rate-limited by
    /// `FRESH_FALLBACK_MIN_US` so duplicate reads in one frame never double-drain.
    /// `sample_fb` gets the keys held by pad buttons ([`State::bound_keys`]).
    fn refresh_fallback_at(
        &mut self,
        devices: &[Device; DEVICES],
        one_pad: bool,
        ts: u64,
        sample_fb: impl FnOnce(&[KeyState]) -> PadState,
    ) -> bool {
        if !self.slots[FALLBACK].connected
            || ts.saturating_sub(self.last_fallback_us) < FRESH_FALLBACK_MIN_US
        {
            return false;
        }
        let capture =
            mouse::mnk_enabled() && (mouse::mouse_captured() || mouse::foreground_is_ours());
        let sampled = sample_fb(&self.bound_keys);
        let fb = self.taps[FALLBACK].poll(sampled, capture, ts);
        // The title's own call: the input is not the menu's, and no pad in use
        // is gone, or its device would not be connected.
        let pads = self.with_pad_taps(self.last_pads, true, ts);
        let pad = if one_pad {
            pads.into_iter().flatten().fold(fb, merged)
        } else if let Some(slot) = self.takeover.slot() {
            pads[slot].map_or(fb, |p| merged(p, fb))
        } else {
            fb
        };
        let mut ignored = Vec::new();
        self.update(devices, FALLBACK, Some(Value::Pad(pad)), ts, &mut ignored);
        self.last_fallback_us = ts;
        true
    }

    /// Records a device's state: a reading when it changed, callbacks when
    /// the device came or went.
    fn update(
        &mut self,
        devices: &[Device; DEVICES],
        index: usize,
        value: Option<Value>,
        now: u64,
        events: &mut Vec<Event>,
    ) {
        let slot = &mut self.slots[index];
        let was = slot.connected;
        slot.connected = value.is_some();
        if let Some(value) = value
            && (!was || slot.history.back().is_none_or(|r| r.value != value))
        {
            slot.sequence += 1;
            if let Value::Pad(pad) = &value {
                stats::changed(index, slot.sequence, now, pad);
            }
            if slot.history.len() == HISTORY {
                slot.history.pop_front();
            }
            slot.history.push_back(Ref::new(Reading {
                vtable: &READING,
                refs: AtomicU32::new(1),
                device: &devices[index],
                sequence: slot.sequence,
                timestamp: now,
                value,
            }));
        }
        if was != slot.connected {
            tracing::debug!(device = index, connected = !was, "input device: connection changed");
            let (current, previous) = if was {
                (0, STATUS_CONNECTED)
            } else {
                (STATUS_CONNECTED, 0)
            };
            events.extend(
                self.callbacks
                    .iter()
                    .filter(|r| r.matches(devices, index) && r.status & STATUS_CONNECTED != 0)
                    .map(|r| r.event(index, now, current, previous)),
            );
        }
    }
}

/// The host's input: pads from SDL when it starts (wrapped with PlayStation
/// HID routing only when `XIAOHU_DUALSENSE_HID_WITH_SDL=1`), else from XInput
/// and, unless `XIAOHU_DUALSENSE=0`, PlayStation pads over HID; the keyboard
/// either way.
fn host() -> Box<dyn Source> {
    match sdl::start() {
        Ok(sdl) => {
            if playstation::hid_with_sdl_enabled() {
                tracing::info!(
                    "host pads: XIAOHU_DUALSENSE_HID_WITH_SDL=1 — PlayStation HID owns DualSense/DS4 alongside SDL"
                );
                Box::new(PlayStationSource::new(sdl))
            } else {
                if playstation::enabled() {
                    tracing::info!(
                        "host pads: SDL3.dll reads the DualSense and cannot set its adaptive triggers: take the DLL away, or set XIAOHU_DUALSENSE_HID_WITH_SDL=1 (not beside DS4Windows: each press would count twice)"
                    );
                }
                sdl
            }
        }
        Err(why) => {
            let hid = playstation::mode() != playstation::Mode::Off;
            tracing::info!("{}", no_sdl_note(hid, &why));
            Box::new(host::Host::default())
        }
    }
}

/// Routes `slot` to HID pad `id` (`u64::MAX`: to none) and stops the motors of
/// the HID pad that leaves it, which the title's rumble for the slot no longer
/// reaches. Returns whether the slot changed hands.
fn ps_route(slot: usize, id: u64, ps_rumble: fn(u64, u16, u16)) -> bool {
    let old = host::swap_ps_slot_id(slot, id);
    if old != id && old != u64::MAX {
        ps_rumble(old, 0, 0);
    }
    old != id
}

/// [`ps_route`] for every slot at once, from who owns each now.
fn ps_route_all(owners: &[Option<u64>; PADS], ps_rumble: fn(u64, u16, u16)) {
    for (slot, owner) in owners.iter().enumerate() {
        ps_route(slot, owner.unwrap_or(u64::MAX), ps_rumble);
    }
}

/// Sets the motors of the HID pad on `slot`, if there is one; whether there is.
fn ps_rumble_slot(slot: usize, low: u16, high: u16, mut ps_rumble: impl FnMut(u64, u16, u16)) -> bool {
    let id = host::ps_slot_id(slot);
    if id == u64::MAX {
        return false;
    }
    ps_rumble(id, low, high);
    // The pad may have left the slot, and been stopped, since the first look:
    // these speeds landed after its stop, and nobody would stop it again.
    if host::ps_slot_id(slot) != id {
        ps_rumble(id, 0, 0);
    }
    true
}

struct PlayStationSource {
    inner: Box<dyn Source>,
    inner_pads: [Option<PadState>; PADS],
    ps_cache: Vec<(u64, PadState)>,
    packets: Packets,
    hid_prev: [Option<PadState>; PADS],
    hid_changes: [u32; PADS],
    /// Sets a HID pad's motor speeds ([`playstation::rumble`]): here, to stop
    /// the pad that leaves a slot.
    ps_rumble: fn(u64, u16, u16),
}

impl PlayStationSource {
    fn new(inner: Box<dyn Source>) -> Self {
        Self {
            inner,
            inner_pads: [None; PADS],
            ps_cache: Vec::new(),
            packets: Packets::default(),
            hid_prev: [None; PADS],
            hid_changes: [0; PADS],
            ps_rumble: playstation::rumble,
        }
    }

    fn poll_with(
        &mut self,
        slot: usize,
        mode: playstation::Mode,
        read_ps: impl FnOnce(&mut Vec<(u64, PadState)>, [Option<playstation::Sony>; PADS]),
        mut on_ps: impl FnMut(usize, &PadState),
    ) -> Option<PadState> {
        let ps_rumble = self.ps_rumble;
        if slot == 0 {
            let inner = &mut self.inner;
            let packets = &mut self.packets;
            let hid_prev = &mut self.hid_prev;
            self.inner_pads = playstation::read_xinput_slots(
                |i| inner.pad(i),
                // Called for every slot an inner pad reads, every poll. Only a
                // takeover (the slot leaving a HID pad) stops the old HID pad's
                // motors and clears its packet history.
                |i, _inner_pad| {
                    if ps_route(i, u64::MAX, ps_rumble) {
                        hid_prev[i] = None;
                        packets.gone(i);
                    }
                },
            );
            if mode == playstation::Mode::Off {
                self.ps_cache.clear();
            } else {
                let steam = if mode == playstation::Mode::Auto {
                    inner.steam_pads()
                } else {
                    [None; PADS]
                };
                read_ps(&mut self.ps_cache, steam);
            }
        }
        // Inner pads (SDL) claim their slots first; any vacant slot is filled
        // by PlayStation HID in slot order 0..PADS.
        if let Some(pad) = self.inner_pads[slot] {
            return Some(pad);
        }
        if let Some((ps_id, ps_pad)) =
            playstation::hid_for_slot(slot, &self.ps_cache, host::ps_slot_id)
        {
            if ps_route(slot, ps_id, ps_rumble) {
                self.hid_prev[slot] = None;
                self.packets.gone(slot);
            }
            if self.hid_prev[slot] != Some(ps_pad) {
                self.hid_prev[slot] = Some(ps_pad);
                self.hid_changes[slot] = self.hid_changes[slot].wrapping_add(1);
            }
            let down = u32::from(host::xinput_buttons(ps_pad.buttons))
                | (u32::from(ps_pad.left_trigger >= 0.5) << 16)
                | (u32::from(ps_pad.right_trigger >= 0.5) << 17);
            self.packets
                .read_pad(slot, self.hid_changes[slot], down, &ps_pad, true);
            on_ps(slot, &ps_pad);
            return Some(ps_pad);
        }
        if ps_route(slot, u64::MAX, ps_rumble) || self.hid_prev[slot].take().is_some() {
            self.packets.gone(slot);
        }
        None
    }

    fn rumbler_with(
        &self,
        mut on_ps_rumble: impl FnMut(u64, u16, u16) + Send + 'static,
    ) -> Rumbler {
        let mut inner_rumble = self.inner.rumbler();
        Box::new(move |slot, low, high| {
            if !ps_rumble_slot(slot, low, high, &mut on_ps_rumble) {
                inner_rumble(slot, low, high);
            }
        })
    }
}

impl Source for PlayStationSource {
    fn pad(&mut self, slot: usize) -> Option<PadState> {
        self.poll_with(
            slot,
            playstation::mode(),
            playstation::pads_into,
            |_slot, _ps_pad| {},
        )
    }

    fn owners(&self) -> [u64; PADS] {
        std::array::from_fn(host::ps_slot_id)
    }

    fn keys(&mut self) -> Vec<KeyState> {
        self.inner.keys()
    }

    fn rumbler(&self) -> Rumbler {
        self.rumbler_with(playstation::rumble)
    }
}

/// The log line when SDL does not start, saying which pads xiaohu's own backend
/// reads: XInput's, and DualShock 4 / DualSense over HID when `hid`.
fn no_sdl_note(hid: bool, why: &str) -> String {
    if hid {
        format!("host pads: from XInput, and DualShock 4 / DualSense over HID: {why}")
    } else {
        format!(
            "host pads: from XInput only (XIAOHU_DUALSENSE=0 turns off DualShock 4 / DualSense over HID): {why}"
        )
    }
}

#[cfg(test)]
#[test]
fn no_sdl_note_names_the_hid_pads_only_when_they_are_read() {
    let on = no_sdl_note(true, "SDL3.dll not loaded from X");
    assert_eq!(
        on,
        "host pads: from XInput, and DualShock 4 / DualSense over HID: SDL3.dll not loaded from X"
    );
    let off = no_sdl_note(false, "SDL3.dll not loaded from X");
    assert!(off.starts_with("host pads: from XInput only"));
    assert!(off.contains("XIAOHU_DUALSENSE=0"));
    assert!(off.ends_with(": SDL3.dll not loaded from X"));
}

/// The title's hub once it runs, for [`stop_rumble`].
static STARTED: std::sync::OnceLock<&'static Hub> = std::sync::OnceLock::new();
static HUB: LazyLock<&'static Hub> = LazyLock::new(|| Hub::start(script::wrap(host())));

type This = *const Object;
type Out = *mut *const c_void;

/// The DLL's only export (ordinal 1): the input object, static and shared.
pub extern "system" fn GameInputCreate(out: *mut This) -> HRESULT {
    tracing::debug!("GameInputCreate: called");
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes room for a pointer.
    unsafe { out.write(&HUB.object) };
    S_OK
}

fn hub(this: This) -> &'static Hub {
    // SAFETY: `this` is a hub's object; hubs are never freed.
    unsafe { &*(*this).hub }
}

/// Clears a COM out pointer and returns `hr`.
fn fail(out: Out, hr: HRESULT) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a pointer.
        unsafe { out.write(std::ptr::null()) };
    }
    hr
}

/// Gives the title a reference to `reading`, or fails as with none.
fn hand(out: Out, reading: Option<&Ref>) -> HRESULT {
    match reading {
        _ if out.is_null() => E_INVALIDARG,
        Some(reading) => {
            // SAFETY: checked non-null; the title passes room for a pointer.
            unsafe { out.write(reading.share().cast()) };
            S_OK
        }
        None => fail(out, READING_NOT_FOUND),
    }
}

extern "system" fn no_interface(_: *const c_void, _iid: *const c_void, out: Out) -> HRESULT {
    tracing::warn!("input: QueryInterface not implemented");
    fail(out, E_NOINTERFACE)
}
/// The input object and devices live as long as the process.
extern "system" fn add_ref(_: *const c_void) -> u32 {
    1
}

extern "system" fn timestamp(_: This) -> u64 {
    stats::timestamp();
    now()
}

/// The keys of an on-demand refresh: the keyboard's without those the closed
/// menu still holds back, and the keys held by pad buttons (`bound`, which the
/// last poll has cleared of the menu's).
fn refresh_keys<'a>(
    keys: &'a [KeyState],
    bound: &[KeyState],
    swallowed: impl Fn(u8) -> bool,
) -> std::borrow::Cow<'a, [KeyState]> {
    if bound.is_empty() && !keys.iter().any(|k| swallowed(k.virtual_key)) {
        return keys.into();
    }
    let mut all: Vec<KeyState> = keys.iter().copied().filter(|k| !swallowed(k.virtual_key)).collect();
    for key in bound {
        if !all.iter().any(|k| k.virtual_key == key.virtual_key) {
            all.push(*key);
        }
    }
    all.into()
}

extern "system" fn current_reading(
    this: This,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    let hub = hub(this);
    let fast = gameinput_fast();
    let dev_idx = if device.is_null() {
        None
    } else {
        hub.index(device)
    };
    stats::call(stats::Call::Current, dev_idx);
    let mut state = hub.state();
    if fast_input()
        && kind & GAMEPAD_KIND != 0
        && mouse::mnk_enabled()
        && !crate::settings::is_open()
        && !xiaohu_gpu::pipeline::holding_input()
        && !text_entry::takes_input()
        && (device.is_null() || dev_idx == Some(FALLBACK))
    {
        let ts = now();
        state.refresh_fallback_at(&hub.devices, hub.one_pad, ts, |bound| {
            let swallowed = crate::settings::is_swallowed_vk;
            if fast {
                host::with_fallback_keys(|keys| fallback(&refresh_keys(keys, bound, swallowed)))
            } else {
                fallback(&refresh_keys(&host::keys(), bound, swallowed))
            }
        });
    }
    let newest = |i: usize| {
        state.slots[i]
            .history
            .back()
            .filter(|r| r.kind() & kind != 0)
    };
    let found = if device.is_null() {
        (0..DEVICES)
            .filter(|&i| state.slots[i].connected)
            .filter_map(newest)
            .max_by_key(|r| r.timestamp)
    } else {
        match dev_idx {
            None => return fail(out, E_INVALIDARG),
            Some(i) if !state.slots[i].connected => return fail(out, DEVICE_DISCONNECTED),
            Some(i) => newest(i),
        }
    };
    tracing::trace!(
        kind = format_args!("{kind:#x}"),
        device = ?dev_idx,
        sequence = found.map(|r| r.sequence),
        "input: current reading"
    );
    counted(&state, dev_idx, found, true);
    let seen = if mouse::mnk_enabled() || taps::pads() {
        found.and_then(|r| match r.value {
            Value::Pad(p) => Some((hub.index(r.device)?, p)),
            _ => None,
        })
    } else {
        None
    };
    let result = hand(out, found);
    if result == S_OK
        && let Some((slot, pad)) = seen
        && slot <= FALLBACK
    {
        state.taps_read(hub.one_pad, slot, pad);
    }
    result
}

/// Counts what a reading call on `device` answers (`stats`).
fn counted(state: &State, device: Option<usize>, found: Option<&Ref>, current: bool) {
    match found {
        Some(r) if matches!(r.value, Value::Pad(_)) => {
            // SAFETY: our readings name one of the hub's devices.
            let index = unsafe { (*r.device).index };
            let newest = state.slots[index].sequence;
            stats::pad_reading(index, r.sequence, r.timestamp, newest, current);
        }
        Some(_) => {}
        None => stats::failed(device, false),
    }
}

/// The reading after (`forward`) or before `reference` on its device.
fn relative(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
    forward: bool,
) -> HRESULT {
    if reference.is_null() {
        return fail(out, E_INVALIDARG);
    }
    let hub = hub(this);
    // SAFETY: a reading we handed out and the title still holds.
    let reference = unsafe { &*reference };
    let call = if forward {
        stats::Call::Next
    } else {
        stats::Call::Previous
    };
    stats::call(call, hub.index(reference.device));
    // shortcut: with no device given only the reference's device is walked,
    // not every device's readings in time order; the title walks
    // only keyboard readings (one device) and the current pad's previous one.
    let Some(index) = hub.index(reference.device) else {
        return fail(out, E_INVALIDARG);
    };
    if !device.is_null() && !std::ptr::eq(device, reference.device) {
        return fail(out, E_INVALIDARG);
    }
    let state = hub.state();
    let history = &state.slots[index].history;
    if history
        .front()
        .is_none_or(|oldest| reference.sequence < oldest.sequence)
    {
        stats::failed(Some(index), true);
        return fail(out, REFERENCE_TOO_OLD);
    }
    let wanted = |r: &&Ref| r.kind() & kind != 0;
    let found = if forward {
        history
            .iter()
            .filter(|r| r.sequence > reference.sequence)
            .find(wanted)
    } else {
        history
            .iter()
            .rev()
            .filter(|r| r.sequence < reference.sequence)
            .find(wanted)
    };
    counted(&state, Some(index), found, false);
    hand(out, found)
}
extern "system" fn next_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, true)
}
extern "system" fn previous_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, false)
}
/// The device's reading at `time`, among those still kept.
extern "system" fn temporal_reading(
    this: This,
    time: u64,
    device: *const Device,
    out: Out,
) -> HRESULT {
    let hub = hub(this);
    stats::call(stats::Call::Temporal, hub.index(device));
    let Some(index) = hub.index(device) else {
        return fail(out, E_INVALIDARG);
    };
    let state = hub.state();
    let history = &state.slots[index].history;
    let found = history.iter().rev().find(|r| r.timestamp <= time);
    counted(&state, Some(index), found, false);
    hand(out, found)
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn token(out: *mut u64) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)) };
    }
    S_OK
}

// shortcut: reading callbacks never run; the title registers none
// (it polls).
extern "system" fn register_reading(
    _: This,
    _device: *const c_void,
    _kind: u32,
    _threshold: f32,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    tracing::warn!("input: reading callbacks are never called");
    token(out)
}

/// Device callbacks run on our poll thread when a device comes or goes.
/// Enumeration reports the devices already there: blocking on the caller's
/// thread before we return (the title registers holding a lock its callback
/// takes again), asynchronous on the next poll.
extern "system" fn register_device(
    this: This,
    device: *const Device,
    kind: u32,
    status: u32,
    enumeration: u32,
    context: *mut c_void,
    callback: Option<DeviceCallback>,
    out: *mut u64,
) -> HRESULT {
    let Some(callback) = callback else {
        return E_INVALIDARG;
    };
    let hub = hub(this);
    let registration = Registration {
        token: NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
        device: device as usize,
        kind,
        status,
        context: context as usize,
        callback,
    };
    let mut found = Vec::new();
    {
        let mut state = hub.state();
        if enumeration != 0 && status & STATUS_CONNECTED != 0 {
            let now = now();
            found = (0..DEVICES)
                .filter(|&i| state.slots[i].connected && registration.matches(&hub.devices, i))
                .map(|i| registration.event(i, now, STATUS_CONNECTED, 0))
                .collect();
        }
        tracing::debug!(
            kind = format_args!("{kind:#x}"),
            enumeration,
            devices = found.len(),
            "input: device callback registered"
        );
        state.callbacks.push(registration);
        if enumeration == ASYNC_ENUMERATION {
            state.pending.append(&mut found);
        }
    }
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(registration.token) };
    }
    hub.deliver(found);
    S_OK
}
/// Guide button and keyboard layout callbacks: neither ever changes here.
extern "system" fn register_other(
    _: This,
    _device: *const c_void,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    token(out)
}

fn forget(this: This, token: u64) {
    let mut state = hub(this).state();
    state.callbacks.retain(|r| r.token != token);
    state.pending.retain(|e| e.registration.token != token);
}
extern "system" fn stop_callback(this: This, token: u64) {
    forget(this, token);
}
/// Stops the callback, then waits up to `timeout` Âµs for a call of it that
/// is running; false on time-out, or from inside that callback (it cannot
/// wait for itself), as documented. Either way it is never called again.
extern "system" fn unregister_callback(this: This, token: u64, timeout: u64) -> bool {
    forget(this, token);
    let hub = hub(this);
    let me = std::thread::current().id();
    let deadline = Instant::now().checked_add(Duration::from_micros(timeout));
    let mut state = hub.state();
    loop {
        let running = state.running.iter().filter(|r| r.0 == token);
        if running.clone().any(|r| r.1 == me) {
            return false;
        }
        if running.count() == 0 {
            return true;
        }
        state = match deadline {
            None => hub.returned.wait(state).unwrap_or_else(PoisonError::into_inner),
            Some(deadline) => {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                    return false;
                };
                let waited = hub.returned.wait_timeout(state, left);
                waited.unwrap_or_else(PoisonError::into_inner).0
            }
        };
    }
}

/// Dispatcher and aggregate device: no title of ours asks for them.
extern "system" fn create_dispatcher(_: This, out: Out) -> HRESULT {
    tracing::warn!("input: dispatcher not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn create_aggregate(_: This, _kind: u32, out: Out) -> HRESULT {
    tracing::warn!("input: aggregate device not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn find_by_id(this: This, id: *const [u8; 32], out: Out) -> HRESULT {
    if id.is_null() || out.is_null() {
        return fail(out, E_INVALIDARG);
    }
    // SAFETY: checked non-null; the title passes a device id.
    let id = unsafe { &*id };
    match hub(this).devices.iter().find(|d| d.info.id == *id) {
        Some(device) => {
            // SAFETY: checked non-null.
            unsafe { out.write((device as *const Device).cast()) };
            S_OK
        }
        None => fail(out, DEVICE_NOT_FOUND),
    }
}
/// Lookup by object, platform handle or platform string: our devices have
/// none of these.
extern "system" fn find_device(_: This, _value: *const c_void, out: Out) -> HRESULT {
    fail(out, DEVICE_NOT_FOUND)
}
extern "system" fn enable_oem_device(
    _: This,
    _vendor: u16,
    _product: u16,
    _interface: u8,
    _collection: u8,
) -> HRESULT {
    S_OK
}
extern "system" fn set_focus_policy(_: This, _policy: u32) {}

static INPUT: Table<22> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    timestamp as *const (),           // 0x18
    current_reading as *const (),     // 0x20
    next_reading as *const (),        // 0x28
    previous_reading as *const (),    // 0x30
    temporal_reading as *const (),    // 0x38
    register_reading as *const (),    // 0x40
    register_device as *const (),     // 0x48
    register_other as *const (),      // 0x50 guide button
    register_other as *const (),      // 0x58 keyboard layout
    stop_callback as *const (),       // 0x60
    unregister_callback as *const (), // 0x68
    create_dispatcher as *const (),   // 0x70
    create_aggregate as *const (),    // 0x78
    find_by_id as *const (),          // 0x80
    find_device as *const (),         // 0x88 by object
    find_device as *const (),         // 0x90 by platform handle
    find_device as *const (),         // 0x98 by platform string
    enable_oem_device as *const (),   // 0xa0
    set_focus_policy as *const (),    // 0xa8
]);

extern "system" fn device_info(this: *const Device) -> *const DeviceInfo {
    // SAFETY: one of our devices.
    unsafe { &(*this).info }
}
extern "system" fn device_status(this: *const Device) -> u32 {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    if device.hub().state().slots[device.index].connected {
        STATUS_CONNECTED
    } else {
        0
    }
}
/// The host slot that rumble set on device `index` goes to: a pad's own, and
/// for the stand-in's device the slot of the pad on it (`taken_over`), if
/// any. The keyboard has none.
fn rumble_slot(index: usize, taken_over: impl FnOnce() -> Option<usize>) -> Option<usize> {
    match index {
        FALLBACK => taken_over(),
        slot if slot < PADS => Some(slot),
        _ => None,
    }
}

#[cfg(test)]
#[test]
fn rumble_on_the_stand_in_device_reaches_the_pad_on_it() {
    assert_eq!(rumble_slot(FALLBACK, || Some(2)), Some(2));
    assert_eq!(rumble_slot(FALLBACK, || None), None);
    assert_eq!(rumble_slot(1, || Some(2)), Some(1));
    assert_eq!(rumble_slot(KEYBOARD, || Some(2)), None);
}

// shortcut: trigger motors are dropped. XInput has none; SDL drives them
// (`SDL_RumbleGamepadTriggers`) on pads that have them, and is not asked to.
// The title sends trigger levels in slot 0x50.
extern "system" fn set_rumble(this: *const Device, params: *const [f32; 4]) {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    let hub = device.hub();
    let one_pad = hub.one_pad;
    let one_pad_fallback = one_pad && device.index == FALLBACK;
    let target_slot = if one_pad_fallback {
        Some(0)
    } else {
        rumble_slot(device.index, || hub.state().takeover.slot())
    };
    let Some(slot) = target_slot else {
        return;
    };
    let [low, high, left_trigger, right_trigger] = if params.is_null() {
        [0.0; 4]
    } else {
        // SAFETY: checked non-null; four motor levels.
        unsafe { *params }
    };
    if playstation::trace_enabled() {
        playstation::trace_rumble(low, high, left_trigger, right_trigger);
    }
    if playstation::enabled() {
        playstation::set_levels(left_trigger, right_trigger);
    }
    if crate::xbox_triggers::enabled() {
        crate::xbox_triggers::set_title_triggers(slot, left_trigger, right_trigger);
    }
    let speed = |level: f32| (level.clamp(0.0, 1.0) * f32::from(u16::MAX)) as u16;
    // The call returns at once, as the API's does: the levels are left for
    // the rumble thread, which sets the newest on the host. The title calls
    // this from its input update; the host's call can block, and under the
    // source's lock it held up the readings as well.
    let asked = Instant::now();
    let wanted = RUMBLE_SET | u64::from(speed(low)) << 16 | u64::from(speed(high));
    if one_pad_fallback {
        let connected = hub.connected_pads.load(Ordering::Relaxed);
        for pad_slot in 0..PADS {
            if connected & (1u8 << pad_slot) != 0 {
                hub.rumble[pad_slot].store(wanted, Ordering::Relaxed);
            }
        }
    } else {
        hub.rumble[slot].store(wanted, Ordering::Relaxed);
    }
    stats::rumble(asked.elapsed());
}

const RUMBLE_SET: u64 = 1 << 32;
extern "system" fn unsupported<const SLOT: usize>(_: *const c_void) -> HRESULT {
    tracing::warn!(
        slot = format_args!("{SLOT:#x}"),
        "input device: method not implemented"
    );
    E_NOTIMPL
}

static DEVICE: Table<21> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    device_info as *const (),         // 0x18
    device_status as *const (),       // 0x20
    unsupported::<0x28> as *const (), // battery
    unsupported::<0x30> as *const (), // force feedback
    unsupported::<0x38> as *const (), //
    unsupported::<0x40> as *const (), //
    unsupported::<0x48> as *const (), // haptics
    set_rumble as *const (),          // 0x50
    unsupported::<0x58> as *const (), // input synchronization
    unsupported::<0x60> as *const (), //
    unsupported::<0x68> as *const (), // power off
    unsupported::<0x70> as *const (), // raw device access
    unsupported::<0x78> as *const (), //
    unsupported::<0x80> as *const (), //
    unsupported::<0x88> as *const (), //
    unsupported::<0x90> as *const (), //
    unsupported::<0x98> as *const (), //
    unsupported::<0xa0> as *const (), //
]);

fn reading<'a>(this: *const Reading) -> &'a Reading {
    // SAFETY: a reading we handed out and the title still holds.
    unsafe { &*this }
}
extern "system" fn reading_add_ref(this: *const Reading) -> u32 {
    reading(this).refs.fetch_add(1, Ordering::Relaxed) + 1
}
extern "system" fn reading_release(this: *const Reading) -> u32 {
    let left = reading(this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference is gone; `Ref::new` boxed it.
        drop(unsafe { Box::from_raw(this.cast_mut()) });
    }
    left
}
extern "system" fn input_kind(this: *const Reading) -> u32 {
    reading(this).kind()
}
extern "system" fn sequence_number(this: *const Reading, kind: u32) -> u64 {
    let reading = reading(this);
    if reading.kind() & kind != 0 {
        reading.sequence
    } else {
        0
    }
}
extern "system" fn reading_timestamp(this: *const Reading) -> u64 {
    reading(this).timestamp
}
extern "system" fn reading_device(this: *const Reading, out: *mut *const Device) {
    if !out.is_null() {
        // SAFETY: checked non-null; devices need no reference.
        unsafe { out.write(reading(this).device) };
    }
}
extern "system" fn key_count(this: *const Reading) -> u32 {
    match &reading(this).value {
        Value::Keys(keys) => keys.len() as u32,
        Value::Pad(_) => 0,
    }
}
extern "system" fn key_state(this: *const Reading, count: u32, out: *mut KeyState) -> u32 {
    let Value::Keys(keys) = &reading(this).value else {
        return 0;
    };
    if out.is_null() {
        return 0;
    }
    let n = keys.len().min(count as usize);
    // SAFETY: the title passes room for `count` keys.
    unsafe { std::ptr::copy_nonoverlapping(keys.as_ptr(), out, n) };
    n as u32
}
extern "system" fn gamepad_state(this: *const Reading, out: *mut PadState) -> bool {
    match &reading(this).value {
        Value::Pad(state) if !out.is_null() => {
            // SAFETY: checked non-null.
            use xiaohu_core::mod_api::{INPUT, Input};
            let event = Input { kind: 2, message: 0, hwnd: 0, wparam: 0, lparam: 0, pad: std::ptr::from_ref(state).cast() };
            let consume = INPUT.active() && INPUT.dispatch(&event);
            let given = if consume { PadState::default() } else { *state };
            let PadState { left_trigger, right_trigger, left_x, left_y, right_x, right_y, .. } = given;
            xiaohu_gpu::tick_trace::note_pad([right_x, right_y, left_x, left_y, right_trigger, left_trigger]);
            unsafe { out.write(given) };
            true
        }
        _ => false,
    }
}
// The title also polls GetAsyncKeyState. Mask a consumed key until its release
// or focus loss so the polled keyboard and its virtual pad see the same input.
fn clear_mod_keys() {
    xiaohu_core::mod_api::INPUT.clear_keys();
}
fn mod_key_consumed(vk: u8) -> bool {
    xiaohu_core::mod_api::INPUT.key_consumed(vk)
}
/// Kinds our devices do not have: no count, no state.
extern "system" fn nothing(_: *const c_void) -> usize {
    0
}

static READING: Table<25> = Table([
    no_interface as *const (),      // 0x00
    reading_add_ref as *const (),   // 0x08
    reading_release as *const (),   // 0x10
    input_kind as *const (),        // 0x18
    sequence_number as *const (),   // 0x20
    reading_timestamp as *const (), // 0x28
    reading_device as *const (),    // 0x30
    nothing as *const (),           // 0x38 raw report
    nothing as *const (),           // 0x40 controller axes, buttons, switches
    nothing as *const (),           // 0x48
    nothing as *const (),           // 0x50
    nothing as *const (),           // 0x58
    nothing as *const (),           // 0x60
    nothing as *const (),           // 0x68
    key_count as *const (),         // 0x70
    key_state as *const (),         // 0x78
    nothing as *const (),           // 0x80 mouse
    nothing as *const (),           // 0x88 touch
    nothing as *const (),           // 0x90
    nothing as *const (),           // 0x98 motion
    nothing as *const (),           // 0xa0 arcade stick
    nothing as *const (),           // 0xa8 flight stick
    gamepad_state as *const (),     // 0xb0
    nothing as *const (),           // 0xb8 racing wheel
    nothing as *const (),           // 0xc0 UI navigation
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "gameinput",
        dlls: &["gameinput.dll"],
        // Titles import it by ordinal only.
        exports: vec![crate::hle_export!("#1", GameInputCreate)],
    }
}

/// Host input: XInput pads, the keyboard while our process has focus.
mod host {
    use std::time::{Duration, Instant};

    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_DELETE, VK_DOWN, VK_INSERT, VK_PRIOR, VK_RETURN,
    };
    use windows_sys::Win32::UI::Input::XboxController::{
        XINPUT_GAMEPAD, XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK,
        XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT,
        XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_LEFT_THUMB,
        XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_RIGHT_THUMB, XINPUT_GAMEPAD_START,
        XINPUT_GAMEPAD_X, XINPUT_GAMEPAD_Y, XINPUT_STATE, XINPUT_VIBRATION, XInputGetState,
        XInputSetState,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };

    use super::*;

    /// Asking XInput about an empty slot is slow (up to 67 ms),
    /// so a thread of its own does it, this often
    /// ([`empty_slots`]); the poll thread asks only about slots with a pad.
    const EMPTY_SLOT_RECHECK: Duration = Duration::from_secs(1);
    /// Per host slot: a pad was there when it was last asked about.
    static CONNECTED: [std::sync::atomic::AtomicBool; PADS] = [const { std::sync::atomic::AtomicBool::new(false) }; PADS];
    /// A trigger pressed past this counts as down in the edge lines.
    const TRIGGER_DOWN: u8 = 128;

    /// Per host slot with a pad: it is a Microsoft pad that no program makes
    /// ([`super::playstation::is_microsofts_own`]).
    static OWN_PAD: [std::sync::atomic::AtomicBool; PADS] = [const { std::sync::atomic::AtomicBool::new(false) }; PADS];

    /// The vendor and product id of the pad on `slot`, where this Windows
    /// tells: `XInputGetCapabilitiesEx`, the library's export 108, which has
    /// no name.
    fn pad_ids(slot: usize) -> Option<(u16, u16)> {
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        use windows_sys::Win32::UI::Input::XboxController::XINPUT_CAPABILITIES;

        #[repr(C)]
        #[allow(dead_code)]
        struct CapabilitiesEx {
            known: XINPUT_CAPABILITIES,
            vendor: u16,
            product: u16,
            /// The version and what is not known, with room to spare.
            rest: [u32; 8],
        }
        type Ask = unsafe extern "system" fn(u32, u32, u32, *mut CapabilitiesEx) -> u32;
        static ASK: std::sync::OnceLock<Option<Ask>> = std::sync::OnceLock::new();
        let ask = (*ASK.get_or_init(|| {
            let name: Vec<u16> = "xinput1_4.dll".encode_utf16().chain([0]).collect();
            // SAFETY: a terminated name of a library this process has loaded
            // already, and an ordinal in place of the export's name.
            let export = unsafe { GetProcAddress(LoadLibraryW(name.as_ptr()), 108usize as *const u8) }?;
            // SAFETY: the export's signature.
            Some(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, Ask>(export) })
        }))?;
        // SAFETY: plain numbers, for which all zeros is a value.
        let mut told: CapabilitiesEx = unsafe { std::mem::zeroed() };
        // SAFETY: room for the answer and more; the first argument is always 1.
        (unsafe { ask(1, slot as u32, 0, &mut told) } == 0).then_some((told.vendor, told.product))
    }

    /// Asks XInput about every slot that had no pad when last asked.
    fn empty_slots() {
        for (slot, connected) in CONNECTED.iter().enumerate() {
            if connected.load(Ordering::Relaxed) {
                continue;
            }
            let mut state = XINPUT_STATE::default();
            let asked = Instant::now();
            // SAFETY: room for the state.
            let found = unsafe { XInputGetState(slot as u32, &mut state) } == 0;
            stats::get_state(asked.elapsed(), false);
            if found && super::playstation::beside_xbox() {
                let ids = pad_ids(slot);
                let own = ids.is_some_and(|(vendor, product)| super::playstation::is_microsofts_own(vendor, product));
                tracing::info!(
                    slot,
                    ids = %ids.map_or_else(|| "not told".to_owned(), |(vendor, product)| format!("{vendor:04x}:{product:04x}")),
                    own,
                    "host pads: XInput has a pad"
                );
                OWN_PAD[slot].store(own, Ordering::Relaxed);
            }
            connected.store(found, Ordering::Release);
        }
    }

    const BUTTONS: [(u16, u32); 14] = [
        (XINPUT_GAMEPAD_START, MENU),
        (XINPUT_GAMEPAD_BACK, VIEW),
        (XINPUT_GAMEPAD_A, A),
        (XINPUT_GAMEPAD_B, B),
        (XINPUT_GAMEPAD_X, X),
        (XINPUT_GAMEPAD_Y, Y),
        (XINPUT_GAMEPAD_DPAD_UP, UP),
        (XINPUT_GAMEPAD_DPAD_DOWN, DOWN),
        (XINPUT_GAMEPAD_DPAD_LEFT, LEFT),
        (XINPUT_GAMEPAD_DPAD_RIGHT, RIGHT),
        (XINPUT_GAMEPAD_LEFT_SHOULDER, LEFT_SHOULDER),
        (XINPUT_GAMEPAD_RIGHT_SHOULDER, RIGHT_SHOULDER),
        (XINPUT_GAMEPAD_LEFT_THUMB, LEFT_STICK),
        (XINPUT_GAMEPAD_RIGHT_THUMB, RIGHT_STICK),
    ];

    /// Raw values, no dead zone: titles apply their own.
    pub(super) fn convert(pad: &XINPUT_GAMEPAD) -> PadState {
        let stick = |v: i16| (f32::from(v) / 32767.0).max(-1.0);
        PadState {
            buttons: BUTTONS
                .iter()
                .filter(|(host, _)| pad.wButtons & host != 0)
                .fold(0, |all, (_, bit)| all | bit),
            left_trigger: f32::from(pad.bLeftTrigger) / 255.0,
            right_trigger: f32::from(pad.bRightTrigger) / 255.0,
            left_x: stick(pad.sThumbLX),
            left_y: stick(pad.sThumbLY),
            right_x: stick(pad.sThumbRX),
            right_y: stick(pad.sThumbRY),
        }
    }

    /// Our button bits as XInput's.
    pub(super) fn xinput_buttons(buttons: u32) -> u16 {
        BUTTONS.iter().filter(|(_, bit)| buttons & bit != 0).fold(0, |all, (host, _)| all | host)
    }

    /// Native PlayStation HID pad IDs currently assigned to each slot.
    static PS_SLOT_IDS: [AtomicU64; PADS] = [const { AtomicU64::new(u64::MAX) }; PADS];

    pub(super) fn ps_slot_id(slot: usize) -> u64 {
        PS_SLOT_IDS[slot].load(Ordering::Relaxed)
    }

    pub(super) fn swap_ps_slot_id(slot: usize, id: u64) -> u64 {
        PS_SLOT_IDS[slot].swap(id, Ordering::Relaxed)
    }

    pub(super) fn slot0_is_playstation() -> bool {
        PS_SLOT_IDS[0].load(Ordering::Relaxed) != u64::MAX
    }

    #[derive(Default)]
    pub(super) struct Host {
        packets: Packets,
        merged: [Option<PadState>; PADS],
        hid_slots: [Option<u64>; PADS],
        hid_prev: [Option<PadState>; PADS],
        hid_changes: [u32; PADS],
        generic_slots: [Option<u64>; PADS],
        generic_prev: [Option<PadState>; PADS],
        generic_changes: [u32; PADS],
    }

    impl Source for Host {
        fn pad(&mut self, slot: usize) -> Option<PadState> {
            // The slots are asked about once here, so that the first poll
            // sees the pads there are, then by a thread of their own.
            static EMPTY: std::sync::Once = std::sync::Once::new();
            EMPTY.call_once(|| {
                empty_slots();
                std::thread::spawn(|| {
                    xiaohu_tracy::thread_name("gameinput: empty slots");
                    loop {
                        std::thread::sleep(EMPTY_SLOT_RECHECK);
                        empty_slots();
                    }
                });
            });
            if slot == 0 {
                let mut xinput = [None; PADS];
                for (i, out) in xinput.iter_mut().enumerate() {
                    if !CONNECTED[i].load(Ordering::Acquire) {
                        continue;
                    }
                    let mut state = XINPUT_STATE::default();
                    let asked = Instant::now();
                    // SAFETY: room for the state.
                    let failed = unsafe { XInputGetState(i as u32, &mut state) } != 0;
                    stats::get_state(asked.elapsed(), !failed);
                    if !failed {
                        let down = u32::from(state.Gamepad.wButtons)
                            | (u32::from(state.Gamepad.bLeftTrigger >= TRIGGER_DOWN) << 16)
                            | (u32::from(state.Gamepad.bRightTrigger >= TRIGGER_DOWN) << 17);
                        let pad = convert(&state.Gamepad);
                        self.packets.read(i, state.dwPacketNumber, down, &pad);
                        *out = Some(pad);
                    } else {
                        CONNECTED[i].store(false, Ordering::Relaxed);
                        self.packets.gone(i);
                    }
                }
                let own = std::array::from_fn(|i| xinput[i].map(|_| OWN_PAD[i].load(Ordering::Relaxed)));
                self.merged = super::playstation::slots(
                    super::playstation::mode_beside(super::playstation::mode(), own),
                    xinput,
                    &mut self.hid_slots,
                    super::playstation::pads,
                );
                // A HID pad that leaves its slot (an XInput pad came, or the
                // pad fell silent) is stopped: the title's stop for the slot
                // no longer reaches it, and it would shake for good.
                super::ps_route_all(&self.hid_slots, super::playstation::rumble);
                for i in 0..PADS {
                    let ps_id = self.hid_slots[i];
                    if ps_id.is_some() {
                        if let Some(pad) = self.merged[i] {
                            if self.hid_prev[i] != Some(pad) {
                                self.hid_prev[i] = Some(pad);
                                self.hid_changes[i] = self.hid_changes[i].wrapping_add(1);
                            }
                            let down = u32::from(xinput_buttons(pad.buttons))
                                | (u32::from(pad.left_trigger >= 0.5) << 16)
                                | (u32::from(pad.right_trigger >= 0.5) << 17);
                            self.packets.read_pad(i, self.hid_changes[i], down, &pad, true);
                        }
                    } else {
                        if self.hid_prev[i].take().is_some() && xinput[i].is_none() {
                            self.packets.gone(i);
                        }
                    }
                }
                if super::generic::enabled() {
                    super::generic::fill_empty_slots(
                        &mut self.merged,
                        &mut self.generic_slots,
                        super::generic::pads,
                    );
                    for i in 0..PADS {
                        if self.generic_slots[i].is_some() {
                            if let Some(pad) = self.merged[i] {
                                if self.generic_prev[i] != Some(pad) {
                                    self.generic_prev[i] = Some(pad);
                                    self.generic_changes[i] =
                                        self.generic_changes[i].wrapping_add(1);
                                }
                                let down = u32::from(xinput_buttons(pad.buttons))
                                    | (u32::from(pad.left_trigger >= 0.5) << 16)
                                    | (u32::from(pad.right_trigger >= 0.5) << 17);
                                self.packets
                                    .read_pad(i, self.generic_changes[i], down, &pad, false);
                            }
                        } else if self.generic_prev[i].take().is_some()
                            && xinput[i].is_none()
                            && self.hid_slots[i].is_none()
                        {
                            self.packets.gone(i);
                        }
                    }
                }
            }
            self.merged[slot]
        }

        fn owners(&self) -> [u64; PADS] {
            // The generic pads' ids are counted apart from the PlayStation ones'.
            const GENERIC: u64 = 1 << 63;
            std::array::from_fn(|slot| {
                self.hid_slots[slot]
                    .or(self.generic_slots[slot].map(|id| id | GENERIC))
                    .unwrap_or(super::idle_pad::OF_THE_SLOT)
            })
        }

        fn keys(&mut self) -> Vec<KeyState> {
            keys()
        }

        fn rumbler(&self) -> Rumbler {
            Box::new(|slot, low, high| {
                if super::ps_rumble_slot(slot, low, high, super::playstation::rumble) {
                    return;
                }
                if slot == 0 && crate::xbox_triggers::enabled() {
                    crate::xbox_triggers::set_grip_motors(low, high);
                    if crate::xbox_triggers::owns_slot(slot) {
                        return;
                    }
                }
                let speeds = XINPUT_VIBRATION {
                    wLeftMotorSpeed: low,
                    wRightMotorSpeed: high,
                };
                let asked = Instant::now();
                // SAFETY: a valid vibration; an empty slot just fails.
                unsafe { XInputSetState(slot as u32, &speeds) };
                stats::set_state(asked.elapsed());
            })
        }
    }

    /// Keys held down while our process has focus, none without it.
    pub(super) fn keys() -> Vec<KeyState> {
        if !focused() {
            return Vec::new();
        }
        let physical = physical_keys();
        SHARED_KEYS.key_states(held_virtual_keys(|vk| down_in(physical.as_ref(), vk)))
    }

    fn async_down(vk: u8) -> bool {
        // SAFETY: plain query. Only the physical down bit is used.
        !super::mod_key_consumed(vk) && unsafe { GetAsyncKeyState(i32::from(vk)) < 0 }
    }

    /// Whether `vk` is down: from `physical` where the poll has it
    /// ([`physical_keys`]), else asked of the system.
    fn down_in(physical: Option<&KeyBits>, vk: u8) -> bool {
        match physical {
            Some(bits) => !super::mod_key_consumed(vk) && is_set(bits, vk),
            None => async_down(vk),
        }
    }

    /// Every virtual key's physical down bit, by its code.
    type KeyBits = [u64; 4];

    fn is_set(bits: &KeyBits, vk: u8) -> bool {
        (bits[usize::from(vk) / 64] >> (vk % 64)) & 1 != 0
    }

    /// The keys as the last whole scan found them, and when that was.
    struct KeyScan {
        bits: KeyBits,
        /// The system's tick of its last input (`GetLastInputInfo`), read
        /// before the scan.
        input: u32,
        /// The tick at which the scan began.
        at: u32,
    }

    /// How long after an input a scan must begin to be known to have seen it.
    /// The system's tick moves in steps of up to 16 ms, so another input may
    /// still get the same tick until then.
    const INPUT_SETTLED_MS: u32 = 64;
    /// A scan is used this long at most, input or not.
    const SCAN_KEPT_MS: u32 = 100;

    /// Whether `scan` still says how the keys are at the tick `now`, with the
    /// system's last input at the tick `input`. The ticks wrap; an input whose
    /// tick lies ahead (a program may give its own) never lets a scan stand.
    fn scan_stands(scan: &KeyScan, input: u32, now: u32) -> bool {
        scan.input == input
            && (INPUT_SETTLED_MS..1 << 31).contains(&scan.at.wrapping_sub(input))
            && now.wrapping_sub(scan.at) < SCAN_KEPT_MS
    }

    /// `XIAOHU_KEYS_ON_INPUT` (alias `VICTORY_KEYS_ON_INPUT`, default off): a
    /// poll asks the system for every key only if there was an input since the
    /// last time it did. No key moves without one, and one call says so; the
    /// keys themselves are some 245 calls into the kernel, 250 times a second.
    fn keys_on_input() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| {
            let on = xiaohu_core::switch::asked_either("XIAOHU_KEYS_ON_INPUT", "VICTORY_KEYS_ON_INPUT").unwrap_or(false);
            tracing::info!(on, "input: the keyboard is asked for its keys only after an input (XIAOHU_KEYS_ON_INPUT)");
            on
        })
    }

    /// The system's tick of the last input of any device it knows; `None` if
    /// it does not say.
    fn last_input() -> Option<u32> {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        let mut info = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        // SAFETY: a structure of the size it names.
        (unsafe { GetLastInputInfo(&mut info) } != 0).then_some(info.dwTime)
    }

    /// The keys' physical state for a poll, with [`keys_on_input`]; `None`
    /// where each key is to be asked for: without the switch, where the system
    /// does not tell its last input, or while another thread scans.
    fn physical_keys() -> Option<KeyBits> {
        static LAST: Mutex<Option<KeyScan>> = Mutex::new(None);
        if !keys_on_input() {
            return None;
        }
        let mut last = LAST.try_lock().ok()?;
        let input = last_input()?;
        // SAFETY: a plain query.
        let now = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount() };
        // SAFETY: a plain query. Only the physical down bit is used.
        Some(keys_at(&mut last, input, now, |vk| unsafe { GetAsyncKeyState(i32::from(vk)) < 0 }))
    }

    /// The keys at the tick `now`: `last`'s while it stands, else scanned.
    fn keys_at(last: &mut Option<KeyScan>, input: u32, now: u32, mut down: impl FnMut(u8) -> bool) -> KeyBits {
        if let Some(scan) = last.as_ref().filter(|s| scan_stands(s, input, now)) {
            return scan.bits;
        }
        let mut bits = [0u64; 4];
        for vk in 0x08..=0xFEu8 {
            if down(vk) {
                bits[usize::from(vk) / 64] |= 1 << (vk % 64);
            }
        }
        *last = Some(KeyScan { bits, input, at: now });
        bits
    }

    fn held_virtual_keys(mut down: impl FnMut(u8) -> bool) -> impl Iterator<Item = u8> {
        // Preserve side-specific bindings and report generic Shift once if the
        // host only supplies VK_SHIFT. Sample both sides just once per poll.
        let left = down(0xA0);
        let right = down(0xA1);
        (0x08..=0xFE).filter(move |&vk| match vk {
            0x10 => !left && !right && down(vk),
            0x11 | 0x12 => false,
            0xA0 => left,
            0xA1 => right,
            _ => down(vk),
        })
    }

    /// Stack-allocated fallback key query for `current_reading`: `fallback()`
    /// inspects only `virtual_key`, so `MapVirtualKeyW` and heap `Vec`
    /// allocation are skipped for up to 32 simultaneous held keys.
    pub(super) fn with_fallback_keys<R>(f: impl FnOnce(&[KeyState]) -> R) -> R {
        if !focused() {
            return f(&[]);
        }
        let physical = physical_keys();
        with_held_keys(&SHARED_KEYS, held_virtual_keys(|vk| down_in(physical.as_ref(), vk)), f)
    }

    fn with_held_keys<R>(keyboard: &SharedKeys, held: impl Iterator<Item = u8>, f: impl FnOnce(&[KeyState]) -> R) -> R {
        const INLINE: usize = 32;
        let mut stack = [KeyState::default(); INLINE];
        let mut n = 0usize;
        let mut spill: Vec<KeyState> = Vec::new();
        for vk in held {
            // The window may have taken the press (Alt+Enter). Like the full
            // scan, wait for a side even when we need only the virtual key.
            if shared_key(u16::from(vk)) {
                let sides = keyboard.sides(vk);
                if !sides.plain && !sides.extended {
                    continue;
                }
            }
            let ks = KeyState {
                virtual_key: vk,
                ..Default::default()
            };
            if n < INLINE {
                stack[n] = ks;
                n += 1;
            } else {
                if spill.is_empty() {
                    spill.reserve(INLINE + 8);
                    spill.extend_from_slice(&stack);
                }
                spill.push(ks);
            }
        }
        if spill.is_empty() {
            f(&stack[..n])
        } else {
            f(&spill)
        }
    }

    // Set 1 scan codes of the numeric keypad, which sits in the same place
    // on every layout. Wine's MapVirtualKeyW answers 0 for these VKs, so
    // the title would read a keypad key with no scan code.
    const fn keypad_scan(vk: u8) -> u32 {
        match vk {
            0x60 => 0x52, // VK_NUMPAD0
            0x61 => 0x4F,
            0x62 => 0x50,
            0x63 => 0x51,
            0x64 => 0x4B,
            0x65 => 0x4C,
            0x66 => 0x4D,
            0x67 => 0x47,
            0x68 => 0x48,
            0x69 => 0x49, // VK_NUMPAD9
            0x6A => 0x37, // VK_MULTIPLY
            0x6B => 0x4E, // VK_ADD
            0x6D => 0x4A, // VK_SUBTRACT
            0x6E => 0x53, // VK_DECIMAL
            0x6F => 0xE035, // VK_DIVIDE
            _ => 0,
        }
    }

    /// The keypad's fixed scan code, or the layout mapping for other keys.
    const fn scan_for(vk: u8, mapped: u32) -> u32 {
        let fixed = keypad_scan(vk);
        if fixed != 0 { fixed } else { mapped }
    }

    // Both Enter keys share VK_RETURN. With Num Lock off, the keypad also
    // shares VKs with the navigation cluster. Only the window message tells
    // us which physical key was pressed. GetAsyncKeyState still gates the VK.
    fn shared_key(vk: u16) -> bool {
        matches!(vk, VK_RETURN | VK_PRIOR..=VK_DOWN | VK_INSERT | VK_DELETE)
    }

    #[derive(Clone, Copy)]
    struct KeySides {
        plain: bool,
        extended: bool,
    }

    type KeyTable = [KeySides; 256];
    const NO_KEYS: KeyTable = [KeySides { plain: false, extended: false }; 256];
    struct SharedKeys(Mutex<Option<KeyTable>>);

    static SHARED_KEYS: SharedKeys = SharedKeys::new();

    /// Remember the extended bit before the window routes keys to the menu.
    pub(super) fn keyboard_message(message: u32, wparam: usize, lparam: isize) {
        SHARED_KEYS.message(message, wparam, lparam);
    }

    impl SharedKeys {
        const fn new() -> Self {
            Self(Mutex::new(None))
        }

        fn message(&self, message: u32, wparam: usize, lparam: isize) {
            use windows_sys::Win32::UI::WindowsAndMessaging as wm;

            let down = match message {
                wm::WM_KEYDOWN | wm::WM_SYSKEYDOWN => true,
                wm::WM_KEYUP | wm::WM_SYSKEYUP => false,
                wm::WM_SETFOCUS => {
                    *lock(&self.0) = Some(NO_KEYS);
                    return;
                }
                wm::WM_KILLFOCUS => {
                    *lock(&self.0) = None;
                    return;
                }
                _ => return,
            };
            let Ok(vk) = u8::try_from(wparam) else { return };
            if shared_key(u16::from(vk)) {
                let mut keys = lock(&self.0);
                let keys = keys.get_or_insert(NO_KEYS);
                let sides = &mut keys[usize::from(vk)];
                let side = if lparam & (1 << 24) != 0 { &mut sides.extended } else { &mut sides.plain };
                // Alt+Enter is the window's and its press never comes here. With Alt let go
                // first, the Enter still held goes on repeating without Alt: no press of the
                // title's either, until it is up again.
                let repeat = down && lparam & (1 << 30) != 0;
                if !(repeat && u16::from(vk) == VK_RETURN && !*side) {
                    *side = down;
                }
            }
        }

        fn sides(&self, vk: u8) -> KeySides {
            // Polling can beat WM_KEYDOWN. Once the window reports focus
            // or keys, wait for the extended bit to avoid reporting main
            // Enter just before keypad Enter.
            if let Some(keys) = lock(&self.0).as_ref() {
                return keys[usize::from(vk)];
            }
            // Without window messages, assume the main keyboard.
            let enter = u16::from(vk) == VK_RETURN;
            KeySides { plain: enter, extended: !enter }
        }

        fn key_states(&self, held: impl Iterator<Item = u8>) -> Vec<KeyState> {
            let mut keys = Vec::new();
            // Looked up once a poll, and only with a key held.
            let mut layout = None;
            for vk in held {
                let layout = *layout.get_or_insert_with(super::key_places::scan_layout);
                let scan = scan_for(vk, super::key_places::scan_code(vk, layout));
                let key = |scan_code| KeyState {
                    scan_code,
                    virtual_key: vk,
                    // The title reads only scan codes and virtual keys.
                    ..Default::default()
                };
                if !shared_key(u16::from(vk)) || scan == 0 {
                    keys.push(key(scan));
                    continue;
                }
                // The layout can name the keypad's scan code for either key.
                let sides = self.sides(vk);
                let base = scan & 0xFF;
                if sides.plain {
                    keys.push(key(base));
                }
                if sides.extended {
                    keys.push(key(base | 0xE000));
                }
            }
            keys
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn keys_are_scanned_again_only_after_an_input() {
            use std::cell::Cell;
            let (asked, held) = (Cell::new(0u32), Cell::new(None::<u8>));
            let mut last = None;
            let mut poll = |input: u32, now: u32| {
                asked.set(0);
                let bits = keys_at(&mut last, input, now, |vk| {
                    asked.set(asked.get() + 1);
                    held.get() == Some(vk)
                });
                (asked.get() != 0, is_set(&bits, b'W'))
            };
            // Long after the last input: one scan does for the polls after it.
            assert_eq!(poll(1_000, 5_000), (true, false));
            assert_eq!(poll(1_000, 5_004), (false, false));
            // A key goes down: its input has a new tick.
            held.set(Some(b'W'));
            assert_eq!(poll(5_006, 5_008), (true, true));
            // It goes up again within the same tick: no new tick says so, so
            // polls this soon after an input always scan.
            held.set(None);
            assert_eq!(poll(5_006, 5_012), (true, false));
            // A scan begun long enough after the input stands ...
            assert_eq!(poll(5_006, 5_070), (true, false));
            assert_eq!(poll(5_006, 5_074), (false, false));
            // ... but not for ever.
            assert_eq!(poll(5_006, 5_170), (true, false));
            // An input from ahead.
            assert_eq!(poll(9_000, 5_300), (true, false));
            assert_eq!(poll(9_000, 5_304), (true, false));
            // The ticks wrap after 49 days.
            assert_eq!(poll(u32::MAX - 10, 100), (true, false));
            assert_eq!(poll(u32::MAX - 10, 104), (false, false));
        }

        #[test]
        fn mouse_shift_binding_tracks_either_side_and_generic_only_with_w() {
            for (snapshot, expected) in [
                (&[0x10, 0xA0, b'W'][..], &[b'W', 0xA0][..]),
                (&[0x10, 0xA0, 0xA1, b'W'], &[b'W', 0xA0, 0xA1]),
                (&[0x10, 0xA1, b'W'], &[b'W', 0xA1]),
                (&[0x10, b'W'], &[0x10, b'W']),
                (&[b'W'], &[b'W']),
            ] {
                assert_eq!(held_virtual_keys(|vk| snapshot.contains(&vk)).collect::<Vec<_>>(), expected);
            }
        }

        #[test]
        fn key_states_preserve_order_and_virtual_keys() {
            let keys = SharedKeys::new().key_states([b'A', b'B', b'Z'].into_iter());

            assert_eq!(
                keys.iter().map(|key| key.virtual_key).collect::<Vec<_>>(),
                [b'A', b'B', b'Z']
            );
            assert!(keys.iter().all(|key| key.code_point == 0 && !key.dead_key));
        }

        fn read_pair(keys: Vec<KeyState>) -> [(u8, u32); 2] {
            let reading = Reading {
                vtable: &READING,
                refs: AtomicU32::new(1),
                device: std::ptr::null(),
                sequence: 1,
                timestamp: 0,
                value: Value::Keys(keys),
            };
            let mut out = [KeyState::default(); 2];
            assert_eq!(key_count(&reading), 2);
            assert_eq!(key_state(&reading, 2, out.as_mut_ptr()), 2);
            out.map(|key| (key.virtual_key, key.scan_code))
        }

        #[test]
        fn keypad_keys_keep_a_scan_code_when_the_layout_gives_none() {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

            // Set 1 make codes from the Win32 keyboard input table.
            for (vk, scan) in [
                (VK_NUMPAD0, 0x52),
                (VK_NUMPAD1, 0x4F),
                (VK_NUMPAD2, 0x50),
                (VK_NUMPAD3, 0x51),
                (VK_NUMPAD4, 0x4B),
                (VK_NUMPAD5, 0x4C),
                (VK_NUMPAD6, 0x4D),
                (VK_NUMPAD7, 0x47),
                (VK_NUMPAD8, 0x48),
                (VK_NUMPAD9, 0x49),
                (VK_MULTIPLY, 0x37),
                (VK_ADD, 0x4E),
                (VK_SUBTRACT, 0x4A),
                (VK_DECIMAL, 0x53),
                (VK_DIVIDE, 0xE035),
            ] {
                // Wine's MapVirtualKeyW answers 0 for keypad VKs.
                assert_eq!(scan_for(vk as u8, 0), scan, "VK {vk:#x}");
            }
            // Keypad positions stay fixed even if the host returns a wrong mapping.
            assert_eq!(scan_for(VK_NUMPAD8 as u8, 0x48), 0x48);
            assert_eq!(scan_for(VK_DECIMAL as u8, 0x79), 0x53);
            assert_eq!(scan_for(VK_NUMPAD1 as u8, 0x79), 0x4F);
            assert_eq!(scan_for(b'A', 0x1E), 0x1E);
            assert_eq!(scan_for(b'A', 0), 0);
            assert_eq!(scan_for(VK_SEPARATOR as u8, 0), 0);
        }

        /// Wine answers the reverse lookup of E0 1D, E0 38 and E0 35 with
        /// the key without E0 (left Ctrl, left Alt, the main `/`); the exact
        /// extended scan codes are checked before it, so only these three
        /// folds are let through.
        fn host_folds_to_plain_key(extended: u16, plain: u16, vk: u32) -> bool {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
            matches!(extended, VK_RCONTROL | VK_RMENU | VK_DIVIDE) && vk == u32::from(plain)
        }

        #[test]
        fn only_three_folds_to_the_plain_key_pass_the_reverse_lookup() {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

            for (extended, plain) in [
                (VK_RCONTROL, VK_LCONTROL),
                (VK_RMENU, VK_LMENU),
                (VK_DIVIDE, VK_OEM_2),
            ] {
                assert!(host_folds_to_plain_key(extended, plain, u32::from(plain)));
            }
            for (extended, plain, vk) in [
                (VK_RMENU, VK_LMENU, VK_LCONTROL),
                (VK_RCONTROL, VK_LCONTROL, VK_LMENU),
                (VK_DIVIDE, VK_OEM_2, VK_OEM_MINUS),
                (VK_RMENU, VK_LMENU, VK_RMENU),
                (VK_UP, VK_NUMPAD8, VK_NUMPAD8),
                (VK_DELETE, VK_DECIMAL, VK_DECIMAL),
                (VK_RMENU, VK_LMENU, 0),
            ] {
                assert!(
                    !host_folds_to_plain_key(extended, plain, u32::from(vk)),
                    "{extended:#x} to {vk:#x}"
                );
            }
        }

        #[test]
        fn extended_scan_codes_survive_keyboard_readings() {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
            use windows_sys::Win32::UI::WindowsAndMessaging as wm;

            // Set 1 make codes from the Win32 keyboard input table. The key
            // at 0x35 prints different characters on different layouts.
            // SAFETY: plain layout query.
            let slash = unsafe { MapVirtualKeyW(0x35, MAPVK_VSC_TO_VK_EX) } as u16;
            let mut wrong = Vec::new();
            for (extended, plain, scan) in [
                (VK_UP, VK_NUMPAD8, 0x48),
                (VK_DOWN, VK_NUMPAD2, 0x50),
                (VK_LEFT, VK_NUMPAD4, 0x4B),
                (VK_RIGHT, VK_NUMPAD6, 0x4D),
                (VK_INSERT, VK_NUMPAD0, 0x52),
                (VK_DELETE, VK_DECIMAL, 0x53),
                (VK_HOME, VK_NUMPAD7, 0x47),
                (VK_END, VK_NUMPAD1, 0x4F),
                (VK_PRIOR, VK_NUMPAD9, 0x49),
                (VK_NEXT, VK_NUMPAD3, 0x51),
                (VK_RCONTROL, VK_LCONTROL, 0x1D),
                (VK_RMENU, VK_LMENU, 0x38),
                (VK_DIVIDE, slash, 0x35),
            ] {
                let pair = [extended as u8, plain as u8];
                let keyboard = SharedKeys::new();
                let out = read_pair(keyboard.key_states(pair.into_iter()));
                let want = [(pair[0], 0xE000 | scan), (pair[1], scan)];
                if out != want {
                    wrong.push(format!(
                        "{extended:#x}/{plain:#x}: read {out:x?}, want {want:x?}"
                    ));
                    continue;
                }
                keyboard.message(wm::WM_SETFOCUS, 0, 0);
                keyboard.message(wm::WM_KEYDOWN, usize::from(extended), 1 << 24);
                keyboard.message(wm::WM_KEYDOWN, usize::from(plain), 0);
                let held = read_pair(keyboard.key_states(pair.into_iter()));
                if held != out {
                    wrong.push(format!(
                        "{extended:#x}/{plain:#x}: held {held:x?}, want {out:x?}"
                    ));
                }
                // SAFETY: plain layout query. The non-extended keypad scan
                // alone cannot recover Num Lock, so check its VK above.
                let vk = unsafe { MapVirtualKeyW(out[0].1, MAPVK_VSC_TO_VK_EX) };
                if vk != u32::from(extended) && !host_folds_to_plain_key(extended, plain, vk) {
                    wrong.push(format!(
                        "{extended:#x}: {:#x} maps back to {vk:#x}",
                        out[0].1
                    ));
                }
            }
            assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        }

        #[test]
        fn shared_virtual_keys_keep_both_physical_keys_until_release() {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_UP;
            use windows_sys::Win32::UI::WindowsAndMessaging as wm;

            const EXTENDED: isize = 1 << 24;
            for (vk, scan, fallback) in [(VK_RETURN, 0x1C, 0x1C), (VK_UP, 0x48, 0xE048)] {
                let keyboard = SharedKeys::new();
                let held = || keyboard.key_states(std::iter::once(vk as u8));
                let message = |msg, flags| keyboard.message(msg, usize::from(vk), flags);
                let single = |scan_code| {
                    assert_eq!(
                        held(),
                        [KeyState { virtual_key: vk as u8, scan_code, ..Default::default() }]
                    );
                };
                single(fallback);
                message(wm::WM_SETFOCUS, 0);
                assert!(held().is_empty());
                message(wm::WM_KEYDOWN, EXTENDED);
                single(0xE000 | scan);
                message(wm::WM_KEYDOWN, 0);
                message(wm::WM_KEYDOWN, 1 << 30);
                assert_eq!(
                    read_pair(held()),
                    [(vk as u8, scan), (vk as u8, 0xE000 | scan)]
                );
                message(wm::WM_KEYUP, EXTENDED);
                single(scan);
                message(wm::WM_SYSKEYDOWN, EXTENDED);
                message(wm::WM_SYSKEYUP, 0);
                single(0xE000 | scan);
                message(wm::WM_KEYUP, EXTENDED);
                assert!(held().is_empty());
                message(wm::WM_KEYDOWN, EXTENDED);
                assert!(keyboard.key_states(std::iter::empty()).is_empty());
                message(wm::WM_KEYDOWN, 0);
                message(wm::WM_KILLFOCUS, 0);
                single(fallback);
            }
        }

        #[test]
        fn enter_held_on_after_alt_enter_is_no_press() {
            use windows_sys::Win32::UI::WindowsAndMessaging as wm;

            const REPEAT: isize = 1 << 30;
            for (side, scan) in [(0, 0x1C), (1 << 24, 0xE01C)] {
                let keyboard = SharedKeys::new();
                let message = |msg, flags| keyboard.message(msg, usize::from(VK_RETURN), side | flags);
                let held = || {
                    let physical = std::iter::once(VK_RETURN as u8);
                    let keys = keyboard.key_states(physical.clone());
                    with_held_keys(&keyboard, physical, |fast| {
                        assert_eq!(fast.is_empty(), keys.is_empty(), "fast refresh, {scan:#x}");
                    });
                    keys.iter().map(|key| key.scan_code).collect::<Vec<_>>()
                };
                assert_eq!(held(), [0x1C], "no window messages");
                message(wm::WM_SETFOCUS, 0);
                // The window took Alt+Enter; then Alt goes up and Enter stays down.
                assert!(held().is_empty());
                for _ in 0..3 {
                    message(wm::WM_KEYDOWN, REPEAT);
                    assert!(held().is_empty(), "{scan:#x}");
                }
                message(wm::WM_KEYUP, REPEAT);
                assert!(held().is_empty(), "{scan:#x}");
                // Pressed anew it is the title's, however long it is held.
                message(wm::WM_KEYDOWN, 0);
                assert_eq!(held(), [scan]);
                message(wm::WM_KEYDOWN, REPEAT);
                assert_eq!(held(), [scan]);
                message(wm::WM_KEYUP, REPEAT);
                assert!(held().is_empty(), "{scan:#x}");
            }
        }
    }

    /// The foreground window is one of ours (the title's or our fallback).
    pub(super) fn focused() -> bool {
        let mut process = 0;
        // SAFETY: plain queries; a null window gives process 0.
        unsafe {
            GetWindowThreadProcessId(GetForegroundWindow(), &mut process);
            process == GetCurrentProcessId()
        }
    }

}

/// `XIAOHU_TRAINER=1` (off by default): a page shared with a mod menu running inside the title
/// (the Z-ROX trainer). We publish the host pads' buttons there, and while the menu says it is
/// open, the buttons that drive it (D-pad, A, B, LB, RB) are held back from the title, so they
/// move the menu and not the game. The menu writes a heartbeat; one that stops (the menu gone)
/// ends the hold within a second. Without the switch no page is mapped and nothing changes.
///
/// Ported from Darner contributors / Z-ROX (`cgbj-controller-hold.patch`), GPL-3.0-or-later.
mod menu_share {
    use super::{A, B, DOWN, LEFT, LEFT_SHOULDER, RIGHT, RIGHT_SHOULDER, UP};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{LazyLock, Mutex};
    use std::time::{Duration, Instant};

    /// "ZROX" in the address, 64 KiB aligned; the menu looks for the page here.
    pub const ADDRESS: usize = 0x5A52_4F58_0000;
    const MAGIC: u32 = 0x5A52_4F58;
    const MENU_BUTTONS: u32 = UP | DOWN | LEFT | RIGHT | A | B | LEFT_SHOULDER | RIGHT_SHOULDER;

    #[repr(C)]
    struct Page {
        magic: AtomicU32,
        version: AtomicU32,
        buttons: AtomicU32,
        menu_open: AtomicU32,
        heartbeat: AtomicU32,
    }

    static PAGE: LazyLock<Option<&'static Page>> =
        LazyLock::new(|| if super::super::trainer() { map() } else { None });
    static BEAT: Mutex<(u32, Option<Instant>)> = Mutex::new((0, None));

    #[cfg(windows)]
    fn map() -> Option<&'static Page> {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        // SAFETY: a fresh committed page at a fixed address, or null if it is taken.
        let at = unsafe { VirtualAlloc(ADDRESS as *const _, 4096, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        if at as usize != ADDRESS {
            tracing::info!("trainer menu page not mapped (address taken)");
            return None;
        }
        // SAFETY: committed, zeroed, ours for the process' life; only atomics live there.
        let page = unsafe { &*(at as *const Page) };
        page.version.store(1, Ordering::Relaxed);
        page.magic.store(MAGIC, Ordering::Release);
        tracing::info!("trainer menu page mapped (XIAOHU_TRAINER=1)");
        Some(page)
    }

    #[cfg(not(windows))]
    fn map() -> Option<&'static Page> {
        None
    }

    /// Publishes the host pads' `buttons`; returns the buttons to hold back from the title.
    pub fn exchange(buttons: u32) -> u32 {
        let Some(page) = *PAGE else { return 0 };
        page.buttons.store(buttons, Ordering::Release);
        if page.menu_open.load(Ordering::Acquire) != 1 {
            return 0;
        }
        let beat = page.heartbeat.load(Ordering::Acquire);
        let mut last = BEAT.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if last.0 != beat || last.1.is_none() {
            *last = (beat, Some(now));
        }
        if last.1.is_some_and(|t| now.duration_since(t) > Duration::from_secs(1)) {
            return 0;
        }
        MENU_BUTTONS
    }
}

#[cfg(test)]
mod cpug_tests {
    use super::*;

    #[test]
    fn cpug_hub_index_pointer_math_matches_linear_and_microbench() {
        use std::hint::black_box;
        use std::time::Instant;

        let devices: [Device; DEVICES] = std::array::from_fn(Device::new);
        for i in 0..DEVICES {
            let ptr = &devices[i] as *const Device;
            assert_eq!(device_index_fast(&devices, ptr), Some(i));
            // Misaligned interior pointer must return None.
            let misaligned = (ptr as usize + 1) as *const Device;
            assert_eq!(device_index_fast(&devices, misaligned), None);
        }
        assert_eq!(device_index_fast(&devices, std::ptr::null()), None);
        let past_end = unsafe { devices.as_ptr().add(DEVICES) };
        assert_eq!(device_index_fast(&devices, past_end), None);
        let before = (devices.as_ptr() as usize).saturating_sub(size_of::<Device>()) as *const Device;
        assert_eq!(device_index_fast(&devices, before), None);

        let iters = 500_000usize;
        let ptrs: [*const Device; DEVICES] = std::array::from_fn(|i| &devices[i] as *const Device);
        let t0 = Instant::now();
        for i in 0..iters {
            let p = black_box(ptrs[i % DEVICES]);
            black_box(devices.iter().position(|d| std::ptr::eq(d, p)));
        }
        let linear_ns = t0.elapsed().as_nanos() as f64 / iters as f64;

        let t1 = Instant::now();
        for i in 0..iters {
            let p = black_box(ptrs[i % DEVICES]);
            black_box(device_index_fast(&devices, p));
        }
        let fast_ns = t1.elapsed().as_nanos() as f64 / iters as f64;
        eprintln!(
            "bench_cpug_hub_index: linear={linear_ns:.2} ns/call -> ptr_math={fast_ns:.2} ns/call ({:.2}x)",
            linear_ns / fast_ns.max(0.01)
        );
    }

    #[test]
    fn drop_pause_holds_stand_in_on_active_pad_drop_and_leaves_kbm_only_untouched() {
        struct ResetLastInput(u8);
        impl Drop for ResetLastInput {
            fn drop(&mut self) {
                LAST_INPUT.store(self.0, Ordering::Relaxed);
            }
        }

        let _mouse_guard = mouse::test_lock();
        let _reset = ResetLastInput(LAST_INPUT.swap(0, Ordering::Relaxed));

        let make_state = || State {
            drop_pause: Default::default(),
            takeover: Default::default(),
            slots: Default::default(),
            taps: Default::default(),
            pad_taps: Default::default(),
            pads_away: false,
            callbacks: Vec::new(),
            pending: Vec::new(),
            running: Vec::new(),
            last_pads: [None; PADS],
            bound_keys: Vec::new(),
            last_fallback_us: 0,
        };
        let devices: [Device; DEVICES] = std::array::from_fn(Device::new);
        let no_pads = [None; PADS];
        let one_host_pad = [Some(PadState { buttons: A, ..Default::default() }), None, None, None];
        let key_w = vec![KeyState { virtual_key: b'W', ..Default::default() }];

        for one_pad in [true, false] {
            // 1. KBM-only player with no pad ever connected: stand-in stays connected, nothing new.
            LAST_INPUT.store(0, Ordering::Relaxed);
            let mut st = make_state();
            st.poll(&devices, one_pad, no_pads, Vec::new());
            assert!(st.slots[FALLBACK].connected, "one_pad={one_pad}: kbm-only connects stand-in");
            st.poll(&devices, one_pad, no_pads, key_w.clone());
            assert!(st.slots[FALLBACK].connected, "one_pad={one_pad}: kbm-only stays connected");
            st.poll(&devices, one_pad, no_pads, Vec::new());
            assert!(st.slots[FALLBACK].connected, "one_pad={one_pad}: kbm-only never drops");

            // 2. Active pad drops out: title has no connected gamepad until KBM or pad returns.
            LAST_INPUT.store(0, Ordering::Relaxed);
            let mut st = make_state();
            note_input(LastInput::Pad);
            st.poll(&devices, one_pad, one_host_pad, Vec::new());
            assert_eq!(st.slots[0].connected, !one_pad);
            assert_eq!(st.slots[FALLBACK].connected, one_pad);

            // Pad drops out -> all gamepad slots disconnected.
            st.poll(&devices, one_pad, no_pads, Vec::new());
            assert!(!st.slots[0].connected, "one_pad={one_pad}: host slot disconnected");
            assert!(
                !st.slots[FALLBACK].connected,
                "one_pad={one_pad}: stand-in held back so title shows disconnected screen"
            );

            // Pressing a key restores the stand-in on the same poll.
            st.poll(&devices, one_pad, no_pads, key_w.clone());
            assert!(
                st.slots[FALLBACK].connected,
                "one_pad={one_pad}: keyboard input brings stand-in back"
            );

            // 3. Idle pad drops out while KBM was used last: stand-in stays connected.
            note_input(LastInput::KeyboardMouse);
            st.poll(&devices, one_pad, one_host_pad, Vec::new());
            st.poll(&devices, one_pad, no_pads, Vec::new());
            assert!(
                st.slots[FALLBACK].connected,
                "one_pad={one_pad}: idle pad drop while using KBM connects stand-in immediately"
            );
        }
    }

    #[test]
    fn input_fast_and_one_pad_prefer_xiaohu_over_victory_and_default_on() {
        use std::ffi::OsStr;

        assert!(default_on_zero_off(None, None));
        assert!(!default_on_zero_off(Some(OsStr::new("0")), None));
        assert!(!default_on_zero_off(None, Some(OsStr::new("0"))));
        assert!(!default_on_zero_off(Some(OsStr::new("0")), Some(OsStr::new("1"))));
        assert!(default_on_zero_off(Some(OsStr::new("1")), Some(OsStr::new("0"))));
        // Every off word, as a command window writes it too; an empty one says nothing.
        for off in ["0 ", "\"0\"", "off", "False", "no"] {
            assert!(!default_on_zero_off(Some(OsStr::new(off)), None), "{off:?}");
        }
        assert!(!default_on_zero_off(Some(OsStr::new("")), Some(OsStr::new("0"))));
        assert!(default_on_zero_off(Some(OsStr::new("")), None));
    }

    #[test]
    fn switches_unset_pass_pad_input_and_rumble_through_byte_for_byte() {
        use std::sync::{Arc, Mutex};

        // 1. All new switches default OFF when unset.
        assert!(!xiaohu_core::switch::on_either_in(
            "XIAOHU_PAD_BINDINGS",
            None,
            "VICTORY_PAD_BINDINGS",
            None,
        ));
        assert!(!xiaohu_core::switch::on_either_in(
            "XIAOHU_GENERIC_PADS",
            None,
            "VICTORY_GENERIC_PADS",
            None,
        ));
        assert!(!xiaohu_core::switch::on_either_in(
            "XIAOHU_XBOX_TRIGGER_RUMBLE",
            None,
            "VICTORY_XBOX_TRIGGER_RUMBLE",
            None,
        ));
        let _mouse_guard = mouse::test_lock();
        let _bind_guard = bindings::TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        bindings::reset_all();
        assert!(!generic::enabled());
        assert!(!crate::xbox_triggers::enabled());
        assert!(!crate::xbox_triggers::owns_slot(0));

        // 2. With no button bound and XIAOHU_PAD_BINDINGS unset, the poll path must not enter
        //    bindings::apply and must deliver the exact input bytes.
        assert!(!bindings::enabled());

        let expected_pad = PadState {
            buttons: A | B | Y | LEFT_SHOULDER | UP,
            left_trigger: 0.725,
            right_trigger: 0.375,
            left_x: -0.625,
            left_y: 0.875,
            right_x: 0.25,
            right_y: -0.5,
        };
        let expected_keys = vec![KeyState {
            scan_code: 0x1E,
            code_point: 0,
            virtual_key: b'A',
            dead_key: false,
        }];
        let recorded_rumble: Arc<Mutex<Vec<(usize, u16, u16)>>> = Arc::new(Mutex::new(Vec::new()));

        struct FixedSource {
            pad: PadState,
            keys: Vec<KeyState>,
            rumble_log: Arc<Mutex<Vec<(usize, u16, u16)>>>,
        }
        impl Source for FixedSource {
            fn pad(&mut self, slot: usize) -> Option<PadState> {
                (slot == 0).then_some(self.pad)
            }
            fn keys(&mut self) -> Vec<KeyState> {
                self.keys.clone()
            }
            fn rumbler(&self) -> Rumbler {
                let log = self.rumble_log.clone();
                Box::new(move |slot, low, high| {
                    log.lock().unwrap().push((slot, low, high));
                })
            }
        }

        crate::settings::set_menu_open_for_test(false);
        let hub = Hub::new(
            Box::new(FixedSource {
                pad: expected_pad,
                keys: expected_keys.clone(),
                rumble_log: recorded_rumble.clone(),
            }),
            false,
        );
        hub.poll();

        // Compare delivered PadState byte-for-byte against the source PadState.
        let state = hub.state();
        let delivered_pad = match &state.slots[0].history.back().expect("slot 0 reading").value {
            Value::Pad(p) => *p,
            Value::Keys(_) => panic!("expected pad reading"),
        };
        // SAFETY: PadState is #[repr(C)] with plain u32/f32 fields and no padding (28 bytes).
        let got_bytes: [u8; size_of::<PadState>()] =
            unsafe { std::mem::transmute_copy(&delivered_pad) };
        let want_bytes: [u8; size_of::<PadState>()] =
            unsafe { std::mem::transmute_copy(&expected_pad) };
        assert_eq!(got_bytes, want_bytes, "off path must preserve PadState byte-for-byte");

        // Compare delivered rumble against exact XInput scaling (trigger motors untouched).
        drop(state);
        let motors: [f32; 4] = [0.5, 0.25, 0.9, 0.8];
        set_rumble(&hub.devices[0], &motors);
        hub.rumble(0);
        let want_low = (0.5f32 * f32::from(u16::MAX)) as u16;
        let want_high = (0.25f32 * f32::from(u16::MAX)) as u16;
        assert_eq!(
            *recorded_rumble.lock().unwrap(),
            vec![(0, want_low, want_high)]
        );
        if !playstation::enabled() && !playstation::trace_enabled() {
            assert_eq!(hub.devices[0].info.rumble_motors, 0x3);
        }

        // Another strength is set at once, though the title asks for nothing new.
        recorded_rumble.lock().unwrap().clear();
        hub.rumble_at(50, 0);
        hub.rumble_at(50, 0);
        hub.rumble_at(0, 0);
        assert_eq!(
            *recorded_rumble.lock().unwrap(),
            vec![(0, feel::motor(want_low, 50), feel::motor(want_high, 50)), (0, 0, 0)]
        );
    }
}

#[cfg(test)]
mod connection_tests {
    use super::*;

    extern "system" fn ignore(_: u64, _: *mut c_void, _: *const Device, _: u64, _: u32, _: u32) {}

    /// A hub's state with the title registered for gamepad connections.
    fn state() -> State {
        State {
            drop_pause: Default::default(),
            takeover: Default::default(),
            slots: Default::default(),
            taps: Default::default(),
            pad_taps: Default::default(),
            pads_away: false,
            callbacks: vec![Registration {
                token: 1,
                device: 0,
                kind: GAMEPAD_KIND,
                status: STATUS_CONNECTED,
                context: 0,
                callback: ignore,
            }],
            pending: Vec::new(),
            running: Vec::new(),
            last_pads: [None; PADS],
            bound_keys: Vec::new(),
            last_fallback_us: 0,
        }
    }

    /// What the title is told in one poll: (device, connected) per callback.
    fn told(
        state: &mut State,
        devices: &[Device; DEVICES],
        pads: [Option<PadState>; PADS],
    ) -> Vec<(usize, bool)> {
        let events = state.poll(devices, false, pads, Vec::new());
        events
            .iter()
            .map(|e| (e.device, e.current & STATUS_CONNECTED != 0))
            .collect()
    }

    #[test]
    fn a_pad_connecting_beside_the_stand_in_leaves_the_titles_gamepad_connected() {
        let _guard = mouse::test_lock();
        crate::settings::set_menu_open_for_test(false);
        let devices: [Device; DEVICES] = std::array::from_fn(Device::new);
        let pad = Some(PadState::default());
        let mut s = state();
        assert_eq!(told(&mut s, &devices, [None; PADS]), [(FALLBACK, true)]);
        // The title is told of no change: the device it took as its gamepad
        // stays, and no "controller disconnected" screen comes up.
        assert_eq!(told(&mut s, &devices, [None, pad, None, None]), []);
        assert_eq!(told(&mut s, &devices, [None, pad, None, None]), []);
        // A second pad is a device of its own.
        assert_eq!(told(&mut s, &devices, [None, pad, pad, None]), [(2, true)]);
        // A pad there from the start is a device of its own, and the stand-in
        // never connects.
        let mut s = state();
        assert_eq!(told(&mut s, &devices, [pad, None, None, None]), [(0, true)]);
    }

    #[test]
    fn a_refresh_takes_the_bound_keys_and_not_the_menus() {
        let key = |virtual_key| KeyState { virtual_key, ..Default::default() };
        let vks = |keys: &[KeyState], bound: &[KeyState]| {
            refresh_keys(keys, bound, |vk| vk == 0x1B).iter().map(|k| k.virtual_key).collect::<Vec<_>>()
        };
        assert_eq!(vks(&[key(b'W')], &[]), [b'W']);
        assert_eq!(vks(&[key(0x1B), key(b'W')], &[]), [b'W']);
        assert_eq!(vks(&[], &[key(b'X')]), [b'X']);
        assert_eq!(vks(&[key(b'W'), key(b'X')], &[key(b'X')]), [b'W', b'X']);
    }

    #[test]
    fn a_pad_button_bound_to_a_key_stays_held_and_is_no_use_of_the_keyboard() {
        use std::sync::Arc;

        struct Host(Arc<Mutex<(u32, Vec<KeyState>)>>);
        impl Source for Host {
            fn pad(&mut self, slot: usize) -> Option<PadState> {
                (slot == 0).then(|| PadState { buttons: lock(&self.0).0, ..Default::default() })
            }
            fn keys(&mut self) -> Vec<KeyState> {
                lock(&self.0).1.clone()
            }
            fn rumbler(&self) -> Rumbler {
                Box::new(|_, _, _| {})
            }
        }
        struct Restore(u8);
        impl Drop for Restore {
            fn drop(&mut self) {
                bindings::reset_all();
                LAST_INPUT.store(self.0, Ordering::Relaxed);
            }
        }
        let _guard = mouse::test_lock();
        let _bind_guard = bindings::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = Restore(LAST_INPUT.load(Ordering::Relaxed));
        crate::settings::set_menu_open_for_test(false);
        bindings::reset_all();
        bindings::set_action_for_button(
            bindings::button_index("paddle_l1").unwrap(),
            bindings::TargetAction::Key(b'X'),
        );
        let host = Arc::new(Mutex::new((bindings::PADDLE_L1_BIT, Vec::new())));
        let hub = Hub::new(Box::new(Host(host.clone())), true);
        // The buttons of a reading the title asks for `after` us after the
        // last sample; the keyboard itself holds nothing.
        let read = |after: u64| {
            let mut state = hub.state();
            let ts = state.last_fallback_us + after;
            assert!(state.refresh_fallback_at(&hub.devices, true, ts, |bound| {
                fixed_fallback(&refresh_keys(&[], bound, |_| false))
            }));
            match &state.slots[FALLBACK].history.back().unwrap().value {
                Value::Pad(pad) => pad.buttons,
                Value::Keys(_) => panic!("a pad's reading"),
            }
        };

        note_input(LastInput::Pad);
        hub.poll();
        assert_eq!(read(4_500), X, "held between two polls");
        // (Other tests note pads of their own kind meanwhile.)
        assert_ne!(last_input(), Some(LastInput::KeyboardMouse));
        // Let go: the key goes with it, and the pad still vibrates.
        lock(&host).0 = 0;
        hub.poll();
        assert_eq!(read(4_500), 0);
        assert_ne!(last_input(), Some(LastInput::KeyboardMouse));
        // A key of the keyboard is one, beside a bound button too.
        *lock(&host) = (bindings::PADDLE_L1_BIT, vec![KeyState { virtual_key: b'W', ..Default::default() }]);
        hub.poll();
        assert_eq!(last_input(), Some(LastInput::KeyboardMouse));
        // The same key held on both is the keyboard's.
        note_input(LastInput::Pad);
        lock(&host).1 = vec![KeyState { virtual_key: b'X', ..Default::default() }];
        hub.poll();
        assert!(hub.state().bound_keys.is_empty());
        assert_eq!(last_input(), Some(LastInput::KeyboardMouse));
    }

    #[test]
    fn an_input_thread_is_lifted_one_step() {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
        let lifted = std::thread::spawn(|| {
            // SAFETY: the calling thread's own pseudo handle.
            run_above_normal().then(|| unsafe { GetThreadPriority(GetCurrentThread()) })
        });
        assert_eq!(lifted.join().unwrap(), Some(1));
    }

    #[test]
    fn a_pad_press_between_two_reads_reaches_the_title_once() {
        let _guard = mouse::test_lock();
        crate::settings::set_menu_open_for_test(false);
        let devices: [Device; DEVICES] = std::array::from_fn(Device::new);
        let pad = |buttons| Some(PadState { buttons, ..Default::default() });
        let newest = |s: &State, device: usize| match &s.slots[device].history.back().unwrap().value {
            Value::Pad(pad) => pad.buttons,
            Value::Keys(_) => panic!("a pad's reading"),
        };
        let read = |s: &mut State, one_pad: bool, device: usize| {
            let buttons = newest(s, device);
            s.taps_read(one_pad, device, PadState { buttons, ..Default::default() });
            buttons
        };
        let rest = [None, pad(0), pad(0), None];
        for one_pad in [true, false] {
            // On the title's one pad, or on the device of its own slot.
            let device = if one_pad { FALLBACK } else { 1 };
            let mut s = state();
            // Two pads, one press each, both over before the title reads.
            for pads in [rest, [None, pad(A), pad(B), None], rest] {
                s.poll(&devices, one_pad, pads, Vec::new());
            }
            assert_eq!(read(&mut s, one_pad, device), if one_pad { A | B } else { A });
            s.poll(&devices, one_pad, rest, Vec::new());
            assert_eq!(newest(&s, device), 0, "one_pad={one_pad}: seen once");
            if !one_pad {
                assert_eq!(newest(&s, 2), B, "the title has not read that device");
            }
            // A press the title saw while it was down gets no longer by it.
            s.poll(&devices, one_pad, [None, pad(X), pad(0), None], Vec::new());
            assert_eq!(read(&mut s, one_pad, device), X);
            s.poll(&devices, one_pad, rest, Vec::new());
            assert_eq!(newest(&s, device), 0);
        }
        // The refresh at the title's own call has the press too, and only
        // until it is read: on the one pad, and with the pad on the stand-in's
        // device.
        for one_pad in [true, false] {
            let mut s = state();
            if !one_pad {
                s.poll(&devices, false, [None; PADS], Vec::new());
            }
            for pads in [rest, [None, pad(A), pad(0), None], rest] {
                s.poll(&devices, one_pad, pads, Vec::new());
            }
            assert_eq!(s.takeover.slot(), (!one_pad).then_some(1));
            let refreshed = |s: &mut State| {
                let ts = s.last_fallback_us + FRESH_FALLBACK_MIN_US;
                assert!(s.refresh_fallback_at(&devices, one_pad, ts, |_| PadState::default()));
                newest(s, FALLBACK)
            };
            assert_eq!(refreshed(&mut s), A, "one_pad={one_pad}");
            assert_eq!(refreshed(&mut s), A, "one_pad={one_pad}: not read yet");
            assert_eq!(read(&mut s, one_pad, FALLBACK), A);
            assert_eq!(refreshed(&mut s), 0, "one_pad={one_pad}: seen once");
        }
        // A press under our menu is not the title's.
        let mut s = state();
        crate::settings::set_menu_open_for_test(true);
        s.poll(&devices, true, [pad(A), None, None, None], Vec::new());
        crate::settings::set_menu_open_for_test(false);
        s.poll(&devices, true, [pad(0), None, None, None], Vec::new());
        assert_eq!(newest(&s, FALLBACK), 0);
    }

    #[test]
    fn focus_loss_discards_unread_pad_taps_even_on_refresh() {
        let _guard = mouse::test_lock();
        crate::settings::set_menu_open_for_test(false);
        let devices: [Device; DEVICES] = std::array::from_fn(Device::new);
        let mut s = state();
        let mut filter = front_only::FrontOnly::default();
        let down = PadState { buttons: A, left_trigger: 0.8, ..Default::default() };
        let rest = PadState::default();
        for (front, input, expected) in [
            (true, down, down), (false, down, rest), (true, down, rest),
            (true, rest, rest), (true, down, down),
        ] {
            let mut pads = [Some(input), None, None, None];
            filter.poll(&mut pads, front);
            s.pads_away = !front;
            s.poll(&devices, true, pads, Vec::new());
            let ts = s.last_fallback_us + FRESH_FALLBACK_MIN_US;
            assert!(s.refresh_fallback_at(&devices, true, ts, |_| rest));
            let Value::Pad(pad) = &s.slots[FALLBACK].history.back().unwrap().value else {
                panic!("a pad's reading");
            };
            assert_eq!((pad.buttons, pad.left_trigger), (expected.buttons, expected.left_trigger));
        }
    }

    /// The slots' HID owners are the process's: one test at a time.
    static PS_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn a_hid_pad_that_leaves_its_slot_is_stopped() {
        static SENT: Mutex<Vec<(u64, u16, u16)>> = Mutex::new(Vec::new());
        fn send(id: u64, low: u16, high: u16) {
            lock(&SENT).push((id, low, high));
        }
        let _guard = lock(&PS_TEST_LOCK);
        ps_route_all(&[None; PADS], |_, _, _| {});
        // The DualSense is on slot 0 and shakes.
        ps_route_all(&[Some(7), None, None, None], send);
        assert!(ps_rumble_slot(0, 900, 800, send));
        assert!(!ps_rumble_slot(1, 900, 800, send), "no HID pad there");
        // It stays while it is the slot's.
        ps_route_all(&[Some(7), None, None, None], send);
        assert_eq!(std::mem::take(&mut *lock(&SENT)), [(7, 900, 800)]);
        // An XInput pad comes: the slots are XInput's, and the title's stop
        // goes there.
        ps_route_all(&[None; PADS], send);
        assert_eq!(std::mem::take(&mut *lock(&SENT)), [(7, 0, 0)]);
        assert!(!ps_rumble_slot(0, 0, 0, send));
        // Speeds that land as the pad leaves are taken back.
        ps_route_all(&[Some(7), None, None, None], send);
        let mut sent = Vec::new();
        ps_rumble_slot(0, 5, 6, |id, low, high| {
            if sent.is_empty() {
                host::swap_ps_slot_id(0, u64::MAX);
            }
            sent.push((id, low, high));
        });
        assert_eq!(sent, [(7, 5, 6), (7, 0, 0)]);
        ps_route_all(&[None; PADS], |_, _, _| {});
    }

    #[test]
    fn a_pad_that_was_gone_when_the_title_stopped_it_starts_still() {
        use std::sync::Arc;

        struct Blinking(Arc<Mutex<Option<PadState>>>, Arc<Mutex<Vec<(usize, u16, u16)>>>);
        impl Source for Blinking {
            fn pad(&mut self, slot: usize) -> Option<PadState> {
                if slot == 0 { *lock(&self.0) } else { None }
            }
            fn keys(&mut self) -> Vec<KeyState> {
                Vec::new()
            }
            fn rumbler(&self) -> Rumbler {
                let sent = self.1.clone();
                Box::new(move |slot, low, high| lock(&sent).push((slot, low, high)))
            }
        }
        let _guard = mouse::test_lock();
        crate::settings::set_menu_open_for_test(false);
        let pad = Arc::new(Mutex::new(Some(PadState::default())));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let hub = Hub::new(Box::new(Blinking(pad.clone(), sent.clone())), true);
        hub.poll();
        hub.rumble(0);
        lock(&sent).clear();
        set_rumble(&hub.devices[FALLBACK], &[1.0, 1.0, 0.0, 0.0]);
        hub.rumble(0);
        *lock(&pad) = None;
        hub.poll();
        set_rumble(&hub.devices[FALLBACK], &[0.0; 4]);
        hub.rumble(0);
        assert_eq!(*lock(&sent), [(0, u16::MAX, u16::MAX)], "no pad, no call");
        *lock(&pad) = Some(PadState::default());
        hub.poll();
        hub.rumble(0);
        assert_eq!(*lock(&sent), [(0, u16::MAX, u16::MAX), (0, 0, 0)]);
        // Nothing more while it stays.
        hub.poll();
        hub.rumble(0);
        assert_eq!(lock(&sent).len(), 2);
        // Laid down (slot 0 idle) it stays still, picked up it goes on.
        lock(&sent).clear();
        set_rumble(&hub.devices[FALLBACK], &[1.0, 0.0, 0.0, 0.0]);
        hub.rumble(0b0001);
        assert!(lock(&sent).is_empty());
        hub.rumble(0);
        assert_eq!(*lock(&sent), [(0, u16::MAX, 0)]);
    }

    /// What the host was told: slot, low, high.
    type Told = std::sync::Arc<Mutex<Vec<(usize, u16, u16)>>>;

    /// The same pads at every poll, and what their motors are told.
    struct Still([Option<PadState>; PADS], Told);
    impl Source for Still {
        fn pad(&mut self, slot: usize) -> Option<PadState> {
            self.0[slot]
        }
        fn keys(&mut self) -> Vec<KeyState> {
            Vec::new()
        }
        fn rumbler(&self) -> Rumbler {
            let told = self.1.clone();
            Box::new(move |slot, low, high| lock(&told).push((slot, low, high)))
        }
    }

    /// Held: such a pad is idle for nobody, whatever other tests play with.
    const HELD: Option<PadState> = Some(PadState {
        buttons: A,
        left_trigger: 0.0,
        right_trigger: 0.0,
        left_x: 0.0,
        left_y: 0.0,
        right_x: 0.0,
        right_y: 0.0,
    });
    const REST: Option<PadState> = Some(PadState { buttons: 0, ..HELD.unwrap() });
    const SHOT: [f32; 4] = [1.0, 1.0, 0.0, 0.0];

    #[test]
    fn at_the_end_every_pad_is_stopped_and_none_starts_again() {
        let _guard = mouse::test_lock();
        crate::settings::set_menu_open_for_test(false);
        let told = Told::default();
        let hub = Hub::new(Box::new(Still([HELD, HELD, None, None], told.clone())), true);
        hub.poll();
        hub.rumble_look();
        lock(&told).clear();
        set_rumble(&hub.devices[FALLBACK], &SHOT);
        hub.rumble_look();
        let max = u16::MAX;
        assert_eq!(std::mem::take(&mut *lock(&told)), [(0, max, max), (1, max, max)]);

        // The end of the process, beside a thread that looks as in play, and a
        // title that goes on shooting.
        let over = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !over.load(Ordering::Relaxed) {
                    set_rumble(&hub.devices[FALLBACK], &SHOT);
                    hub.rumble_look();
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
            let done = hub.motors_off(u64::MAX, Duration::from_secs(10));
            lock(&told).push((9, 9, 9));
            std::thread::sleep(Duration::from_millis(20));
            over.store(true, Ordering::Relaxed);
            assert!(done);
        });
        let told = lock(&told);
        assert_eq!(told[told.len() - 3..], [(0, 0, 0), (1, 0, 0), (9, 9, 9)]);
        // A second way out finds it done.
        assert!(hub.motors_off(u64::MAX, Duration::ZERO));
    }

    #[test]
    fn a_second_end_waits_for_the_motors_as_the_first_does() {
        let _guard = mouse::test_lock();
        crate::settings::set_menu_open_for_test(false);
        let hub = Hub::new(Box::new(Still([HELD, None, None, None], Told::default())), true);
        hub.poll();
        hub.rumble_look();
        // Ctrl+C has just asked, and the title ends itself on another thread:
        // nothing has been stopped yet for either.
        assert!(!hub.motors_off(u64::MAX, Duration::ZERO));
        assert!(!hub.motors_off(u64::MAX, Duration::ZERO));
        hub.rumble_look();
        hub.rumble_look();
        assert!(!hub.motors_off(u64::MAX, Duration::ZERO));
        // Both wait for the same look, which whoever comes later finds done.
        hub.rumble_look();
        assert!(hub.motors_off(u64::MAX, Duration::ZERO));
    }

    #[test]
    fn a_panic_leaves_the_threads_of_the_pads_running() {
        // What the panic hook calls, with no hub and no pad.
        stop_rumble_after_panic();
        assert!(!playstation::stopping());
        assert!(!crate::xbox_triggers::stopped());
    }

    #[test]
    fn with_a_pad_each_the_title_alone_says_which_one_shakes() {
        let _guard = mouse::test_lock();
        crate::settings::set_menu_open_for_test(false);
        for (one_pad, lying) in [(true, 0b0001), (false, 0)] {
            let hub = Hub::new(Box::new(Still([REST, REST, None, None], Told::default())), one_pad);
            // The one on slot 1 was played with, ten seconds after the other.
            let ids = [idle_pad::OF_THE_SLOT; PADS];
            lock(&hub.used_pads).poll(&[REST, REST, None, None], ids, now());
            lock(&hub.used_pads).poll(&[REST, HELD, None, None], ids, now() + 10_000_000);
            hub.poll();
            assert_eq!(hub.lying_pads.load(Ordering::Relaxed), lying, "XIAOHU_ONE_PAD: {one_pad}");
        }
    }

    #[test]
    fn after_a_panic_that_was_caught_the_motors_do_again_what_the_title_asks() {
        let _guard = mouse::test_lock();
        crate::settings::set_menu_open_for_test(false);
        let told = Told::default();
        let hub = Hub::new(Box::new(Still([HELD, None, None, None], told.clone())), true);
        hub.poll();
        set_rumble(&hub.devices[FALLBACK], &SHOT);
        hub.rumble_look();
        lock(&told).clear();
        // Nobody looks here, so the wait runs out; the rest holds all the same.
        assert!(!hub.motors_off(now() + 200_000, Duration::ZERO));
        hub.rumble_look();
        assert_eq!(*lock(&told), [(0, 0, 0)]);
        std::thread::sleep(Duration::from_millis(250));
        hub.rumble_look();
        assert_eq!(*lock(&told), [(0, 0, 0), (0, u16::MAX, u16::MAX)]);
    }

    #[test]
    fn a_shot_shakes_the_pad_in_the_hand_and_not_the_one_on_the_desk() {
        let _guard = mouse::test_lock();
        crate::settings::set_menu_open_for_test(false);
        let told = Told::default();
        let hub = Hub::new(Box::new(Still([REST, HELD, None, None], told.clone())), true);
        hub.poll();
        hub.rumble(0);
        lock(&told).clear();
        let ids = [idle_pad::OF_THE_SLOT; PADS];
        let lying = lock(&hub.used_pads).poll(&[REST, HELD, None, None], ids, now() + 10_000_000);
        set_rumble(&hub.devices[FALLBACK], &SHOT);
        let held = hub.held_pads.load(Ordering::Relaxed);
        hub.rumble(idle_pad::idle(Some(LastInput::Pad), held, lying));
        assert_eq!(*lock(&told), [(1, u16::MAX, u16::MAX)]);
    }

    #[test]
    fn a_pad_pressed_behind_another_window_is_not_the_device_used_last() {
        let _guard = mouse::test_lock();
        assert!(!host::focused());
        front_only::tests::ON.set(Some(true));
        note_input(LastInput::KeyboardMouse);
        Packets::default().read(0, 1, 0, &HELD.unwrap());
        let last = last_input();
        front_only::tests::ON.set(None);
        assert_eq!(last, Some(LastInput::KeyboardMouse));
    }

    /// The A that closed the other window, still down as the game comes back.
    #[test]
    fn a_pad_held_as_the_window_comes_back_is_used_once_it_was_let_go() {
        let mut packets = Packets::default();
        let mut used = |pad: PadState, front: bool| packets.in_hand_in_front(0, &pad, front);
        let worn = PadState { left_x: 0.4, ..Default::default() };
        let held = PadState { buttons: A, right_trigger: 1.0, ..worn };
        assert!(!used(worn, true));
        assert!(used(held, true));
        assert!(!used(held, false), "behind another window");
        for _ in 0..3 {
            assert!(!used(held, true), "held since then");
        }
        // Another button is a press; what was held is one once it was let go.
        assert!(used(PadState { buttons: A | B, ..held }, true));
        assert!(!used(held, true));
        assert!(!used(worn, true));
        assert!(used(PadState { buttons: A, ..worn }, true));
        assert!(used(PadState { right_trigger: 1.0, ..worn }, true));
        // A pad that comes to the slot has nothing held.
        assert!(!used(held, false));
        packets.gone(0);
        assert!(packets.in_hand_in_front(0, &held, true));
    }

    #[test]
    fn the_prompts_of_the_stand_in_pad_show_the_letters_it_reads() {
        use super::key_places::tests::{LETTERS, azerty};
        use xiaohu_core::pad::{PadControl, fallback_key};
        use xiaohu_game::prompts::PromptKey;
        let us = LETTERS.get();
        let key = |control: PadControl| stand_in_prompt_keys(0).into_iter().find(|(c, _)| *c == control).map(|(_, keys)| keys);
        for &control in PadControl::ALL {
            assert_eq!(key(control), Some(vec![PromptKey::Virtual(fallback_key(control))]), "{control:?}");
        }
        let before = stand_in_prompt_revision();
        LETTERS.set(azerty());
        let (up, menu, after) = (key(PadControl::LeftStickUp), key(PadControl::Menu), stand_in_prompt_revision());
        LETTERS.set(us);
        assert_eq!(up, Some(vec![PromptKey::Virtual(b'Z')]));
        assert_eq!(menu, Some(vec![PromptKey::Virtual(fallback_key(PadControl::Menu))]));
        assert_ne!(before, after);
    }

    #[test]
    fn behind_another_window_a_pad_plays_on_unless_the_switch_says_no() {
        let _guard = mouse::test_lock();
        crate::settings::set_menu_open_for_test(false);
        // No window of this process is in front.
        assert!(!host::focused());
        for (switch, pad, speeds) in [(false, HELD, u16::MAX), (true, REST, 0)] {
            front_only::tests::ON.set(Some(switch));
            let told = Told::default();
            let hub = Hub::new(Box::new(Still([HELD, None, None, None], told.clone())), false);
            hub.poll();
            let read = match &hub.state().slots[0].history.back().expect("a reading").value {
                Value::Pad(pad) => *pad,
                Value::Keys(_) => panic!("a pad's reading"),
            };
            assert_eq!(Some(read), pad, "XIAOHU_PAD_FOCUS_ONLY: {switch}");
            hub.rumble_look();
            lock(&told).clear();
            set_rumble(&hub.devices[0], &SHOT);
            hub.rumble_look();
            let sum: u32 = lock(&told).iter().map(|&(_, low, _)| u32::from(low)).sum();
            assert_eq!(sum, u32::from(speeds), "XIAOHU_PAD_FOCUS_ONLY: {switch}");
        }
        front_only::tests::ON.set(None);
    }

    #[cfg(windows)]
    #[test]
    fn playstation_source_routes_steam_takeover_and_stops_hid_motors() {
        use std::sync::{Arc, Mutex};

        static STOPPED: Mutex<Vec<(u64, u16, u16)>> = Mutex::new(Vec::new());
        let _guard = PS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for slot in 0..PADS {
            host::swap_ps_slot_id(slot, u64::MAX);
        }
        STOPPED.lock().unwrap_or_else(|e| e.into_inner()).clear();

        fn record_stop(id: u64, low: u16, high: u16) {
            STOPPED
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((id, low, high));
        }

        struct FakeInner {
            pads: Arc<Mutex<[Option<PadState>; PADS]>>,
            steam: Arc<Mutex<[Option<playstation::Sony>; PADS]>>,
            rumbles: Arc<Mutex<Vec<(usize, u16, u16)>>>,
        }
        impl Source for FakeInner {
            fn pad(&mut self, slot: usize) -> Option<PadState> {
                self.pads.lock().unwrap()[slot]
            }
            fn steam_pads(&self) -> [Option<playstation::Sony>; PADS] {
                *self.steam.lock().unwrap()
            }
            fn keys(&mut self) -> Vec<KeyState> {
                Vec::new()
            }
            fn rumbler(&self) -> Rumbler {
                let rumbles = self.rumbles.clone();
                Box::new(move |slot, low, high| {
                    rumbles.lock().unwrap().push((slot, low, high));
                })
            }
        }

        let inner_pads = Arc::new(Mutex::new([None; PADS]));
        let inner_steam = Arc::new(Mutex::new([None; PADS]));
        let inner_rumbles = Arc::new(Mutex::new(Vec::new()));
        let mut source = PlayStationSource::new(Box::new(FakeInner {
            pads: inner_pads.clone(),
            steam: inner_steam.clone(),
            rumbles: inner_rumbles.clone(),
        }));
        source.ps_rumble = record_stop;

        let ps_rumbles = Arc::new(Mutex::new(Vec::new()));
        let ps_rumbles_cb = ps_rumbles.clone();
        let mut rumbler = source.rumbler_with(move |id, low, high| {
            ps_rumbles_cb.lock().unwrap().push((id, low, high));
        });

        let ds = PadState { buttons: A, ..Default::default() };
        let xbox = PadState { buttons: X, ..Default::default() };
        let hid_pads = [(10, playstation::Sony::DualSense, ds)];
        let poll = |src: &mut PlayStationSource| -> [Option<PadState>; PADS] {
            std::array::from_fn(|slot| {
                src.poll_with(
                    slot,
                    playstation::Mode::Auto,
                    |out, steam| {
                        *out = playstation::test_states(&hid_pads, &steam);
                    },
                    |_, _| {},
                )
            })
        };

        // HID DualSense alone: owns slot 0 and receives rumble.
        assert_eq!(poll(&mut source), [Some(ds), None, None, None]);
        assert!(host_slot0_is_playstation());
        rumbler(0, 1000, 2000);
        assert_eq!(*ps_rumbles.lock().unwrap(), [(10, 1000, 2000)]);

        // Steam maps the DualSense to slot 0 + an Xbox pad on slot 1: HID stops
        // motors and yields slot 0 to Steam, while Xbox stays visible on slot 1.
        *inner_pads.lock().unwrap() = [Some(ds), Some(xbox), None, None];
        *inner_steam.lock().unwrap() = [Some(playstation::Sony::DualSense), None, None, None];
        assert_eq!(poll(&mut source), [Some(ds), Some(xbox), None, None]);
        assert!(!host_slot0_is_playstation());
        assert_eq!(*STOPPED.lock().unwrap(), [(10, 0, 0)]);
        rumbler(0, 3000, 4000);
        assert_eq!(*inner_rumbles.lock().unwrap(), [(0, 3000, 4000)]);

        // Steam detaches while Xbox stays on slot 1: HID returns on slot 0.
        *inner_pads.lock().unwrap() = [None, Some(xbox), None, None];
        *inner_steam.lock().unwrap() = [None; PADS];
        assert_eq!(poll(&mut source), [Some(ds), Some(xbox), None, None]);
        assert!(host_slot0_is_playstation());

        for slot in 0..PADS {
            host::swap_ps_slot_id(slot, u64::MAX);
        }
    }
}
