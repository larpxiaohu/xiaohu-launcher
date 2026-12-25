//! The mouse on the title's world map (build 1.0.2.1; RVAs from the
//! preferred base `0x140000000`), with mouse and keyboard on (not
//! `XIAOHU_CONTROLS=pad` / `VICTORY_MNK=0`; `VICTORY_MAP_MOUSE=0` /
//! `XIAOHU_MAP_MOUSE=0` turns this part off).
//!
//! Ported from Darner contributors (`mousehook.rs` and `modules/gameinput.rs`,
//! GPL-3.0-or-later): the map hooks and the map's share of its UI mouse state.
//!
//! While the map is open the mouse is let go (`gameinput::mouse` releases
//! its capture and takes it back when the map closes) and:
//! - the map's own cursor follows the Windows cursor;
//! - a left click (no drag) presses A: a waypoint where the cursor is, or
//!   the blip under it;
//! - left or middle drag pans the map 1:1 under the cursor
//!   (`XIAOHU_MAP_DRAG_SENS`, default 2.5; `XIAOHU_MAP_DRAG_INVERT=1`);
//! - the wheel zooms around the cursor (`XIAOHU_MAP_WHEEL_INVERT=1` turns
//!   it around); in an interior, wheel down leaves the interior view;
//! - a middle click presses X, a right click B (back), the side buttons LB
//!   and RB;
//! - when the title pans to a marker of its own choice (a mission picked in
//!   the list), its cursor goes back to the title until the mouse moves: the
//!   marker ends up in the middle, and its description stays only while the
//!   title's cursor is on it.
//!
//! `XIAOHU_MAP_MOUSE=wheel` keeps only the wheel: the mouse is not let go, no
//! cursor shows, moving the mouse does nothing on the map, the map is moved
//! with the keys, and each wheel notch zooms as a trigger press does. The
//! buttons keep their pad buttons, as in play (LMB / RMB: the triggers).
//!
//! Hooks: `MapInputHandler` update / bind / unbind / destructor (which
//! handler is live), the call that fetches the handler's `MapCam` (where the
//! cursor, drag and zoom are applied, on the title's own map thread), and
//! the call that centres the map's cursor (kept where the mouse is). Every
//! hook and helper waits for its prologue to match that build's bytes.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::Instant;

use xiaohu_loader::callhook::{self, Regs};
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

/// What the map's clicks press on the pad in one poll (`gameinput::mouse` turns it into pad bits).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MapPad {
    pub a: bool,
    pub b: bool,
    pub x: bool,
    pub left_shoulder: bool,
    pub right_shoulder: bool,
    pub left_trigger: bool,
    pub right_trigger: bool,
}

const PREFERRED: usize = 0x1_4000_0000;

const MAP_MGR: usize = 0x074f_c260;
const MAP_INPUT_HANDLER_VTABLE: usize = 0x061b_ae50;
const MAP_UPDATE_ENTRY: usize = 0x0232_2ea0;
const MAP_UPDATE_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54];
const MAP_BIND_INPUT: usize = 0x0232_3df0;
const MAP_BIND_PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40];
const MAP_UNBIND_INPUT: usize = 0x0232_2a20;
const MAP_UNBIND_PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xec, 0x20];
const MAP_UNBIND_CHECK: [u8; 10] = [0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x83, 0x79, 0x48, 0x00];
const MAP_DTOR_ENTRY: usize = 0x0232_2dc0;
const MAP_DTOR_PROLOGUE: [u8; 6] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x28];
const MAP_GET_CAM_SITE: usize = 0x0232_2ec3;
const MAP_GET_CAM_TARGET: usize = 0x0232_4020;
const MAP_CENTER_CURSOR_SITE: usize = 0x0232_3392;
const MAP_ADD_TARGET_DELTA: usize = 0x022d_aac0;
const MAP_ADD_TARGET_DELTA_PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xec, 0x60];
const MAP_ZOOM_STEP_PIVOT: usize = 0x022d_af20;
const MAP_ZOOM_STEP_PIVOT_PROLOGUE: [u8; 12] = [0x48, 0x83, 0xec, 0x28, 0x48, 0x83, 0xb9, 0xc0, 0x01, 0x00, 0x00, 0x00];
const MAP_SCREEN_NORM_TO_WORLD: usize = 0x022d_a8c0;
const MAP_SCREEN_NORM_TO_WORLD_PROLOGUE: [u8; 8] = [0x56, 0x48, 0x83, 0xec, 0x30, 0x48, 0x89, 0xce];
const MAP_SET_INTERIOR_MODE: usize = 0x022d_a980;
const MAP_SET_INTERIOR_MODE_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48];
const MAP_ON_DRAG_POST: usize = 0x022c_9be0;
const MAP_ON_DRAG_POST_PROLOGUE: [u8; 8] = [0x56, 0x48, 0x83, 0xec, 0x40, 0xc4, 0xe2, 0x79];
const MAP_SET_CURSOR_NORM: usize = 0x0232_46d0;
const MAP_SET_CURSOR_NORM_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x50, 0xc5];
const MAP_INIT_CURSOR: usize = 0x0232_4060;
const MAP_INIT_CURSOR_PROLOGUE: [u8; 8] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x48, 0x48, 0x89];
const MAP_SET_CURSOR_ACTIVE: usize = 0x0232_40c0;
const MAP_SET_CURSOR_ACTIVE_PROLOGUE: [u8; 8] = [0x48, 0x81, 0xc1, 0x59, 0x01, 0x00, 0x00, 0x45];
const MAP_MARK_PANNED: usize = 0x0232_4120;
const MAP_MARK_PANNED_PROLOGUE: [u8; 8] = [0x38, 0x91, 0x5b, 0x01, 0x00, 0x00, 0x75, 0x01];
const MAP_MGR_RESET_IDLE: usize = 0x022d_dfc0;
const MAP_MGR_RESET_IDLE_PROLOGUE: [u8; 8] = [0xc7, 0x81, 0xb8, 0x04, 0x00, 0x00, 0x00, 0x00];
/// The title's cursor in its handler, x and y: `MAP_SET_CURSOR_NORM` stores it there in pixels of
/// the interface's 3840x2160 plane. The marker under the cursor, the waypoint and the map's own
/// renderer read it as a place in the map camera's picture; the interface draws the ring at it.
const MAP_CURSOR_POS: u64 = 0x140;
const INTERFACE_SIZE: [f32; 2] = [3840.0, 2160.0];
/// The interface's copy of a bound value into a float of its own: `rcx` the value, `r8b` its type.
const UI_BIND_FLOAT_SITE: usize = 0x0059_2e7e;
const UI_BIND_FLOAT: usize = 0x00a2_deb0;
const UI_BIND_FLOAT_PROLOGUE: [u8; 12] = [0x56, 0x57, 0x48, 0x83, 0xec, 0x48, 0xc5, 0xf8, 0x29, 0x74, 0x24, 0x30];
/// `cmp r8b, 7`, for a float, and further on `vmovss xmm0, [rcx]`.
const UI_BIND_TYPE_CHECK: [u8; 4] = [0x41, 0x80, 0xf8, 0x07];
const UI_BIND_FLOAT_READ: [u8; 4] = [0xc5, 0xfa, 0x10, 0x01];
const UI_TYPE_FLOAT: u64 = 7;
/// The map counts as open while its handler updated this recently.
const MAP_UPDATE_STALE_US: u64 = 250_000;
/// It does for this long while the title is still in that one frame
/// ([`crate::long_frame`]).
const MAP_LONG_FRAME_US: u64 = 5_000_000;

const DEFAULT_MAP_DRAG_SENS: f32 = 2.5;
const MIN_MAP_DRAG_SENS: f32 = 0.05;
const MAX_MAP_DRAG_SENS: f32 = 50.0;
/// A press moves this far (squared, client pixels) before it is a drag.
const MAP_DRAG_THRESHOLD_SQ: i64 = 16;
/// Client-pixel motion squared needed for mouse to claim the map pointer.
const MAP_CURSOR_ACTIVATE_SQ: i64 = 4;
/// The same while the title shows a marker of its own: a hand resting on the
/// mouse does not take the cursor off it.
const MAP_CURSOR_RETAKE_SQ: i64 = 64;
/// A pulsed button is held at least this long and for this many polls of the pad.
const PULSE_MIN_US: u64 = 60_000;
const PULSE_MIN_POLLS: u32 = 2;
const PULSE_MAX_US: u64 = 150_000;

fn first_var(names: &[&str]) -> Option<String> {
    for &name in names {
        if let Ok(v) = std::env::var(name)
            && !v.trim().is_empty()
        {
            return Some(v);
        }
    }
    None
}

fn var_is(names: &[&str], value: &str) -> bool {
    first_var(names).is_some_and(|v| v.trim() == value)
}

/// What the mouse does on the world map (`XIAOHU_MAP_MOUSE` / `VICTORY_MAP_MOUSE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MapMouse {
    /// `0`: nothing; the map is left to the keys.
    Off,
    /// `wheel`: only the wheel, which zooms as the triggers do. The mouse stays
    /// captured (no cursor), its buttons press what they press in play, and
    /// the map is moved with the keys.
    Wheel,
    /// Anything else: cursor, click, drag and wheel.
    Full,
}

fn map_mouse(value: Option<&str>) -> MapMouse {
    match value.map(str::trim) {
        Some("0") => MapMouse::Off,
        Some(v) if v.eq_ignore_ascii_case("wheel") => MapMouse::Wheel,
        _ => MapMouse::Full,
    }
}

static MODE: LazyLock<MapMouse> = LazyLock::new(|| {
    map_mouse(first_var(&["XIAOHU_MAP_MOUSE", "VICTORY_MAP_MOUSE"]).as_deref())
});
static ON: LazyLock<bool> =
    LazyLock::new(|| crate::modules::gameinput::mouse::mnk_enabled() && *MODE != MapMouse::Off);

/// Whether the map takes only the wheel (`XIAOHU_MAP_MOUSE=wheel`): the mouse
/// is not let go when the map opens.
pub(crate) fn wheel_only() -> bool {
    *ON && *MODE == MapMouse::Wheel
}
static WHEEL_INVERT: LazyLock<bool> =
    LazyLock::new(|| var_is(&["XIAOHU_MAP_WHEEL_INVERT", "VICTORY_MAP_WHEEL_INVERT"], "1"));
static DRAG_INVERT: LazyLock<bool> =
    LazyLock::new(|| var_is(&["XIAOHU_MAP_DRAG_INVERT", "VICTORY_MAP_DRAG_INVERT"], "1"));
static DRAG_SENS: LazyLock<f32> = LazyLock::new(|| {
    first_var(&["XIAOHU_MAP_DRAG_SENS", "VICTORY_MAP_DRAG_SENS"])
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(DEFAULT_MAP_DRAG_SENS)
        .clamp(MIN_MAP_DRAG_SENS, MAX_MAP_DRAG_SENS)
});

/// The image, once the map hooks are in (0: not hooked).
static BASE: AtomicUsize = AtomicUsize::new(0);
static MAP_CAM_AFTER: AtomicUsize = AtomicUsize::new(0);
/// Used only by the title's map hooks. Input threads read the published activity.
static LIVE_MAP_HANDLER: AtomicUsize = AtomicUsize::new(0);
/// Zero means inactive. A nonzero value is the last confirmed active time.
static PUBLISHED_ACTIVE_US: AtomicU64 = AtomicU64::new(0);
/// The title's frame then ([`crate::long_frame::now`]). Stored first: read with
/// an older time it only says that the map was open since.
static PUBLISHED_FRAME: AtomicU64 = AtomicU64::new(0);
static ZOOM_OK: AtomicBool = AtomicBool::new(false);
static HELPERS_OK: AtomicBool = AtomicBool::new(false);
static RAYCAST_OK: AtomicBool = AtomicBool::new(false);
static LOGGED_ACTIVE: AtomicBool = AtomicBool::new(false);
static LOGGED_DRAG: AtomicBool = AtomicBool::new(false);
static LOGGED_ZOOM: AtomicBool = AtomicBool::new(false);

/// The Windows cursor over the window, as a share of its client area.
static CURSOR_NX: AtomicU32 = AtomicU32::new(0x3f00_0000);
static CURSOR_NY: AtomicU32 = AtomicU32::new(0x3f00_0000);
/// The mouse has moved on the open map: the map's cursor follows it.
static CURSOR_ACTIVE: AtomicBool = AtomicBool::new(false);
static CLICK_EDGES: LazyLock<bool> = LazyLock::new(|| var_is(&["XIAOHU_MAP_CLICK_EDGES"], "1"));
static WHEEL_NOTCHES: LazyLock<bool> = LazyLock::new(|| var_is(&["XIAOHU_MAP_WHEEL_NOTCHES"], "1"));
static PRESERVE_SELECTION: LazyLock<bool> = LazyLock::new(|| var_is(&["XIAOHU_MAP_PRESERVE_SELECTION"], "1"));
static PAD_RESET_PENDING: AtomicBool = AtomicBool::new(false);
static FOCUS_HANDOVER: LazyLock<bool> =
    LazyLock::new(|| !var_is(&["XIAOHU_MAP_FOCUS_HANDOVER"], "0"));
/// Off until somebody has seen it on a screen that is not 16:9.
static RING_PLACE: LazyLock<bool> = LazyLock::new(|| {
    xiaohu_core::switch::asked_either("XIAOHU_MAP_RING_PLACE", "VICTORY_MAP_RING_PLACE").unwrap_or(false)
});
/// Where the interface is told to draw the ring (x, y), in place of the title's cursor.
static RING_AT: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static LOGGED_RING: AtomicBool = AtomicBool::new(false);
/// The marker of the title's own pan under way, once seen (0: no such pan).
static FOCUS_PAN_SEEN: AtomicU32 = AtomicU32::new(0);
/// The title got its cursor back for such a pan, and the mouse has not moved since.
static TITLE_SHOWS_MARKER: AtomicBool = AtomicBool::new(false);
static LOGGED_HANDOVER: AtomicBool = AtomicBool::new(false);
static WHEEL_DELTA: AtomicI32 = AtomicI32::new(0);
static DRAG_STEP: Mutex<Option<DragStep>> = Mutex::new(None);
static INPUT_GENERATION: AtomicU64 = AtomicU64::new(0);
static UI: Mutex<Ui> = Mutex::new(Ui::new());

#[derive(Clone, Copy)]
struct GetterCaller {
    handler: u64,
    generation: u64,
}

impl GetterCaller {
    const NONE: Self = Self { handler: 0, generation: 0 };
}

struct MapCamCall {
    ret: u64,
    handler: u64,
    generation: u64,
}

thread_local! {
    /// Only the update calls the getter. A bind is not its caller.
    static GETTER_CALLER: Cell<GetterCaller> = const { Cell::new(GetterCaller::NONE) };
    /// Save the caller with each return address across nested getter calls.
    static MAP_CAM_CALLS: RefCell<Vec<MapCamCall>> = const { RefCell::new(Vec::new()) };
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_us() -> u64 {
    #[cfg(test)]
    if let Some(now) = tests::MAP_CLOCK_US.get() {
        if let Some(pause) = tests::ON_CLOCK_READ.take() {
            pause();
        }
        return now;
    }
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_micros() as u64
}

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

fn image_size(base: usize) -> usize {
    // SAFETY: a mapped image keeps its headers.
    unsafe {
        let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((nt + 0x50) as *const u32).read_unaligned() as usize
    }
}

fn bytes_match(base: usize, rva: usize, expected: &[u8]) -> bool {
    if rva.saturating_add(expected.len()) > image_size(base) {
        return false;
    }
    // SAFETY: inside the mapped image, whose headers gave its size.
    unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) == expected }
}

#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
struct AlignedVec4([f32; 4]);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct DragStep {
    prev_norm: [f32; 2],
    cur_norm: [f32; 2],
    dx_px: i32,
    dy_px: i32,
}

// Finite normalized coordinates never encode this NaN pair.
const NO_EDGE: u64 = u64::MAX;
static EDGE_POSITION: AtomicU64 = AtomicU64::new(NO_EDGE);

fn cursor_norm() -> [f32; 2] {
    edge_position(&EDGE_POSITION).unwrap_or_else(pointer_norm)
}

