//! Host pads through SDL3's gamepad API: XInput's pads, and those XInput
//! does not see, the DualShock 4 and the DualSense over USB and Bluetooth.
//! `SDL3.dll` is loaded at run time from the folder `XIAOHU_SDL_PATH` names,
//! else from beside the executable; without it, or when SDL's gamepads do
//! not start, the pads come from XInput (`super::host`). The keyboard is
//! read as with XInput (`host::keys`).
//!
//! One thread owns SDL. It starts it, then every [`TICK`] updates open pad
//! states and writes snapshots. It enumerates the device list on the first
//! tick at least [`PLUG_SCAN`] (8 ms) after the last successful scan. A
//! disconnected open handle forces an early scan.
//! It also applies the motor speeds the title asked for.
//! [`Sdl::pad`] reads the snapshot and never calls SDL. Pads take the lowest
//! free slot in the order SDL lists them (the order they connected); a slot
//! is free again when its pad goes. A pad beyond the slots gets one when
//! one is free.
//!
//! SDL has no packet number: the thread counts the changes of each pad's
//! state it sees, and that count stands in for XInput's in the counters and
//! the edge lines ([`super::Packets`]): it rises by more than one between
//! two polls when the pad changed more than once between them.
//!
//! SDL's video subsystem is not started, so SDL makes no window to show;
//! its joystick code makes message-only windows, which no enumeration of
//! windows lists.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::mpsc::{RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
};

use super::playstation::Sony;
use super::{
    A, B, DOWN, KeyState, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PADS, Packets, PadState, RIGHT,
    RIGHT_SHOULDER, RIGHT_STICK, Rumbler, Source, UP, VIEW, X, Y, host, lock,
};

/// The thread's period. XInput is read at each poll (`super::POLL`, 8 ms);
/// a snapshot is at most this much older than SDL's state when a poll
/// reads it.
const TICK: Duration = Duration::from_millis(1);
/// Refresh the SDL device list at 125 Hz, not on every 1 ms state sample.
const PLUG_SCAN: Duration = Duration::from_millis(8);

fn plug_scan_due(last: Option<Instant>, now: Instant, disconnected: impl FnOnce() -> bool) -> bool {
    last.is_none_or(|last| now.saturating_duration_since(last) >= PLUG_SCAN) || disconnected()
}
/// How long the hub's start waits for SDL to start before it gives up on it.
const START_WAIT: Duration = Duration::from_secs(10);
/// SDL runs a rumble for a duration; the title, as XInput, sets a speed
/// that holds until the next. A speed is sent for this long and sent again
/// after [`RUMBLE_RESEND`] (SDL then only moves its end), so it holds until
/// the title changes it, and ends by itself should this thread stop.
const RUMBLE_HOLD_MS: u32 = 2000;
const RUMBLE_RESEND: Duration = Duration::from_secs(1);
/// A pad SDL listed but did not open is tried again after this, the wait
/// doubling with each failure up to [`REOPEN_MAX`]: an open can fail while
/// Windows is still setting a pad up, or while another program holds it.
const REOPEN_FIRST: Duration = Duration::from_millis(500);
const REOPEN_MAX: Duration = Duration::from_secs(8);
/// A trigger at least this far down (of 32767) counts as down in the edge
/// lines: half way, as XInput's 128 of 255.
const TRIGGER_DOWN: i16 = 16384;

const SDL_INIT_GAMEPAD: u32 = 0x2000;

/// `SDL_GamepadButton` by position (south: Xbox A, PlayStation cross), and
/// our bit for it. Not given to the title: guide, touchpad, paddles, misc.
const BUTTONS: [(c_int, u32); 14] = [
    (0, A), // south
    (1, B), // east
    (2, X), // west
    (3, Y), // north
    (4, VIEW),
    (6, MENU), // start
    (7, LEFT_STICK),
    (8, RIGHT_STICK),
    (9, LEFT_SHOULDER),
    (10, RIGHT_SHOULDER),
    (11, UP),
    (12, DOWN),
    (13, LEFT),
    (14, RIGHT),
];
/// Extra SDL3 buttons read only for the controller bindings (never exposed to the title).
const EXTRA_BUTTONS: [(c_int, u32); 7] = [
    (5, super::bindings::GUIDE_BIT),
    (15, super::bindings::MISC_BIT),
    (16, super::bindings::PADDLE_R1_BIT),
    (17, super::bindings::PADDLE_L1_BIT),
    (18, super::bindings::PADDLE_R2_BIT),
    (19, super::bindings::PADDLE_L2_BIT),
    (20, super::bindings::TOUCHPAD_BIT),
];
/// `SDL_GamepadAxis`: left x and y, right x and y, left and right trigger.
const AXES: usize = 6;

/// SDL's hints for a process that is not SDL's app, set before it starts
/// (`SDL_hints.h`).
const HINTS: [(&CStr, &CStr); 3] = [
    // SDL would set the system timer to 1 ms for the process: the title's
    // timing would then differ with SDL3.dll there or not.
    (c"SDL_TIMER_RESOLUTION", c"0"),
    // SDL would turn SIGINT and SIGTERM into a quit event nobody here reads
    // (documented for POSIX; set wherever).
    (c"SDL_NO_SIGNAL_HANDLERS", c"1"),
    // The pads are read whatever window has focus, as XInput reads them;
    // focus is the layer's to judge (the keyboard's).
    (c"SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS", c"1"),
];

/// Hints keeping SDL away from Sony PlayStation pads when
/// `XIAOHU_DUALSENSE_HID_WITH_SDL=1` so `playstation.rs`'s direct HID reader
/// owns them alongside `SDL3.dll`.
const PS_IGNORE_HINTS: [(&CStr, &CStr); 2] = [
    (c"SDL_JOYSTICK_HIDAPI_PS4", c"0"),
    (c"SDL_JOYSTICK_HIDAPI_PS5", c"0"),
];

/// The pads `playstation::Sony::of` knows, as SDL's device lists write them
/// (`0xVVVV/0xPPPP`, between commas).
const PS_IGNORE_DEVICES: &str =
    "0x054C/0x05C4,0x054C/0x09CC,0x054C/0x0BA0,0x054C/0x0CE6,0x054C/0x0DF2";

/// `SDL_HintPriority`'s `SDL_HINT_OVERRIDE`: a hint set at it is used over an
/// environment variable of the same name.
const SDL_HINT_OVERRIDE: c_int = 2;

