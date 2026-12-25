//! Generic HID gamepad reader (`XIAOHU_GENERIC_PADS=1`, alias `VICTORY_GENERIC_PADS`, off by default).
//!
//! Reads non-Xbox, non-PlayStation USB/Bluetooth HID gamepads (DirectInput pads, Switch Pro,
//! 8BitDo controllers in HID mode, no-name pads) into any host slots left empty by XInput and
//! the native PlayStation reader.
//!
//! `XIAOHU_PAD_BUTTONS` (alias `VICTORY_PAD_BUTTONS`) accepts 12, 16, or 20 comma-separated
//! 1-based HID button numbers (`0` for none):
//! - 1..=12: A, B, X, Y, LB, RB, LT, RT, View, Menu, LS, RS
//! - 13..=16: D-pad Up, Down, Left, Right (for pads reporting D-pad as buttons)
//! - 17..=20: Paddle R1, Paddle L1, Paddle R2, Paddle L2 (usable by `XIAOHU_PAD_BINDINGS=1`,
//!   e.g. an 8BitDo Ultimate 2's R4, L4, PR, PL; never exposed directly to the title).
//!
//! When `XIAOHU_GENERIC_PADS` is off (the default), no HID scan thread starts and zero devices
//! are opened.

use std::sync::OnceLock;

use super::bindings::{PADDLE_L1_BIT, PADDLE_L2_BIT, PADDLE_R1_BIT, PADDLE_R2_BIT};
use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PADS, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};

/// Number of entries in a full generic button layout (12 standard + 4 D-pad + 4 paddles).
pub const LAYOUT_LEN: usize = 20;

/// Title button bits (or paddle bits for indices 16..20) corresponding to each [`ButtonLayout`] entry.
const TARGET_BITS: [u32; LAYOUT_LEN] = [
    A,
    B,
    X,
    Y,
    LEFT_SHOULDER,
    RIGHT_SHOULDER,
    0, // index 6: left trigger (analog 1.0)
    0, // index 7: right trigger (analog 1.0)
    VIEW,
    MENU,
    LEFT_STICK,
    RIGHT_STICK,
    UP,
    DOWN,
    LEFT,
    RIGHT,
    PADDLE_R1_BIT,
    PADDLE_L1_BIT,
    PADDLE_R2_BIT,
    PADDLE_L2_BIT,
];

const LEFT_TRIGGER_IDX: usize = 6;
const RIGHT_TRIGGER_IDX: usize = 7;
const FIRST_PADDLE_IDX: usize = 16;

/// Vendor IDs for built-in default layouts.
const VID_SONY: u16 = 0x054C;
const VID_LOGITECH: u16 = 0x046D;
const VID_NINTENDO: u16 = 0x057E;
const VID_MICROSOFT: u16 = 0x045E;

/// Whether generic HID pad reading is enabled (`XIAOHU_GENERIC_PADS=1` / `VICTORY_GENERIC_PADS=1`).
/// Read once at startup and logged once; off by default.
pub fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let on = xiaohu_core::switch::on_either("XIAOHU_GENERIC_PADS", "VICTORY_GENERIC_PADS");
        tracing::info!(
            enabled = on,
            "generic HID pads: {} (XIAOHU_GENERIC_PADS)",
            if on { "on" } else { "off" }
        );
        on
    })
}

/// Optional user-specified button layout from `XIAOHU_PAD_BUTTONS` / `VICTORY_PAD_BUTTONS`.
pub fn configured_layout() -> Option<ButtonLayout> {
    static LAYOUT: OnceLock<Option<ButtonLayout>> = OnceLock::new();
    *LAYOUT.get_or_init(|| {
        let raw = std::env::var("XIAOHU_PAD_BUTTONS")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_PAD_BUTTONS")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            })?;
        match ButtonLayout::parse(&raw) {
            Some(layout) => {
                tracing::info!("generic HID pads: using custom XIAOHU_PAD_BUTTONS layout");
                Some(layout)
            }
            None => {
                tracing::warn!(
                    value = raw.as_str(),
                    "XIAOHU_PAD_BUTTONS: expected 12, 16, or 20 comma-separated button numbers; ignored"
                );
                None
            }
        }
    })
}