fn edge_position(position: &AtomicU64) -> Option<[f32; 2]> {
    let bits = position.load(Ordering::Acquire);
    (bits != NO_EDGE).then(|| [f32::from_bits((bits >> 32) as u32), f32::from_bits(bits as u32)])
}

fn wheel_pivot() -> AlignedVec4 {
    let [nx, ny] = pointer_norm();
    AlignedVec4([nx, ny, 0.0, 0.0])
}

fn pointer_norm() -> [f32; 2] {
    [
        f32::from_bits(CURSOR_NX.load(Ordering::Relaxed)),
        f32::from_bits(CURSOR_NY.load(Ordering::Relaxed)),
    ]
}

// ---------------------------------------------------------------------------
// The title's map.
// ---------------------------------------------------------------------------

/// # Safety
/// The map hook keeps a non-null widget holder alive through the read.
unsafe fn widget_from_holder(holder: u64) -> Option<u64> {
    if !ptr_ok(holder) {
        return None;
    }
    #[cfg(test)]
    tests::ON_TITLE_READ.get()();
    // SAFETY: a validated widget holder (`0x14530dc70` reads `+0x10`).
    let w = unsafe { ((holder + 0x10) as *const u64).read_unaligned() };
    ptr_ok(w).then_some(w)
}

/// # Safety
/// The map hook supplies a live widget for any valid address.
unsafe fn is_widget_visible(w: u64) -> bool {
    if !ptr_ok(w) {
        return false;
    }
    #[cfg(test)]
    tests::ON_TITLE_READ.get()();
    // SAFETY: a validated `fwuiWidget*`: vtable pointer and visibility bytes
    // as `0x14530e200` and `0x142a2b0b9..0x142a2b0c9` read them.
    unsafe {
        let vtbl = (w as *const u64).read_unaligned();
        if !ptr_ok(vtbl) {
            return false;
        }
        let flags = ((w + 0x148) as *const u32).read_unaligned();
        (flags & 0x400) == 0 && ((w + 0x153) as *const u8).read() == 1 && ((w + 0x155) as *const u8).read() == 1
    }
}

/// `handler` is the map's input handler, active and bound to input.
///
/// # Safety
/// The title hook supplies a live handler and the matching image base.
unsafe fn is_map_handler_bound(base: usize, handler: u64) -> bool {
    if base == 0 || !ptr_ok(handler) {
        return false;
    }
    #[cfg(test)]
    tests::ON_TITLE_READ.get()();
    // SAFETY: pointer-validated; vtable `0x1461bae50`, the root behaviour's
    // active byte (`+0x3c`) and the live input binding (`+0x48`).
    unsafe {
        if (handler as *const u64).read_unaligned() != (base + MAP_INPUT_HANDLER_VTABLE) as u64 {
            return false;
        }
        if ((handler + 0x3c) as *const u8).read() == 0 {
            return false;
        }
        ptr_ok(((handler + 0x48) as *const u64).read_unaligned())
    }
}

/// An empty holder leaves visibility unknown until the getter returns.
///
/// # Safety
/// The map thread supplies a live, bound handler. A camera override must be
/// the live camera returned by the getter in this call.
unsafe fn is_map_active_at(handler: u64, returned_cam: Option<u64>) -> Option<bool> {
    #[cfg(test)]
    tests::ON_TITLE_READ.get()();
    // SAFETY: the map thread owns the handler and its widget holder for
    // this call. No camera pointer survives the call.
    unsafe {
        let map_cam = if let Some(cam) = returned_cam {
            cam
        } else {
            let holder = ((handler + 0x30) as *const u64).read_unaligned();
            if holder == 0 {
                return None;
            }
            let Some(cam) = widget_from_holder(holder) else {
                return Some(false);
            };
            cam
        };
        Some(is_widget_visible(map_cam) && ptr_ok(((map_cam + 0x1c0) as *const u64).read_unaligned()))
    }
}

#[cfg(test)]
static FORCE_ACTIVE_FOR_TEST: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
pub(crate) fn set_map_active_for_test(active: bool) {
    FORCE_ACTIVE_FOR_TEST.store(active, Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn map_active_for_test() -> bool {
    FORCE_ACTIVE_FOR_TEST.load(Ordering::Relaxed)
}

/// Whether the title's interactive world map is open and updating (and the
/// F10 menu is closed).
pub fn is_map_active() -> bool {
    #[cfg(test)]
    if FORCE_ACTIVE_FOR_TEST.load(Ordering::Relaxed) {
        return !crate::settings::is_open();
    }
    // Acquire pairs with publish_map_activity's Release. Activity and its
    // timestamp come from the same observation, even across a close and reopen.
    let last = PUBLISHED_ACTIVE_US.load(Ordering::Acquire);
    if last == 0 || crate::settings::is_open() {
        return false;
    }
    let age = now_us().saturating_sub(last);
    age <= MAP_UPDATE_STALE_US
        || (age <= MAP_LONG_FRAME_US && crate::long_frame::still(PUBLISHED_FRAME.load(Ordering::Relaxed)))
}

fn publish_map_activity(active: bool) {
    let last = if active { now_us().max(1) } else { 0 };
    if active {
        PUBLISHED_FRAME.store(crate::long_frame::now(), Ordering::Relaxed);
    }
    // Release publishes the entire observation to the Acquire in is_map_active.
    PUBLISHED_ACTIVE_US.store(last, Ordering::Release);
}

fn discard_map_inputs() {
    publish_map_activity(false);
    // UI before DRAG_STEP. Advance the generation under both locks so neither
    // a pulse nor a held button or active cursor can outlive its owner between pad polls.
    let mut ui = lock(&UI);
    let mut drag = lock(&DRAG_STEP);
    *ui = Ui::new();
    *drag = None;
    WHEEL_DELTA.store(0, Ordering::Relaxed);
    CURSOR_ACTIVE.store(false, Ordering::Release);
    FOCUS_PAN_SEEN.store(0, Ordering::Relaxed);
    TITLE_SHOWS_MARKER.store(false, Ordering::Relaxed);
    EDGE_POSITION.store(NO_EDGE, Ordering::Release);
    // Release pairs with active_input_generation and map_cam_returned: a new generation cannot see
    // the old activity, cursor ownership, or stale getter calls.
    INPUT_GENERATION.fetch_add(1, Ordering::Release);
}

fn forget_map() {
    discard_map_inputs();
    LIVE_MAP_HANDLER.store(0, Ordering::Relaxed);
    GETTER_CALLER.set(GetterCaller::NONE);
}

/// # Safety
/// The hook supplies a live handler on the title's map thread.
unsafe fn observe_map_handler(handler: u64) -> bool {
    // Acquire pairs with install's Release of the matching image base.
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !ptr_ok(handler) {
        return false;
    }
    let owner = LIVE_MAP_HANDLER.load(Ordering::Relaxed);
    // SAFETY: the entry hook supplies the live handler for this image.
    if !unsafe { is_map_handler_bound(base, handler) } {
        if owner == handler as usize {
            forget_map();
        }
        return false;
    }
    if owner != handler as usize {
        discard_map_inputs();
        LIVE_MAP_HANDLER.store(handler as usize, Ordering::Relaxed);
    }
    // An empty holder must neither cancel a held drag nor extend its lifetime.
    // SAFETY: the live handler is bound and owns the holder during this call.
    if let Some(active) = unsafe { is_map_active_at(handler, None) } {
        publish_map_activity(active);
    }
    true
}

/// # Safety
/// The update hook supplies saved registers with the live handler in rcx.
unsafe extern "C" fn map_update_entered(regs: *mut Regs) {
    // SAFETY: callhook saved the live receiver at method entry.
    let handler = unsafe { (*regs).rcx };
    // SAFETY: the update runs on the map thread with this handler live.
    let bound = unsafe { observe_map_handler(handler) };
    let caller = if bound {
        GetterCaller {
            handler,
            // Acquire pairs with discard_map_inputs' Release so a same-address rebind has a new
            // generation.
            generation: INPUT_GENERATION.load(Ordering::Acquire),
        }
    } else {
        GetterCaller::NONE
    };
    GETTER_CALLER.set(caller);
}

/// # Safety
/// The bind hook supplies saved registers with the live handler in rcx.
unsafe extern "C" fn map_bind_entered(regs: *mut Regs) {
    // SAFETY: callhook saved the live receiver on the map thread at bind entry.
    unsafe { observe_map_handler((*regs).rcx) };
}

/// # Safety
/// The unbind and destructor hooks supply the departing handler in rcx.
unsafe extern "C" fn map_unbind_or_dtor_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved volatile registers.
    let handler = unsafe { (*regs).rcx as usize };
    if handler != 0 && LIVE_MAP_HANDLER.load(Ordering::Relaxed) == handler {
        forget_map();
    }
}

/// Before the title centres the map's cursor: put it where the mouse is.
unsafe extern "C" fn map_center_cursor_before(regs: *mut Regs) {
    if crate::settings::is_open() || !CURSOR_ACTIVE.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: `callhook`'s saved volatile registers at `call MAP_SET_CURSOR_NORM`.
    let regs = unsafe { &*regs };
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !ptr_ok(regs.rcx) || !ptr_ok(regs.rdx) {
        return;
    }
    let norm = cursor_norm();
    // SAFETY: `rdx` points to the call's `[f32; 4]` cursor buffer on the stack.
    unsafe {
        (regs.rdx as *mut [f32; 2]).write_unaligned(norm);
        if HELPERS_OK.load(Ordering::Relaxed) && ((regs.rcx + 0x159) as *const u8).read() == 0 {
            type SetCursorActiveFn = unsafe extern "C" fn(u64, u8);
            let set_active: SetCursorActiveFn = std::mem::transmute(base + MAP_SET_CURSOR_ACTIVE);
            set_active(regs.rcx, 1);
        }
    }
}

/// The axis (0: x, 1: y) if `source` is the cursor of the live map `handler` (0: none).
fn cursor_axis(source: u64, handler: usize) -> Option<usize> {
    if handler == 0 {
        return None;
    }
    match source.wrapping_sub(handler as u64 + MAP_CURSOR_POS) {
        0 => Some(0),
        4 => Some(1),
        _ => None,
    }
}

/// Where on the interface's plane the ring belongs for the title's cursor `at`, both in the
/// plane's pixels: the cursor is a place in the picture, which is `shrink` times as large as the
/// plane on screen. Beside the plane the ring waits at its edge.
fn ring_on_plane(at: f32, axis: usize, shrink: [f32; 2]) -> Option<f32> {
    let whole = INTERFACE_SIZE[axis];
    let middle = whole * 0.5;
    (0.0..=whole).contains(&at).then(|| ((at - middle) * shrink[axis] + middle).clamp(0.0, whole))
}

/// Before the interface copies a bound float: for the map's cursor it is handed the ring's place.
/// The title's own value stays as it is, for everything that picks a place on the map with it.
///
/// # Safety
/// The call hook supplies saved registers; `rcx` is the value the call is about to read.
unsafe extern "C" fn ui_bind_float_before(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved volatile registers.
    let regs = unsafe { &mut *regs };
    let Some(axis) = cursor_axis(regs.rcx, LIVE_MAP_HANDLER.load(Ordering::Relaxed)) else {
        return;
    };
    if regs.r8 & 0xff != UI_TYPE_FLOAT {
        return;
    }
    let Some(shrink) = xiaohu_gpu::planes::interface_shrink() else {
        return;
    };
    // SAFETY: a float the replaced call reads next.
    let at = unsafe { (regs.rcx as *const f32).read() };
    let Some(ring) = ring_on_plane(at, axis, shrink) else {
        return;
    };
    RING_AT[axis].store(ring.to_bits(), Ordering::Relaxed);
    regs.rcx = RING_AT[axis].as_ptr() as u64;
    if !LOGGED_RING.swap(true, Ordering::Relaxed) {
        tracing::info!(
            axis,
            at,
            ring,
            ?shrink,
            "mouse and keyboard: the map's ring is drawn under the pointer (XIAOHU_MAP_RING_PLACE)"
        );
    }
}

/// # Safety
/// As [`install`].
unsafe fn install_ring_place(base: usize) {
    if !*RING_PLACE || xiaohu_core::NATIVE_OUTPUT.get().is_none() {
        return;
    }
    if !bytes_match(base, UI_BIND_FLOAT, &UI_BIND_FLOAT_PROLOGUE)
        || !bytes_match(base, UI_BIND_FLOAT + 0x1c, &UI_BIND_TYPE_CHECK)
        || !bytes_match(base, UI_BIND_FLOAT + 0x39, &UI_BIND_FLOAT_READ)
    {
        tracing::warn!("mouse and keyboard: the interface's binding differs: map ring hook not placed");
        return;
    }
    // SAFETY: the caller's promise; `redirect_call` checks the call's target.
    match unsafe { callhook::redirect_call(base + UI_BIND_FLOAT_SITE, base + UI_BIND_FLOAT, ui_bind_float_before) } {
        Ok(()) => tracing::info!("mouse and keyboard: map ring hook installed (XIAOHU_MAP_RING_PLACE)"),
        Err(e) => tracing::warn!(error = %e, "mouse and keyboard: map ring hook not placed"),
    }
}

/// # Safety
/// The getter call hook supplies saved registers with a writable return slot.
unsafe extern "C" fn map_get_cam_before(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved volatile registers and stack return slot.
    let regs = unsafe { &mut *regs };
    let after = MAP_CAM_AFTER.load(Ordering::Relaxed);
    if after == 0 {
        return;
    }
    let GetterCaller { handler, generation } = GETTER_CALLER.replace(GetterCaller::NONE);
    let call = MapCamCall {
        ret: regs.ret,
        handler,
        generation,
    };
    MAP_CAM_CALLS.with(|c| c.borrow_mut().push(call));
    regs.ret = after as u64;
}

/// Client-pixel drag to a world delta for `MapCam::AddTargetDelta`, turned
/// by the map's heading and scaled by its zoom (`[MapCam + 0x314]`).
fn map_drag_world_delta(dx_px: i32, dy_px: i32, heading_deg: f32, zoom: f32, sens: f32, invert: bool) -> [f32; 2] {
    if dx_px == 0 && dy_px == 0 {
        return [0.0, 0.0];
    }
    let sign = if invert { -1.0 } else { 1.0 };
    let u = -(dx_px as f32) * sign;
    let v = (dy_px as f32) * sign;
    let safe_zoom = if zoom.is_finite() && zoom > 0.05 { zoom } else { 1.0 };
    let scale = sens / safe_zoom;
    let rad = if heading_deg.is_finite() { heading_deg.to_radians() } else { 0.0 };
    let (sin_h, cos_h) = rad.sin_cos();
    [(u * cos_h + v * sin_h) * scale, (v * cos_h - u * sin_h) * scale]
}

fn clamp_drag_ray_pair(prev_norm: [f32; 2], cur_norm: [f32; 2]) -> ([f32; 2], [f32; 2]) {
    let in_safe_viewport = |p: [f32; 2]| (0.02..=0.98).contains(&p[0]) && (0.12..=0.98).contains(&p[1]);
    if in_safe_viewport(prev_norm) && in_safe_viewport(cur_norm) {
        return (prev_norm, cur_norm);
    }
    let dnx = (cur_norm[0] - prev_norm[0]).clamp(-0.8, 0.8);
    let dny = (cur_norm[1] - prev_norm[1]).clamp(-0.7, 0.7);
    ([0.5 - 0.5 * dnx, 0.5 - 0.5 * dny], [0.5 + 0.5 * dnx, 0.5 + 0.5 * dny])
}

/// The world points under the drag's two cursor positions, through the
/// map's own screen-to-world call: the map moves exactly with the mouse.
unsafe fn raycast_map_drag_world_delta(
    base: usize,
    map_cam: u64,
    prev_norm: [f32; 2],
    cur_norm: [f32; 2],
    sens: f32,
    invert: bool,
) -> Option<[f32; 2]> {
    if !RAYCAST_OK.load(Ordering::Relaxed)
        || prev_norm == cur_norm
        || !prev_norm.iter().chain(cur_norm.iter()).all(|v| v.is_finite())
    {
        return None;
    }
    // SAFETY: `map_cam` is a live `MapCam*`; the call's prologue matched at install.
    unsafe {
        let vp_ctx = ((map_cam + 0x1c0) as *const u64).read_unaligned();
        if !ptr_ok(vp_ctx) {
            return None;
        }
        let z_plane = ((map_cam + 0x308) as *const f32).read_unaligned();
        if !z_plane.is_finite() {
            return None;
        }
        type NormToWorldFn = unsafe extern "C" fn(u64, *const [f32; 4], f32, *mut [f32; 4]) -> u8;
        let to_world: NormToWorldFn = std::mem::transmute(base + MAP_SCREEN_NORM_TO_WORLD);
        let (safe_prev, safe_cur) = clamp_drag_ray_pair(prev_norm, cur_norm);
        let a = AlignedVec4([safe_prev[0], safe_prev[1], 0.0, 0.0]);
        let b = AlignedVec4([safe_cur[0], safe_cur[1], 0.0, 0.0]);
        let mut wa = AlignedVec4([f32::NAN; 4]);
        let mut wb = AlignedVec4([f32::NAN; 4]);
        if to_world(vp_ctx, &a.0, z_plane, &mut wa.0) == 0 || to_world(vp_ctx, &b.0, z_plane, &mut wb.0) == 0 {
            return None;
        }
        let sign = if invert { -1.0 } else { 1.0 };
        let user_mul = (sens / DEFAULT_MAP_DRAG_SENS) * sign;
        let dx = (wa.0[0] - wb.0[0]) * user_mul;
        let dy = (wa.0[1] - wb.0[1]) * user_mul;
        if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) || dx.hypot(dy) > 8_000.0 {
            return None;
        }
        Some([dx, dy])
    }
}