/// `SDL_GAMECONTROLLER_IGNORE_DEVICES` with the PlayStation pads in it: the
/// pairs of [`PS_IGNORE_DEVICES`], then the list the variable already held
/// (`existing`), as written. SDL takes a value of `@` and a path for the file
/// there holding the list; `read` gives that file's text, `None` when it
/// cannot be read.
fn build_ignore_devices_hint(
    existing: Option<&str>,
    read: impl FnOnce(&str) -> Option<String>,
) -> CString {
    let theirs = match existing {
        Some(value) => match value.strip_prefix('@') {
            Some(path) => read(path).unwrap_or_default(),
            None => value.to_owned(),
        },
        None => String::new(),
    };
    // SDL reads a C string: nothing after a NUL, which a file can hold.
    let theirs = theirs.split('\0').next().unwrap_or_default().trim();
    let listed = plain_pairs(theirs).unwrap_or_default();
    let mut list: Vec<&str> = PS_IGNORE_DEVICES
        .split(',')
        .filter(|ours| !pair(ours).is_some_and(|ours| listed.contains(&ours)))
        .collect();
    if !theirs.is_empty() {
        list.push(theirs);
    }
    CString::new(list.join(",")).expect("no NUL is left")
}

/// A pair written `0xVVVV/0xPPPP`, with one to four hex digits each.
fn pair(text: &str) -> Option<(u16, u16)> {
    let hex = |part: &str| {
        let digits = part.strip_prefix("0x")?;
        if digits.is_empty() || digits.len() > 4 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u16::from_str_radix(digits, 16).ok()
    };
    let (vendor, product) = text.split_once('/')?;
    Some((hex(vendor)?, hex(product)?))
}

/// The pairs of a list that is only pairs between commas and white space,
/// which SDL reads as they are written; `None` for any other text.
fn plain_pairs(list: &str) -> Option<Vec<(u16, u16)>> {
    list.split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|item| !item.is_empty())
        .map(pair)
        .collect()
}

fn should_ignore_playstation(mode: super::playstation::Mode, hid_with_sdl: bool) -> bool {
    hid_with_sdl && mode != super::playstation::Mode::Off
}

type Gamepad = *mut c_void;
type Export = unsafe extern "system" fn() -> isize;

