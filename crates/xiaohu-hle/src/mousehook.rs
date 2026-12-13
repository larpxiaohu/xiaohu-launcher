//! Direct 1:1 mouse camera (`XIAOHU_MOUSE_CAMERA=direct` /
//! `VICTORY_MOUSE_CAMERA=direct`, default ON when M&K is enabled), for build
//! 1.0.2.1 (RVAs from the preferred base `0x140000000`). Set
//! `XIAOHU_MOUSE_CAMERA=stick` (or `0`/`off`) to restore emulated right-stick
//! camera control (`gameinput::mouse`).
//!
//! Hooks `look_pull` (`0x140e4e3d0`), the one consumer that fills the
//! `LookInputBlock` `(dHeading, dPitch)` radian deltas for both of the
//! title's look cameras. When it returns, the raw mouse motion since the last
//! call, times the sensitivity and the title's own zoom scale (`[block +
//! 0x30]`, `[block + 0x34]`), is added to the deltas `[block + 0x00]`
//! (heading) and `[block + 0x04]` (pitch): no stick, no dead zone, no
//! smoothing, no acceleration. While the weapon / radio wheel is open, while
//! holding `right_stick_mouse` (default Alt), or while the title has not asked
//! for the camera lately (menus, the map), the mouse goes to the right stick
//! as before. Nothing is hooked unless M&K is enabled and the hook's prologue
//! matches that build's bytes.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use xiaohu_loader::callhook::{self, Regs};

use crate::modules::gameinput::mouse;

/// The first 16 hex digits of build 1.0.2.1's BLAKE3 hash.
const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";
const PREFERRED: usize = 0x1_4000_0000;
const LOOK_PULL: usize = 0x00e4_e3d0;
const LOOK_PULL_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];

const ENGINE_TIME_MS: usize = 0x0abb_ef40;
const UI_FRONTEND_ACTIVE: usize = 0x0984_8c01;
const USER_PAUSE: usize = 0x0abb_e2e0;
const MENU_PAUSE: usize = 0x0abb_e2e1;
const SYS_PAUSE: usize = 0x0744_6278;
const LOCAL_PLAYER: usize = 0x0ab5_6e38;
const UI_HUD_MGR: usize = 0x0999_abd8;
const HUD_STD_STATE_VFN: usize = 0x04df_8430;
/// Build 1.0.2.1 `CControl` player singleton and its `ioMapper` action slots
/// (verified from `0x14501bdd0` / `0x14501bc50`).
const CONTROL_MGR: usize = 0x0ab7_78d0;
const CONTROL_ENTRIES_OFF: usize = 0x0308;
const CONTROL_GEN_OFF: usize = 0x2a45;
const CONTROL_MAP_OFF: usize = 0x2a50;
const CONTROL_ENTRY_STRIDE: usize = 0x160;
const CONTROL_ENTRY_FLAGS_OFF: usize = 0x158;
const CONTROL_ENTRY_ACTIVE_BIT: u8 = 0x02;
const CONTROL_ACTION_COUNT: usize = 0x35a;
const CONTROL_MAX_SLOT: usize = 4096;

/// Verified action indices in build 1.0.2.1's `0x146191240` action table.
const ACT_MOVE_LR: usize = 65; // INPUT_MOVE_LR (0x4d8fb4c1)
const ACT_VEH_ACCELERATE: usize = 165; // INPUT_VEH_ACCELERATE (0x5b9fd4e2)
const ACT_GAME_MENU_UP: usize = 429; // INPUT_GAME_MENU_UP (0x911cb09e)
const ACT_GAME_MENU_DOWN: usize = 430; // INPUT_GAME_MENU_DOWN (0x4403f97f)
const ACT_MINIGAME_POOL_ADJUST_AIM_LR: usize = 770; // INPUT_MINIGAME_POOL_ADJUST_AIM_LR (0xeafad9ba)

/// The weapon / equipment / radio wheel.
const HUD_QUICK_SELECT: u32 = crate::namehash::joaat("hud_quick_select");
const HUD_PAUSE_MENU: u32 = crate::namehash::joaat("pause_menu");
const HUD_SHOP_MENU: u32 = crate::namehash::joaat("shop_menu");
const HUD_CELLPHONE: u32 = crate::namehash::joaat("cellphone");
const HUD_CELLPHONE_CAMERA: u32 = crate::namehash::joaat("cellphone_camera");
const HUD_MAP: u32 = crate::namehash::joaat("map");