/// Mapping from logical pad controls to 1-based HID button numbers (`0` = unused).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ButtonLayout(pub [u16; LAYOUT_LEN]);

impl ButtonLayout {
    /// Common PlayStation-style generic USB pads.
    pub const PLAYSTATION_LIKE: Self = Self([
        3, 2, 4, 1, 5, 6, 7, 8, 9, 10, 11, 12, 0, 0, 0, 0, 0, 0, 0, 0,
    ]);
    /// Classic DirectInput ordering (Logitech F310/F710 in D mode, etc.).
    pub const DIRECTINPUT: Self = Self([
        2, 3, 1, 4, 5, 6, 7, 8, 9, 10, 11, 12, 0, 0, 0, 0, 0, 0, 0, 0,
    ]);
    /// Nintendo Switch Pro Controller positional layout.
    pub const NINTENDO: Self = Self([
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 0, 0, 0, 0, 0, 0, 0, 0,
    ]);
    /// Microsoft Xbox pad over Bluetooth HID when XInput does not list it.
    pub const XBOX_BT: Self = Self([
        1, 2, 4, 5, 7, 8, 0, 0, 11, 12, 14, 15, 0, 0, 0, 0, 0, 0, 0, 0,
    ]);

    /// Default layout for a USB/BT vendor ID.
    pub const fn for_vendor(vendor_id: u16) -> Self {
        match vendor_id {
            VID_LOGITECH => Self::DIRECTINPUT,
            VID_NINTENDO => Self::NINTENDO,
            VID_MICROSOFT => Self::XBOX_BT,
            _ => Self::PLAYSTATION_LIKE,
        }
    }

    /// Parses 12, 16, or 20 comma-separated 1-based HID button numbers (`0` = unused).
    pub fn parse(text: &str) -> Option<Self> {
        let nums: Vec<u16> = text
            .split(',')
            .map(|part| part.trim().parse::<u16>().ok())
            .collect::<Option<Vec<_>>>()?;
        if !matches!(nums.len(), 12 | 16 | 20) {
            return None;
        }
        let mut out = [0u16; LAYOUT_LEN];
        out[..nums.len()].copy_from_slice(&nums);
        Some(Self(out))
    }

    /// Applies pressed 1-based HID button numbers into `pad`.
    /// Extra paddle indices (`16..20`) are only set when `include_paddles` is true.
    pub fn apply_buttons(&self, pressed: &[u16], pad: &mut PadState, include_paddles: bool) {
        let limit = if include_paddles {
            LAYOUT_LEN
        } else {
            FIRST_PADDLE_IDX
        };
        for i in 0..limit {
            let num = self.0[i];
            if num == 0 || !pressed.contains(&num) {
                continue;
            }
            if i == LEFT_TRIGGER_IDX {
                pad.left_trigger = 1.0;
            } else if i == RIGHT_TRIGGER_IDX {
                pad.right_trigger = 1.0;
            } else {
                pad.buttons |= TARGET_BITS[i];
            }
        }
    }
}

/// Decodes a HID Hat Switch value into D-pad bits (`UP`, `DOWN`, `LEFT`, `RIGHT`).
pub fn hat_to_dpad(value: i32, logical_min: i32, logical_max: i32) -> u32 {
    if value < logical_min || value > logical_max {
        return 0;
    }
    let span = logical_max - logical_min + 1;
    let rel = value - logical_min;
    match span {
        8 => match rel {
            0 => UP,
            1 => UP | RIGHT,
            2 => RIGHT,
            3 => DOWN | RIGHT,
            4 => DOWN,
            5 => DOWN | LEFT,
            6 => LEFT,
            7 => UP | LEFT,
            _ => 0,
        },
        4 => match rel {
            0 => UP,
            1 => RIGHT,
            2 => DOWN,
            3 => LEFT,
            _ => 0,
        },
        _ => 0,
    }
}