/// The SDL functions used, with their signatures from SDL 3.4's headers.
/// One marked `#[optional]` is `None` in an `SDL3.dll` without it, which is
/// used all the same.
macro_rules! api {
    (
        $($field:ident: $name:literal => $ty:ty,)*
        $(#[optional] $optional:ident: $optional_name:literal => $optional_ty:ty,)*
    ) => {
        struct Api {
            $($field: $ty,)*
            $($optional: Option<$optional_ty>,)*
        }

        impl Api {
            fn bind(find: impl Fn(&CStr) -> Result<Export, String>) -> Result<Api, String> {
                Ok(Api {
                    $($field: {
                        let f = find($name)?;
                        // SAFETY: SDL's export of that name, of that signature.
                        unsafe { std::mem::transmute::<Export, $ty>(f) }
                    },)*
                    $($optional: find($optional_name).ok().map(|f| {
                        // SAFETY: as above.
                        unsafe { std::mem::transmute::<Export, $optional_ty>(f) }
                    }),)*
                })
            }
        }
    };
}

api! {
    get_version: c"SDL_GetVersion" => unsafe extern "C" fn() -> c_int,
    set_main_ready: c"SDL_SetMainReady" => unsafe extern "C" fn(),
    set_hint: c"SDL_SetHint" => unsafe extern "C" fn(*const c_char, *const c_char) -> bool,
    init: c"SDL_Init" => unsafe extern "C" fn(u32) -> bool,
    quit: c"SDL_Quit" => unsafe extern "C" fn(),
    get_error: c"SDL_GetError" => unsafe extern "C" fn() -> *const c_char,
    free: c"SDL_free" => unsafe extern "C" fn(*mut c_void),
    set_joystick_events_enabled: c"SDL_SetJoystickEventsEnabled" => unsafe extern "C" fn(bool),
    set_gamepad_events_enabled: c"SDL_SetGamepadEventsEnabled" => unsafe extern "C" fn(bool),
    update_gamepads: c"SDL_UpdateGamepads" => unsafe extern "C" fn(),
    get_gamepads: c"SDL_GetGamepads" => unsafe extern "C" fn(*mut c_int) -> *mut u32,
    open_gamepad: c"SDL_OpenGamepad" => unsafe extern "C" fn(u32) -> Gamepad,
    close_gamepad: c"SDL_CloseGamepad" => unsafe extern "C" fn(Gamepad),
    gamepad_connected: c"SDL_GamepadConnected" => unsafe extern "C" fn(Gamepad) -> bool,
    get_gamepad_name: c"SDL_GetGamepadName" => unsafe extern "C" fn(Gamepad) -> *const c_char,
    get_gamepad_button: c"SDL_GetGamepadButton" => unsafe extern "C" fn(Gamepad, c_int) -> bool,
    get_gamepad_axis: c"SDL_GetGamepadAxis" => unsafe extern "C" fn(Gamepad, c_int) -> i16,
    rumble_gamepad: c"SDL_RumbleGamepad" => unsafe extern "C" fn(Gamepad, u16, u16, u32) -> bool,
    #[optional]
    steam_handle: c"SDL_GetGamepadSteamHandle" => unsafe extern "C" fn(Gamepad) -> u64,
    #[optional]
    get_gamepad_type: c"SDL_GetGamepadType" => unsafe extern "C" fn(Gamepad) -> c_int,
    #[optional]
    set_hint_with_priority: c"SDL_SetHintWithPriority" => unsafe extern "C" fn(*const c_char, *const c_char, c_int) -> bool,
}

impl Api {
    /// `SDL3.dll` from `XIAOHU_SDL_PATH`'s folder or the executable's, and its
    /// path.
    fn load() -> Result<(Api, PathBuf), String> {
        let folder = match std::env::var_os("XIAOHU_SDL_PATH")
            .filter(|p| !p.is_empty())
            .or_else(|| std::env::var_os("VICTORY_SDL_PATH").filter(|p| !p.is_empty()))
        {
            Some(folder) => PathBuf::from(folder),
            None => std::env::current_exe()
                .map_err(|e| format!("no SDL3.dll: the executable's folder is not known ({e})"))?
                .parent()
                .map(PathBuf::from)
                .unwrap_or_default(),
        };
        let path = folder.join("SDL3.dll");
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: a terminated path.
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            return Err(format!(
                "SDL3.dll not loaded from {} ({}; XIAOHU_SDL_PATH names its folder)",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        let api = Api::bind(|name| {
            // SAFETY: a loaded module and a terminated name.
            unsafe { GetProcAddress(module, name.as_ptr().cast()) }
                .ok_or_else(|| format!("{} has no {}", path.display(), name.to_string_lossy()))
        })?;
        Ok((api, path))
    }

    /// SDL's message for the last error on this thread.
    fn error(&self) -> String {
        // SAFETY: SDL's own string, valid until its next call on this thread.
        unsafe { text((self.get_error)()) }
    }

    /// The pads SDL lists now, in the order they connected; `None` when SDL
    /// fails to say.
    fn gamepads(&self) -> Option<Vec<u32>> {
        let mut count = 0;
        // SAFETY: room for the count.
        let list = unsafe { (self.get_gamepads)(&mut count) };
        if list.is_null() {
            return None;
        }
        // SAFETY: SDL's array of `count` ids, freed with SDL_free.
        let ids = unsafe { std::slice::from_raw_parts(list, count.max(0) as usize) }.to_vec();
        // SAFETY: as above.
        unsafe { (self.free)(list.cast()) };
        Some(ids)
    }
}

/// A C string of SDL's, or "" for none.
///
/// # Safety
/// `s` is null or a terminated string.
unsafe fn text(s: *const c_char) -> String {
    if s.is_null() {
        String::new()
    } else {
        // SAFETY: the caller's.
        unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
    }
}

/// Whether an SDL gamepad's reported name belongs to a PlayStation controller.
fn is_playstation_pad_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ["playstation", "dualsense", "dualshock", "ps5", "ps4", "ps3", "sony"]
        .iter()
        .any(|needle| lower.contains(needle))
}

// SDL_GetGamepadType reports the original family for Steam virtual pads.
// A type alone cannot distinguish a virtual pad from an ordinary SDL pad.
fn steam_family(handle: u64, kind: c_int) -> Option<Sony> {
    const PS4: c_int = 5;
    const PS5: c_int = 6;
    match (handle, kind) {
        (0, _) => None,
        (_, PS4) => Some(Sony::DualShock4),
        (_, PS5) => Some(Sony::DualSense),
        _ => None,
    }
}

fn read_steam_family(api: &Api, gamepad: Gamepad) -> Option<Sony> {
    let steam_handle = api.steam_handle?;
    let get_type = api.get_gamepad_type?;
    // SAFETY: the SDL thread owns this open gamepad.
    let handle = unsafe { steam_handle(gamepad) };
    if handle == 0 {
        return None;
    }
    // SAFETY: as above.
    steam_family(handle, unsafe { get_type(gamepad) })
}

/// A slot's pad as the poll reads it.
#[derive(Clone, Copy)]
struct Snapshot {
    state: PadState,
    /// What is down, in [`Packets`]' layout.
    down: u32,
    /// The changes of the slot's state the thread has seen.
    changes: u32,
    /// True when the pad is a PlayStation controller (DualSense / DualShock).
    playstation: bool,
    /// Steam Input PlayStation family when `XIAOHU_DUALSENSE_HID_WITH_SDL=1`.
    steam: Option<Sony>,
}

/// Between the thread and the source.
struct Shared {
    pads: Mutex<[Option<Snapshot>; PADS]>,
    /// The motor speeds the title asked for last per slot (low, high) that
    /// the thread has not sent yet.
    rumble: Mutex<[Option<(u16, u16)>; PADS]>,
}

/// The source: SDL's pads, the keyboard as with XInput.
pub(super) struct Sdl {
    shared: Arc<Shared>,
    packets: Packets,
    steam: [Option<Sony>; PADS],
}

impl Source for Sdl {
    fn pad(&mut self, slot: usize) -> Option<PadState> {
        let Some(pad) = lock(&self.shared.pads)[slot] else {
            self.steam[slot] = None;
            self.packets.gone(slot);
            return None;
        };
        self.steam[slot] = pad.steam;
        self.packets
            .read_pad(slot, pad.changes, pad.down, &pad.state, pad.playstation);
        Some(pad.state)
    }

    fn steam_pads(&self) -> [Option<Sony>; PADS] {
        self.steam
    }

    fn keys(&mut self) -> Vec<KeyState> {
        host::keys()
    }

    /// Leaves the speeds for the thread, which owns SDL.
    fn rumbler(&self) -> Rumbler {
        let shared = self.shared.clone();
        Box::new(move |slot, low, high| lock(&shared.rumble)[slot] = Some((low, high)))
    }
}

/// Starts SDL on a thread of its own and, once its gamepads run and the pads
/// there are open, the source over them; why not, when it does not start.
pub(super) fn start() -> Result<Box<dyn Source>, String> {
    let shared = Arc::new(Shared {
        pads: Mutex::new([None; PADS]),
        rumble: Mutex::new([None; PADS]),
    });
    // Unbuffered: a thread that starts after the wait gave up finds no one
    // to tell, and stops SDL.
    let (ready, started) = std::sync::mpsc::sync_channel(0);
    let theirs = shared.clone();
    std::thread::spawn(move || {
        xiaohu_tracy::thread_name("gameinput: sdl");
        super::input_thread();
        run(ready, &theirs);
    });
    match started.recv_timeout(START_WAIT) {
        Ok(Ok(what)) => {
            tracing::info!("host pads: from {what}");
            Ok(Box::new(Sdl {
                shared,
                packets: Packets::default(),
                steam: [None; PADS],
            }))
        }
        Ok(Err(why)) => Err(why),
        Err(RecvTimeoutError::Timeout) => Err(format!(
            "SDL's gamepads did not start within {} s",
            START_WAIT.as_secs()
        )),
        Err(RecvTimeoutError::Disconnected) => Err("SDL's thread ended before SDL started".into()),
    }
}

/// SDL loaded, its hints set and its gamepads started.
fn sdl() -> Result<(Api, String), String> {
    let (api, path) = Api::load()?;
    // SAFETY: SDL's functions, called on the one thread that calls SDL, with
    // terminated strings.
    unsafe {
        // SDL_Init refuses a process whose entry point is not SDL's without it.
        (api.set_main_ready)();
        for (name, value) in HINTS {
            (api.set_hint)(name.as_ptr(), value.as_ptr());
        }
        if should_ignore_playstation(
            super::playstation::mode(),
            super::playstation::hid_with_sdl_enabled(),
        ) {
            leave_playstation_pads(&api);
        }
        if !(api.init)(SDL_INIT_GAMEPAD) {
            let why = api.error();
            (api.quit)();
            return Err(format!("SDL's gamepads did not start: {why}"));
        }
        // Nothing reads SDL's events here: the state is read from the pads.
        (api.set_joystick_events_enabled)(false);
        (api.set_gamepad_events_enabled)(false);
    }
    // SAFETY: as above.
    let version = unsafe { (api.get_version)() };
    let what = format!(
        "SDL {}.{}.{} ({})",
        version / 1_000_000,
        version / 1000 % 1000,
        version % 1000,
        path.display()
    );
    Ok((api, what))
}

/// Has SDL leave the PlayStation pads to `playstation.rs`'s HID reader, before
/// `SDL_Init`. The hints are set at [`SDL_HINT_OVERRIDE`], since a variable of
/// the same name in the environment would otherwise be used instead; any pads
/// already listed in `SDL_GAMECONTROLLER_IGNORE_DEVICES` stay ignored.
fn leave_playstation_pads(api: &Api) {
    let existing = std::env::var_os("SDL_GAMECONTROLLER_IGNORE_DEVICES")
        .map(|value| value.to_string_lossy().into_owned());
    let devices = build_ignore_devices_hint(existing.as_deref(), |path| {
        std::fs::read(path)
            .ok()
            .map(|text| String::from_utf8_lossy(&text).into_owned())
    });
    let set = |name: &CStr, value: &CStr| {
        // SAFETY: SDL's functions, on the one thread that calls SDL, with
        // terminated strings.
        let taken = unsafe {
            match api.set_hint_with_priority {
                Some(set_with_priority) => {
                    set_with_priority(name.as_ptr(), value.as_ptr(), SDL_HINT_OVERRIDE)
                }
                None => (api.set_hint)(name.as_ptr(), value.as_ptr()),
            }
        };
        if !taken {
            tracing::warn!(
                "host pads: SDL refused {}, so it may read a PlayStation pad the HID reader reads too: {}",
                name.to_string_lossy(),
                api.error()
            );
        }
        taken
    };
    for (name, value) in PS_IGNORE_HINTS {
        set(name, value);
    }
    if set(c"SDL_GAMECONTROLLER_IGNORE_DEVICES", &devices) && existing.is_some() {
        // Do not log the merged value: an `@file` list can carry user comments.
        tracing::info!(
            "host pads: SDL_GAMECONTROLLER_IGNORE_DEVICES was set, the PlayStation pads are added to it"
        );
    }
}

/// A pad SDL opened, in a slot.
struct Pad {
    id: u32,
    gamepad: Gamepad,
    name: String,
    playstation: bool,
    steam: Option<Sony>,
    raw: Raw,
    /// The speeds being held, and when they were last sent.
    rumble: Option<((u16, u16), Instant)>,
}

/// A pad's state as SDL gives it: our button bits, the axes.
#[derive(Clone, Copy, Default, PartialEq)]
struct Raw {
    buttons: u32,
    axes: [i16; AXES],
}

impl Raw {
    fn read(api: &Api, gamepad: Gamepad, playstation: bool) -> Raw {
        // SAFETY: an open gamepad and SDL's button and axis numbers.
        unsafe {
            let mut buttons = BUTTONS
                .iter()
                .filter(|&&(button, _)| (api.get_gamepad_button)(gamepad, button))
                .fold(0, |all, (_, bit)| all | bit);
            if super::bindings::reads_extra() {
                for &(button, bit) in &EXTRA_BUTTONS {
                    if (api.get_gamepad_button)(gamepad, button) {
                        buttons |= bit;
                    }
                }
                if playstation && (buttons & VIEW) != 0 {
                    buttons |= super::bindings::CREATE_BIT;
                }
            }
            Raw {
                buttons,
                axes: std::array::from_fn(|axis| (api.get_gamepad_axis)(gamepad, axis as c_int)),
            }
        }
    }

    /// Raw values, no dead zone, as XInput's (`host::convert`): sticks -1
    /// to 1 with up positive (SDL's y is positive down), triggers 0 to 1.
    fn state(&self) -> PadState {
        let [
            left_x,
            left_y,
            right_x,
            right_y,
            left_trigger,
            right_trigger,
        ] = self.axes.map(f32::from);
        let stick = |v: f32| (v / 32767.0).clamp(-1.0, 1.0);
        let trigger = |v: f32| (v / 32767.0).clamp(0.0, 1.0);
        PadState {
            buttons: self.buttons,
            left_trigger: trigger(left_trigger),
            right_trigger: trigger(right_trigger),
            left_x: stick(left_x),
            left_y: stick(-left_y),
            right_x: stick(right_x),
            right_y: stick(-right_y),
        }
    }

    /// [`Self::state`] as the title gets it: a PlayStation pad's triggers are
    /// fully pressed a little short of their end, as over HID.
    fn title_state(&self, playstation: bool) -> PadState {
        let state = self.state();
        if playstation { super::playstation::from_sdl(state) } else { state }
    }

    /// What is down, in [`Packets`]' layout: XInput's button bits, the
    /// triggers past half way above them.
    fn down(&self) -> u32 {
        u32::from(host::xinput_buttons(self.buttons))
            | u32::from(self.axes[4] >= TRIGGER_DOWN) << 16
            | u32::from(self.axes[5] >= TRIGGER_DOWN) << 17
    }
}

// The reopen backoff is adapted from xiaohu-more-better (`e605cbd`, after
// xiaohu-frontier), licensed under GPL-3.0-or-later.

/// When a pad SDL did not open is tried again.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Retry {
    failures: u32,
    at: Instant,
}

/// Pads SDL listed but did not open, each with its next try.
#[derive(Default)]
struct Refused(Vec<(u32, Retry)>);

impl Refused {
    /// Forgets the pads SDL no longer lists: one plugged in again starts afresh.
    fn forget_unlisted(&mut self, listed: &[u32]) {
        self.0.retain(|(id, _)| listed.contains(id));
    }

    /// Whether `id` failed to open and is not due another try at `now`.
    fn waiting(&self, id: u32, now: Instant) -> bool {
        self.0.iter().any(|&(refused, retry)| refused == id && now < retry.at)
    }

    /// Notes another failed open of `id`; returns how many in a row.
    fn failed(&mut self, id: u32, now: Instant) -> u32 {
        let failures = self
            .0
            .iter()
            .find(|(refused, _)| *refused == id)
            .map_or(1, |(_, retry)| retry.failures.saturating_add(1));
        self.opened(id);
        self.0.push((id, Retry { failures, at: now + reopen_wait(failures) }));
        failures
    }

    fn opened(&mut self, id: u32) {
        self.0.retain(|(refused, _)| *refused != id);
    }
}

fn reopen_wait(failures: u32) -> Duration {
    REOPEN_FIRST
        .saturating_mul(1 << failures.saturating_sub(1).min(16))
        .min(REOPEN_MAX)
}

/// What the thread keeps across ticks.
struct Thread<'a> {
    api: Api,
    shared: &'a Shared,
    pads: [Option<Pad>; PADS],
    /// Per slot, the changes of its state seen, a pad coming counting as
    /// one: it only rises, whichever pad is in the slot.
    changes: [u32; PADS],
    /// Last successful enumeration of SDL's device list.
    last_plug_scan: Option<Instant>,
    /// Pads SDL did not open, tried again with a growing wait while it lists them.
    refused: Refused,
    /// SDL refused a rumble (said once).
    rumble_refused: bool,
    /// Poll Steam Input PlayStation handles (only when `XIAOHU_DUALSENSE_HID_WITH_SDL=1`).
    track_steam: bool,
}