/// Radians per mouse count at `sensitivity = 1.0`.
const DEFAULT_CAMERA_SENS: f32 = 0.0015;
/// The camera counts as live while the title asked for it this recently.
const LIVE_US: u64 = 100_000;
/// A second look camera that asks within this time gets the same motion.
const BLEND_US: u64 = 1_500;
/// Maximum age of the cached radial-wheel hint before falling back to a live HUD check.
const RADIAL_HINT_MAX_AGE_US: u64 = 50_000;

/// The mapped title image once its build-1.0.2.1 prologue matched (0: not matched).
/// Populated whenever MnK is enabled so HUD/wheel queries work under both
/// `XIAOHU_MOUSE_CAMERA=direct` and `XIAOHU_MOUSE_CAMERA=stick`.
static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
/// The image, once the look hook is in (0: not hooked).
static BASE: AtomicUsize = AtomicUsize::new(0);
static AFTER: AtomicUsize = AtomicUsize::new(0);
/// Cached radial-wheel flag refreshed on the input poll so `look_returned`
/// avoids walking the HUD table on the camera thread.
static RADIAL_WHEEL_CACHED: AtomicBool = AtomicBool::new(false);
static RADIAL_WHEEL_CACHED_US: AtomicU64 = AtomicU64::new(0);
/// Cached pool-minigame aim flag (`INPUT_MINIGAME_POOL_ADJUST_AIM_LR` active)
/// refreshed on the input poll so `look_returned` pauses direct camera look
/// and lets mouse horizontal movement drive `right_x`.
static POOL_AIM_CACHED: AtomicBool = AtomicBool::new(false);
static POOL_AIM_CACHED_US: AtomicU64 = AtomicU64::new(0);
/// Mouse counts not yet given to the camera.
static CAM_DX: AtomicI32 = AtomicI32::new(0);
static CAM_DY: AtomicI32 = AtomicI32::new(0);
/// When the title last asked for the camera (µs since [`START`]; 0: never).
static LAST_LOOK_US: AtomicU64 = AtomicU64::new(0);
/// `(block, when, dx, dy)` of the last hand-out, for the second camera.
static BLEND_LATCH: Mutex<(usize, u64, i32, i32)> = Mutex::new((0, 0, 0, 0));
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn parse_direct_camera(value: Option<&str>) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()) {
        None => true,
        Some(v) if v.is_empty() => true,
        Some(v) => !matches!(
            v.as_str(),
            "0" | "off" | "false" | "no" | "stick" | "emulated"
        ),
    }
}

/// Direct 1:1 mouse camera is ON by default whenever M&K is enabled, unless
/// opted out via `VICTORY_MOUSE_CAMERA=stick|0|off` or `XIAOHU_MOUSE_CAMERA=stick|0|off`.
static WANTED: LazyLock<bool> = LazyLock::new(|| {
    mouse::mnk_enabled()
        && parse_direct_camera(
            std::env::var("VICTORY_MOUSE_CAMERA")
                .or_else(|_| std::env::var("XIAOHU_MOUSE_CAMERA"))
                .ok()
                .as_deref(),
        )
});
/// Radians per count at `sensitivity = 1.0` (`VICTORY_MOUSE_CAMERA_SENS` / `XIAOHU_MOUSE_CAMERA_SENS`).
static CAMERA_SENS: LazyLock<f32> = LazyLock::new(|| {
    std::env::var("VICTORY_MOUSE_CAMERA_SENS")
        .or_else(|_| std::env::var("XIAOHU_MOUSE_CAMERA_SENS"))
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && (0.00005..=0.05).contains(v))
        .unwrap_or(DEFAULT_CAMERA_SENS)
});

thread_local! {
    /// Calls of `look_pull` under way on this thread: `(real_ret, block)`.
    static LOOK_CALLS: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
}

fn now_us() -> u64 {
    START.elapsed().as_micros() as u64 + 1
}

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

/// The mapped image's size, from its headers.
fn image_size(base: usize) -> usize {
    // SAFETY: a mapped image keeps its headers: `e_lfanew` at 0x3c, and the
    // 64-bit optional header's `SizeOfImage` at NT headers + 0x50.
    unsafe {
        let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((nt + 0x50) as *const u32).read_unaligned() as usize
    }
}

