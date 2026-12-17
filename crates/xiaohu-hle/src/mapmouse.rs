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
//!   and RB.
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

use std::cell::RefCell;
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
/// The map counts as open while its handler updated this recently.
const MAP_UPDATE_STALE_US: u64 = 250_000;

const DEFAULT_MAP_DRAG_SENS: f32 = 2.5;
const MIN_MAP_DRAG_SENS: f32 = 0.05;
const MAX_MAP_DRAG_SENS: f32 = 50.0;
/// A press moves this far (squared, client pixels) before it is a drag.
const MAP_DRAG_THRESHOLD_SQ: i64 = 16;
/// Client-pixel motion squared needed for mouse to claim the map pointer.
const MAP_CURSOR_ACTIVATE_SQ: i64 = 4;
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
static LIVE_MAP_HANDLER: AtomicUsize = AtomicUsize::new(0);
static LIVE_MAP_CAM: AtomicUsize = AtomicUsize::new(0);
static LAST_MAP_UPDATE_US: AtomicU64 = AtomicU64::new(0);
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
static WHEEL_DELTA: AtomicI32 = AtomicI32::new(0);
static DRAG_STEP: Mutex<Option<DragStep>> = Mutex::new(None);
static UI: Mutex<Ui> = Mutex::new(Ui::new());