/// The thread that owns SDL: starts it, tells `ready` how it went, then
/// ticks for as long as the process runs.
fn run(ready: SyncSender<Result<String, String>>, shared: &Shared) {
    let (api, what) = match sdl() {
        Ok(started) => started,
        Err(why) => {
            let _ = ready.send(Err(why));
            return;
        }
    };
    let mut thread = Thread {
        api,
        shared,
        pads: [const { None }; PADS],
        changes: [0; PADS],
        last_plug_scan: None,
        refused: Refused::default(),
        rumble_refused: false,
        track_steam: super::playstation::hid_with_sdl_enabled(),
    };
    // The first poll sees the pads there are.
    thread.tick();
    if ready.send(Ok(what)).is_err() {
        thread.stop();
        return;
    }
    loop {
        std::thread::sleep(TICK);
        thread.tick();
    }
}

impl Thread<'_> {
    fn tick(&mut self) {
        self.tick_with_clock(Instant::now);
    }

    fn tick_with_clock(&mut self, now: impl Fn() -> Instant) {
        pump();
        // SAFETY: SDL's call, on its thread.
        unsafe { (self.api.update_gamepads)() };
        if plug_scan_due(self.last_plug_scan, now(), || {
            self.pads.iter().flatten().any(|pad| {
                // SAFETY: this SDL thread owns each open handle until plug() closes it.
                unsafe { !(self.api.gamepad_connected)(pad.gamepad) }
            })
        }) {
            self.last_plug_scan = self.plug().then(now);
        }
        self.read();
        self.rumble();
    }

    /// Closes the pads that went, opens those that came.
    fn plug(&mut self) -> bool {
        let Some(listed) = self.api.gamepads() else {
            return false;
        };
        for slot in 0..PADS {
            let Some(pad) = &self.pads[slot] else {
                continue;
            };
            // SAFETY: an open gamepad.
            if listed.contains(&pad.id) && unsafe { (self.api.gamepad_connected)(pad.gamepad) } {
                continue;
            }
            tracing::info!(slot, "host pads: disconnected: {}", pad.name);
            // SAFETY: an open gamepad, closed once.
            unsafe { (self.api.close_gamepad)(pad.gamepad) };
            self.pads[slot] = None;
            lock(&self.shared.pads)[slot] = None;
        }
        self.refused.forget_unlisted(&listed);
        let now = Instant::now();
        for id in listed {
            if self.refused.waiting(id, now) || self.pads.iter().flatten().any(|p| p.id == id) {
                continue;
            }
            let Some(slot) = self.pads.iter().position(Option::is_none) else {
                return true;
            };
            // SAFETY: an id SDL listed.
            let gamepad = unsafe { (self.api.open_gamepad)(id) };
            if gamepad.is_null() {
                let failures = self.refused.failed(id, now);
                if failures == 1 {
                    tracing::warn!(
                        id,
                        "host pads: SDL did not open a pad, trying again: {}",
                        self.api.error()
                    );
                } else {
                    tracing::debug!(
                        id,
                        failures,
                        "host pads: SDL still does not open a pad: {}",
                        self.api.error()
                    );
                }
                continue;
            }
            self.refused.opened(id);
            // SAFETY: an open gamepad; its name or null.
            let name = unsafe { text((self.api.get_gamepad_name)(gamepad)) };
            tracing::info!(slot, "host pads: connected: {name}");
            let playstation = is_playstation_pad_name(&name);
            let steam = if self.track_steam {
                read_steam_family(&self.api, gamepad)
            } else {
                None
            };
            let raw = Raw::read(&self.api, gamepad, playstation);
            self.pads[slot] = Some(Pad {
                id,
                gamepad,
                name,
                playstation,
                steam,
                raw,
                rumble: None,
            });
            self.changes[slot] = self.changes[slot].wrapping_add(1);
            lock(&self.shared.pads)[slot] = Some(Snapshot {
                state: raw.title_state(playstation),
                down: raw.down(),
                changes: self.changes[slot],
                playstation,
                steam,
            });
        }
        true
    }

    /// The open pads' states into the snapshot.
    fn read(&mut self) {
        let mut changed = [None; PADS];
        for (slot, pad) in self.pads.iter_mut().enumerate() {
            let Some(pad) = pad else {
                continue;
            };
            let raw = Raw::read(&self.api, pad.gamepad, pad.playstation);
            let steam = if self.track_steam {
                read_steam_family(&self.api, pad.gamepad)
            } else {
                None
            };
            if raw != pad.raw || steam != pad.steam {
                pad.steam = steam;
                pad.raw = raw;
                self.changes[slot] = self.changes[slot].wrapping_add(1);
                changed[slot] = Some(Snapshot {
                    state: raw.title_state(pad.playstation),
                    down: raw.down(),
                    changes: self.changes[slot],
                    playstation: pad.playstation,
                    steam,
                });
            }
        }
        if changed.iter().any(Option::is_some) {
            let mut snapshot = lock(&self.shared.pads);
            for (slot, pad) in changed.into_iter().enumerate() {
                if pad.is_some() {
                    snapshot[slot] = pad;
                }
            }
        }
    }

    /// Sends the speeds the title asked for, and again those held (a request
    /// for an empty slot is dropped, as XInput's fails); 0, 0 stops.
    fn rumble(&mut self) {
        let asked = std::mem::take(&mut *lock(&self.shared.rumble));
        for (slot, pad) in self.pads.iter_mut().enumerate() {
            let Some(pad) = pad else {
                continue;
            };
            let held = pad
                .rumble
                .filter(|(_, sent)| sent.elapsed() >= RUMBLE_RESEND)
                .map(|(speeds, _)| speeds);
            let Some(speeds @ (low, high)) = asked[slot].or(held) else {
                continue;
            };
            let stop = speeds == (0, 0);
            // SAFETY: an open gamepad.
            let sent = unsafe {
                (self.api.rumble_gamepad)(
                    pad.gamepad,
                    low,
                    high,
                    if stop { 0 } else { RUMBLE_HOLD_MS },
                )
            };
            if !sent && !self.rumble_refused {
                self.rumble_refused = true;
                tracing::warn!(
                    slot,
                    "host pads: SDL refused a rumble, the pad stays still: {}",
                    self.api.error()
                );
            }
            pad.rumble = (!stop).then(|| (speeds, Instant::now()));
        }
    }

    /// Closes the pads and stops SDL.
    fn stop(&mut self) {
        for pad in self.pads.iter_mut().filter_map(Option::take) {
            // SAFETY: an open gamepad, closed once.
            unsafe { (self.api.close_gamepad)(pad.gamepad) };
        }
        // SAFETY: SDL's call, on the thread that started it.
        unsafe { (self.api.quit)() };
    }
}