fn bytes(base: usize, rva: usize, n: usize) -> Vec<u8> {
    if rva.saturating_add(n) > image_size(base) {
        return Vec::new();
    }
    // SAFETY: inside the mapped image, whose headers gave its size.
    unsafe { std::slice::from_raw_parts((base + rva) as *const u8, n) }.to_vec()
}

/// Whether the direct 1:1 mouse camera hook is installed.
pub fn active() -> bool {
    BASE.load(Ordering::Acquire) != 0
}

/// Refreshes the cached radial-wheel state from the input poll thread.
pub fn refresh_radial_wheel_cache() -> bool {
    let open = is_radial_wheel_active();
    RADIAL_WHEEL_CACHED.store(open, Ordering::Relaxed);
    RADIAL_WHEEL_CACHED_US.store(now_us(), Ordering::Release);
    open
}

fn cached_radial_wheel_active() -> bool {
    let last = RADIAL_WHEEL_CACHED_US.load(Ordering::Acquire);
    if last != 0 && now_us().saturating_sub(last) <= RADIAL_HINT_MAX_AGE_US {
        RADIAL_WHEEL_CACHED.load(Ordering::Relaxed)
    } else {
        is_radial_wheel_active()
    }
}

/// Refreshes the cached pool-aim state from the input poll thread.
/// When `enabled` is false (`pool_controls = 0`), clears the cache to false.
pub fn refresh_pool_aim_cache(enabled: bool) -> bool {
    let active = enabled && is_pool_aim_active();
    POOL_AIM_CACHED.store(active, Ordering::Relaxed);
    POOL_AIM_CACHED_US.store(now_us(), Ordering::Release);
    active
}

fn cached_pool_aim_active() -> bool {
    let last = POOL_AIM_CACHED_US.load(Ordering::Acquire);
    if last != 0 && now_us().saturating_sub(last) <= RADIAL_HINT_MAX_AGE_US {
        POOL_AIM_CACHED.load(Ordering::Relaxed)
    } else {
        false
    }
}

/// Raw mouse motion (counts), from `WM_INPUT` while the mouse is captured.
pub fn add_motion(dx: i32, dy: i32) {
    if BASE.load(Ordering::Relaxed) != 0 {
        CAM_DX.fetch_add(dx, Ordering::Relaxed);
        CAM_DY.fetch_add(dy, Ordering::Relaxed);
    }
}

/// Drops motion not yet given to the camera (the mouse was let go).
pub fn clear_motion() {
    CAM_DX.store(0, Ordering::Relaxed);
    CAM_DY.store(0, Ordering::Relaxed);
}

/// Whether the mouse turns the camera directly now: the hook is in, the
/// title asked for the camera lately, no weapon / radio wheel is open,
/// pool cue aiming is not active, and `right_stick_mouse` (default Alt) is not held.
/// Otherwise the mouse goes to the right stick.
pub fn camera_live() -> bool {
    if BASE.load(Ordering::Relaxed) == 0 || mouse::right_stick_mouse_active() {
        return false;
    }
    let last = LAST_LOOK_US.load(Ordering::Relaxed);
    last != 0
        && now_us().saturating_sub(last) < LIVE_US
        && !cached_radial_wheel_active()
        && !cached_pool_aim_active()
}

/// The motion since the last hand-out; repeated for the second camera that
/// asks within [`BLEND_US`]. Motion gathered while the camera was not asked
/// for (menus, the map) is dropped, so the view does not jump afterwards.
fn take_motion(block: usize) -> (i32, i32) {
    let now = now_us();
    let last = LAST_LOOK_US.swap(now, Ordering::Relaxed);
    let mut latch = BLEND_LATCH.lock().unwrap_or_else(|e| e.into_inner());
    let (last_block, last_us, last_dx, last_dy) = *latch;
    if block != last_block && last_block != 0 && now.saturating_sub(last_us) < BLEND_US {
        return (last_dx, last_dy);
    }
    let dx = CAM_DX.swap(0, Ordering::AcqRel);
    let dy = CAM_DY.swap(0, Ordering::AcqRel);
    let (dx, dy) = if last == 0 || now.saturating_sub(last) >= LIVE_US { (0, 0) } else { (dx, dy) };
    *latch = (block, now, dx, dy);
    (dx, dy)
}