thread_local! {
    /// Calls of the `MapCam` getter under way on this thread: their real return.
    static MAP_CAM_CALLS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_us() -> u64 {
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

unsafe fn widget_from_holder(holder: u64) -> Option<u64> {
    if !ptr_ok(holder) {
        return None;
    }
    // SAFETY: a validated widget holder (`0x14530dc70` reads `+0x10`).
    let w = unsafe { ((holder + 0x10) as *const u64).read_unaligned() };
    ptr_ok(w).then_some(w)
}

unsafe fn is_widget_visible(w: u64) -> bool {
    if !ptr_ok(w) {
        return false;
    }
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
unsafe fn is_map_handler_bound(base: usize, handler: u64) -> bool {
    if base == 0 || !ptr_ok(handler) {
        return false;
    }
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

unsafe fn is_map_active_at(base: usize, handler: u64, map_cam_override: u64, recent_update: bool) -> bool {
    // SAFETY: the caller's base; pointers validated before each read.
    if !recent_update || !unsafe { is_map_handler_bound(base, handler) } {
        return false;
    }
    // SAFETY: `handler` was validated above, the `MapCam` is checked as a
    // visible widget with a viewport context at `+0x1c0`.
    unsafe {
        let map_cam = if ptr_ok(map_cam_override) && (map_cam_override & 0x0f) == 0 {
            map_cam_override
        } else {
            match widget_from_holder(((handler + 0x30) as *const u64).read_unaligned()) {
                Some(cam) => cam,
                None => return false,
            }
        };
        is_widget_visible(map_cam) && ptr_ok(((map_cam + 0x1c0) as *const u64).read_unaligned())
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
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || crate::settings::is_open() {
        return false;
    }
    let handler = LIVE_MAP_HANDLER.load(Ordering::Acquire) as u64;
    let map_cam = LIVE_MAP_CAM.load(Ordering::Acquire) as u64;
    let last = LAST_MAP_UPDATE_US.load(Ordering::Acquire);
    let recent = last != 0 && now_us().saturating_sub(last) <= MAP_UPDATE_STALE_US;
    // SAFETY: `BASE` is set only for the matching build.
    unsafe { is_map_active_at(base, handler, map_cam, recent) }
}

fn forget_map() {
    LIVE_MAP_HANDLER.store(0, Ordering::Release);
    LIVE_MAP_CAM.store(0, Ordering::Release);
    LAST_MAP_UPDATE_US.store(0, Ordering::Release);
    CURSOR_ACTIVE.store(false, Ordering::Release);
}

unsafe extern "C" fn map_update_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved volatile registers.
    let handler = unsafe { (*regs).rcx };
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !ptr_ok(handler) {
        return;
    }
    // SAFETY: pointer-validated; vtable checked before the binding.
    unsafe {
        if (handler as *const u64).read_unaligned() != (base + MAP_INPUT_HANDLER_VTABLE) as u64 {
            return;
        }
        if is_map_handler_bound(base, handler) {
            LIVE_MAP_HANDLER.store(handler as usize, Ordering::Release);
            LAST_MAP_UPDATE_US.store(now_us(), Ordering::Release);
        } else if LIVE_MAP_HANDLER.load(Ordering::Relaxed) == handler as usize {
            forget_map();
        }
    }
}

unsafe extern "C" fn map_bind_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved volatile registers.
    let handler = unsafe { (*regs).rcx };
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !ptr_ok(handler) {
        return;
    }
    // SAFETY: pointer-validated; vtable and live binding checked.
    unsafe {
        if (handler as *const u64).read_unaligned() != (base + MAP_INPUT_HANDLER_VTABLE) as u64
            || !is_map_handler_bound(base, handler)
        {
            return;
        }
        LIVE_MAP_HANDLER.store(handler as usize, Ordering::Release);
        LAST_MAP_UPDATE_US.store(now_us(), Ordering::Release);
        if let Some(cam) = widget_from_holder(((handler + 0x30) as *const u64).read_unaligned())
            && (cam & 0x0f) == 0
        {
            LIVE_MAP_CAM.store(cam as usize, Ordering::Release);
        }
    }
}

unsafe extern "C" fn map_unbind_or_dtor_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved volatile registers.
    let handler = unsafe { (*regs).rcx as usize };
    if handler != 0 && LIVE_MAP_HANDLER.load(Ordering::Acquire) == handler {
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

unsafe extern "C" fn map_get_cam_before(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved volatile registers and stack return slot.
    let regs = unsafe { &mut *regs };
    let after = MAP_CAM_AFTER.load(Ordering::Relaxed);
    if after == 0 {
        return;
    }
    MAP_CAM_CALLS.with(|c| c.borrow_mut().push(regs.ret));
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
unsafe extern "C" fn map_cam_returned(rax: u64, slot: *mut u64) {
    let Some(ret) = MAP_CAM_CALLS.with(|c| c.borrow_mut().pop()) else {
        crate::hook_return_lost("the map camera hook (mapmouse)");
    };
    // SAFETY: `after_code`'s return-address slot on the stack.
    unsafe { *slot = ret };

    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !ptr_ok(rax) || (rax & 0x0f) != 0 {
        let _ = take_map_inputs();
        return;
    }
    LIVE_MAP_CAM.store(rax as usize, Ordering::Release);
    let handler = LIVE_MAP_HANDLER.load(Ordering::Acquire) as u64;
    // SAFETY: both pointer-validated before the map's state is read.
    if !unsafe { is_map_active_at(base, handler, rax, true) } {
        let _ = take_map_inputs();
        return;
    }
    LAST_MAP_UPDATE_US.store(now_us(), Ordering::Release);
    if !LOGGED_ACTIVE.swap(true, Ordering::Relaxed) {
        tracing::info!("mouse and keyboard: the world map is open (mouse cursor, click, drag and wheel on it)");
    }
    // While the map is still opening, keep what was queued.
    // SAFETY: `rax` is a validated live `MapCam*`.
    if unsafe { ((rax + 0x450) as *const u32).read_unaligned() } != 0 {
        return;
    }
    let (drag_step, wheel_delta) = take_map_inputs();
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

    fn note_move_xy(&mut self, x: i32, y: i32) -> bool {
        match self.last_xy {
            None => {
                self.last_xy = Some((x, y));
                false
            }
            Some((lx, ly)) => {
                let dx = i64::from(x) - i64::from(lx);
                let dy = i64::from(y) - i64::from(ly);
                if dx * dx + dy * dy >= MAP_CURSOR_ACTIVATE_SQ {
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
                // SAFETY: plain key state queries.
                let down = |vk: u16| unsafe {
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(i32::from(vk)) < 0
                };
                self.swallow_lmb = down(0x01);
                self.swallow_rmb = down(0x02);
                self.swallow_mmb = down(0x04);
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

fn queue_drag(dx: i32, dy: i32, prev_norm: [f32; 2], cur_norm: [f32; 2]) {
    let mut step = lock(&DRAG_STEP);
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

/// The window's mouse messages (its thread). The title still gets them.
pub(crate) fn on_message(hwnd: HWND, message: u32, wparam: usize, lparam: isize) -> bool {
    if BASE.load(Ordering::Relaxed) == 0 {
        return false;
    }
    let mut ui = lock(&UI);
    if !ui.sync(is_map_active()) {
        return false;
    }
    let (x, y) = ((lparam & 0xffff) as i16 as i32, ((lparam >> 16) & 0xffff) as i16 as i32);
    let now = now_us();
    match message {
        wm::WM_MOUSEMOVE => {
            ui.drop_released(wparam);
            let Some(norm) = client_norm(hwnd, x, y) else {
                return false;
            };
            let already_active = CURSOR_ACTIVE.load(Ordering::Relaxed);
            let moved_enough = ui.note_move_xy(x, y);
            if !already_active && !moved_enough && ui.lmb.is_none() && ui.mmb.is_none() {
                return false;
            }
            CURSOR_NX.store(norm[0].to_bits(), Ordering::Relaxed);
            CURSOR_NY.store(norm[1].to_bits(), Ordering::Relaxed);
            ui.move_cursor(norm, &CURSOR_ACTIVE);
            if let Some((dx, dy, prev_norm)) = ui.moved(x, y, norm)
                && (dx != 0 || dy != 0)
            {
                queue_drag(dx, dy, prev_norm, norm);
            }
            true
        }
        wm::WM_LBUTTONDOWN | wm::WM_MBUTTONDOWN => {
            let norm = client_norm(hwnd, x, y).unwrap_or_else(pointer_norm);
            CURSOR_NX.store(norm[0].to_bits(), Ordering::Relaxed);
            CURSOR_NY.store(norm[1].to_bits(), Ordering::Relaxed);
            ui.selected_at = None;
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
            let delta = wheel_delta(wparam, *WHEEL_INVERT);
            let wheel_only = *MODE == MapMouse::Wheel;
            if !wheel_only {
                ui.selected_at = None;
                CURSOR_ACTIVE.store(true, Ordering::Release);
            }
            if ZOOM_OK.load(Ordering::Relaxed) && !wheel_only {
                WHEEL_DELTA.fetch_add(delta, Ordering::Relaxed);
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
    if !ui.sync(is_map_active()) {
        return MapPad::default();
    }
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
        assert!(!ui.note_move_xy(500, 300));
        assert!(!ui.note_move_xy(500, 300));
        assert!(!ui.note_move_xy(501, 300));
        assert!(ui.note_move_xy(502, 300));

        // LPARAM coordinates are signed 16-bit values. Their maximum delta
        // exceeds i16 and would overflow an i32 square at the old code path.
        let mut extremes = Ui::new();
        assert!(!extremes.note_move_xy(i16::MIN.into(), i16::MIN.into()));
        assert!(extremes.note_move_xy(i16::MAX.into(), i16::MAX.into()));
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