/// The messages of this thread's windows: any window SDL made on it gets
/// them here, as an app's event loop would give them.
fn pump() {
    // SAFETY: room for a message; a message taken is handed on as is.
    unsafe {
        let mut message: MSG = std::mem::zeroed();
        while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_playstation_trigger_short_of_its_end_is_a_full_press_as_over_hid() {
        // Unless this machine's own setting says to leave SDL alone.
        if std::env::var_os("XIAOHU_DUALSENSE_HID_WITH_SDL").is_some()
            || std::env::var_os("VICTORY_DUALSENSE_HID_WITH_SDL").is_some()
        {
            return;
        }
        let raw = Raw { buttons: A, axes: [100, -200, 0, 0, 31_200, 15_000] };
        let (sony, other) = (raw.title_state(true), raw.title_state(false));
        assert_eq!(other, raw.state(), "another pad as SDL gives it");
        assert_eq!(sony.left_trigger, 1.0);
        assert!(other.left_trigger < 0.96);
        assert!((sony.right_trigger - other.right_trigger / 0.95).abs() < 1e-6);
        assert_eq!(PadState { left_trigger: 0.0, right_trigger: 0.0, ..sony }, PadState {
            left_trigger: 0.0,
            right_trigger: 0.0,
            ..other
        });
    }

    #[test]
    fn plug_scan_starts_immediately_then_waits_eight_ms() {
        let start = Instant::now();
        assert!(plug_scan_due(None, start, || false));
        assert!(!plug_scan_due(
            Some(start),
            start + Duration::from_millis(7),
            || false
        ));
        assert!(plug_scan_due(Some(start), start + PLUG_SCAN, || false));
    }

    #[test]
    fn disconnected_pad_forces_scan_before_interval() {
        let start = Instant::now();
        assert!(plug_scan_due(Some(start), start + TICK, || true));
        assert!(!plug_scan_due(Some(start), start + TICK, || false));
    }

    #[test]
    fn plug_scan_rate_is_bounded_to_125_per_second() {
        let start = Instant::now();
        let mut last = None;
        let mut scans = 0;
        for ms in 0..1000 {
            let now = start + Duration::from_millis(ms);
            if plug_scan_due(last, now, || false) {
                last = Some(now);
                scans += 1;
            }
        }
        assert_eq!(scans, 125);
    }

    #[test]
    fn refused_pads_are_tried_again_with_a_growing_wait() {
        let start = Instant::now();
        let mut refused = Refused::default();
        assert!(!refused.waiting(7, start));
        assert_eq!(refused.failed(7, start), 1);
        assert!(refused.waiting(7, start));
        assert!(refused.waiting(7, start + REOPEN_FIRST - Duration::from_millis(1)));
        assert!(!refused.waiting(7, start + REOPEN_FIRST));
        assert!(!refused.waiting(8, start), "another pad is not held back");
        let later = start + REOPEN_FIRST;
        assert_eq!(refused.failed(7, later), 2);
        assert!(refused.waiting(7, later + REOPEN_FIRST));
        assert!(!refused.waiting(7, later + REOPEN_FIRST * 2));
        refused.opened(7);
        assert!(!refused.waiting(7, later));
        // Unplugged and plugged in again, a pad starts afresh.
        refused.failed(7, later);
        refused.failed(7, later);
        refused.forget_unlisted(&[8]);
        assert!(!refused.waiting(7, later));
        assert_eq!(refused.failed(7, later), 1);
    }

    #[test]
    fn reopen_wait_doubles_up_to_its_cap() {
        assert_eq!(reopen_wait(1), REOPEN_FIRST);
        assert_eq!(reopen_wait(2), REOPEN_FIRST * 2);
        assert_eq!(reopen_wait(3), REOPEN_FIRST * 4);
        assert_eq!(reopen_wait(5), REOPEN_MAX);
        assert_eq!(reopen_wait(u32::MAX), REOPEN_MAX);
    }

    #[test]
    fn a_pad_sdl_did_not_open_is_opened_on_a_later_try() {
        use std::cell::{Cell, RefCell};
        thread_local! {
            static CONNECTED: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
            static OPENS: Cell<u32> = const { Cell::new(0) };
        }
        unsafe extern "C" fn gamepads(count: *mut c_int) -> *mut u32 {
            CONNECTED.with_borrow_mut(|ids| {
                // SAFETY: the wrapper passes valid space for the count.
                unsafe { *count = ids.len() as c_int };
                ids.as_mut_ptr()
            })
        }
        // The first open fails, as one does while Windows still sets a pad up.
        unsafe extern "C" fn open(id: u32) -> Gamepad {
            OPENS.set(OPENS.get() + 1);
            if OPENS.get() == 1 {
                std::ptr::null_mut()
            } else {
                std::ptr::without_provenance_mut(id as usize)
            }
        }
        unsafe extern "C" fn connected(pad: Gamepad) -> bool {
            CONNECTED.with_borrow(|ids| ids.contains(&(pad.addr() as u32)))
        }
        unsafe extern "C" fn noop() {}
        unsafe extern "C" fn version() -> c_int { 3_004_020 }
        unsafe extern "C" fn hint(_: *const c_char, _: *const c_char) -> bool { true }
        unsafe extern "C" fn init(_: u32) -> bool { true }
        unsafe extern "C" fn text() -> *const c_char { std::ptr::null() }
        // The test owns CONNECTED's storage; SDL's free must leave it intact.
        unsafe extern "C" fn free(_: *mut c_void) {}
        unsafe extern "C" fn events(_: bool) {}
        unsafe extern "C" fn close(_: Gamepad) {}
        unsafe extern "C" fn name(_: Gamepad) -> *const c_char { std::ptr::null() }
        unsafe extern "C" fn button(_: Gamepad, _: c_int) -> bool { false }
        unsafe extern "C" fn axis(_: Gamepad, _: c_int) -> i16 { 0 }
        unsafe extern "C" fn rumble(_: Gamepad, _: u16, _: u16, _: u32) -> bool { true }
        let api = Api {
            get_version: version, set_main_ready: noop, set_hint: hint, init,
            quit: noop, get_error: text, free,
            set_joystick_events_enabled: events, set_gamepad_events_enabled: events,
            update_gamepads: noop, get_gamepads: gamepads, open_gamepad: open,
            close_gamepad: close, gamepad_connected: connected, get_gamepad_name: name,
            get_gamepad_button: button,
            get_gamepad_axis: axis, rumble_gamepad: rumble,
            steam_handle: None, get_gamepad_type: None, set_hint_with_priority: None,
        };
        let shared = Shared { pads: Mutex::new([None; PADS]), rumble: Mutex::new([None; PADS]) };
        let mut thread = Thread {
            api, shared: &shared, pads: [const { None }; PADS], changes: [0; PADS],
            last_plug_scan: None,
            refused: Refused::default(), rumble_refused: false,
            track_steam: false,
        };
        CONNECTED.with_borrow_mut(|v| *v = vec![21]);
        thread.tick();
        assert!(lock(&shared.pads)[0].is_none(), "the first open failed");
        // Keep this deterministic if a slow runner delays the next tick past 500ms.
        thread.refused.0[0].1.at = Instant::now() + Duration::from_secs(60);
        thread.last_plug_scan = None;
        thread.tick();
        assert_eq!(OPENS.get(), 1, "not tried again before its wait is over");
        // The wait is over.
        thread.refused.0[0].1.at = Instant::now();
        thread.last_plug_scan = None;
        thread.tick();
        assert_eq!(OPENS.get(), 2);
        assert!(lock(&shared.pads)[0].is_some(), "the pad is opened on the later try");
        assert!(thread.refused.0.is_empty());
    }

    #[test]
    fn playstation_pad_names_are_distinguished_from_xbox_pads() {
        for ps in [
            "PS5 Controller",
            "DualSense Wireless Controller",
            "DualSense Edge",
            "PS4 Controller",
            "Sony DualShock 4",
            "PlayStation 4 Controller",
        ] {
            assert!(is_playstation_pad_name(ps), "{ps}");
        }
        for xbox in [
            "Xbox Series X Controller",
            "Xbox One Controller",
            "XInput Controller",
            "Nintendo Switch Pro Controller",
            "",
        ] {
            assert!(!is_playstation_pad_name(xbox), "{xbox}");
        }
    }

    #[test]
    fn disconnect_forces_plug_scan_before_polling_interval() {
        use std::cell::{Cell, RefCell};
        thread_local! {
            static CONNECTED: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
            static SCANS: Cell<usize> = const { Cell::new(0) };
        }
        unsafe extern "C" fn gamepads(count: *mut c_int) -> *mut u32 {
            SCANS.set(SCANS.get() + 1);
            CONNECTED.with_borrow_mut(|ids| {
                // SAFETY: the wrapper passes valid space for the count.
                unsafe { *count = ids.len() as c_int };
                ids.as_mut_ptr()
            })
        }
        unsafe extern "C" fn open(id: u32) -> Gamepad {
            std::ptr::without_provenance_mut(id as usize)
        }
        unsafe extern "C" fn connected(pad: Gamepad) -> bool {
            CONNECTED.with_borrow(|ids| ids.contains(&(pad.addr() as u32)))
        }
        unsafe extern "C" fn noop() {}
        unsafe extern "C" fn version() -> c_int { 3_004_020 }
        unsafe extern "C" fn hint(_: *const c_char, _: *const c_char) -> bool { true }
        unsafe extern "C" fn init(_: u32) -> bool { true }
        unsafe extern "C" fn text() -> *const c_char { std::ptr::null() }
        unsafe extern "C" fn free(_: *mut c_void) {}
        unsafe extern "C" fn events(_: bool) {}
        unsafe extern "C" fn close(_: Gamepad) {}
        unsafe extern "C" fn name(_: Gamepad) -> *const c_char { std::ptr::null() }
        unsafe extern "C" fn button(_: Gamepad, _: c_int) -> bool { false }
        unsafe extern "C" fn axis(_: Gamepad, _: c_int) -> i16 { 0 }
        unsafe extern "C" fn rumble(_: Gamepad, _: u16, _: u16, _: u32) -> bool { true }
        let api = Api {
            get_version: version, set_main_ready: noop, set_hint: hint, init,
            quit: noop, get_error: text, free,
            set_joystick_events_enabled: events, set_gamepad_events_enabled: events,
            update_gamepads: noop, get_gamepads: gamepads, open_gamepad: open,
            close_gamepad: close, gamepad_connected: connected, get_gamepad_name: name,
            get_gamepad_button: button,
            get_gamepad_axis: axis, rumble_gamepad: rumble,
            steam_handle: None, get_gamepad_type: None, set_hint_with_priority: None,
        };
        let shared = Shared { pads: Mutex::new([None; PADS]), rumble: Mutex::new([None; PADS]) };
        let mut thread = Thread {
            api, shared: &shared, pads: [const { None }; PADS], changes: [0; PADS],
            last_plug_scan: None,
            refused: Refused::default(), rumble_refused: false,
            track_steam: false,
        };
        let start = Instant::now();
        CONNECTED.with_borrow_mut(|v| *v = vec![20, 21]);
        thread.tick_with_clock(|| start);
        assert_eq!(SCANS.get(), 1);
        thread.tick_with_clock(|| start + TICK);
        assert_eq!(SCANS.get(), 1, "connected pads don't force enumeration");
        CONNECTED.with_borrow_mut(|v| *v = vec![21]);
        thread.tick_with_clock(|| start + TICK * 2);
        assert_eq!(SCANS.get(), 2, "disconnect forces a scan before the interval");
        assert!(lock(&shared.pads)[0].is_none());
        thread.stop();
    }

    #[test]
    fn steam_routing_requires_both_a_handle_and_a_playstation_family() {
        assert_eq!(steam_family(0, 6), None);
        assert_eq!(steam_family(91, 3), None);
        assert_eq!(steam_family(91, 0), None);
        assert_eq!(steam_family(91, 5), Some(Sony::DualShock4));
        assert_eq!(steam_family(91, 6), Some(Sony::DualSense));
    }

    #[test]
    fn playstation_ignore_hints_follow_dualsense_mode_and_switch() {
        use super::super::playstation::{Mode, Sony};

        assert!(!should_ignore_playstation(Mode::Auto, false));
        assert!(!should_ignore_playstation(Mode::Both, false));
        assert!(!should_ignore_playstation(Mode::Off, true));
        assert!(should_ignore_playstation(Mode::Auto, true));
        assert!(should_ignore_playstation(Mode::Both, true));
        assert_eq!(PS_IGNORE_HINTS.len(), 2);

        for entry in PS_IGNORE_DEVICES.split(',') {
            let (vid, pid) = entry.split_once('/').expect("VID/PID pair");
            let vid = u16::from_str_radix(vid.trim_start_matches("0x"), 16).unwrap();
            let pid = u16::from_str_radix(pid.trim_start_matches("0x"), 16).unwrap();
            assert_eq!(vid, 0x054C);
            assert!(
                Sony::of(vid, pid).is_some(),
                "unexpected Sony PID in ignore list: {entry}"
            );
            assert_eq!(pair(entry), Some((vid, pid)));
        }
        assert_eq!(
            plain_pairs(PS_IGNORE_DEVICES).map(|pairs| pairs.len()),
            Some(5)
        );
    }

    #[test]
    fn the_playstation_pads_join_the_ignore_list_the_user_set() {
        let merged = |existing| {
            build_ignore_devices_hint(existing, |_| panic!("no file is named"))
                .into_string()
                .unwrap()
        };
        assert_eq!(merged(None), PS_IGNORE_DEVICES);
        assert_eq!(merged(Some("")), PS_IGNORE_DEVICES);
        assert_eq!(merged(Some(" \t ")), PS_IGNORE_DEVICES);
        assert_eq!(
            merged(Some("0x1234/0x5678")),
            format!("{PS_IGNORE_DEVICES},0x1234/0x5678")
        );
        assert_eq!(
            merged(Some(" 0x057E/0x2009, 0x2DC8/0x6001\n")),
            format!("{PS_IGNORE_DEVICES},0x057E/0x2009, 0x2DC8/0x6001")
        );
        assert_eq!(
            merged(Some("0x054c/0x0ce6,0x1234/0x5678")),
            "0x054C/0x05C4,0x054C/0x09CC,0x054C/0x0BA0,0x054C/0x0DF2,0x054c/0x0ce6,0x1234/0x5678"
        );
        assert_eq!(
            merged(Some("0x54C/0x5C4 0x054C/0x0DF2")),
            "0x054C/0x09CC,0x054C/0x0BA0,0x054C/0x0CE6,0x54C/0x5C4 0x054C/0x0DF2"
        );
        assert_eq!(merged(Some(PS_IGNORE_DEVICES)), PS_IGNORE_DEVICES);
        assert_eq!(
            merged(Some("0X054C/0X0CE6")),
            format!("{PS_IGNORE_DEVICES},0X054C/0X0CE6")
        );
        assert_eq!(merged(Some("0x1234")), format!("{PS_IGNORE_DEVICES},0x1234"));
        assert_eq!(
            merged(Some("pads: 0x054C/0x0CE6")),
            format!("{PS_IGNORE_DEVICES},pads: 0x054C/0x0CE6")
        );
        assert_eq!(
            merged(Some("0x054C/0x0CE6/0x1234")),
            format!("{PS_IGNORE_DEVICES},0x054C/0x0CE6/0x1234")
        );
    }

    #[test]
    fn an_ignore_list_in_a_file_is_merged_in_place_of_its_name() {
        let file = |path: &str| {
            assert_eq!(path, r"C:\pads.txt");
            Some("0x054C/0x05C4\r\n0x1234/0x5678\r\n".to_owned())
        };
        assert_eq!(
            build_ignore_devices_hint(Some(r"@C:\pads.txt"), file)
                .to_str()
                .unwrap(),
            "0x054C/0x09CC,0x054C/0x0BA0,0x054C/0x0CE6,0x054C/0x0DF2,0x054C/0x05C4\r\n0x1234/0x5678"
        );
        assert_eq!(
            build_ignore_devices_hint(Some("@missing.txt"), |_| None)
                .to_str()
                .unwrap(),
            PS_IGNORE_DEVICES
        );
        assert_eq!(
            build_ignore_devices_hint(Some("@pads.txt"), |_| {
                Some("0x1234/0x5678\0 0x2DC8/0x6001".to_owned())
            })
            .to_str()
            .unwrap(),
            format!("{PS_IGNORE_DEVICES},0x1234/0x5678")
        );
        assert_eq!(
            build_ignore_devices_hint(Some(" @pads.txt"), |_| panic!("not a file"))
                .to_str()
                .unwrap(),
            format!("{PS_IGNORE_DEVICES},@pads.txt")
        );
    }

    #[test]
    fn an_sdl3_dll_without_optional_exports_is_still_used() {
        unsafe extern "system" fn export() -> isize {
            0
        }
        fn without(missing: &'static CStr) -> impl Fn(&CStr) -> Result<Export, String> {
            move |name: &CStr| {
                if name == missing {
                    Err("not exported".into())
                } else {
                    Ok(export as Export)
                }
            }
        }
        let api = Api::bind(without(c"SDL_SetHintWithPriority")).expect("optional");
        assert!(api.set_hint_with_priority.is_none());
        let api = Api::bind(without(c"SDL_GetGamepadSteamHandle")).expect("optional");
        assert!(api.steam_handle.is_none());
        assert!(Api::bind(without(c"SDL_SetHint")).is_err(), "needed");
        let full = Api::bind(|_| Ok(export as Export)).unwrap();
        assert!(full.set_hint_with_priority.is_some());
        assert!(full.steam_handle.is_some());
        assert!(full.get_gamepad_type.is_some());
    }

    #[test]
    fn steam_handle_changes_update_snapshot_even_when_buttons_are_idle() {
        use std::cell::{Cell, RefCell};
        thread_local! {
            static CONNECTED: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
            static STEAM: Cell<u64> = const { Cell::new(0) };
        }
        unsafe extern "C" fn gamepads(count: *mut c_int) -> *mut u32 {
            CONNECTED.with_borrow_mut(|ids| {
                // SAFETY: caller provides valid storage for count.
                unsafe { *count = ids.len() as c_int };
                ids.as_mut_ptr()
            })
        }
        unsafe extern "C" fn open(id: u32) -> Gamepad {
            std::ptr::without_provenance_mut(id as usize)
        }
        unsafe extern "C" fn connected(pad: Gamepad) -> bool {
            CONNECTED.with_borrow(|ids| ids.contains(&(pad.addr() as u32)))
        }
        unsafe extern "C" fn steam_handle(_: Gamepad) -> u64 {
            STEAM.get()
        }
        unsafe extern "C" fn gamepad_type(pad: Gamepad) -> c_int {
            match pad.addr() {
                24 => 6,
                _ => 0,
            }
        }
        unsafe extern "C" fn noop() {}
        unsafe extern "C" fn version() -> c_int { 3_004_020 }
        unsafe extern "C" fn hint(_: *const c_char, _: *const c_char) -> bool { true }
        unsafe extern "C" fn init(_: u32) -> bool { true }
        unsafe extern "C" fn text() -> *const c_char { std::ptr::null() }
        unsafe extern "C" fn free(_: *mut c_void) {}
        unsafe extern "C" fn events(_: bool) {}
        unsafe extern "C" fn close(_: Gamepad) {}
        unsafe extern "C" fn name(_: Gamepad) -> *const c_char { std::ptr::null() }
        unsafe extern "C" fn button(_: Gamepad, _: c_int) -> bool { false }
        unsafe extern "C" fn axis(_: Gamepad, _: c_int) -> i16 { 0 }
        unsafe extern "C" fn rumble(_: Gamepad, _: u16, _: u16, _: u32) -> bool { true }
        let api = Api {
            get_version: version, set_main_ready: noop, set_hint: hint, init,
            quit: noop, get_error: text, free,
            set_joystick_events_enabled: events, set_gamepad_events_enabled: events,
            update_gamepads: noop, get_gamepads: gamepads, open_gamepad: open,
            close_gamepad: close, gamepad_connected: connected, get_gamepad_name: name,
            get_gamepad_button: button, get_gamepad_axis: axis, rumble_gamepad: rumble,
            steam_handle: Some(steam_handle), get_gamepad_type: Some(gamepad_type),
            set_hint_with_priority: None,
        };
        let shared = Shared { pads: Mutex::new([None; PADS]), rumble: Mutex::new([None; PADS]) };
        let mut thread = Thread {
            api, shared: &shared, pads: [const { None }; PADS], changes: [0; PADS],
            last_plug_scan: None,
            refused: Refused::default(), rumble_refused: false,
            track_steam: true,
        };
        CONNECTED.with_borrow_mut(|v| *v = vec![24]);
        thread.tick();
        assert_eq!(lock(&shared.pads)[0].unwrap().steam, None);
        STEAM.set(91);
        thread.tick();
        assert_eq!(lock(&shared.pads)[0].unwrap().steam, Some(Sony::DualSense));
        STEAM.set(0);
        thread.tick();
        assert_eq!(lock(&shared.pads)[0].unwrap().steam, None);
        thread.stop();
    }
}