unsafe extern "C" fn look_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved volatile registers and stack return slot.
    let regs = unsafe { &mut *regs };
    let block = regs.rcx;
    if !ptr_ok(block) {
        return;
    }
    LOOK_CALLS.with(|c| c.borrow_mut().push((regs.ret, block)));
    regs.ret = AFTER.load(Ordering::Relaxed) as u64;
}

unsafe extern "C" fn look_returned(_rax: u64, slot: *mut u64) {
    let Some((ret, block)) = LOOK_CALLS.with(|c| c.borrow_mut().pop()) else {
        crate::hook_return_lost("the mouse look hook (mousehook)");
    };
    // SAFETY: `after_code`'s return-address slot on the stack.
    unsafe { *slot = ret };

    if !mouse::mouse_captured() {
        clear_motion();
        LAST_LOOK_US.store(now_us(), Ordering::Relaxed);
        return;
    }
    if cached_radial_wheel_active()
        || cached_pool_aim_active()
        || mouse::right_stick_mouse_active()
    {
        clear_motion();
        return;
    }
    let (dx, dy) = take_motion(block as usize);
    if dx == 0 && dy == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(|| {
        let base = BASE.load(Ordering::Relaxed);
        let sens = *CAMERA_SENS * mouse::camera_look_sensitivity();
        let invert_y = mouse::look_invert_y();
        // SAFETY: `block` is the live `LookInputBlock` whose callee just
        // filled `+0x00..+0x38`; `base + ENGINE_TIME_MS` lies inside mapped `.data`.
        unsafe {
            let zoom_x = (block as *const u8).add(0x30).cast::<f32>().read_unaligned();
            let zoom_y = (block as *const u8).add(0x34).cast::<f32>().read_unaligned();
            let sx = if zoom_x.is_finite() && (0.02..=2.0).contains(&zoom_x) { zoom_x } else { 1.0 };
            let sy = if zoom_y.is_finite() && (0.02..=2.0).contains(&zoom_y) { zoom_y } else { 1.0 };
            // Z up, right handed: the mouse right (+dx) turns clockwise
            // (-heading), the mouse up (-dy) raises the pitch.
            let dh = -(dx as f32) * sens * sx;
            let dp = if invert_y { dy as f32 } else { -(dy as f32) } * sens * sy;
            let heading_ptr = (block as *mut u8).cast::<f32>();
            let pitch_ptr = (block as *mut u8).add(0x04).cast::<f32>();
            let cur_h = heading_ptr.read_unaligned();
            let cur_p = pitch_ptr.read_unaligned();
            heading_ptr.write_unaligned(if cur_h.is_finite() { cur_h + dh } else { dh });
            pitch_ptr.write_unaligned(if cur_p.is_finite() { cur_p + dp } else { dp });
            // The block's "looked lately" fields, as a stick that moved.
            let now_ms = ((base + ENGINE_TIME_MS) as *const u32).read_unaligned();
            (block as *mut u8).add(0x8c).cast::<f32>().write_unaligned(1.0);
            (block as *mut u8).add(0x90).cast::<u32>().write_unaligned(now_ms);
            (block as *mut u8).add(0x94).write(1);
        }
    });
}

/// Whether the HUD component `hash` is shown, from the HUD manager's sorted
/// table (`count` entries at `entries`).
unsafe fn hud_comp_visible(base: usize, entries: u64, count: usize, hash: u32) -> bool {
    let (mut lo, mut hi) = (0usize, count);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let entry = entries + (mid * 16) as u64;
        // SAFETY: the caller checked `entries` points at a table of `count` entries.
        let entry_hash = unsafe { (entry as *const u32).read_unaligned() };
        match entry_hash.cmp(&hash) {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => {
                // SAFETY: each pointer is checked before it is read through.
                unsafe {
                    let comp = ((entry + 8) as *const u64).read_unaligned();
                    if !ptr_ok(comp) {
                        return false;
                    }
                    let vtbl = (comp as *const u64).read_unaligned();
                    if !ptr_ok(vtbl)
                        || ((vtbl + 0x28) as *const u64).read_unaligned()
                            != (base + HUD_STD_STATE_VFN) as u64
                    {
                        return false;
                    }
                    if ((comp + 0x3a) as *const u8).read() != 2
                        || ((comp + 0x38) as *const u16).read_unaligned() != 0
                    {
                        return false;
                    }
                    let vis = ((comp + 0x34) as *const u32).read_unaligned();
                    return (vis & 2) != 0 || (vis & 1) == 0;
                }
            }
        }
    }
    false
}