/// Turns the map's cursor on if it is off, as `MapInputHandler::OnInputEvent` does.
unsafe fn ensure_map_cursor_ready(base: usize, handler: u64) {
    if !HELPERS_OK.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: a live handler on the map's thread; prologues matched at install.
    unsafe {
        if ((handler + 0x159) as *const u8).read() == 0 {
            type InitCursorFn = unsafe extern "C" fn(u64);
            type SetCursorActiveFn = unsafe extern "C" fn(u64, u8);
            let init_cursor: InitCursorFn = std::mem::transmute(base + MAP_INIT_CURSOR);
            let set_active: SetCursorActiveFn = std::mem::transmute(base + MAP_SET_CURSOR_ACTIVE);
            init_cursor(handler);
            set_active(handler, 1);
        }
    }
}

/// Stops a pan the title is easing toward, so the drag wins.
unsafe fn cancel_map_pan_lerp(map_cam: u64) {
    // SAFETY: a live `MapCam*` on the map's thread.
    unsafe {
        if ((map_cam + 0x350) as *const u32).read_unaligned() != 0 {
            ((map_cam + 0x350) as *mut u32).write_unaligned(0);
            ((map_cam + 0x478) as *mut u32).write_unaligned(0);
        }
    }
}

/// The marker the title is easing the map toward, 0 for none. While it eases,
/// the title counts that marker as under its cursor wherever the cursor is;
/// afterwards only if the cursor is on it, which is the middle of the screen.
///
/// # Safety
/// `map_cam` is a live `MapCam*` on the map's thread.
unsafe fn focus_pan_target(map_cam: u64) -> u32 {
    // SAFETY: the caller's.
    unsafe {
        if ((map_cam + 0x350) as *const u32).read_unaligned() == 0 {
            0
        } else {
            ((map_cam + 0x478) as *const u32).read_unaligned()
        }
    }
}

/// Whether a pan to `target` has just begun. While `busy` (a button is held or
/// a click on its way to the title) it is left for the next look.
fn focus_pan_began(seen: &AtomicU32, target: u32, busy: bool) -> bool {
    if target != 0 && busy {
        return false;
    }
    seen.swap(target, Ordering::Relaxed) != target && target != 0
}

/// Tells the map it was panned or zoomed (its idle timer, the "panned" flag).
unsafe fn notify_map_pan_or_zoom(base: usize, handler: u64) {
    if !HELPERS_OK.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: pointers validated before each call; prologues matched at install.
    unsafe {
        let map_mgr = ((base + MAP_MGR) as *const u64).read_unaligned();
        if ptr_ok(map_mgr) {
            type ResetIdleFn = unsafe extern "C" fn(u64);
            let reset_idle: ResetIdleFn = std::mem::transmute(base + MAP_MGR_RESET_IDLE);
            reset_idle(map_mgr);
        }
        type MarkPannedFn = unsafe extern "C" fn(u64, u8);
        let mark_panned: MarkPannedFn = std::mem::transmute(base + MAP_MARK_PANNED);
        mark_panned(handler, 1);
    }
}

unsafe fn after_pan_or_zoom(base: usize, map_cam: u64, handler: u64) {
    if !HELPERS_OK.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: the caller's live `MapCam*` and handler; prologues matched at install.
    unsafe {
        ((map_cam + 0x48b) as *mut u8).write(2);
        type OnDragPostFn = unsafe extern "C" fn(u64);
        let on_drag_post: OnDragPostFn = std::mem::transmute(base + MAP_ON_DRAG_POST);
        on_drag_post(map_cam);
        notify_map_pan_or_zoom(base, handler);
    }
}

fn take_map_inputs() -> (Option<DragStep>, i32) {
    (lock(&DRAG_STEP).take(), WHEEL_DELTA.swap(0, Ordering::AcqRel))
}