/// Normalizes a HID axis value in `[min, max]` to `[-1.0, 1.0]`.
pub fn norm_signed_axis(val: i32, min: i32, max: i32) -> f32 {
    if max <= min {
        return 0.0;
    }
    let span = f64::from(max) - f64::from(min);
    let mid = f64::from(min) + span * 0.5;
    let half = span * 0.5;
    (((f64::from(val) - mid) / half) as f32).clamp(-1.0, 1.0)
}

/// Normalizes a HID trigger value in `[min, max]` to `[0.0, 1.0]`.
pub fn norm_trigger_axis(val: i32, min: i32, max: i32) -> f32 {
    if max <= min {
        return 0.0;
    }
    let span = f64::from(max) - f64::from(min);
    (((f64::from(val) - f64::from(min)) / span) as f32).clamp(0.0, 1.0)
}

/// HID usages of the Generic Desktop page that are the right stick or the triggers.
#[cfg(any(windows, test))]
const USAGE_Z: u16 = 0x32;
#[cfg(any(windows, test))]
const USAGE_RX: u16 = 0x33;
#[cfg(any(windows, test))]
const USAGE_RY: u16 = 0x34;
#[cfg(any(windows, test))]
const USAGE_RZ: u16 = 0x35;

/// Whether a pad's Rx and Ry are its right stick, by the Generic Desktop axes
/// it has. As a rule Z and Rz are the stick and Rx and Ry the triggers; a pad
/// with Rx and Ry but neither of the others has its stick there. At rest
/// in the middle, they read as two triggers half pulled for good.
#[cfg(any(windows, test))]
fn stick_on_rx_ry(axes: &[u16]) -> bool {
    let has = |usage| axes.contains(&usage);
    has(USAGE_RX) && has(USAGE_RY) && !has(USAGE_Z) && !has(USAGE_RZ)
}

/// `path` as Windows wants it, with a zero at its end
/// ([`super::playstation::hid_paths`] gives it without).
#[cfg(any(windows, test))]
fn terminated(path: &[u16]) -> Vec<u16> {
    path.iter()
        .copied()
        .take_while(|&c| c != 0)
        .chain([0])
        .collect()
}

/// Places generic HID pads into slots left empty by XInput and PlayStation HID, keeping
/// stable pad-ID to slot assignments while connected.
pub(super) fn fill_empty_slots(
    merged: &mut [Option<PadState>; PADS],
    generic_slots: &mut [Option<u64>; PADS],
    list_pads: impl FnOnce() -> Vec<(u64, PadState)>,
) {
    let live = list_pads();
    // Clear slots where XInput/PlayStation took over or the generic pad disconnected.
    for slot in 0..PADS {
        if merged[slot].is_some() {
            generic_slots[slot] = None;
            continue;
        }
        if let Some(id) = generic_slots[slot] {
            if let Some(&(_, state)) = live.iter().find(|&&(lid, _)| lid == id) {
                merged[slot] = Some(state);
            } else {
                generic_slots[slot] = None;
            }
        }
    }
    // Assign newly seen generic pads to any remaining empty slots.
    for (id, state) in live {
        if generic_slots.contains(&Some(id)) {
            continue;
        }
        let Some(free) = (0..PADS).find(|&s| merged[s].is_none()) else {
            break;
        };
        generic_slots[free] = Some(id);
        merged[free] = Some(state);
    }
}

/// Returns current snapshots of connected generic HID pads `(pad_id, PadState)`.
#[cfg(windows)]
pub(super) fn pads() -> Vec<(u64, PadState)> {
    win::pads()
}

#[cfg(not(windows))]
pub(super) fn pads() -> Vec<(u64, PadState)> {
    Vec::new()
}