/// The HUD table, when it is there: `(entries, count)`.
unsafe fn hud_table(base: usize) -> Option<(u64, usize)> {
    // SAFETY: `base + UI_HUD_MGR` lies in the known build's `.data`; the
    // manager is checked before it is read through.
    unsafe {
        let mgr = ((base + UI_HUD_MGR) as *const u64).read_unaligned();
        if !ptr_ok(mgr) {
            return None;
        }
        let entries = ((mgr + 0x20) as *const u64).read_unaligned();
        let count = ((mgr + 0x28) as *const u16).read_unaligned() as usize;
        ((1..=4096).contains(&count) && ptr_ok(entries)).then_some((entries, count))
    }
}

/// Returns the verified build-1.0.2.1 title image base for read-only HUD queries,
/// independent of whether the direct look hook (`BASE`) is installed.
fn hud_query_base() -> usize {
    IMAGE_BASE.load(Ordering::Acquire)
}

/// Whether the title is currently in a pause, frontend, or shop menu.
pub fn is_menu_or_paused() -> bool {
    let base = hud_query_base();
    if base == 0 {
        return false;
    }
    // SAFETY: `IMAGE_BASE` is set only for the known build; the RVAs lie in its `.data`.
    unsafe {
        if *((base + UI_FRONTEND_ACTIVE) as *const u8) != 0
            || *((base + USER_PAUSE) as *const u8) != 0
            || *((base + MENU_PAUSE) as *const u8) != 0
            || *((base + SYS_PAUSE) as *const u8) != 0
            || ((base + LOCAL_PLAYER) as *const u64).read_unaligned() == 0
        {
            return true;
        }
        if let Some((entries, count)) = hud_table(base) {
            return hud_comp_visible(base, entries, count, HUD_PAUSE_MENU)
                || hud_comp_visible(base, entries, count, HUD_SHOP_MENU);
        }
    }
    false
}
/// Whether the title shows its weapon / equipment / radio wheel
/// (`hud_quick_select`), and no pause or shop menu.
pub fn is_radial_wheel_active() -> bool {
    let base = hud_query_base();
    if base == 0 {
        return false;
    }
    // SAFETY: `IMAGE_BASE` is set only for the known build; the RVAs lie in its `.data`.
    unsafe {
        if *((base + UI_FRONTEND_ACTIVE) as *const u8) != 0
            || *((base + USER_PAUSE) as *const u8) != 0
            || *((base + MENU_PAUSE) as *const u8) != 0
            || *((base + SYS_PAUSE) as *const u8) != 0
            || ((base + LOCAL_PLAYER) as *const u64).read_unaligned() == 0
        {
            return false;
        }
        if let Some((entries, count)) = hud_table(base) {
            if hud_comp_visible(base, entries, count, HUD_PAUSE_MENU)
                || hud_comp_visible(base, entries, count, HUD_SHOP_MENU)
            {
                return false;
            }
            return hud_comp_visible(base, entries, count, HUD_QUICK_SELECT);
        }
    }
    false
}

/// Whether `action_idx` (`0..CONTROL_ACTION_COUNT`) is mapped and active in
/// `CControl` at `ctrl` (matching `0x14501bdd0` + `0x14501bc50`).
unsafe fn control_action_active_at(ctrl: usize, action_idx: usize) -> bool {
    if action_idx >= CONTROL_ACTION_COUNT || !ptr_ok(ctrl as u64) {
        return false;
    }
    // SAFETY: caller verified `ctrl` points to a readable `CControl` block.
    unsafe {
        let entries = ((ctrl + CONTROL_ENTRIES_OFF) as *const u64).read_unaligned();
        if !ptr_ok(entries) {
            return false;
        }
        let cur_gen = ((ctrl + CONTROL_GEN_OFF) as *const u8).read();
        let map_at = ctrl + CONTROL_MAP_OFF + action_idx * 4;
        let slot = (map_at as *const u16).read_unaligned() as usize;
        let entry_gen = ((map_at + 2) as *const u8).read();
        if slot == 0 || slot >= CONTROL_MAX_SLOT || entry_gen == 0 || entry_gen != cur_gen {
            return false;
        }
        let entry = entries.wrapping_add((slot * CONTROL_ENTRY_STRIDE) as u64);
        if !ptr_ok(entry) {
            return false;
        }
        let flags = ((entry as usize) + CONTROL_ENTRY_FLAGS_OFF) as *const u8;
        (flags.read() & CONTROL_ENTRY_ACTIVE_BIT) != 0
    }
}