/// The map's `MapCam` getter returned (on the title's map thread): put the
/// map's cursor where the mouse is, and apply the drag and the wheel.
///
/// # Safety
/// The after-stub supplies the getter result and a writable return slot
/// while the title's map update is still executing.
unsafe extern "C" fn map_cam_returned(rax: u64, slot: *mut u64) {
    let Some(call) = MAP_CAM_CALLS.with(|c| c.borrow_mut().pop()) else {
        crate::hook_return_lost("the map camera hook (mapmouse)");
    };
    let MapCamCall { ret, handler, generation } = call;
    // SAFETY: `after_code`'s return-address slot on the stack.
    unsafe { *slot = ret };

    // A foreign or superseded call owns neither the publication nor pending input.
    // Acquire pairs with discard_map_inputs' Release so unbind+rebind at the same address is
    // rejected.
    if handler == 0
        || LIVE_MAP_HANDLER.load(Ordering::Relaxed) != handler as usize
        || INPUT_GENERATION.load(Ordering::Acquire) != generation
    {
        return;
    }
    // Acquire pairs with install's Release of the matching image base.
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !ptr_ok(rax) || (rax & 0x0f) != 0 {
        discard_map_inputs();
        return;
    }
    // SAFETY: this getter runs inside the map update, on the same thread
    // that records and forgets the handler. rax is this call's live camera.
    let active = unsafe { is_map_handler_bound(base, handler) && is_map_active_at(handler, Some(rax)) == Some(true) };
    if !active {
        discard_map_inputs();
        return;
    }
    publish_map_activity(true);
    if !LOGGED_ACTIVE.swap(true, Ordering::Relaxed) {
        tracing::info!("mouse and keyboard: the world map is open (mouse cursor, click, drag and wheel on it)");
    }
    // While the map is still opening, keep what was queued.
    // SAFETY: `rax` is a validated live `MapCam*`.
    if unsafe { ((rax + 0x450) as *const u32).read_unaligned() } != 0 {
        return;
    }
    let (drag_step, wheel_delta) = take_map_inputs();
    // A drag or a turn of the wheel ends the title's pan below.
    if drag_step.is_none() && wheel_delta == 0 && *FOCUS_HANDOVER {
        // SAFETY: as above.
        let target = unsafe { focus_pan_target(rax) };
        // Under UI, so that a click cannot land between the look and the handover.
        let ui = lock(&UI);
        if focus_pan_began(&FOCUS_PAN_SEEN, target, ui.busy())
            && CURSOR_ACTIVE.swap(false, Ordering::AcqRel)
        {
            TITLE_SHOWS_MARKER.store(true, Ordering::Relaxed);
            if !LOGGED_HANDOVER.swap(true, Ordering::Relaxed) {
                tracing::info!(
                    "mouse and keyboard: the title shows a marker on the map; its cursor stays there until the mouse moves"
                );
            }
        }
    }
    let mouse_cursor = CURSOR_ACTIVE.load(Ordering::Acquire);
    if !mouse_cursor && drag_step.is_none() && wheel_delta == 0 {
        return;
    }

    let _ = std::panic::catch_unwind(|| {
        // SAFETY: `handler` and `rax` are validated this frame, and every
        // helper's prologue matched at install.
        unsafe {
            if HELPERS_OK.load(Ordering::Relaxed) && mouse_cursor {
                ensure_map_cursor_ready(base, handler);
                // Keeps the cursor from locking onto a blip or pulling the map toward it.
                ((rax + 0x48b) as *mut u8).write(2);
                let norm = cursor_norm();
                type SetCursorNormFn = unsafe extern "C" fn(u64, *const [f32; 2]);
                type SetCursorActiveFn = unsafe extern "C" fn(u64, u8);
                let set_norm: SetCursorNormFn = std::mem::transmute(base + MAP_SET_CURSOR_NORM);
                let set_active: SetCursorActiveFn = std::mem::transmute(base + MAP_SET_CURSOR_ACTIVE);
                set_norm(handler, &norm);
                set_active(handler, 1);
            }

            if let Some(drag) = drag_step {
                ensure_map_cursor_ready(base, handler);
                cancel_map_pan_lerp(rax);
                let (sens, invert) = (*DRAG_SENS, *DRAG_INVERT);
                let world = raycast_map_drag_world_delta(base, rax, drag.prev_norm, drag.cur_norm, sens, invert)
                    .unwrap_or_else(|| {
                        let heading = ((rax + 0x238) as *const f32).read_unaligned();
                        let zoom = ((rax + 0x314) as *const f32).read_unaligned();
                        map_drag_world_delta(drag.dx_px, drag.dy_px, heading, zoom, sens, invert)
                    });
                if world[0].is_finite() && world[1].is_finite() && (world[0] != 0.0 || world[1] != 0.0) {
                    let delta = AlignedVec4([world[0], world[1], 0.0, 0.0]);
                    type AddTargetDeltaFn = unsafe extern "C" fn(u64, *const [f32; 4]) -> u8;
                    let add_delta: AddTargetDeltaFn = std::mem::transmute(base + MAP_ADD_TARGET_DELTA);
                    let _ = add_delta(rax, &delta.0);
                    after_pan_or_zoom(base, rax, handler);
                    if !LOGGED_DRAG.swap(true, Ordering::Relaxed) {
                        tracing::info!(
                            dx_px = drag.dx_px,
                            dy_px = drag.dy_px,
                            world_dx = world[0],
                            world_dy = world[1],
                            "mouse and keyboard: map dragged"
                        );
                    }
                }
            }

            if wheel_delta != 0 && ZOOM_OK.load(Ordering::Relaxed) {
                ensure_map_cursor_ready(base, handler);
                cancel_map_pan_lerp(rax);
                let in_interior = ((rax + 0x3cc) as *const u8).read() != 0;
                if in_interior {
                    // Wheel down in an interior's view: back to the world map.
                    if wheel_delta < 0 && HELPERS_OK.load(Ordering::Relaxed) {
                        let map_mgr = ((base + MAP_MGR) as *const u64).read_unaligned();
                        let locked = ptr_ok(map_mgr) && ((map_mgr + 0x486) as *const u8).read() != 0;
                        if !locked {
                            type SetInteriorFn = unsafe extern "C" fn(u64, u8, u8);
                            type SetCursorActiveFn = unsafe extern "C" fn(u64, u8);
                            let set_interior: SetInteriorFn = std::mem::transmute(base + MAP_SET_INTERIOR_MODE);
                            let set_active: SetCursorActiveFn = std::mem::transmute(base + MAP_SET_CURSOR_ACTIVE);
                            set_interior(rax, 0, 1);
                            set_active(handler, 1);
                            notify_map_pan_or_zoom(base, handler);
                        }
                    }
                } else {
                    let steps = (wheel_delta as f32 / 120.0).clamp(-12.0, 12.0);
                    let factor = 1.24_f32.powf(steps);
                    if factor.is_finite() && factor > 0.0 {
                        let pivot = wheel_pivot();
                        let [nx, ny, _, _] = pivot.0;
                        type ZoomStepPivotFn = unsafe extern "C" fn(u64, f32, *const [f32; 4]) -> u8;
                        let zoom_step: ZoomStepPivotFn = std::mem::transmute(base + MAP_ZOOM_STEP_PIVOT);
                        let _ = zoom_step(rax, factor, &pivot.0);
                        after_pan_or_zoom(base, rax, handler);
                        if !LOGGED_ZOOM.swap(true, Ordering::Relaxed) {
                            tracing::info!(wheel_delta, factor, nx, ny, "mouse and keyboard: map zoomed at the cursor");
                        }
                    }
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------
// The mouse on the map (the window's thread, and the pad's poll).
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Press {
    A,
    B,
    X,
    LeftShoulder,
    RightShoulder,
    LeftTrigger,
    RightTrigger,
}

#[derive(Clone, Copy, Debug)]
struct Pulse {
    press: Press,
    start_us: u64,
    polls: u32,
}

/// One mouse button held on the map: where it went down and was last seen.
#[derive(Clone, Copy, Debug)]
struct Held {
    origin: (i32, i32),
    last: (i32, i32),
    last_norm: [f32; 2],
    dragged: bool,
}

#[derive(Debug)]
struct Ui {
    /// The map was open at the last look.
    on_map: bool,
    /// Last client-space cursor position, used to ignore synthetic stationary moves.
    last_xy: Option<(i32, i32)>,
    lmb: Option<Held>,
    mmb: Option<Held>,
    /// Buttons held when the map opened: theirs until let go.
    swallow_lmb: bool,
    swallow_mmb: bool,
    swallow_rmb: bool,
    selected_at: Option<[f32; 2]>,
    pulses: Vec<Pulse>,
    pending_clicks: [u8; 5],
    selections: std::collections::VecDeque<[f32; 2]>,
    active_selection: Option<[f32; 2]>,
    wheel_remainder: i32,
    wheel_presses: std::collections::VecDeque<Press>,
}

impl Ui {
    const fn new() -> Self {
        Self {
            on_map: false,
            last_xy: None,
            lmb: None,
            mmb: None,
            swallow_lmb: false,
            swallow_mmb: false,
            swallow_rmb: false,
            selected_at: None,
            pulses: Vec::new(),
            pending_clicks: [0; 5],
            selections: std::collections::VecDeque::new(),
            active_selection: None,
            wheel_remainder: 0,
            wheel_presses: std::collections::VecDeque::new(),
        }
    }

    fn click(&mut self, press: Press, now: u64, discrete: bool) {
        if discrete {
            let count = &mut self.pending_clicks[press as usize];
            *count = count.saturating_add(1);
        } else {
            self.push(press, now);
        }
    }

    fn wheel(&mut self, delta: i32, now: u64, discrete: bool) {
        if discrete {
            let total = self.wheel_remainder + delta;
            self.wheel_remainder = total % 120;
            let steps = total / 120;
            if let Some(press) = wheel_press(steps) {
                let room = 512 - self.wheel_presses.len();
                self.wheel_presses.extend(std::iter::repeat_n(press, room.min(steps.unsigned_abs() as usize)));
            }
        } else if let Some(press) = wheel_press(delta) {
            self.push(press, now);
        }
    }

    fn start_pending(&mut self, now: u64) {
        if !self.pulses.iter().any(|p| p.press == Press::A)
            && let Some(norm) = self.selections.pop_front()
        {
            self.active_selection = Some(norm);
            self.push(Press::A, now);
        }
        for press in [Press::B, Press::X, Press::LeftShoulder, Press::RightShoulder] {
            let count = &mut self.pending_clicks[press as usize];
            if *count != 0 && !self.pulses.iter().any(|p| p.press == press) {
                *count -= 1;
                self.push(press, now);
            }
        }
        if !self.pulses.iter().any(|p| matches!(p.press, Press::LeftTrigger | Press::RightTrigger))
            && let Some(press) = self.wheel_presses.pop_front()
        {
            self.push(press, now);
        }
    }

    /// A button is held, or a click has not reached the title yet.
    fn busy(&self) -> bool {
        self.lmb.is_some()
            || self.mmb.is_some()
            || !self.pulses.is_empty()
            || !self.selections.is_empty()
            || self.pending_clicks != [0; 5]
    }

    /// Whether the pointer went at least `far_sq` (squared pixels) from where
    /// it was last noted.
    fn note_move_xy(&mut self, x: i32, y: i32, far_sq: i64) -> bool {
        match self.last_xy {
            None => {
                self.last_xy = Some((x, y));
                false
            }
            Some((lx, ly)) => {
                let dx = i64::from(x) - i64::from(lx);
                let dy = i64::from(y) - i64::from(ly);
                if dx * dx + dy * dy >= far_sq {
                    self.last_xy = Some((x, y));
                    true
                } else {
                    false
                }
            }
        }
    }

    fn push(&mut self, press: Press, now: u64) {
        self.pulses.retain(|p| p.press != press);
        self.pulses.push(Pulse {
            press,
            start_us: now,
            polls: 0,
        });
    }

    fn lose_focus(&mut self) {
        let on_map = self.on_map;
        *self = Self::new();
        self.on_map = on_map;
    }

    /// Follows the map opening and closing; true while it is open.
    /// A newly opened map starts without a mouse cursor: only fresh mouse
    /// movement on it shows one, so a pad-opened map never inherits a stale
    /// position from the last mouse session.
    fn sync(&mut self, on_map: bool) -> bool {
        if on_map != self.on_map {
            EDGE_POSITION.store(NO_EDGE, Ordering::Release);
            *self = Self::new();
            self.on_map = on_map;
            if on_map {
                CURSOR_ACTIVE.store(false, Ordering::Relaxed);
                TITLE_SHOWS_MARKER.store(false, Ordering::Relaxed);
            }
        }
        on_map
    }

    fn move_cursor(&mut self, norm: [f32; 2], owner: &AtomicBool) {
        if self.selected_at != Some(norm) {
            self.selected_at = None;
            owner.store(true, Ordering::Release);
        }
    }

    fn select(&mut self, norm: [f32; 2], preserve: bool, now: u64, discrete: bool) {
        if discrete && self.selections.len() >= u8::MAX as usize {
            return;
        }
        if preserve {
            self.selected_at = Some(norm);
        }
        if discrete {
            self.selections.push_back(norm);
        } else {
            self.push(Press::A, now);
        }
    }

    /// Lets go of the buttons a move's `wparam` no longer has down. Without
    /// mouse capture a button let go outside the window sends that window no
    /// `WM_*BUTTONUP`, so the next move back inside is the first word of it.
    fn drop_released(&mut self, wparam: usize) {
        const MK_LBUTTON: usize = 0x0001;
        const MK_RBUTTON: usize = 0x0002;
        const MK_MBUTTON: usize = 0x0010;
        if wparam & MK_LBUTTON == 0 {
            self.lmb = None;
            self.swallow_lmb = false;
        }
        if wparam & MK_RBUTTON == 0 {
            self.swallow_rmb = false;
        }
        if wparam & MK_MBUTTON == 0 {
            self.mmb = None;
            self.swallow_mmb = false;
        }
    }
    /// A move to `(x, y)`: the drag it makes, if any, from `prev_norm`.
    fn moved(&mut self, x: i32, y: i32, norm: [f32; 2]) -> Option<(i32, i32, [f32; 2])> {
        let mut out = None;
        for held in [self.lmb.as_mut(), self.mmb.as_mut()].into_iter().flatten() {
            let step = if held.dragged {
                Some((x - held.last.0, y - held.last.1, held.last_norm))
            } else {
                let (dx, dy) = (x - held.origin.0, y - held.origin.1);
                // Signed 16-bit client coordinates can be 65,535 pixels apart.
                let distance_sq = i64::from(dx).pow(2) + i64::from(dy).pow(2);
                (distance_sq >= MAP_DRAG_THRESHOLD_SQ).then(|| {
                    held.dragged = true;
                    (dx, dy, held.last_norm)
                })
            };
            if held.dragged {
                held.last = (x, y);
                held.last_norm = norm;
            }
            // Both buttons dragging: one of them moves the map.
            if out.is_none() {
                out = step;
            }
        }
        out
    }
}

fn map_client_to_picture_norm(x: i32, y: i32, w: i32, h: i32, pic: [f32; 4]) -> Option<[f32; 2]> {
    if w <= 0 || h <= 0 || pic[2] <= 0.0 || pic[3] <= 0.0 {
        return None;
    }
    let cx = x as f32 / w as f32;
    let cy = y as f32 / h as f32;
    Some([
        ((cx - pic[0]) / pic[2]).clamp(0.0, 1.0),
        ((cy - pic[1]) / pic[3]).clamp(0.0, 1.0),
    ])
}

fn client_norm(hwnd: HWND, x: i32, y: i32) -> Option<[f32; 2]> {
    let mut rect = RECT::default();
    // SAFETY: a plain query on a live window.
    if unsafe { wm::GetClientRect(hwnd, &mut rect) } == 0 {
        return None;
    }
    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    map_client_to_picture_norm(x, y, w, h, xiaohu_gpu::present_picture_rect_norm())
}

/// Capture this before routing a message or computing a gesture. A replacement
/// may already be active when the resulting input reaches the queue.
pub(crate) fn active_input_generation() -> Option<u64> {
    // Acquire pairs with discard_map_inputs' Release. Read the generation first
    // so a new generation can never be paired with the old activity timestamp.
    let generation = INPUT_GENERATION.load(Ordering::Acquire);
    is_map_active().then_some(generation)
}

// UI serializes both the pulse queue and its generation with discard_map_inputs.
fn active_ui(mut ui: MutexGuard<'static, Ui>, generation: u64) -> Option<MutexGuard<'static, Ui>> {
    if generation != INPUT_GENERATION.load(Ordering::Relaxed) {
        return None;
    }
    let active = is_map_active();
    if !active || ui.on_map {
        return ui.sync(active).then_some(ui);
    }

    // Query held buttons only on opening, outside UI. The owner or another
    // input thread may have changed the UI while the lock was released.
    drop(ui);
    // SAFETY: plain key state queries.
    let down = |vk: i32| unsafe {
        windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk) < 0
    };
    // As the window's messages name them, which these are to swallow.
    let (left, right) = crate::modules::gameinput::mouse::as_meant(
        (down(0x01), down(0x02)),
        crate::modules::gameinput::mouse::mouse_buttons_swapped(),
    );
    let middle = down(0x04);
    ui = lock(&UI);
    if generation != INPUT_GENERATION.load(Ordering::Relaxed) || !is_map_active() {
        return None;
    }
    if !ui.on_map {
        ui.sync(true);
        ui.swallow_lmb = left;
        ui.swallow_rmb = right;
        ui.swallow_mmb = middle;
    }
    Some(ui)
}

fn queue_map_input(generation: u64, enqueue: impl FnOnce(&mut Option<DragStep>)) {
    // UI (mouse only) precedes DRAG_STEP. Both producers commit under the same
    // lock as discard_map_inputs, so a late event cannot refill a drained queue.
    let mut drag = lock(&DRAG_STEP);
    if generation == INPUT_GENERATION.load(Ordering::Relaxed) {
        enqueue(&mut drag);
    }
}

fn accumulate_drag(step: &mut Option<DragStep>, dx: i32, dy: i32, prev_norm: [f32; 2], cur_norm: [f32; 2]) {
    match step.as_mut() {
        Some(s) => {
            s.cur_norm = cur_norm;
            s.dx_px = s.dx_px.saturating_add(dx);
            s.dy_px = s.dy_px.saturating_add(dy);
        }
        None => {
            *step = Some(DragStep {
                prev_norm,
                cur_norm,
                dx_px: dx,
                dy_px: dy,
            })
        }
    }
}

#[cfg(test)]
const TOUCHPAD_MAP_PX: f32 = 1280.0;

#[cfg(test)]
fn accumulate_touchpad_drag(slot: &mut Option<DragStep>, dnx: f32, dny: f32) {
    if !dnx.is_finite() || !dny.is_finite() || (dnx == 0.0 && dny == 0.0) {
        return;
    }
    let dx_px = (dnx * TOUCHPAD_MAP_PX).round() as i32;
    let dy_px = (dny * TOUCHPAD_MAP_PX).round() as i32;
    match slot.as_mut() {
        Some(s) => {
            s.cur_norm[0] = (s.cur_norm[0] + dnx).clamp(0.05, 0.95);
            s.cur_norm[1] = (s.cur_norm[1] + dny).clamp(0.15, 0.95);
            s.dx_px = s.dx_px.saturating_add(dx_px);
            s.dy_px = s.dy_px.saturating_add(dy_px);
        }
        None => {
            *slot = Some(DragStep {
                prev_norm: [0.5, 0.5],
                cur_norm: [(0.5 + dnx).clamp(0.05, 0.95), (0.5 + dny).clamp(0.15, 0.95)],
                dx_px,
                dy_px,
            });
        }
    }
}

#[cfg(test)]
fn center_touchpad_cursor() {
    CURSOR_ACTIVE.store(false, Ordering::Relaxed);
    CURSOR_NX.store(0.5_f32.to_bits(), Ordering::Relaxed);
    CURSOR_NY.store(0.5_f32.to_bits(), Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn on_touchpad_drag(generation: u64, dnx: f32, dny: f32) {
    if BASE.load(Ordering::Acquire) == 0 || !is_map_active() {
        return;
    }
    if !dnx.is_finite() || !dny.is_finite() || (dnx == 0.0 && dny == 0.0) {
        return;
    }
    queue_map_input(generation, |drag| {
        center_touchpad_cursor();
        accumulate_touchpad_drag(drag, dnx, dny);
    });
}

#[cfg(test)]
pub(crate) fn on_touchpad_zoom(generation: u64, delta: i32) {
    if BASE.load(Ordering::Acquire) == 0 || delta == 0 || !is_map_active() {
        return;
    }
    queue_map_input(generation, |_| {
        center_touchpad_cursor();
        if ZOOM_OK.load(Ordering::Relaxed) {
            WHEEL_DELTA.fetch_add(delta, Ordering::Relaxed);
        }
    });
}

/// The window's mouse messages (its thread). The title still gets them.
pub(crate) fn on_message(generation: u64, hwnd: HWND, message: u32, wparam: usize, lparam: isize) -> bool {
    if BASE.load(Ordering::Relaxed) == 0 {
        return false;
    }
    let (x, y) = ((lparam & 0xffff) as i16 as i32, ((lparam >> 16) & 0xffff) as i16 as i32);
    // GetClientRect and HUD queries must not run under UI.
    let norm_opt = match message {
        wm::WM_MOUSEMOVE | wm::WM_LBUTTONDOWN | wm::WM_MBUTTONDOWN => client_norm(hwnd, x, y),
        _ => None,
    };
    let invert_wheel = message == wm::WM_MOUSEWHEEL && *WHEEL_INVERT;
    let Some(mut ui) = active_ui(lock(&UI), generation) else {
        return false;
    };
    let now = now_us();
    match message {
        wm::WM_MOUSEMOVE => {
            ui.drop_released(wparam);
            let Some(norm) = norm_opt else {
                return false;
            };
            let already_active = CURSOR_ACTIVE.load(Ordering::Relaxed);
            let far_sq = if TITLE_SHOWS_MARKER.load(Ordering::Relaxed) {
                MAP_CURSOR_RETAKE_SQ
            } else {
                MAP_CURSOR_ACTIVATE_SQ
            };
            let moved_enough = ui.note_move_xy(x, y, far_sq);
            if !already_active && !moved_enough && ui.lmb.is_none() && ui.mmb.is_none() {
                return false;
            }
            TITLE_SHOWS_MARKER.store(false, Ordering::Relaxed);
            CURSOR_NX.store(norm[0].to_bits(), Ordering::Relaxed);
            CURSOR_NY.store(norm[1].to_bits(), Ordering::Relaxed);
            ui.move_cursor(norm, &CURSOR_ACTIVE);
            if let Some((dx, dy, prev_norm)) = ui.moved(x, y, norm)
                && (dx != 0 || dy != 0)
            {
                queue_map_input(generation, |drag| accumulate_drag(drag, dx, dy, prev_norm, norm));
            }
            true
        }
        wm::WM_LBUTTONDOWN | wm::WM_MBUTTONDOWN => {
            let norm = norm_opt.unwrap_or_else(pointer_norm);
            CURSOR_NX.store(norm[0].to_bits(), Ordering::Relaxed);
            CURSOR_NY.store(norm[1].to_bits(), Ordering::Relaxed);
            ui.selected_at = None;
            TITLE_SHOWS_MARKER.store(false, Ordering::Relaxed);
            CURSOR_ACTIVE.store(true, Ordering::Release);
            let held = Some(Held {
                origin: (x, y),
                last: (x, y),
                last_norm: norm,
                dragged: false,
            });
            if message == wm::WM_LBUTTONDOWN {
                if !ui.swallow_lmb {
                    ui.lmb = held;
                }
            } else if !ui.swallow_mmb {
                ui.mmb = held;
            }
            true
        }
        wm::WM_LBUTTONUP => {
            ui.swallow_lmb = false;
            if let Some(held) = ui.lmb.take()
                && !held.dragged
            {
                let norm = if *CLICK_EDGES {
                    client_norm(hwnd, x, y).unwrap_or_else(pointer_norm)
                } else {
                    pointer_norm()
                };
                ui.select(norm, *PRESERVE_SELECTION, now, *CLICK_EDGES);
            }
            true
        }
        wm::WM_MBUTTONUP => {
            ui.swallow_mmb = false;
            if let Some(held) = ui.mmb.take()
                && !held.dragged
            {
                ui.click(Press::X, now, *CLICK_EDGES);
            }
            true
        }
        wm::WM_RBUTTONDOWN => {
            if !ui.swallow_rmb {
                ui.click(Press::B, now, *CLICK_EDGES);
            }
            true
        }
        wm::WM_RBUTTONUP => {
            ui.swallow_rmb = false;
            true
        }
        wm::WM_XBUTTONDOWN => match (wparam >> 16) & 0xffff {
            1 => { ui.click(Press::LeftShoulder, now, *CLICK_EDGES); true }
            2 => { ui.click(Press::RightShoulder, now, *CLICK_EDGES); true }
            _ => false,
        },
        wm::WM_MOUSEWHEEL => {
            let delta = wheel_delta(wparam, invert_wheel);
            let wheel_only = *MODE == MapMouse::Wheel;
            if !wheel_only {
                ui.selected_at = None;
                TITLE_SHOWS_MARKER.store(false, Ordering::Relaxed);
                CURSOR_ACTIVE.store(true, Ordering::Release);
            }
            if ZOOM_OK.load(Ordering::Relaxed) && !wheel_only {
                queue_map_input(generation, |_| {
                    WHEEL_DELTA.fetch_add(delta, Ordering::Relaxed);
                });
            } else {
                // No zoom call, or no cursor to zoom around (wheel only): the
                // triggers zoom.
                ui.wheel(delta, now, *WHEEL_NOTCHES);
            }
            true
        }
        _ => false,
    }
}

pub(crate) fn on_pad_activity() {
    CURSOR_ACTIVE.store(false, Ordering::Relaxed);
    WHEEL_DELTA.store(0, Ordering::Relaxed);
    PAD_RESET_PENDING.store(true, Ordering::Release);
}

/// A `WM_MOUSEWHEEL`'s turn (its `wparam`'s high word: 120 a notch, up
/// positive), the other way round with `invert` (`XIAOHU_MAP_WHEEL_INVERT=1`).
fn wheel_delta(wparam: usize, invert: bool) -> i32 {
    let delta = i32::from(((wparam >> 16) & 0xffff) as i16);
    if invert { -delta } else { delta }
}

/// The trigger a wheel turn presses where the wheel zooms by presses (no zoom
/// call, or `XIAOHU_MAP_MOUSE=wheel`): the right one (in) up, the left one
/// (out) down; one press a message, however many notches it holds.
fn wheel_press(delta: i32) -> Option<Press> {
    match delta.signum() {
        1 => Some(Press::RightTrigger),
        -1 => Some(Press::LeftTrigger),
        _ => None,
    }
}

/// The window lost the focus: no button-up messages are coming.
pub(crate) fn on_focus_lost() {
    let mut ui = lock(&UI);
    ui.lose_focus();
    EDGE_POSITION.store(NO_EDGE, Ordering::Release);
    *lock(&DRAG_STEP) = None;
    WHEEL_DELTA.store(0, Ordering::Relaxed);
}

/// The map's share of one poll of the pad: the clicks' pulses.
pub(crate) fn pad() -> MapPad {
    if BASE.load(Ordering::Relaxed) == 0 {
        return MapPad::default();
    }
    let mut ui = lock(&UI);
    if PAD_RESET_PENDING.swap(false, Ordering::AcqRel) {
        let on_map = ui.on_map;
        *ui = Ui::new();
        ui.on_map = on_map;
        *lock(&DRAG_STEP) = None;
    }
    let generation = INPUT_GENERATION.load(Ordering::Relaxed);
    let Some(mut ui) = active_ui(ui, generation) else {
        return MapPad::default();
    };
    poll_map_pad(&mut ui, now_us(), &CURSOR_ACTIVE, &EDGE_POSITION)
}

fn poll_map_pad(ui: &mut Ui, now: u64, owner: &AtomicBool, position: &AtomicU64) -> MapPad {
    let previous = ui.active_selection;
    let pad = poll_pulses(ui, now, owner);
    if previous != ui.active_selection {
        let bits = ui.active_selection.map_or(NO_EDGE, |[x, y]| {
            u64::from(x.to_bits()) << 32 | u64::from(y.to_bits())
        });
        position.store(bits, Ordering::Release);
    }
    pad
}

fn poll_pulses(ui: &mut Ui, now: u64, owner: &AtomicBool) -> MapPad {
    let mut pad = MapPad::default();
    // Dispatch before expiration so a retrigger always has a released poll.
    if !ui.selections.is_empty() || ui.pending_clicks != [0; 5] || !ui.wheel_presses.is_empty() {
        ui.start_pending(now);
    }
    ui.pulses.retain(|p| {
        let age = now.saturating_sub(p.start_us);
        let held = age < PULSE_MAX_US && (age < PULSE_MIN_US || p.polls < PULSE_MIN_POLLS);
        if !held && p.press == Press::A {
            ui.active_selection = None;
        }
        if !held && p.press == Press::A && ui.selections.is_empty() && ui.selected_at.is_some() {
            // Keep the pointer over the marker through the A press, then let
            // the title control the selected marker until new pointer input.
            if p.polls > 0 {
                owner.store(false, Ordering::Release);
            } else {
                ui.selected_at = None;
            }
        }
        held
    });
    for p in &mut ui.pulses {
        p.polls += 1;
        match p.press {
            Press::A => pad.a = true,
            Press::B => pad.b = true,
            Press::X => pad.x = true,
            Press::LeftShoulder => pad.left_shoulder = true,
            Press::RightShoulder => pad.right_shoulder = true,
            Press::LeftTrigger => pad.left_trigger = true,
            Press::RightTrigger => pad.right_trigger = true,
        }
    }
    pad
}

/// Places the map hooks when the image is build 1.0.2.1.
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet. Every
/// hook's prologue is checked inside the image first, so another build
/// gets no hook.
pub unsafe fn install(base: usize) {
    if !*ON {
        return;
    }
    LazyLock::force(&CLICK_EDGES);
    LazyLock::force(&WHEEL_NOTCHES);
    LazyLock::force(&PRESERVE_SELECTION);
    LazyLock::force(&FOCUS_HANDOVER);
    if !bytes_match(base, MAP_UPDATE_ENTRY, &MAP_UPDATE_PROLOGUE)
        || !bytes_match(base, MAP_BIND_INPUT, &MAP_BIND_PROLOGUE)
        || !bytes_match(base, MAP_DTOR_ENTRY, &MAP_DTOR_PROLOGUE)
    {
        tracing::info!("mouse and keyboard: not build 1.0.2.1's map: no mouse on the map");
        return;
    }
    BASE.store(base, Ordering::Release);
    // SAFETY: the caller's promise; `hook_entry` checks the prologue.
    if let Err(e) = unsafe { callhook::hook_entry(base + MAP_UPDATE_ENTRY, &MAP_UPDATE_PROLOGUE, map_update_entered) } {
        BASE.store(0, Ordering::Release);
        tracing::warn!(error = %e, "mouse and keyboard: no mouse on the map (its update differs)");
        return;
    }
    // SAFETY: as above, each checked.
    unsafe {
        if let Err(e) = callhook::hook_entry(base + MAP_BIND_INPUT, &MAP_BIND_PROLOGUE, map_bind_entered) {
            tracing::warn!(error = %e, "mouse and keyboard: map bind hook not placed");
        }
        if bytes_match(base, MAP_UNBIND_INPUT, &MAP_UNBIND_CHECK)
            && let Err(e) = callhook::hook_entry(base + MAP_UNBIND_INPUT, &MAP_UNBIND_PROLOGUE, map_unbind_or_dtor_entered)
        {
            tracing::warn!(error = %e, "mouse and keyboard: map unbind hook not placed");
        }
        if let Err(e) = callhook::hook_entry(base + MAP_DTOR_ENTRY, &MAP_DTOR_PROLOGUE, map_unbind_or_dtor_entered) {
            tracing::warn!(error = %e, "mouse and keyboard: map destructor hook not placed");
        }
    }
    if !bytes_match(base, MAP_ADD_TARGET_DELTA, &MAP_ADD_TARGET_DELTA_PROLOGUE) {
        tracing::warn!("mouse and keyboard: the map's pan call differs: clicks only, no cursor, drag or wheel zoom");
        return;
    }
    let stub = match callhook::after_stub(map_cam_returned) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!(error = %e, "mouse and keyboard: map cursor, drag and zoom off (after_stub failed)");
            return;
        }
    };
    MAP_CAM_AFTER.store(stub, Ordering::Relaxed);
    // SAFETY: the caller's promise; `redirect_call` checks the call's target.
    if let Err(e) = unsafe { callhook::redirect_call(base + MAP_GET_CAM_SITE, base + MAP_GET_CAM_TARGET, map_get_cam_before) } {
        tracing::warn!(error = %e, "mouse and keyboard: map cursor, drag and zoom off (call site differs)");
        return;
    }
    let zoom_ok = bytes_match(base, MAP_ZOOM_STEP_PIVOT, &MAP_ZOOM_STEP_PIVOT_PROLOGUE);
    ZOOM_OK.store(zoom_ok, Ordering::Release);
    let raycast_ok = bytes_match(base, MAP_SCREEN_NORM_TO_WORLD, &MAP_SCREEN_NORM_TO_WORLD_PROLOGUE);
    RAYCAST_OK.store(raycast_ok, Ordering::Release);
    let helpers_ok = bytes_match(base, MAP_SET_INTERIOR_MODE, &MAP_SET_INTERIOR_MODE_PROLOGUE)
        && bytes_match(base, MAP_ON_DRAG_POST, &MAP_ON_DRAG_POST_PROLOGUE)
        && bytes_match(base, MAP_SET_CURSOR_NORM, &MAP_SET_CURSOR_NORM_PROLOGUE)
        && bytes_match(base, MAP_INIT_CURSOR, &MAP_INIT_CURSOR_PROLOGUE)
        && bytes_match(base, MAP_SET_CURSOR_ACTIVE, &MAP_SET_CURSOR_ACTIVE_PROLOGUE)
        && bytes_match(base, MAP_MARK_PANNED, &MAP_MARK_PANNED_PROLOGUE)
        && bytes_match(base, MAP_MGR_RESET_IDLE, &MAP_MGR_RESET_IDLE_PROLOGUE);
    HELPERS_OK.store(helpers_ok, Ordering::Release);
    let cursor_kept = helpers_ok
        // SAFETY: the caller's promise; `redirect_call` checks the call's target.
        && match unsafe {
            callhook::redirect_call(base + MAP_CENTER_CURSOR_SITE, base + MAP_SET_CURSOR_NORM, map_center_cursor_before)
        } {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(error = %e, "mouse and keyboard: map cursor centring hook not placed");
                false
            }
        };
    if helpers_ok {
        // SAFETY: the caller's promise.
        unsafe { install_ring_place(base) };
    }
    tracing::info!(
        at = format_args!("{:#x}", PREFERRED + MAP_GET_CAM_SITE),
        zoom_ok,
        raycast_ok,
        helpers_ok,
        cursor_kept,
        drag_sens = *DRAG_SENS,
        "mouse and keyboard: map mouse hooks installed (click = A, drag pans, wheel zooms, right click = B)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        pub(super) static MAP_CLOCK_US: Cell<Option<u64>> = const { Cell::new(None) };
        pub(super) static ON_CLOCK_READ: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
        pub(super) static ON_TITLE_READ: Cell<fn()> = const { Cell::new(|| {}) };
        static TITLE_READS: Cell<usize> = const { Cell::new(0) };
    }

    #[repr(align(16))]
    struct Camera([u8; 0x47c]);

    fn visible_camera() -> Camera {
        let mut camera = Camera([0; 0x47c]);
        camera.0[..8].copy_from_slice(&0x10000_u64.to_ne_bytes());
        camera.0[0x153] = 1;
        camera.0[0x155] = 1;
        camera.0[0x1c0..0x1c8].copy_from_slice(&0x20000_u64.to_ne_bytes());
        camera
    }

    // Run the real hooks with live, aligned storage for every title field they read.
    fn with_bound_map(test: impl FnOnce(&[u64; 10], &mut Regs, u64)) {
        let _guard = crate::modules::gameinput::mouse::test_lock();
        // The F10 gate is shared with the settings tests. Take input first.
        let _settings = crate::settings::test_globals();
        let mut camera = visible_camera();
        camera.0[0x450] = 1; // still opening: no cursor or drag inputs applied
        let holder = [0_u64, 0, camera.0.as_ptr() as u64];
        let mut handler = [0_u64; 10];
        handler[0] = (PREFERRED + MAP_INPUT_HANDLER_VTABLE) as u64;
        handler[0x30 / 8] = holder.as_ptr() as u64;
        handler[0x38 / 8] = 1 << 32; // active byte at +0x3c
        handler[0x48 / 8] = 0x30000;
        // SAFETY: Regs contains only integers, for which zero is valid.
        let mut regs: Regs = unsafe { std::mem::zeroed() };
        regs.rcx = handler.as_ptr() as u64;

        struct Reset {
            zoom_ok: bool,
            inputs: (Option<DragStep>, i32),
        }
        impl Drop for Reset {
            fn drop(&mut self) {
                forget_map();
                ZOOM_OK.store(self.zoom_ok, Ordering::Relaxed);
                *lock(&DRAG_STEP) = self.inputs.0;
                WHEEL_DELTA.store(self.inputs.1, Ordering::Relaxed);
                BASE.store(0, Ordering::Relaxed);
                MAP_CAM_AFTER.store(0, Ordering::Relaxed);
                MAP_CAM_CALLS.with(|calls| calls.borrow_mut().clear());
                MAP_CLOCK_US.set(None);
                ON_TITLE_READ.set(|| {});
            }
        }
        let _reset = Reset {
            zoom_ok: ZOOM_OK.swap(true, Ordering::Relaxed),
            inputs: take_map_inputs(),
        };
        MAP_CLOCK_US.set(Some(10));
        BASE.store(PREFERRED, Ordering::Relaxed);
        MAP_CAM_AFTER.store(456, Ordering::Relaxed);
        // SAFETY: the handler, holder and camera above outlive the hook and test.
        unsafe { map_update_entered(&mut regs) };
        test(&handler, &mut regs, camera.0.as_ptr() as u64);
    }

    /// # Safety
    /// The fixture keeps the current handler and any non-null camera alive.
    unsafe fn getter_returns(regs: &mut Regs, cam: u64) {
        regs.ret = 123;
        // SAFETY: the saved registers and return slot belong to this simulated call.
        unsafe { map_get_cam_before(regs) };
        assert_eq!(regs.ret, 456);
        // SAFETY: the caller keeps the fixture live, and ret is writable.
        unsafe { map_cam_returned(cam, &mut regs.ret) };
        assert_eq!(regs.ret, 123);
    }

    fn count_title_reads() {
        TITLE_READS.set(0);
        ON_TITLE_READ.set(|| TITLE_READS.set(TITLE_READS.get() + 1));
    }

    fn current_generation() -> u64 {
        active_input_generation().expect("fixture has an active map")
    }

    #[test]
    fn lost_binding_cannot_cancel_the_next_cameras_pan() {
        with_bound_map(|handler, regs, cam| {
            let mut owner = *handler;
            regs.rcx = owner.as_ptr() as u64;
            // SAFETY: the owner shares the fixture's live holder.
            unsafe { map_update_entered(regs) };
            let mut next = *handler;
            on_touchpad_zoom(current_generation(), 120);
            // SAFETY: the fixture camera is visible but still opening.
            unsafe { getter_returns(regs, cam) };
            assert_eq!(WHEEL_DELTA.load(Ordering::Relaxed), 120);
            owner[0x48 / 8] = 0;
            regs.rcx = owner.as_ptr() as u64;
            // SAFETY: the unbound handler is live and returns no camera.
            unsafe {
                map_update_entered(regs);
                getter_returns(regs, 0);
            }
            assert!(!is_map_active());

            let mut ready = ready_interior_camera();
            let camera = ready.0.as_mut_ptr() as u64;
            next[0x30 / 8] = 0;
            regs.rcx = next.as_ptr() as u64;
            // SAFETY: the new handler and writable camera cover both pan fields.
            unsafe {
                map_update_entered(regs);
                getter_returns(regs, camera);
            }
            assert!(is_map_active());
            assert_eq!((ready.0[0x350], ready.0[0x478]), (1, 2));
            on_touchpad_zoom(current_generation(), 120);
            // SAFETY: the same interior camera is live for the new owner's zoom.
            unsafe {
                map_update_entered(regs);
                getter_returns(regs, camera);
            }
            assert_eq!((ready.0[0x350], ready.0[0x478]), (0, 0));
        });
    }

    #[test]
    fn lost_binding_discards_drag_even_with_a_non_null_getter() {
        with_bound_map(|handler, regs, cam| {
            let mut owner = *handler;
            regs.rcx = owner.as_ptr() as u64;
            // SAFETY: the owner shares the fixture's live holder.
            unsafe { map_update_entered(regs) };
            on_touchpad_drag(current_generation(), 0.25, 0.0);
            assert!(lock(&DRAG_STEP).is_some());
            owner[0x48 / 8] = 0;
            regs.rcx = owner.as_ptr() as u64;
            // SAFETY: the original handler and camera are still live.
            unsafe {
                map_update_entered(regs);
                getter_returns(regs, cam);
            }
            assert_eq!(take_map_inputs(), (None, 0));
        });
    }

    #[test]
    fn replacement_between_touchpad_decision_and_callbacks_rejects_both_deltas() {
        with_bound_map(|handler, regs, _| {
            let generation = current_generation();
            let gesture = || {
                on_touchpad_drag(generation, 0.25, 0.0);
                on_touchpad_zoom(generation, 120);
            };
            gesture();
            let (drag, zoom) = take_map_inputs();
            assert_eq!(drag.expect("live pan").dx_px, 320);
            assert_eq!(zoom, 120);

            // Same decision, but the title replaces the handler before dispatch.
            let next = *handler;
            regs.rcx = next.as_ptr() as u64;
            // SAFETY: the replacement shares the fixture's live holder.
            unsafe { map_update_entered(regs) };
            assert!(is_map_active());
            gesture();
            assert_eq!(take_map_inputs(), (None, 0));
        });
    }

    // The mouse mode and wheel direction are cached for the process lifetime.
    fn with_wheel_map(test: impl FnOnce(&[u64; 10], &mut Regs, u64)) {
        if std::env::var_os("XIAOHU_TEST_MAP_WHEEL").is_some() {
            with_bound_map(test);
            return;
        }
        let current = std::thread::current();
        let name = current.name().expect("named libtest thread");
        for mode in ["full", "wheel"] {
            let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
                .args(["--exact", name])
                .env("XIAOHU_TEST_MAP_WHEEL", "1")
                .env("XIAOHU_CONTROLS", "mnk")
                .env("XIAOHU_MAP_MOUSE", mode)
                .env("XIAOHU_MAP_WHEEL_INVERT", "0")
                .output()
                .expect("run the wheel test in isolation");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("test result: ok. 1 passed"),
                "{mode}: {stdout} {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    fn wheel_up(generation: u64) -> bool {
        on_message(generation, std::ptr::null_mut(), wm::WM_MOUSEWHEEL, 120 << 16, 0)
    }

    #[test]
    fn replacement_between_mouse_routing_and_dispatch_rejects_old_wheel() {
        with_wheel_map(|handler, regs, _| {
            let generation = current_generation();
            let next = *handler;
            regs.rcx = next.as_ptr() as u64;
            // SAFETY: the replacement shares the fixture's live holder.
            unsafe { map_update_entered(regs) };
            assert!(is_map_active());
            assert!(!wheel_up(generation));
            assert_eq!(take_map_inputs(), (None, 0));
            assert!(!pad().right_trigger);
            assert!(wheel_up(current_generation()));
            if wheel_only() {
                assert!(pad().right_trigger);
            } else {
                assert_eq!(take_map_inputs(), (None, 120));
            }
        });
    }

    #[test]
    fn replacement_without_inactive_poll_discards_only_departing_wheel_pulses() {
        with_wheel_map(|handler, regs, _| {
            ZOOM_OK.store(wheel_only(), Ordering::Relaxed);
            let original = current_generation();
            assert!(wheel_up(original));
            assert!(pad().right_trigger);
            let mut next = *handler;
            next[0x48 / 8] = 0;
            regs.rcx = next.as_ptr() as u64;
            // SAFETY: the unrelated, unbound handler is live.
            unsafe { map_update_entered(regs) };
            assert!(pad().right_trigger, "foreign update cancelled a live pulse");
            next[0x48 / 8] = 0x30000;
            regs.rcx = next.as_ptr() as u64;
            // SAFETY: the replacement shares the fixture's live holder.
            unsafe { map_update_entered(regs) };
            assert!(is_map_active());
            assert!(!pad().right_trigger, "replacement inherited a pulse");
            assert!(wheel_up(current_generation()));
            assert!(!wheel_up(original));
            assert!(pad().right_trigger, "late input cancelled the replacement's pulse");

            // SAFETY: the same live handler unbinds and binds again between polls.
            unsafe {
                map_unbind_or_dtor_entered(regs);
                map_bind_entered(regs);
            }
            assert!(is_map_active());
            assert!(!pad().right_trigger, "rebind inherited a pulse");
        });
    }

    #[test]
    fn replacement_rejects_zoom_already_in_flight_for_the_old_owner() {
        with_bound_map(|handler, regs, _| {
            use std::sync::mpsc::channel;
            use std::time::Duration;
            let (read, observed) = channel();
            let (resume, replaced) = channel();
            let timeout = Duration::from_secs(5);
            let input = std::thread::spawn(move || {
                MAP_CLOCK_US.set(Some(10));
                // Pause after is_map_active has loaded the old publication.
                ON_CLOCK_READ.set(Some(Box::new(move || {
                    read.send(()).expect("signal the map thread");
                    replaced.recv_timeout(timeout).expect("replacement completed");
                })));
                on_touchpad_zoom(current_generation(), 120);
            });
            observed.recv_timeout(timeout).expect("input observed the original map");
            let next = *handler;
            regs.rcx = next.as_ptr() as u64;
            // SAFETY: the replacement shares the fixture's live holder.
            unsafe { map_update_entered(regs) };
            assert!(is_map_active());
            on_touchpad_zoom(current_generation(), 240);
            resume.send(()).expect("resume the original zoom");
            input.join().expect("input thread completed");
            assert_eq!(take_map_inputs(), (None, 240));
        });
    }

    #[test]
    fn input_thread_reads_published_activity_without_reading_the_title() {
        with_bound_map(|_, regs, _| {
            count_title_reads();
            // SAFETY: the fixture owns the live handler, holder and visible camera.
            unsafe { map_update_entered(regs) };
            assert_eq!(TITLE_READS.get(), 4, "binding, activity, holder and visibility");
            std::thread::spawn(|| {
                MAP_CLOCK_US.set(Some(10));
                count_title_reads();
                assert!(is_map_active());
                assert_eq!(TITLE_READS.get(), 0);
            })
            .join()
            .expect("input thread observes only published activity");
        });
    }

    #[test]
    fn polling_during_republication_never_revives_expired_activity() {
        with_bound_map(|_, _, _| {
            MAP_CLOCK_US.set(Some(0));
            publish_map_activity(true);
            assert!(is_map_active(), "zero clock must not encode inactivity");
            MAP_CLOCK_US.set(Some(250_002));
            assert!(!is_map_active());

            let start = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                let writer = scope.spawn(|| {
                    MAP_CLOCK_US.set(Some(1));
                    start.wait();
                    for _ in 0..10_000 {
                        publish_map_activity(false);
                        publish_map_activity(true);
                    }
                    publish_map_activity(false);
                    MAP_CLOCK_US.set(Some(250_002));
                    publish_map_activity(true);
                });
                start.wait();
                // Only the very last publication is fresh at the reader's clock.
                let mut seen_fresh = false;
                for _ in 0..10_000 {
                    let active = is_map_active();
                    assert!(!seen_fresh || active, "a later poll went backwards");
                    seen_fresh = active;
                }
                writer.join().expect("map publisher completed");
                assert!(is_map_active());
                publish_map_activity(false);
                assert!(!is_map_active());
            });
        });
    }

    #[test]
    fn empty_holder_keeps_the_same_handlers_drag_until_the_getter_returns() {
        with_bound_map(|handler, regs, cam| {
            let mut empty = *handler;
            empty[0x30 / 8] = 0;
            regs.rcx = empty.as_ptr() as u64;
            // SAFETY: empty and the fixture's camera live through both updates.
            unsafe {
                map_update_entered(regs);
                getter_returns(regs, cam);
            }
            assert!(is_map_active());
            let generation = current_generation();
            on_touchpad_drag(generation, 0.25, 0.0);
            on_touchpad_zoom(generation, 120);
            MAP_CLOCK_US.set(Some(20));
            // SAFETY: this is the same live handler with no holder.
            unsafe { map_update_entered(regs) };
            std::thread::spawn(|| {
                MAP_CLOCK_US.set(Some(20));
                let mut ui = Ui::new();
                ui.on_map = true;
                ui.lmb = Some(Held { origin: (0, 0), last: (5, 0), last_norm: [0.5, 0.5], dragged: true });
                assert!(ui.sync(is_map_active()), "poll between update and getter lost the map");
                assert_eq!(ui.moved(6, 0, [0.6, 0.5]), Some((1, 0, [0.5, 0.5])));
            })
            .join()
            .expect("held drag survives the input poll");
            assert_eq!(PUBLISHED_ACTIVE_US.load(Ordering::Relaxed), 10, "entry renewed activity");
            // SAFETY: the second getter returns the same live camera.
            unsafe { getter_returns(regs, cam) };
            let (drag, wheel) = take_map_inputs();
            assert_eq!(drag.expect("opening drag retained").dx_px, 320);
            assert_eq!(wheel, 120);
            MAP_CLOCK_US.set(Some(250_020));
            assert!(is_map_active(), "the second getter refreshed activity");
            // SAFETY: the handler is still live and the null result needs no storage.
            unsafe {
                map_update_entered(regs);
                getter_returns(regs, 0);
            }
            assert!(!is_map_active());
        });
    }

    #[test]
    fn update_with_a_replacement_handler_drops_the_previous_camera() {
        with_bound_map(|handler, regs, cam| {
            MAP_CLOCK_US.set(Some(250_011));
            assert!(!is_map_active(), "the entry observation must have expired");
            // SAFETY: the fixture's camera and original handler are live.
            unsafe { getter_returns(regs, cam) };
            assert!(is_map_active());
            let generation = current_generation();
            on_touchpad_drag(generation, 0.25, 0.0);
            on_touchpad_zoom(generation, 120);
            let mut replacement = *handler;
            replacement[0x30 / 8] = 0;
            regs.rcx = replacement.as_ptr() as u64;
            // SAFETY: the replacement is a live bound handler with no camera holder.
            unsafe { map_update_entered(regs) };
            assert!(!is_map_active(), "replacement inherited the previous camera");
            assert_eq!(take_map_inputs(), (None, 0));
        });
    }

    #[test]
    fn switching_handlers_clears_active_cursor_ownership() {
        with_bound_map(|handler, regs, _cam| {
            let gen_a = current_generation();
            assert!(on_message(gen_a, std::ptr::null_mut(), wm::WM_LBUTTONDOWN, 1, 0));
            assert!(CURSOR_ACTIVE.load(Ordering::Relaxed));
            EDGE_POSITION.store(1, Ordering::Release);

            let replacement_b = *handler;
            regs.rcx = replacement_b.as_ptr() as u64;
            // SAFETY: replacement_b is a live bound handler sharing the fixture's holder.
            unsafe { map_update_entered(regs) };
            assert_eq!(
                LIVE_MAP_HANDLER.load(Ordering::Relaxed),
                replacement_b.as_ptr() as usize
            );
            assert!(is_map_active());
            assert!(
                !CURSOR_ACTIVE.load(Ordering::Relaxed),
                "replacement handler inherited active cursor"
            );
            assert_eq!(
                EDGE_POSITION.load(Ordering::Acquire),
                NO_EDGE,
                "replacement handler inherited old edge position"
            );
            assert!(!on_message(gen_a, std::ptr::null_mut(), wm::WM_LBUTTONDOWN, 1, 0));
            assert!(!CURSOR_ACTIVE.load(Ordering::Relaxed));

            let gen_b = current_generation();
            assert!(on_message(gen_b, std::ptr::null_mut(), wm::WM_LBUTTONDOWN, 1, 0));
            assert!(CURSOR_ACTIVE.load(Ordering::Relaxed));
            EDGE_POSITION.store(2, Ordering::Release);

            let replacement_c = *handler;
            regs.rcx = replacement_c.as_ptr() as u64;
            // SAFETY: replacement_c is a live bound handler entering bind hook.
            unsafe { map_bind_entered(regs) };
            assert_eq!(
                LIVE_MAP_HANDLER.load(Ordering::Relaxed),
                replacement_c.as_ptr() as usize
            );
            assert!(
                !CURSOR_ACTIVE.load(Ordering::Relaxed),
                "bind replacement inherited active cursor"
            );
            assert_eq!(
                EDGE_POSITION.load(Ordering::Acquire),
                NO_EDGE,
                "bind replacement inherited old edge position"
            );
        });
    }

    #[test]
    fn map_activity_expires_and_is_cleared_on_unbind() {
        with_bound_map(|_, regs, _| {
            MAP_CLOCK_US.set(Some(250_010));
            assert!(is_map_active());
            MAP_CLOCK_US.set(Some(250_011));
            assert!(!is_map_active());
            // SAFETY: the update runs while the fixture's handler is live.
            unsafe { map_update_entered(regs) };
            assert!(is_map_active());
            let generation = current_generation();
            on_touchpad_drag(generation, 0.25, 0.0);
            on_touchpad_zoom(generation, 120);
            // SAFETY: the same live handler now enters unbind.
            unsafe { map_unbind_or_dtor_entered(regs) };
            assert!(!is_map_active());
            assert_eq!(take_map_inputs(), (None, 0));
            assert_eq!(LIVE_MAP_HANDLER.load(Ordering::Relaxed), 0);
            assert_eq!(PUBLISHED_ACTIVE_US.load(Ordering::Relaxed), 0);
        });
    }

    #[test]
    fn one_long_frame_does_not_close_the_map() {
        use crate::long_frame::tests::{FRAME, with_frames};
        with_bound_map(|_, regs, _| {
            with_frames(100, || {
                MAP_CLOCK_US.set(Some(10));
                publish_map_activity(true);
                // 400 ms on, two frames that were under way have gone out.
                MAP_CLOCK_US.set(Some(400_010));
                FRAME.set(Some(102));
                assert!(is_map_active());
                // The title goes on without its map.
                FRAME.set(Some(104));
                assert!(!is_map_active());
                // Frames alone say nothing: at 200 fps they are soon there.
                MAP_CLOCK_US.set(Some(250_010));
                assert!(is_map_active());
                // Not for ever, and not once the title has closed it.
                FRAME.set(Some(100));
                MAP_CLOCK_US.set(Some(5_000_011));
                assert!(!is_map_active());
                MAP_CLOCK_US.set(Some(400_010));
                assert!(is_map_active());
                // SAFETY: the fixture's live handler enters unbind.
                unsafe { map_unbind_or_dtor_entered(regs) };
                assert!(!is_map_active());
            });
        });
    }

    #[test]
    fn late_getter_cannot_reactivate_a_replaced_handler() {
        with_bound_map(|handler, regs, cam| {
            regs.ret = 123;
            // SAFETY: the live original handler starts its getter.
            unsafe { map_get_cam_before(regs) };
            let mut replacement = *handler;
            replacement[0x30 / 8] = 0;
            regs.rcx = replacement.as_ptr() as u64;
            // SAFETY: both handlers and the original camera are still alive.
            unsafe { map_bind_entered(regs) };
            assert!(!is_map_active());
            count_title_reads();
            // SAFETY: the old call's camera and return slot are valid.
            unsafe { map_cam_returned(cam, &mut regs.ret) };
            assert_eq!(regs.ret, 123);
            assert_eq!(TITLE_READS.get(), 0);
            assert!(!is_map_active());
        });
    }

    #[test]
    fn unbound_update_cannot_borrow_or_forget_another_handlers_map() {
        with_bound_map(|handler, regs, cam| {
            let generation = current_generation();
            on_touchpad_drag(generation, 0.25, 0.0);
            on_touchpad_zoom(generation, 120);
            let owner = regs.rcx;
            let mut unbound = *handler;
            unbound[0x48 / 8] = 0;
            regs.rcx = unbound.as_ptr() as u64;
            MAP_CLOCK_US.set(Some(20));
            // SAFETY: both handlers and the camera remain live throughout.
            unsafe { map_update_entered(regs) };
            assert!(is_map_active(), "an unrelated update closed the map");
            assert_eq!(LIVE_MAP_HANDLER.load(Ordering::Relaxed), owner as usize);
            count_title_reads();
            // SAFETY: the unbound handler's getter returns a valid decoy camera.
            unsafe { getter_returns(regs, cam) };
            assert_eq!(TITLE_READS.get(), 0, "foreign getter followed the live handler");
            assert!(is_map_active());
            assert_eq!(PUBLISHED_ACTIVE_US.load(Ordering::Relaxed), 10, "foreign getter renewed activity");
            // SAFETY: the same unbound handler now returns no camera.
            unsafe {
                map_update_entered(regs);
                getter_returns(regs, 0);
            }
            assert!(is_map_active(), "a foreign null result closed the live map");
            let (drag, wheel) = take_map_inputs();
            assert_eq!(drag.expect("foreign getter discarded the owner's drag").dx_px, 320);
            assert_eq!(wheel, 120);
            CURSOR_ACTIVE.store(true, Ordering::Relaxed);
            regs.rcx = owner;
            // SAFETY: unbind runs before the fixture releases the original handler.
            unsafe { map_unbind_or_dtor_entered(regs) };
            assert_eq!(LIVE_MAP_HANDLER.load(Ordering::Relaxed), 0);
            assert!(!CURSOR_ACTIVE.load(Ordering::Relaxed));
            assert!(!is_map_active());
        });
    }

    fn ready_interior_camera() -> Camera {
        let mut ready = visible_camera();
        ready.0[0x3cc] = 1; // interior: zoom in cancels pan without calling the title
        ready.0[0x350] = 1;
        ready.0[0x478] = 2;
        ready
    }

    #[test]
    fn a_pan_is_taken_up_once_and_not_during_a_click() {
        let seen = AtomicU32::new(0);
        assert!(!focus_pan_began(&seen, 0, false));
        assert!(!focus_pan_began(&seen, 7, true), "a click is on its way");
        assert!(focus_pan_began(&seen, 7, false), "taken up right after it");
        assert!(!focus_pan_began(&seen, 7, false), "the same pan");
        assert!(focus_pan_began(&seen, 8, false), "on to another marker");
        assert!(!focus_pan_began(&seen, 0, true), "over");
        assert!(focus_pan_began(&seen, 8, false), "the same marker again");
    }

    /// The title eases the map to a marker: it must find its own cursor in the
    /// middle, not one held at a resting mouse. Without the handover the
    /// marker's description closes as the pan ends.
    #[test]
    fn the_titles_pan_to_a_marker_gets_its_cursor_back() {
        with_bound_map(|_, regs, _| {
            let mut ready = ready_interior_camera();
            ready.0[0x350] = 0;
            ready.0[0x478] = 0;
            let camera = ready.0.as_mut_ptr() as u64;
            let frame = |pan: u8, regs: &mut Regs| {
                // SAFETY: `ready` outlives the closure; both fields are inside it.
                unsafe {
                    ((camera + 0x350) as *mut u8).write(u8::from(pan != 0));
                    ((camera + 0x478) as *mut u8).write(pan);
                    map_update_entered(regs);
                    getter_returns(regs, camera);
                }
            };
            CURSOR_ACTIVE.store(true, Ordering::Relaxed);
            frame(0, regs);
            assert!(CURSOR_ACTIVE.load(Ordering::Relaxed), "no pan: the mouse keeps it");
            frame(7, regs);
            assert!(!CURSOR_ACTIVE.load(Ordering::Relaxed), "the title's marker, its cursor");
            assert!(TITLE_SHOWS_MARKER.load(Ordering::Relaxed));
            // The mouse moves during the same pan: it has the cursor and keeps it.
            CURSOR_ACTIVE.store(true, Ordering::Relaxed);
            frame(7, regs);
            assert!(CURSOR_ACTIVE.load(Ordering::Relaxed));
            frame(0, regs);
            frame(7, regs);
            assert!(!CURSOR_ACTIVE.load(Ordering::Relaxed), "a new pan");
        });
    }

    fn queue_left_click(generation: u64) {
        // Clear any opening `swallow_lmb` from a physically held host LMB before the click.
        assert!(on_message(generation, std::ptr::null_mut(), wm::WM_LBUTTONUP, 0, 0));
        assert!(on_message(generation, std::ptr::null_mut(), wm::WM_LBUTTONDOWN, 1, 0));
        assert!(on_message(generation, std::ptr::null_mut(), wm::WM_LBUTTONUP, 0, 0));
    }

    /// # Safety
    /// `same` remains live, aligned, and pinned until the getter call returns.
    unsafe fn start_empty_holder_getter(same: &mut [u64; 10], regs: &mut Regs, ret: u64) -> u64 {
        same[0x30 / 8] = 0;
        same[0x48 / 8] = 0x30000;
        regs.rcx = same.as_ptr() as u64;
        // SAFETY: `same` is live and points to an empty camera holder.
        unsafe { map_update_entered(regs) };
        regs.ret = ret;
        // SAFETY: `regs` models a live getter call with a writable return slot.
        unsafe { map_get_cam_before(regs) };
        assert_eq!(regs.ret, 456);
        regs.ret
    }

    /// # Safety
    /// `same` and `holder` (and any camera inside `holder`) stay live across the rebind.
    unsafe fn rebind_same_address(
        same: &mut [u64; 10],
        regs: &mut Regs,
        holder: &[u64; 3],
        clock_us: u64,
    ) {
        same[0x48 / 8] = 0;
        regs.rcx = same.as_ptr() as u64;
        // SAFETY: `same` is live as its binding ends.
        unsafe { map_unbind_or_dtor_entered(regs) };
        same[0x30 / 8] = holder.as_ptr() as u64;
        same[0x48 / 8] = 0x30000;
        MAP_CLOCK_US.set(Some(clock_us));
        // SAFETY: `same` and `holder` are live as the same address rebinds.
        unsafe { map_bind_entered(regs) };
    }

    #[test]
    fn same_address_rebind_old_null_getter_preserves_new_pulses() {
        with_wheel_map(|handler, regs, _| {
            let mut same = *handler;
            // SAFETY: `same` stays live and pinned throughout the test.
            let mut old_slot = unsafe { start_empty_holder_getter(&mut same, regs, 123) };

            let visible = visible_camera();
            let visible_holder = [0_u64, 0, visible.0.as_ptr() as u64];
            // SAFETY: `same`, `visible_holder`, and `visible` stay live across rebind.
            unsafe { rebind_same_address(&mut same, regs, &visible_holder, 20) };
            assert!(is_map_active());

            std::thread::spawn(|| {
                MAP_CLOCK_US.set(Some(25));
                let generation = current_generation();
                queue_left_click(generation);
                if wheel_only() {
                    assert!(wheel_up(generation));
                }
            })
            .join()
            .expect("second thread queued fresh map pulses");

            count_title_reads();
            // SAFETY: `old_slot` is writable and matches the stale getter call.
            unsafe { map_cam_returned(0, &mut old_slot) };
            assert_eq!(old_slot, 123);
            assert_eq!(TITLE_READS.get(), 0);
            assert!(is_map_active());
            assert_eq!(PUBLISHED_ACTIVE_US.load(Ordering::Relaxed), 20);

            MAP_CLOCK_US.set(Some(30));
            // SAFETY: the rebound handler and its visible camera are live.
            unsafe {
                map_update_entered(regs);
                getter_returns(regs, visible.0.as_ptr() as u64);
            }
            assert!(is_map_active());
            MAP_CLOCK_US.set(Some(30 + 8_000));
            let polled = pad();
            assert!(polled.a, "left click must survive old null getter after same-address rebind");
            if wheel_only() {
                assert!(
                    polled.right_trigger,
                    "wheel-only +120 pulse must survive old null getter after same-address rebind"
                );
            }

            {
                let mut ui = lock(&UI);
                ui.on_map = true;
                ui.swallow_lmb = true;
                ui.pulses.clear();
            }
            queue_left_click(current_generation());
            {
                let ui = lock(&UI);
                assert!(!ui.swallow_lmb);
                assert!(ui.pulses.iter().any(|p| p.press == Press::A));
            }
            MAP_CLOCK_US.set(Some(30 + 16_000));
            assert!(pad().a);
        });
    }

    #[test]
    fn same_address_rebind_old_ready_getter_is_ignored_for_active_and_inactive_rebinds() {
        with_wheel_map(|handler, regs, _| {
            let mut same = *handler;
            let mut ready = ready_interior_camera();

            // Active same-address rebind keeps queued inputs, timestamp, and camera state.
            // SAFETY: `same` stays live and pinned throughout the test.
            let mut active_slot = unsafe { start_empty_holder_getter(&mut same, regs, 123) };
            let visible = visible_camera();
            let visible_holder = [0_u64, 0, visible.0.as_ptr() as u64];
            // SAFETY: `same`, `visible_holder`, and `visible` stay live across rebind.
            unsafe { rebind_same_address(&mut same, regs, &visible_holder, 20) };
            assert!(is_map_active());

            let generation = current_generation();
            on_touchpad_drag(generation, 0.0001, 0.0);
            on_touchpad_zoom(generation, 120);
            queue_left_click(generation);
            if wheel_only() {
                assert!(wheel_up(generation));
            }

            MAP_CLOCK_US.set(Some(100));
            count_title_reads();
            // SAFETY: `ready` and `active_slot` are valid for the stale getter return.
            unsafe { map_cam_returned(ready.0.as_mut_ptr() as u64, &mut active_slot) };
            assert_eq!(active_slot, 123);
            assert_eq!(TITLE_READS.get(), 0);
            assert_eq!(PUBLISHED_ACTIVE_US.load(Ordering::Relaxed), 20);
            assert_eq!((ready.0[0x350], ready.0[0x478]), (1, 2));
            let (drag, wheel) = take_map_inputs();
            assert_eq!(drag.expect("active drag must remain queued").cur_norm, [0.5001, 0.5]);
            assert_eq!(wheel, 120);
            MAP_CLOCK_US.set(Some(20 + 8_000));
            let polled = pad();
            assert!(polled.a, "active rebind left click must remain queued");
            if wheel_only() {
                assert!(polled.right_trigger, "active rebind wheel pulse must remain queued");
            }

            // Inactive/closed same-address rebind must stay inactive on stale ready getter return.
            MAP_CLOCK_US.set(Some(150));
            // SAFETY: `same` stays live and pinned throughout the test.
            let mut inactive_slot = unsafe { start_empty_holder_getter(&mut same, regs, 789) };
            let mut hidden = visible_camera();
            hidden.0[0x153] = 0;
            let hidden_holder = [0_u64, 0, hidden.0.as_ptr() as u64];
            // SAFETY: `same`, `hidden_holder`, and `hidden` stay live across rebind.
            unsafe { rebind_same_address(&mut same, regs, &hidden_holder, 200) };
            assert!(!is_map_active());
            assert_eq!(PUBLISHED_ACTIVE_US.load(Ordering::Relaxed), 0);

            count_title_reads();
            // SAFETY: `ready` and `inactive_slot` are valid for the stale getter return.
            unsafe { map_cam_returned(ready.0.as_mut_ptr() as u64, &mut inactive_slot) };
            assert_eq!(inactive_slot, 789);
            assert_eq!(TITLE_READS.get(), 0);
            assert!(!is_map_active());
            assert_eq!(PUBLISHED_ACTIVE_US.load(Ordering::Relaxed), 0);
            assert_eq!((ready.0[0x350], ready.0[0x478]), (1, 2));
        });
    }

    #[test]
    fn same_generation_opening_retry_keeps_inputs_and_ready_or_null_handles_them() {
        with_wheel_map(|handler, regs, cam| {
            let mut same = *handler;
            same[0x30 / 8] = 0;
            regs.rcx = same.as_ptr() as u64;
            // SAFETY: `same` and the opening fixture camera `cam` remain live.
            unsafe {
                map_update_entered(regs);
                getter_returns(regs, cam);
            }
            assert!(is_map_active());

            let generation = current_generation();
            queue_left_click(generation);
            if wheel_only() {
                assert!(wheel_up(generation));
            }
            on_touchpad_drag(generation, 0.0001, 0.0);
            on_touchpad_zoom(generation, 120);

            // Opening camera (`+0x450 != 0`) in the same generation keeps all queued inputs intact.
            MAP_CLOCK_US.set(Some(20));
            // SAFETY: `same` and `cam` stay live on the retry update.
            unsafe {
                map_update_entered(regs);
                getter_returns(regs, cam);
            }
            assert_eq!(current_generation(), generation);
            assert!(is_map_active());
            assert!(lock(&DRAG_STEP).is_some());
            assert_eq!(WHEEL_DELTA.load(Ordering::Relaxed), 120);
            MAP_CLOCK_US.set(Some(20 + 8_000));
            let opening_pad = pad();
            assert!(opening_pad.a);
            if wheel_only() {
                assert!(opening_pad.right_trigger);
            }

            // Ready camera (`+0x450 == 0`) in the same generation consumes and delivers inputs.
            let mut ready = ready_interior_camera();
            MAP_CLOCK_US.set(Some(8_030));
            // SAFETY: `same` and writable `ready` stay live across the ready update.
            unsafe {
                map_update_entered(regs);
                getter_returns(regs, ready.0.as_mut_ptr() as u64);
            }
            assert_eq!(current_generation(), generation);
            assert_eq!((ready.0[0x350], ready.0[0x478]), (0, 0));
            assert_eq!(take_map_inputs(), (None, 0));
            MAP_CLOCK_US.set(Some(8_030 + 8_000));
            let ready_pad = pad();
            assert!(ready_pad.a);
            if wheel_only() {
                assert!(ready_pad.right_trigger);
            }

            // Same-generation null getter still discards queued inputs and closes map activity.
            queue_left_click(generation);
            if wheel_only() {
                assert!(wheel_up(generation));
            }
            on_touchpad_drag(generation, 0.0001, 0.0);
            on_touchpad_zoom(generation, 120);
            MAP_CLOCK_US.set(Some(16_040));
            // SAFETY: `same` stays live while returning a null camera.
            unsafe {
                map_update_entered(regs);
                getter_returns(regs, 0);
            }
            assert!(!is_map_active());
            assert_ne!(INPUT_GENERATION.load(Ordering::Relaxed), generation);
            assert_eq!(take_map_inputs(), (None, 0));
            MAP_CLOCK_US.set(Some(16_040 + 8_000));
            assert!(lock(&UI).pulses.is_empty());
            assert_eq!(pad(), MapPad::default());
        });
    }

    #[test]
    fn map_selection_cursor_after_click() {
        let pos = [0.25, 0.75];
        for preserve in [false, true] {
            for move_during_press in [false, true] {
                let owner = AtomicBool::new(false);
                let mut ui = Ui::new();
                ui.move_cursor(pos, &owner);
                ui.select(pos, preserve, 0, false);
                let pressed = MapPad { a: true, ..MapPad::default() };
                assert_eq!(poll_pulses(&mut ui, 0, &owner), pressed);
                let stationary = if move_during_press { [0.26, 0.75] } else { pos };
                ui.move_cursor(stationary, &owner);
                assert_eq!(poll_pulses(&mut ui, 20_000, &owner), pressed);
                assert!(owner.load(Ordering::Relaxed));
                for now in [60_000, 150_000, 1_000_000, 2_000_000] {
                    assert_eq!(poll_pulses(&mut ui, now, &owner), MapPad::default());
                    ui.move_cursor(stationary, &owner);
                    assert_eq!(!owner.load(Ordering::Relaxed), preserve && !move_during_press);
                }
                ui.move_cursor([0.27, 0.75], &owner);
                assert!(owner.load(Ordering::Relaxed));
            }
        }
    }

    #[test]
    fn expired_unpolled_selection_keeps_mouse_ownership() {
        for first_poll in [PULSE_MAX_US, PULSE_MAX_US + 1] {
            let pos = [0.25, 0.75];
            let owner = AtomicBool::new(false);
            let mut ui = Ui::new();
            ui.move_cursor(pos, &owner);
            ui.select(pos, true, 0, false);
            assert_eq!(poll_pulses(&mut ui, first_poll, &owner), MapPad::default());
            assert!(owner.load(Ordering::Relaxed));
            ui.move_cursor(pos, &owner);
            assert!(owner.load(Ordering::Relaxed));
            assert_eq!(ui.selected_at, None);
        }
    }

    #[test]
    fn wheel_pivot_follows_pointer_while_selection_is_held() {
        let mut ui = Ui::new();
        let owner = AtomicBool::new(true);
        ui.select([0.2, 0.4], true, 0, true);
        assert!(poll_map_pad(&mut ui, 0, &owner, &EDGE_POSITION).a);
        let live = pointer_norm();
        let pivot = wheel_pivot();
        let selection = cursor_norm();
        EDGE_POSITION.store(NO_EDGE, Ordering::Release);
        assert_eq!(selection, [0.2, 0.4]);
        assert_ne!(selection, live);
        assert_eq!(pivot.0, [live[0], live[1], 0.0, 0.0]);
    }

    #[test]
    fn input_exact_click_edges_release_between_presses() {
        let owner = AtomicBool::new(true);
        let mut ui = Ui::new();
        let position = AtomicU64::new(NO_EDGE);
        let targets = [[0.2, 0.4], [0.8, 0.6]];
        for target in targets {
            ui.select(target, true, 0, true);
            ui.click(Press::LeftShoulder, 0, true);
        }
        let pressed = MapPad { a: true, left_shoulder: true, ..MapPad::default() };
        for (now, held) in [(0, true), (10_000, true), (60_000, false), (61_000, true),
                             (62_000, true), (121_000, false)] {
            assert_eq!(poll_map_pad(&mut ui, now + PULSE_MAX_US, &owner, &position), if held { pressed } else { MapPad::default() });
            assert_eq!(edge_position(&position), held.then_some(targets[usize::from(now >= 61_000)]));
        }
    }

    #[test]
    fn input_exact_focus_loss_cancels_clicks_notches_and_partial_travel() {
        let owner = AtomicBool::new(false);
        let mut ui = Ui::new();
        ui.on_map = true;
        ui.select([0.3, 0.4], false, 0, true);
        ui.select([0.3, 0.4], false, 0, true);
        ui.wheel(270, 0, true);
        assert!(poll_pulses(&mut ui, 0, &owner).a);
        ui.lose_focus();
        ui.wheel(90, 1, true);
        assert!(ui.on_map);
        assert_eq!(poll_pulses(&mut ui, 1, &owner), MapPad::default());
        assert_eq!(poll_pulses(&mut ui, 200_000, &owner), MapPad::default());
    }

    #[test]
    fn input_exact_wheel_trigger_sequence_preserves_grouping_and_direction() {
        let owner = AtomicBool::new(false);
        for deltas in [vec![30, 30, 30, 30, 360, -120], vec![480, -40, 20, -100]] {
            let mut ui = Ui::new();
            for delta in deltas {
                ui.wheel(delta, 0, true);
            }
            for i in 0..5 {
                let start = i * 100_000;
                let expected = MapPad { right_trigger: i < 4, left_trigger: i == 4, ..MapPad::default() };
                assert_eq!(poll_pulses(&mut ui, start, &owner), expected);
                assert_eq!(poll_pulses(&mut ui, start + 20_000, &owner), expected);
                assert_eq!(poll_pulses(&mut ui, start + 60_000, &owner), MapPad::default());
            }
            assert_eq!(poll_pulses(&mut ui, 500_000, &owner), MapPad::default());
        }
    }

    #[test]
    fn map_mouse_is_full_unless_set_to_0_or_wheel() {
        assert_eq!(map_mouse(None), MapMouse::Full);
        assert_eq!(map_mouse(Some("")), MapMouse::Full);
        assert_eq!(map_mouse(Some("1")), MapMouse::Full);
        assert_eq!(map_mouse(Some(" 0 ")), MapMouse::Off);
        assert_eq!(map_mouse(Some("wheel")), MapMouse::Wheel);
        assert_eq!(map_mouse(Some("Wheel ")), MapMouse::Wheel);
    }

    #[test]
    fn a_wheel_message_presses_one_trigger_by_the_way_it_turns() {
        // A `WM_MOUSEWHEEL`'s wparam: the turn in the high word, the keys and
        // buttons held in the low one.
        let wparam = |delta: i16| usize::from(delta as u16) << 16;
        assert_eq!(wheel_delta(wparam(120), false), 120);
        assert_eq!(wheel_delta(wparam(-120), false), -120);
        assert_eq!(wheel_delta(wparam(120) | 0x0001, false), 120); // MK_LBUTTON held
        // Several notches in one message, and part of one (a fine wheel).
        assert_eq!(wheel_delta(wparam(360), false), 360);
        assert_eq!(wheel_delta(wparam(-30), false), -30);
        // `XIAOHU_MAP_WHEEL_INVERT=1` turns them round.
        assert_eq!(wheel_delta(wparam(120), true), -120);
        assert_eq!(wheel_delta(wparam(-240), true), 240);
        // Up presses the right trigger (in), down the left one (out; in an
        // interior's view that takes the map back out, as on a pad); one
        // press a message, whatever its size; no turn, no press.
        assert_eq!(wheel_press(120), Some(Press::RightTrigger));
        assert_eq!(wheel_press(360), Some(Press::RightTrigger));
        assert_eq!(wheel_press(30), Some(Press::RightTrigger));
        assert_eq!(wheel_press(-120), Some(Press::LeftTrigger));
        assert_eq!(wheel_press(-240), Some(Press::LeftTrigger));
        assert_eq!(wheel_press(0), None);
        // A press pushed again while its pulse runs starts that pulse again:
        // quick turns hold the trigger, they do not queue presses.
        let mut ui = Ui::new();
        ui.push(Press::RightTrigger, 0);
        ui.push(Press::RightTrigger, 10);
        assert_eq!(ui.pulses.len(), 1);
        assert_eq!(ui.pulses[0].start_us, 10);
    }

    #[test]
    fn a_short_press_is_no_drag() {
        let mut ui = Ui::new();
        ui.lmb = Some(Held {
            origin: (100, 100),
            last: (100, 100),
            last_norm: [0.5, 0.5],
            dragged: false,
        });
        assert_eq!(ui.moved(102, 102, [0.5, 0.5]), None);
        assert!(!ui.lmb.unwrap().dragged);
    }

    #[test]
    fn a_long_move_drags_from_the_origin_then_steps() {
        let mut ui = Ui::new();
        ui.lmb = Some(Held {
            origin: (100, 100),
            last: (100, 100),
            last_norm: [0.1, 0.1],
            dragged: false,
        });
        assert_eq!(ui.moved(105, 100, [0.2, 0.1]), Some((5, 0, [0.1, 0.1])));
        assert_eq!(ui.moved(107, 103, [0.3, 0.2]), Some((2, 3, [0.2, 0.1])));
    }

    #[test]
    fn a_button_let_go_outside_the_window_ends_its_drag_at_the_next_move() {
        // WM_MOUSEMOVE's wparam: MK_LBUTTON 0x0001, MK_RBUTTON 0x0002, MK_MBUTTON 0x0010.
        let dragging = |x| Held {
            origin: (100, 100),
            last: (x, 100),
            last_norm: [0.5, 0.5],
            dragged: true,
        };
        let mut ui = Ui::new();
        ui.lmb = Some(dragging(120));
        ui.mmb = Some(dragging(120));
        ui.swallow_lmb = true;
        ui.swallow_rmb = true;
        ui.swallow_mmb = true;

        // Left still down: its drag goes on; middle and right were let go.
        ui.drop_released(0x0001);
        assert!(ui.lmb.is_some() && ui.swallow_lmb);
        assert!(ui.mmb.is_none() && !ui.swallow_mmb && !ui.swallow_rmb);
        assert_eq!(ui.moved(130, 100, [0.6, 0.5]), Some((10, 0, [0.5, 0.5])));

        // Left let go outside the window: a move back in drags nothing, and the
        // next press on the map is not swallowed.
        ui.drop_released(0);
        assert!(ui.lmb.is_none() && !ui.swallow_lmb);
        assert_eq!(ui.moved(150, 100, [0.7, 0.5]), None);
    }

    #[test]
    fn map_drag_distance_handles_signed_message_coordinates() {
        let lo = i32::from(i16::MIN);
        let hi = i32::from(i16::MAX);
        let origin = (lo, hi);
        for (x, y) in [(lo + 4, hi), (hi, hi), (0, -1), (hi, lo)] {
            let mut ui = Ui::new();
            ui.lmb = Some(Held { origin, last: origin, last_norm: [0.0, 1.0], dragged: false });
            assert_eq!(ui.moved(x, y, [1.0, 0.0]), Some((x - lo, y - hi, [0.0, 1.0])));
            assert!(ui.lmb.unwrap().dragged);
        }
    }

    #[test]
    fn the_drag_turns_with_the_map() {
        let d = map_drag_world_delta(10, 0, 0.0, 1.0, 1.0, false);
        assert!((d[0] + 10.0).abs() < 1e-4 && d[1].abs() < 1e-4);
        let d = map_drag_world_delta(10, 0, 90.0, 1.0, 1.0, false);
        assert!(d[0].abs() < 1e-3 && (d[1] - 10.0).abs() < 1e-3);
    }

    /// The title's cursor stays the pointer's place in the picture, which its picks go by; only the
    /// ring moves, so that it shows under the pointer where the interface is laid in the middle.
    #[test]
    fn the_ring_is_drawn_under_the_pointer_beside_16_9() {
        let full = [0.0, 0.0, 1.0, 1.0];
        let ring = |x: i32, y: i32, [w, h]: [i32; 2], shrink: [f32; 2]| {
            let cursor = map_client_to_picture_norm(x, y, w, h, full).unwrap();
            [0, 1].map(|axis| ring_on_plane(cursor[axis] * INTERFACE_SIZE[axis], axis, shrink).unwrap())
        };
        let near = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01;
        // 21:9: the interface covers the client's x from 440 to 3000.
        let wide = ([3440, 1440], [1.34375, 1.0]);
        assert!(near(ring(440, 0, wide.0, wide.1), [0.0, 0.0]));
        assert!(near(ring(1720, 720, wide.0, wide.1), [1920.0, 1080.0]));
        assert!(near(ring(1080, 360, wide.0, wide.1), [960.0, 540.0]));
        assert!(near(ring(3000, 1440, wide.0, wide.1), [3840.0, 2160.0]));
        // Beside it the ring waits at the edge.
        assert!(near(ring(0, 720, wide.0, wide.1), [0.0, 1080.0]));
        assert!(near(ring(3440, 720, wide.0, wide.1), [3840.0, 1080.0]));
        // 16:10: from 80 to 1520 down.
        let tall = ([2560, 1600], [1.0, 10.0 / 9.0]);
        assert!(near(ring(0, 80, tall.0, tall.1), [0.0, 0.0]));
        assert!(near(ring(2560, 1520, tall.0, tall.1), [3840.0, 2160.0]));
        assert!(near(ring(640, 440, tall.0, tall.1), [960.0, 540.0]));
        // What is no place on the plane is left alone.
        for at in [f32::NAN, f32::INFINITY, -1.0, 3841.0] {
            assert_eq!(ring_on_plane(at, 0, wide.1), None);
        }
    }

    #[test]
    fn only_the_live_maps_cursor_is_the_rings() {
        let handler = 0x2_0000_0000usize;
        let at = handler as u64 + MAP_CURSOR_POS;
        assert_eq!(cursor_axis(at, handler), Some(0));
        assert_eq!(cursor_axis(at + 4, handler), Some(1));
        for other in [0, handler as u64, at - 4, at + 1, at + 8] {
            assert_eq!(cursor_axis(other, handler), None, "{other:#x}");
        }
        assert_eq!(cursor_axis(MAP_CURSOR_POS, 0), None);
    }

    #[test]
    fn client_to_picture_norm_uses_centred_picture_rect() {
        // Default full-window picture: identical to x/w, y/h.
        let full = [0.0, 0.0, 1.0, 1.0];
        let p = map_client_to_picture_norm(960, 540, 1920, 1080, full).unwrap();
        assert!((p[0] - 0.5).abs() < 1e-5 && (p[1] - 0.5).abs() < 1e-5);

        // 2560x1440 picture centred in 3440x1440 cover window (440 px bars left/right).
        let cover_uw = [440.0 / 3440.0, 0.0, 2560.0 / 3440.0, 1.0];
        let left_edge = map_client_to_picture_norm(440, 720, 3440, 1440, cover_uw).unwrap();
        assert!(left_edge[0].abs() < 1e-5 && (left_edge[1] - 0.5).abs() < 1e-5);
        let mid = map_client_to_picture_norm(1720, 720, 3440, 1440, cover_uw).unwrap();
        assert!((mid[0] - 0.5).abs() < 1e-5 && (mid[1] - 0.5).abs() < 1e-5);
        let right_edge = map_client_to_picture_norm(3000, 720, 3440, 1440, cover_uw).unwrap();
        assert!((right_edge[0] - 1.0).abs() < 1e-5 && (right_edge[1] - 0.5).abs() < 1e-5);
        // Pointer in the black bar clamps cleanly to the picture edge.
        let in_bar = map_client_to_picture_norm(100, 720, 3440, 1440, cover_uw).unwrap();
        assert_eq!(in_bar[0], 0.0);

        // 1920x1080 picture centred in 3440x1440 (760 px left/right, 180 px top/bottom).
        let cover_box = [760.0 / 3440.0, 180.0 / 1440.0, 1920.0 / 3440.0, 1080.0 / 1440.0];
        let tl = map_client_to_picture_norm(760, 180, 3440, 1440, cover_box).unwrap();
        assert!(tl[0].abs() < 1e-5 && tl[1].abs() < 1e-5);
        let br = map_client_to_picture_norm(2680, 1260, 3440, 1440, cover_box).unwrap();
        assert!((br[0] - 1.0).abs() < 1e-5 && (br[1] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn map_cursor_ignores_stationary_motion_and_handles_coordinate_extremes() {
        let mut ui = Ui::new();
        assert!(!ui.note_move_xy(500, 300, MAP_CURSOR_ACTIVATE_SQ));
        assert!(!ui.note_move_xy(500, 300, MAP_CURSOR_ACTIVATE_SQ));
        assert!(!ui.note_move_xy(501, 300, MAP_CURSOR_ACTIVATE_SQ));
        assert!(ui.note_move_xy(502, 300, MAP_CURSOR_ACTIVATE_SQ));
        // Farther while the title shows a marker, and slow travel adds up.
        assert!(!ui.note_move_xy(506, 300, MAP_CURSOR_RETAKE_SQ));
        assert!(!ui.note_move_xy(509, 300, MAP_CURSOR_RETAKE_SQ));
        assert!(ui.note_move_xy(510, 300, MAP_CURSOR_RETAKE_SQ));

        // LPARAM coordinates are signed 16-bit values. Their maximum delta
        // exceeds i16 and would overflow an i32 square at the old code path.
        let mut extremes = Ui::new();
        assert!(!extremes.note_move_xy(i16::MIN.into(), i16::MIN.into(), MAP_CURSOR_ACTIVATE_SQ));
        assert!(extremes.note_move_xy(i16::MAX.into(), i16::MAX.into(), MAP_CURSOR_ACTIVATE_SQ));
    }

    #[test]
    fn pad_activity_clears_mouse_owned_map_cursor_state() {
        let _guard = crate::modules::gameinput::mouse::test_lock();
        let was_active = CURSOR_ACTIVE.swap(true, Ordering::Relaxed);
        let old_wheel = WHEEL_DELTA.swap(120, Ordering::Relaxed);
        let old_reset_pending = PAD_RESET_PENDING.swap(false, Ordering::Relaxed);

        struct RestoreMapCursorState {
            cursor_active: bool,
            wheel_delta: i32,
            reset_pending: bool,
        }

        impl Drop for RestoreMapCursorState {
            fn drop(&mut self) {
                CURSOR_ACTIVE.store(self.cursor_active, Ordering::Relaxed);
                WHEEL_DELTA.store(self.wheel_delta, Ordering::Relaxed);
                PAD_RESET_PENDING.store(self.reset_pending, Ordering::Relaxed);
            }
        }

        let _restore = RestoreMapCursorState {
            cursor_active: was_active,
            wheel_delta: old_wheel,
            reset_pending: old_reset_pending,
        };
        on_pad_activity();
        assert!(!CURSOR_ACTIVE.load(Ordering::Relaxed));
        assert_eq!(WHEEL_DELTA.load(Ordering::Relaxed), 0);
        assert!(PAD_RESET_PENDING.load(Ordering::Relaxed));
    }

    #[test]
    fn opening_the_map_starts_without_a_stale_mouse_cursor() {
        let _guard = crate::modules::gameinput::mouse::test_lock();
        struct RestoreCursorActive(bool);
        impl Drop for RestoreCursorActive {
            fn drop(&mut self) {
                CURSOR_ACTIVE.store(self.0, Ordering::Relaxed);
            }
        }
        let _restore = RestoreCursorActive(CURSOR_ACTIVE.swap(true, Ordering::Relaxed));

        let mut ui = Ui::new();
        assert!(ui.sync(true));
        assert!(!CURSOR_ACTIVE.load(Ordering::Relaxed));

        // Fresh mouse activity while the map stays open is preserved across polls.
        CURSOR_ACTIVE.store(true, Ordering::Relaxed);
        assert!(ui.sync(true));
        assert!(CURSOR_ACTIVE.load(Ordering::Relaxed));

        // Closing and reopening clears any stale cursor again.
        assert!(!ui.sync(false));
        CURSOR_ACTIVE.store(true, Ordering::Relaxed);
        assert!(ui.sync(true));
        assert!(!CURSOR_ACTIVE.load(Ordering::Relaxed));
    }
}