#[cfg(windows)]
mod win {
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, LazyLock, Mutex};
    use std::time::Duration;

    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HIDP_VALUE_CAPS, HidD_FreePreparsedData,
        HidD_GetAttributes, HidD_GetPreparsedData, HidP_GetCaps, HidP_GetUsageValue,
        HidP_GetUsages, HidP_GetValueCaps, HidP_Input, PHIDP_PREPARSED_DATA,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
        WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        ReadFile,
    };
    use windows_sys::Win32::System::IO::{
        CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
    };
    use windows_sys::Win32::System::Threading::CreateEventW;

    use super::*;

    const SCAN_PERIOD: Duration = Duration::from_secs(2);
    const READ_TIMEOUT_MS: u32 = 1000;
    const USAGE_PAGE_GENERIC_DESKTOP: u16 = 0x01;
    const USAGE_PAGE_SIMULATION: u16 = 0x02;
    const USAGE_PAGE_BUTTON: u16 = 0x09;
    const USAGE_JOYSTICK: u16 = 0x04;
    const USAGE_GAMEPAD: u16 = 0x05;
    const USAGE_X: u16 = 0x30;
    const USAGE_Y: u16 = 0x31;
    const USAGE_HAT: u16 = 0x39;
    const USAGE_BRAKE: u16 = 0xC5;
    const USAGE_ACCEL: u16 = 0xC4;

    struct SharedState {
        pads: Mutex<HashMap<u64, PadState>>,
        open_paths: Mutex<Vec<String>>,
    }

    static NEXT_ID: AtomicU64 = AtomicU64::new(1);

    static SHARED: LazyLock<Arc<SharedState>> = LazyLock::new(|| {
        let shared = Arc::new(SharedState {
            pads: Mutex::new(HashMap::new()),
            open_paths: Mutex::new(Vec::new()),
        });
        let bg = shared.clone();
        let _ = std::thread::Builder::new()
            .name("gameinput: generic-hid".into())
            .spawn(move || scan_loop(bg));
        shared
    });

    pub(super) fn pads() -> Vec<(u64, PadState)> {
        let guard = SHARED.pads.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<(u64, PadState)> = guard.iter().map(|(&k, &v)| (k, v)).collect();
        out.sort_unstable_by_key(|&(id, _)| id);
        out
    }

    fn scan_loop(shared: Arc<SharedState>) {
        // The devices that did not open, each looked at once for the log.
        let mut refused: HashSet<String> = HashSet::new();
        loop {
            for wide_path in super::super::playstation::hid_paths() {
                let key = String::from_utf16_lossy(
                    wide_path.split(|&c| c == 0).next().unwrap_or_default(),
                )
                .to_ascii_uppercase();
                // Skip XInput HID interfaces (`IG_`) so Xbox pads are never double-read.
                if key.contains("IG_") {
                    continue;
                }
                {
                    let opened = shared.open_paths.lock().unwrap_or_else(|e| e.into_inner());
                    if opened.contains(&key) {
                        continue;
                    }
                }
                let handle = match open(&wide_path, GENERIC_READ) {
                    Ok(handle) => handle,
                    Err(error) => {
                        if refused.insert(key) {
                            note_refused(&wide_path, error);
                        }
                        continue;
                    }
                };
                if let Some((vid, pid, preparsed, caps)) = pad_of(handle) {
                    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                    {
                        let mut opened =
                            shared.open_paths.lock().unwrap_or_else(|e| e.into_inner());
                        if opened.contains(&key) {
                            unsafe {
                                HidD_FreePreparsedData(preparsed);
                                CloseHandle(handle);
                            }
                            continue;
                        }
                        opened.push(key.clone());
                    }
                    tracing::info!(
                        id,
                        vid = format_args!("{vid:04X}"),
                        pid = format_args!("{pid:04X}"),
                        "generic HID pad connected"
                    );
                    let shared_reader = shared.clone();
                    let handle_raw = handle as usize;
                    let _ = std::thread::Builder::new()
                        .name(format!("gameinput: generic-{id}"))
                        .spawn(move || {
                            reader_loop(
                                shared_reader,
                                id,
                                key,
                                handle_raw as HANDLE,
                                vid,
                                preparsed,
                                caps,
                            );
                        });
                }
            }
            std::thread::sleep(SCAN_PERIOD);
        }
    }

    /// The HID device at `path` opened with overlapped I/O, or Windows' error.
    fn open(path: &[u16], access: u32) -> Result<HANDLE, u32> {
        let name = terminated(path);
        // SAFETY: a terminated path; no security attributes or template.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            // SAFETY: plain query.
            return Err(unsafe { GetLastError() });
        }
        Ok(handle)
    }

    /// Says so if the device that did not open is a pad. Windows refuses
    /// every keyboard and mouse too; without a right to read it still tells
    /// what a device is.
    fn note_refused(path: &[u16], error: u32) {
        let Ok(handle) = open(path, 0) else {
            return;
        };
        let Some((vid, pid, preparsed, _)) = pad_of(handle) else {
            return;
        };
        // SAFETY: both given to us just now, used by nobody else.
        unsafe {
            HidD_FreePreparsedData(preparsed);
            CloseHandle(handle);
        }
        tracing::warn!(
            vid = format_args!("{vid:04X}"),
            pid = format_args!("{pid:04X}"),
            error,
            "generic HID pad does not open: another program may have it to itself"
        );
    }

    /// What the reader needs to know of an open pad; `None`, and `handle`
    /// closed, for any other device and Sony's pads.
    fn pad_of(handle: HANDLE) -> Option<(u16, u16, PHIDP_PREPARSED_DATA, HIDP_CAPS)> {
        // SAFETY: queries of an open HID device into our own values.
        unsafe {
            let mut attrs = HIDD_ATTRIBUTES {
                Size: size_of::<HIDD_ATTRIBUTES>() as u32,
                ..Default::default()
            };
            if !HidD_GetAttributes(handle, &mut attrs) || attrs.VendorID == VID_SONY {
                CloseHandle(handle);
                return None;
            }
            let mut preparsed: PHIDP_PREPARSED_DATA = 0;
            if !HidD_GetPreparsedData(handle, &mut preparsed) {
                CloseHandle(handle);
                return None;
            }
            let mut caps = HIDP_CAPS::default();
            if HidP_GetCaps(preparsed, &mut caps) != HIDP_STATUS_SUCCESS
                || caps.UsagePage != USAGE_PAGE_GENERIC_DESKTOP
                || !matches!(caps.Usage, USAGE_JOYSTICK | USAGE_GAMEPAD)
                || caps.InputReportByteLength == 0
            {
                HidD_FreePreparsedData(preparsed);
                CloseHandle(handle);
                return None;
            }
            Some((attrs.VendorID, attrs.ProductID, preparsed, caps))
        }
    }

    #[derive(Clone, Copy)]
    struct AxisCap {
        page: u16,
        usage: u16,
        min: i32,
        max: i32,
        bits: u16,
    }

    fn collect_value_caps(preparsed: PHIDP_PREPARSED_DATA, caps: &HIDP_CAPS) -> Vec<AxisCap> {
        let mut count = caps.NumberInputValueCaps;
        if count == 0 {
            return Vec::new();
        }
        let mut raw = vec![HIDP_VALUE_CAPS::default(); count as usize];
        // SAFETY: valid preparsed data and buffer sized to `NumberInputValueCaps`.
        let status =
            unsafe { HidP_GetValueCaps(HidP_Input, raw.as_mut_ptr(), &mut count, preparsed) };
        if status != HIDP_STATUS_SUCCESS {
            return Vec::new();
        }
        let mut out = Vec::new();
        for vc in raw.into_iter().take(count as usize) {
            let max = if vc.LogicalMax > vc.LogicalMin {
                vc.LogicalMax
            } else if vc.BitSize > 0 && vc.BitSize < 31 {
                (1i32 << vc.BitSize) - 1
            } else {
                255
            };
            if vc.IsRange {
                // SAFETY: `IsRange == true` selects `Range`.
                let range = unsafe { vc.Anonymous.Range };
                for u in range.UsageMin..=range.UsageMax {
                    out.push(AxisCap {
                        page: vc.UsagePage,
                        usage: u,
                        min: vc.LogicalMin,
                        max,
                        bits: vc.BitSize,
                    });
                }
            } else {
                // SAFETY: `IsRange == false` selects `NotRange`.
                let nr = unsafe { vc.Anonymous.NotRange };
                out.push(AxisCap {
                    page: vc.UsagePage,
                    usage: nr.Usage,
                    min: vc.LogicalMin,
                    max,
                    bits: vc.BitSize,
                });
            }
        }
        out
    }

    fn decode_signed(raw: u32, cap: AxisCap) -> i32 {
        if cap.min < 0 && cap.bits > 0 && cap.bits < 32 {
            let sign_bit = 1u32 << (cap.bits - 1);
            if (raw & sign_bit) != 0 {
                let mask = !((1u32 << cap.bits) - 1);
                return (raw | mask) as i32;
            }
        }
        raw as i32
    }

    fn reader_loop(
        shared: Arc<SharedState>,
        id: u64,
        key: String,
        handle: HANDLE,
        vid: u16,
        preparsed: PHIDP_PREPARSED_DATA,
        caps: HIDP_CAPS,
    ) {
        let layout = configured_layout().unwrap_or_else(|| ButtonLayout::for_vendor(vid));
        let axes = collect_value_caps(preparsed, &caps);
        let on_the_desktop_page: Vec<u16> = axes
            .iter()
            .filter(|cap| cap.page == USAGE_PAGE_GENERIC_DESKTOP)
            .map(|cap| cap.usage)
            .collect();
        let stick_on_rx_ry = stick_on_rx_ry(&on_the_desktop_page);
        let report_len = caps.InputReportByteLength as usize;
        let mut report = vec![0u8; report_len];
        let mut usages = vec![0u16; 64];

        // SAFETY: event handle owned for the lifetime of this reader thread.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            unsafe {
                HidD_FreePreparsedData(preparsed);
                CloseHandle(handle);
            }
            shared
                .open_paths
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|p| p != &key);
            return;
        }

        loop {
            let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
            ov.hEvent = event;
            let mut got = 0u32;
            // SAFETY: overlapped ReadFile on an open HID handle into our owned buffer.
            let ok = unsafe {
                ReadFile(
                    handle,
                    report.as_mut_ptr(),
                    report.len() as u32,
                    std::ptr::null_mut(),
                    &mut ov,
                )
            };
            if ok == 0 && unsafe { GetLastError() } != ERROR_IO_PENDING {
                break;
            }
            let done = unsafe { GetOverlappedResultEx(handle, &ov, &mut got, READ_TIMEOUT_MS, 0) };
            if done == 0 {
                if unsafe { GetLastError() } == WAIT_TIMEOUT {
                    unsafe {
                        CancelIoEx(handle, &ov);
                        GetOverlappedResult(handle, &ov, &mut got, 1);
                    }
                    continue;
                }
                break;
            }
            if got == 0 {
                continue;
            }

            let mut pad = PadState::default();
            let mut usage_count = usages.len() as u32;
            // SAFETY: valid preparsed data and report buffer.
            let st = unsafe {
                HidP_GetUsages(
                    HidP_Input,
                    USAGE_PAGE_BUTTON,
                    0,
                    usages.as_mut_ptr(),
                    &mut usage_count,
                    preparsed,
                    report.as_mut_ptr(),
                    got,
                )
            };
            if st == HIDP_STATUS_SUCCESS {
                layout.apply_buttons(
                    &usages[..usage_count.min(usages.len() as u32) as usize],
                    &mut pad,
                    super::super::bindings::reads_extra(),
                );
            }

            let mut sim_lt = false;
            let mut sim_rt = false;
            for &cap in &axes {
                let mut raw = 0u32;
                let st = unsafe {
                    HidP_GetUsageValue(
                        HidP_Input,
                        cap.page,
                        0,
                        cap.usage,
                        &mut raw,
                        preparsed,
                        report.as_ptr(),
                        got,
                    )
                };
                if st != HIDP_STATUS_SUCCESS {
                    continue;
                }
                let val = decode_signed(raw, cap);
                match (cap.page, cap.usage) {
                    (USAGE_PAGE_GENERIC_DESKTOP, USAGE_X) => {
                        pad.left_x = norm_signed_axis(val, cap.min, cap.max);
                    }
                    (USAGE_PAGE_GENERIC_DESKTOP, USAGE_Y) => {
                        pad.left_y = -norm_signed_axis(val, cap.min, cap.max);
                    }
                    (USAGE_PAGE_GENERIC_DESKTOP, USAGE_Z) => {
                        pad.right_x = norm_signed_axis(val, cap.min, cap.max);
                    }
                    (USAGE_PAGE_GENERIC_DESKTOP, USAGE_RZ) => {
                        pad.right_y = -norm_signed_axis(val, cap.min, cap.max);
                    }
                    (USAGE_PAGE_GENERIC_DESKTOP, USAGE_RX) if stick_on_rx_ry => {
                        pad.right_x = norm_signed_axis(val, cap.min, cap.max);
                    }
                    (USAGE_PAGE_GENERIC_DESKTOP, USAGE_RY) if stick_on_rx_ry => {
                        pad.right_y = -norm_signed_axis(val, cap.min, cap.max);
                    }
                    (USAGE_PAGE_GENERIC_DESKTOP, USAGE_RX) if !sim_lt => {
                        pad.left_trigger = pad
                            .left_trigger
                            .max(norm_trigger_axis(val, cap.min, cap.max));
                    }
                    (USAGE_PAGE_GENERIC_DESKTOP, USAGE_RY) if !sim_rt => {
                        pad.right_trigger = pad
                            .right_trigger
                            .max(norm_trigger_axis(val, cap.min, cap.max));
                    }
                    (USAGE_PAGE_SIMULATION, USAGE_BRAKE) => {
                        sim_lt = true;
                        pad.left_trigger = pad
                            .left_trigger
                            .max(norm_trigger_axis(val, cap.min, cap.max));
                    }
                    (USAGE_PAGE_SIMULATION, USAGE_ACCEL) => {
                        sim_rt = true;
                        pad.right_trigger = pad
                            .right_trigger
                            .max(norm_trigger_axis(val, cap.min, cap.max));
                    }
                    (USAGE_PAGE_GENERIC_DESKTOP, USAGE_HAT) => {
                        pad.buttons |= hat_to_dpad(val, cap.min, cap.max);
                    }
                    _ => {}
                }
            }

            shared
                .pads
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id, pad);
        }

        tracing::info!(id, "generic HID pad disconnected");
        shared
            .pads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        shared
            .open_paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|p| p != &key);
        unsafe {
            CloseHandle(event);
            HidD_FreePreparsedData(preparsed);
            CloseHandle(handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_parse_accepts_12_16_and_20_buttons_and_rejects_other_lengths() {
        let l12 = ButtonLayout::parse("1,2,3,4,5,6,7,8,9,10,11,12").unwrap();
        assert_eq!(l12.0[0], 1);
        assert_eq!(l12.0[11], 12);
        assert_eq!(l12.0[12..], [0; 8]);

        let l16 = ButtonLayout::parse("1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16").unwrap();
        assert_eq!(l16.0[12..16], [13, 14, 15, 16]);
        assert_eq!(l16.0[16..], [0; 4]);

        let l20 = ButtonLayout::parse("1,2,3,4,5,6,7,8,9,10,11,12,0,0,0,0,17,18,19,20").unwrap();
        assert_eq!(l20.0[16..20], [17, 18, 19, 20]);

        assert!(ButtonLayout::parse("1,2,3").is_none());
        assert!(ButtonLayout::parse("1,2,3,4,5,6,7,8,9,10,11,bad").is_none());
        assert!(ButtonLayout::parse("").is_none());
    }

    #[test]
    fn twenty_button_layout_maps_paddles_only_when_bindings_enabled() {
        let layout = ButtonLayout::parse("1,2,3,4,5,6,7,8,9,10,11,12,0,0,0,0,17,18,19,20").unwrap();

        let mut pad_with_paddles = PadState::default();
        layout.apply_buttons(&[1, 7, 17, 18, 19, 20], &mut pad_with_paddles, true);
        assert_eq!(
            pad_with_paddles.buttons,
            A | PADDLE_R1_BIT | PADDLE_L1_BIT | PADDLE_R2_BIT | PADDLE_L2_BIT
        );
        assert_eq!(pad_with_paddles.left_trigger, 1.0);

        let mut pad_without_paddles = PadState::default();
        layout.apply_buttons(&[1, 7, 17, 18, 19, 20], &mut pad_without_paddles, false);
        assert_eq!(pad_without_paddles.buttons, A);
        assert_eq!(pad_without_paddles.left_trigger, 1.0);
    }

    #[test]
    fn hat_switch_and_axis_normalisation_match_expected_directions() {
        assert_eq!(hat_to_dpad(0, 0, 7), UP);
        assert_eq!(hat_to_dpad(1, 0, 7), UP | RIGHT);
        assert_eq!(hat_to_dpad(4, 0, 7), DOWN);
        assert_eq!(hat_to_dpad(8, 0, 7), 0); // neutral / null
        assert_eq!(hat_to_dpad(1, 1, 8), UP);
        assert_eq!(hat_to_dpad(0, 1, 8), 0);

        assert!((norm_signed_axis(0, 0, 255) - (-1.0)).abs() < 0.01);
        assert!((norm_signed_axis(255, 0, 255) - 1.0).abs() < 0.01);
        assert!(norm_signed_axis(128, 0, 255).abs() < 0.01);
        assert_eq!(norm_trigger_axis(0, 0, 255), 0.0);
        assert_eq!(norm_trigger_axis(255, 0, 255), 1.0);
    }

    #[test]
    fn rx_and_ry_are_the_right_stick_only_of_a_pad_without_z_and_rz() {
        let (x, y) = (0x30, 0x31);
        assert!(stick_on_rx_ry(&[x, y, USAGE_RX, USAGE_RY]));
        // Two sticks, and Rx and Ry the triggers.
        assert!(!stick_on_rx_ry(&[
            x, y, USAGE_Z, USAGE_RZ, USAGE_RX, USAGE_RY
        ]));
        assert!(!stick_on_rx_ry(&[x, y, USAGE_Z, USAGE_RZ]));
        assert!(!stick_on_rx_ry(&[x, y, USAGE_Z, USAGE_RX, USAGE_RY]));
        assert!(!stick_on_rx_ry(&[x, y, USAGE_RX]));
    }

    #[test]
    fn a_device_path_ends_in_one_zero() {
        let path = [0x5C, 0x5C, 0x3F];
        assert_eq!(terminated(&path), [0x5C, 0x5C, 0x3F, 0]);
        assert_eq!(terminated(&[0x5C, 0, 0x41]), [0x5C, 0]);
    }

    #[test]
    fn fill_empty_slots_never_overwrites_xinput_or_playstation_slots() {
        let mut merged = [
            Some(PadState {
                buttons: A,
                ..Default::default()
            }),
            None,
            None,
            None,
        ];
        let mut generic_slots = [None; PADS];
        let gp = PadState {
            buttons: B,
            ..Default::default()
        };
        fill_empty_slots(&mut merged, &mut generic_slots, || vec![(42, gp)]);
        assert_eq!(merged[0].unwrap().buttons, A);
        assert_eq!(merged[1].unwrap().buttons, B);
        assert_eq!(generic_slots, [None, Some(42), None, None]);

        // Disconnecting clears slot 1.
        merged[1] = None;
        fill_empty_slots(&mut merged, &mut generic_slots, Vec::new);
        assert!(merged[1].is_none());
        assert_eq!(generic_slots, [None; PADS]);
    }
}