unsafe fn control_action_active(base: usize, action_idx: usize) -> bool {
    // SAFETY: `IMAGE_BASE` is set only for build 1.0.2.1; `CONTROL_MGR` lies in its `.data`.
    unsafe { control_action_active_at(base + CONTROL_MGR, action_idx) }
}

/// Whether a vertical shop / bar / purchase list menu is currently open, while
/// explicitly excluding the weapon/radio wheel, cellphone, map, and active
/// on-foot / driving gameplay.
pub fn is_vertical_list_menu_active() -> bool {
    let base = hud_query_base();
    if base == 0 || crate::mapmouse::is_map_active() {
        return false;
    }
    // SAFETY: `IMAGE_BASE` is set only for the known build; the RVAs lie in its `.data`.
    unsafe {
        if let Some((entries, count)) = hud_table(base) {
            if hud_comp_visible(base, entries, count, HUD_QUICK_SELECT)
                || hud_comp_visible(base, entries, count, HUD_CELLPHONE)
                || hud_comp_visible(base, entries, count, HUD_CELLPHONE_CAMERA)
                || hud_comp_visible(base, entries, count, HUD_MAP)
            {
                return false;
            }
            if hud_comp_visible(base, entries, count, HUD_SHOP_MENU) {
                return true;
            }
        }
        if ((base + LOCAL_PLAYER) as *const u64).read_unaligned() == 0 {
            return false;
        }
        control_action_active(base, ACT_GAME_MENU_UP)
            && control_action_active(base, ACT_GAME_MENU_DOWN)
            && !control_action_active(base, ACT_MOVE_LR)
            && !control_action_active(base, ACT_VEH_ACCELERATE)
    }
}

/// Whether the pool minigame's cue-aiming context (`INPUT_MINIGAME_POOL_ADJUST_AIM_LR`)
/// is currently active in `CControl` (and no pause/shop/wheel/map menu is open).
pub fn is_pool_aim_active() -> bool {
    let base = hud_query_base();
    if base == 0 || crate::mapmouse::is_map_active() || is_menu_or_paused() || is_radial_wheel_active() {
        return false;
    }
    // SAFETY: `IMAGE_BASE` is set only for the known build; `CONTROL_MGR` lies in its `.data`.
    unsafe { control_action_active(base, ACT_MINIGAME_POOL_ADJUST_AIM_LR) }
}

fn build_matches(blake3_hex: &str) -> bool {
    blake3_hex.to_ascii_lowercase().starts_with(BUILD_1_0_2_1)
}

/// Places the look hook when `XIAOHU_MOUSE_CAMERA=direct` and the image is
/// build 1.0.2.1 (both its BLAKE3 hash and its hook's prologue match).
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if !mouse::mnk_enabled() {
        return;
    }
    if !build_matches(blake3_hex) {
        if *WANTED {
            tracing::warn!(
                "mouse camera: not for this build; direct 1:1 camera stays off and the mouse stays on the right stick"
            );
        }
        return;
    }
    let found = bytes(base, LOOK_PULL, LOOK_PULL_PROLOGUE.len());
    if found != LOOK_PULL_PROLOGUE {
        if *WANTED {
            tracing::warn!(
                ?found,
                "mouse camera: the title's look function differs (another build?): the mouse stays on the right stick"
            );
        }
        return;
    }
    IMAGE_BASE.store(base, Ordering::Release);
    if !*WANTED {
        return;
    }
    let stub = match callhook::after_stub(look_returned) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!(error = %e, "mouse camera: no direct camera (after_stub failed)");
            return;
        }
    };
    AFTER.store(stub, Ordering::Relaxed);
    // SAFETY: the caller's promise; `hook_entry` checks the 8-byte prologue again.
    match unsafe { callhook::hook_entry(base + LOOK_PULL, &LOOK_PULL_PROLOGUE, look_entered) } {
        Ok(()) => {
            BASE.store(base, Ordering::Release);
            tracing::info!(
                at = format_args!("{:#x}", PREFERRED + LOOK_PULL),
                radians_per_count = *CAMERA_SENS,
                "mouse camera: direct 1:1 camera hook installed (XIAOHU_MOUSE_CAMERA=direct)"
            );
        }
        Err(e) => {
            tracing::warn!(error = %e, "mouse camera: hook not placed; the mouse stays on the right stick");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;

    use super::{
        BASE, BUILD_1_0_2_1, IMAGE_BASE, active, build_matches, camera_live, hud_query_base,
        parse_direct_camera,
    };

    static TEST_STATE_LOCK: Mutex<()> = Mutex::new(());

    /// The HUD names hash to the values the title's HUD manager keys by.
    #[test]
    fn hud_names_hash_to_the_titles_keys() {
        assert_eq!(super::HUD_QUICK_SELECT, 0x2c79_0e9c);
        assert_eq!(super::HUD_PAUSE_MENU, 0x01c4_6ad2);
        assert_eq!(super::HUD_SHOP_MENU, 0x4ce0_2008);
        assert_eq!(super::HUD_CELLPHONE, 0xc44a_10d7);
        assert_eq!(super::HUD_CELLPHONE_CAMERA, 0x85f4_84de);
        assert_eq!(super::HUD_MAP, 0x8646_b488);
    }

    #[test]
    fn control_action_active_checks_generation_slot_and_active_bit() {
        let mut ctrl = vec![0u8; super::CONTROL_MAP_OFF + super::CONTROL_ACTION_COUNT * 4];
        let mut entries = vec![0u8; 8 * super::CONTROL_ENTRY_STRIDE];
        let entries_ptr = entries.as_ptr() as u64;
        let ctrl_ptr = ctrl.as_ptr() as usize;

        // Wire entries pointer and current generation = 5.
        ctrl[super::CONTROL_ENTRIES_OFF..super::CONTROL_ENTRIES_OFF + 8]
            .copy_from_slice(&entries_ptr.to_le_bytes());
        ctrl[super::CONTROL_GEN_OFF] = 5;

        // Map pool aim action (770) to slot 3 with matching generation 5 and active bit 0x02.
        let map_off = super::CONTROL_MAP_OFF + super::ACT_MINIGAME_POOL_ADJUST_AIM_LR * 4;
        ctrl[map_off..map_off + 2].copy_from_slice(&3u16.to_le_bytes());
        ctrl[map_off + 2] = 5;
        entries[3 * super::CONTROL_ENTRY_STRIDE + super::CONTROL_ENTRY_FLAGS_OFF] =
            super::CONTROL_ENTRY_ACTIVE_BIT;

        // SAFETY: both buffers are valid heap allocations of the exact expected sizes.
        unsafe {
            assert!(super::control_action_active_at(
                ctrl_ptr,
                super::ACT_MINIGAME_POOL_ADJUST_AIM_LR
            ));
            // Unmapped action (slot 0) must be false.
            assert!(!super::control_action_active_at(ctrl_ptr, super::ACT_GAME_MENU_UP));
            // Out-of-bounds action index must be false.
            assert!(!super::control_action_active_at(ctrl_ptr, super::CONTROL_ACTION_COUNT));
        }

        // Clearing active bit (0x02) must mark the action inactive.
        entries[3 * super::CONTROL_ENTRY_STRIDE + super::CONTROL_ENTRY_FLAGS_OFF] = 0x01;
        unsafe {
            assert!(!super::control_action_active_at(
                ctrl_ptr,
                super::ACT_MINIGAME_POOL_ADJUST_AIM_LR
            ));
        }

        // Restoring active bit but bumping generation must mark the old slot stale/inactive.
        entries[3 * super::CONTROL_ENTRY_STRIDE + super::CONTROL_ENTRY_FLAGS_OFF] =
            super::CONTROL_ENTRY_ACTIVE_BIT;
        ctrl[super::CONTROL_GEN_OFF] = 6;
        unsafe {
            assert!(!super::control_action_active_at(
                ctrl_ptr,
                super::ACT_MINIGAME_POOL_ADJUST_AIM_LR
            ));
        }
    }

    #[test]
    fn camera_live_pauses_while_pool_aim_cached() {
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let now = super::now_us();
        let prev_base = super::BASE.swap(0x1000, Ordering::SeqCst);
        let prev_last = super::LAST_LOOK_US.swap(now, Ordering::SeqCst);
        let prev_wheel = super::RADIAL_WHEEL_CACHED.swap(false, Ordering::SeqCst);
        let prev_wheel_us = super::RADIAL_WHEEL_CACHED_US.swap(now, Ordering::SeqCst);
        let prev_pool = super::POOL_AIM_CACHED.swap(true, Ordering::SeqCst);
        let prev_pool_us = super::POOL_AIM_CACHED_US.swap(now, Ordering::SeqCst);

        assert!(!super::camera_live(), "pool aim must pause direct camera so mouse drives right_x");

        super::POOL_AIM_CACHED.store(false, Ordering::SeqCst);
        assert!(super::camera_live(), "direct camera resumes once pool aim ends");

        super::BASE.store(prev_base, Ordering::SeqCst);
        super::LAST_LOOK_US.store(prev_last, Ordering::SeqCst);
        super::RADIAL_WHEEL_CACHED.store(prev_wheel, Ordering::SeqCst);
        super::RADIAL_WHEEL_CACHED_US.store(prev_wheel_us, Ordering::SeqCst);
        super::POOL_AIM_CACHED.store(prev_pool, Ordering::SeqCst);
        super::POOL_AIM_CACHED_US.store(prev_pool_us, Ordering::SeqCst);
    }

    #[test]
    fn direct_camera_defaults_on_with_stick_opt_out() {
        assert!(parse_direct_camera(None));
        assert!(parse_direct_camera(Some("")));
        assert!(parse_direct_camera(Some("direct")));
        assert!(parse_direct_camera(Some("1")));
        assert!(parse_direct_camera(Some("native")));
        assert!(!parse_direct_camera(Some("stick")));
        assert!(!parse_direct_camera(Some("emulated")));
        assert!(!parse_direct_camera(Some("0")));
        assert!(!parse_direct_camera(Some("off")));
        assert!(!parse_direct_camera(Some("false")));
        assert!(!parse_direct_camera(Some(" OFF ")));
    }

    #[test]
    fn direct_camera_requires_matching_build_hash() {
        assert!(build_matches(BUILD_1_0_2_1));
        assert!(build_matches("B99F876B74D4A77Fdeadbeef"));
        assert!(!build_matches("0000000000000000"));
        assert!(!build_matches(""));
    }

    #[test]
    fn camera_live_is_true_immediately_after_fresh_last_look() {
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev_base = super::BASE.swap(0x1000, std::sync::atomic::Ordering::SeqCst);
        let prev_last = super::LAST_LOOK_US.swap(super::now_us(), std::sync::atomic::Ordering::SeqCst);
        let prev_wheel = super::RADIAL_WHEEL_CACHED.swap(false, std::sync::atomic::Ordering::SeqCst);
        let prev_wheel_us = super::RADIAL_WHEEL_CACHED_US.swap(super::now_us(), std::sync::atomic::Ordering::SeqCst);
        let live = super::camera_live();
        super::BASE.store(prev_base, std::sync::atomic::Ordering::SeqCst);
        super::LAST_LOOK_US.store(prev_last, std::sync::atomic::Ordering::SeqCst);
        super::RADIAL_WHEEL_CACHED.store(prev_wheel, std::sync::atomic::Ordering::SeqCst);
        super::RADIAL_WHEEL_CACHED_US.store(prev_wheel_us, std::sync::atomic::Ordering::SeqCst);
        assert!(live);
    }

    #[test]
    fn radial_wheel_hud_query_base_is_independent_of_direct_hook() {
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev_base = BASE.swap(0, Ordering::AcqRel);
        let prev_img = IMAGE_BASE.swap(0x14000_0000, Ordering::AcqRel);
        assert_eq!(hud_query_base(), 0x14000_0000);
        assert!(!active(), "direct look hook must still report inactive when BASE == 0");
        assert!(!camera_live(), "direct camera must remain inactive when BASE == 0");
        IMAGE_BASE.store(prev_img, Ordering::Release);
        BASE.store(prev_base, Ordering::Release);
    }
}
