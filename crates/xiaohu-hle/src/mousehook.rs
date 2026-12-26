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
//! holding `right_stick_mouse` (default Alt), in an activity that wants the
//! right stick for itself ([`stick_context`]), or while the title has not asked
//! for the camera lately (menus, the map), the mouse goes to the right stick
//! as before. Nothing is hooked unless M&K is enabled and the hook's prologue
//! matches that build's bytes.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use xiaohu_loader::callhook::{self, Regs};

use crate::modules::gameinput::mouse;
use crate::process_memory::peek;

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
/// `CControl`'s stacks of input contexts, as `0x1441cb7a0` reads the top of
/// one: how many stacks there are, then per stack how many contexts it holds
/// (u32) and where (a pointer, 4 bytes on). An entry is 16 bytes and starts
/// with the context's index (u16) in the table of records.
const CONTEXT_STACKS_OFF: usize = 0x0f44;
const CONTEXT_STACK_OFF: usize = 0x0f6c;
const CONTEXT_STACK_STRIDE: usize = 0x60;
const CONTEXT_ENTRY_SIZE: usize = 16;
const CONTEXT_TABLE_OFF: usize = 0x27d8;
const CONTEXT_RECORD_SIZE: usize = 0x98;
const CONTEXT_RECORD_HASH_OFF: usize = 0x84;
/// As many stacks as fit before the table's pointer.
pub(crate) const CONTEXT_MAX_STACKS: usize = 64;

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
/// Preserve recent direct-camera motion across a brief frame hitch.
const HITCH_US: u64 = 250_000;
/// The same while the title is still in that one frame
/// ([`crate::long_frame`]). A turn made longer ago is no longer wanted.
const LONG_FRAME_US: u64 = 1_000_000;
/// A second look camera that asks within this time gets the same motion.
const BLEND_US: u64 = 1_500;
/// Maximum age of the cached radial-wheel hint before falling back to a live HUD check.
const RADIAL_HINT_MAX_AGE_US: u64 = 50_000;

/// The mapped title image once its build-1.0.2.1 prologue matched (0: not matched).
/// Populated whenever MnK is enabled so HUD/wheel queries work under both
/// `XIAOHU_MOUSE_CAMERA=direct` and `XIAOHU_MOUSE_CAMERA=stick`.
static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
/// The image, once the direct-mouse look hook is in (0: not hooked).
static BASE: AtomicUsize = AtomicUsize::new(0);
/// True when `look_pull` is hooked in observe-only mode for pad Frame Warp
/// without M&K direct camera (`BASE == 0`).
static LOOK_OBSERVING: AtomicBool = AtomicBool::new(false);
static AFTER: AtomicUsize = AtomicUsize::new(0);
/// Last valid zoom scales read from `LookInputBlock` (`[+0x30]`, `[+0x34]`), as `f32` bits.
static LAST_ZOOM: [AtomicU32; 2] = [AtomicU32::new(0x3F80_0000), AtomicU32::new(0x3F80_0000)];

/// Monotonic mouse look accumulator and title pad-turn rate state for Frame Warp.
#[derive(Default)]
struct WarpLookTracker {
    cum_mouse: [f64; 2],
    pulled_cum: Option<[f64; 2]>,
    /// The title's own look turns, summed (the right stick's).
    cum_pad: [f64; 2],
    pad_block: usize,
    pad_last_us: u64,
    pad_dt_s: f32,
    pad_rate: [f32; 2],
    pad_stick_then: [f32; 2],
}

static WARP_LOOK: Mutex<WarpLookTracker> = Mutex::new(WarpLookTracker {
    cum_mouse: [0.0, 0.0],
    pulled_cum: None,
    cum_pad: [0.0, 0.0],
    pad_block: 0,
    pad_last_us: 0,
    pad_dt_s: 0.0,
    pad_rate: [0.0, 0.0],
    pad_stick_then: [0.0, 0.0],
});
/// Cached radial-wheel flag refreshed on the input poll so `look_returned`
/// avoids walking the HUD table on the camera thread.
static RADIAL_WHEEL_CACHED: AtomicBool = AtomicBool::new(false);
static RADIAL_WHEEL_CACHED_US: AtomicU64 = AtomicU64::new(0);
/// Cached pool-minigame aim flag (`INPUT_MINIGAME_POOL_ADJUST_AIM_LR` active)
/// refreshed on the input poll so `look_returned` pauses direct camera look
/// and lets mouse horizontal movement drive `right_x`.
static POOL_AIM_CACHED: AtomicBool = AtomicBool::new(false);
static POOL_AIM_CACHED_US: AtomicU64 = AtomicU64::new(0);
/// Whether an activity wants the right stick for itself ([`stick_context`]),
/// refreshed on the input poll.
static ACTIVITY_STICK_CACHED: AtomicBool = AtomicBool::new(false);
static ACTIVITY_STICK_CACHED_US: AtomicU64 = AtomicU64::new(0);
/// The contexts are looked at this often; the input poll is faster.
const CONTEXT_SCAN_US: u64 = 20_000;
static CONTEXT_SCAN_AT_US: AtomicU64 = AtomicU64::new(0);
/// Mouse counts not yet given to the camera, with when non-zero motion was
/// last received (µs since [`START`]; 0: none since the last clear).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Motion {
    dx: i32,
    dy: i32,
    last_us: u64,
}

impl Motion {
    const NONE: Self = Self {
        dx: 0,
        dy: 0,
        last_us: 0,
    };
}

/// One lock for the counts and their stamp: a packet, a hand-out and a clear
/// each see and leave the three together, so a hand-out is judged by the
/// stamp of the counts it takes. Held for a few loads and stores only; the
/// input thread is its one writer per packet.
static MOTION: Mutex<Motion> = Mutex::new(Motion::NONE);
/// When the title last asked for the camera (µs since [`START`]; 0: never).
static LAST_LOOK_US: AtomicU64 = AtomicU64::new(0);
/// The title's frame then ([`crate::long_frame::now`]).
static LAST_LOOK_FRAME: AtomicU64 = AtomicU64::new(0);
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
            std::env::var("XIAOHU_MOUSE_CAMERA")
                .or_else(|_| std::env::var("VICTORY_MOUSE_CAMERA"))
                .ok()
                .as_deref(),
        )
});
/// Radians per count at `sensitivity = 1.0` (`XIAOHU_MOUSE_CAMERA_SENS` / `VICTORY_MOUSE_CAMERA_SENS`).
static CAMERA_SENS: LazyLock<f32> = LazyLock::new(|| {
    std::env::var("XIAOHU_MOUSE_CAMERA_SENS")
        .or_else(|_| std::env::var("VICTORY_MOUSE_CAMERA_SENS"))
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

/// Result of probing the title's pause/shop HUD state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudMenuState {
    /// Title HUD probe is not available (e.g. another build or uninitialized image base):
    /// do not suppress vehicle overrides.
    Unavailable,
    /// HUD table resolved and no pause/shop menu is open.
    Closed,
    /// Frontend/pause flag or `pause_menu` / `shop_menu` component is visible.
    Open,
    /// HUD probe is active on build 1.0.2.1, but the local player pointer is
    /// null or `hud_table()` could not resolve: fail closed for vehicle overrides.
    Unknown,
}

impl HudMenuState {
    /// Whether vehicle keyboard overrides (`driving` / `flying`) must yield.
    pub fn blocks_vehicle_overrides(self) -> bool {
        matches!(self, Self::Open | Self::Unknown)
    }
}

/// Refreshes the cached HUD state `(radial_wheel, hud_menu)` from the input poll thread.
pub fn refresh_hud_state_cache() -> (bool, HudMenuState) {
    let (wheel, hud_menu) = query_hud_state();
    RADIAL_WHEEL_CACHED.store(wheel, Ordering::Relaxed);
    RADIAL_WHEEL_CACHED_US.store(now_us(), Ordering::Release);
    static LAST_HUD_MENU: AtomicU8 = AtomicU8::new(u8::MAX);
    note_hud_menu(&LAST_HUD_MENU, hud_menu);
    (wheel, hud_menu)
}

/// Logs `state` when it differs from the last one noted in `last`, and says
/// whether it did. The state decides whether the vehicle keys drive, and a
/// release build's log shows info lines only.
fn note_hud_menu(last: &AtomicU8, state: HudMenuState) -> bool {
    let changed = last.swap(state as u8, Ordering::Relaxed) != state as u8;
    if changed {
        tracing::info!(
            ?state,
            vehicle_keys_yield = state.blocks_vehicle_overrides(),
            "vehicle controls: pause / shop menu state changed"
        );
    }
    changed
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

/// What `XIAOHU_ACTIVITY_STICK` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivityStick {
    /// `0`: the mouse stays on the direct camera in every activity.
    Off,
    /// Unset or `1`: only the activities of [`StickContext::Stick`].
    On,
    /// `tools`: also those of [`StickContext::Maybe`] while no weapon is in hand.
    Tools,
    /// `all`: also [`StickContext::Maybe`] with a weapon in hand.
    All,
}

fn parse_activity_stick(value: Option<&str>) -> ActivityStick {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => ActivityStick::Off,
        Some("tools" | "tool") => ActivityStick::Tools,
        Some("all") => ActivityStick::All,
        _ => ActivityStick::On,
    }
}

static ACTIVITY_STICK: LazyLock<ActivityStick> =
    LazyLock::new(|| parse_activity_stick(std::env::var("XIAOHU_ACTIVITY_STICK").ok().as_deref()));

/// How sure it is that an input context of the title needs the mouse on the
/// right stick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StickContext {
    /// It has right-stick actions of its own (turn, pick a lock, script axes)
    /// and switches the look actions off: a pad cannot turn the camera there,
    /// so there is no aiming to lose.
    Stick,
    /// The look actions stay on, so the camera may be the player's: on the
    /// stick the mouse would feel softer. Whether such an activity needs the
    /// stick is not known; only on request.
    Maybe,
}

/// The contexts of build 1.0.2.1 (its input-context data) in which the right
/// stick is the activity's. Pool has its own rule ([`is_pool_aim_active`]).
fn stick_context(hash: u32) -> Option<StickContext> {
    match hash {
        // MINIGAME_ROTATE_RIGHT_STICK_*, the look actions off.
        0x1a77_3cee
        // SCRIPT_RIGHT_AXIS_*, the look actions off.
        | 0x243f_5354
        // LOCKPICK_RIGHT_*, LOCKPICK_SINGLE_STICK_*, both sticks: the look actions off.
        | 0x479a_57fa | 0xf4fd_c93b | 0xd8f9_e406 => Some(StickContext::Stick),
        // MOVE_* and MINIGAME_ROTATE_RIGHT_STICK_*; it leaves the look actions on.
        0x2374_45ed
        // AIM, ATTACK, LOOK_* / the same with MOVE_*, CONTEXT_RT and REVEAL_HUD.
        | 0xab2b_3010 | 0xdc45_d1f4 => Some(StickContext::Maybe),
        _ => None,
    }
}

/// Whether the mouse belongs on the right stick with these contexts on.
/// `unarmed` is asked only when it matters.
fn wants_stick(
    contexts: &[u32],
    setting: ActivityStick,
    unarmed: impl FnOnce() -> Option<bool>,
) -> bool {
    let has = |kind| contexts.iter().any(|&h| stick_context(h) == Some(kind));
    let maybe = || has(StickContext::Maybe);
    match setting {
        ActivityStick::Off => false,
        ActivityStick::On => has(StickContext::Stick),
        ActivityStick::Tools => has(StickContext::Stick) || (maybe() && unarmed() == Some(true)),
        ActivityStick::All => has(StickContext::Stick) || maybe(),
    }
}

/// The top context of each of `CControl`'s stacks at `ctrl`: how many went
/// into `out`. The stacks live on the heap and change on the title's thread,
/// so they are read with `read`, which fails instead of faulting.
///
/// # Safety
/// `ctrl` points to a readable `CControl` block.
unsafe fn active_contexts_at(
    ctrl: usize,
    read: impl Fn(usize, &mut [u8]) -> bool,
    out: &mut [u32; CONTEXT_MAX_STACKS],
) -> usize {
    // SAFETY: the caller's.
    unsafe { contexts_at(ctrl, read, out, |_| {}) }
}

/// So many contexts under the top one of a stack are looked at.
const CONTEXT_BELOW: usize = 7;

/// [`active_contexts_at`], and `below` gets each context that lies under the
/// top one of its stack: covered by another, but not over.
///
/// # Safety
/// As there.
unsafe fn contexts_at(
    ctrl: usize,
    read: impl Fn(usize, &mut [u8]) -> bool,
    out: &mut [u32; CONTEXT_MAX_STACKS],
    mut below: impl FnMut(u32),
) -> usize {
    // SAFETY: inside the block, as the caller promises.
    let (stacks, table) = unsafe {
        (
            ((ctrl + CONTEXT_STACKS_OFF) as *const u32).read_unaligned() as usize,
            ((ctrl + CONTEXT_TABLE_OFF) as *const u64).read_unaligned(),
        )
    };
    if !ptr_ok(table) {
        return 0;
    }
    // The hash of the context an entry stands for.
    let hash_of = |entry: &[u8]| {
        let index = u16::from_le_bytes([entry[0], entry[1]]);
        if index == u16::MAX {
            return None;
        }
        let mut hash = [0u8; 4];
        let record = table as usize + usize::from(index) * CONTEXT_RECORD_SIZE;
        (read(record + CONTEXT_RECORD_HASH_OFF, &mut hash) && hash != [0; 4])
            .then(|| u32::from_le_bytes(hash))
    };
    let mut found = 0;
    for i in 0..stacks.min(CONTEXT_MAX_STACKS) {
        let stack = ctrl + CONTEXT_STACK_OFF + i * CONTEXT_STACK_STRIDE;
        // SAFETY: as above.
        let (count, entries) = unsafe {
            (
                (stack as *const u32).read_unaligned() as usize,
                ((stack + 4) as *const u64).read_unaligned(),
            )
        };
        if !(1..=1024).contains(&count) || !ptr_ok(entries) {
            continue;
        }
        // The upper end of the stack, the top one last.
        let taken = count.min(CONTEXT_BELOW + 1);
        let mut bytes = [0u8; (CONTEXT_BELOW + 1) * CONTEXT_ENTRY_SIZE];
        let bytes = &mut bytes[..taken * CONTEXT_ENTRY_SIZE];
        if !read(entries as usize + (count - taken) * CONTEXT_ENTRY_SIZE, bytes) {
            continue;
        }
        let (under, top) = bytes.split_at((taken - 1) * CONTEXT_ENTRY_SIZE);
        if let Some(hash) = hash_of(top) {
            out[found] = hash;
            found += 1;
        }
        under
            .chunks_exact(CONTEXT_ENTRY_SIZE)
            .filter_map(hash_of)
            .for_each(&mut below);
    }
    found
}

/// The input contexts on now, from the image at `base` alone: no hook of the
/// mouse's needs to be there. How many went into `out`; `below` gets those
/// another one covers.
///
/// # Safety
/// `base` is the mapped 1.0.2.1 image.
pub(crate) unsafe fn contexts_on(
    base: usize,
    out: &mut [u32; CONTEXT_MAX_STACKS],
    below: impl FnMut(u32),
) -> usize {
    // SAFETY: `CONTROL_MGR` lies in that build's `.data`.
    unsafe { contexts_at(base + CONTROL_MGR, crate::process_memory::copy, out, below) }
}

/// The game groups of the title's activities (`crate::inputrules::Context::group`).
const ACTIVITY_GROUPS: [u32; 3] = [0x1ce0_4f7f, 0x5920_67fd, 0xf37c_6bae];

/// Logs the activity contexts that are on when they change, so that a release
/// log names the activity a player could not use the mouse in.
fn note_activity_contexts(contexts: &[u32], mouse_on_stick: bool) {
    const MAX_LINES: u32 = 200;
    /// The contexts logged last, when, and how many lines so far.
    static LAST: Mutex<(Vec<u32>, u64, u32)> = Mutex::new((Vec::new(), 0, 0));
    let mut on: Vec<u32> = contexts
        .iter()
        .copied()
        .filter(|&h| {
            stick_context(h).is_some()
                || crate::inputrules::context(h).is_some_and(|c| ACTIVITY_GROUPS.contains(&c.group))
        })
        .collect();
    on.sort_unstable();
    on.dedup();
    let now = now_us();
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last.0 == on
        || last.2 >= MAX_LINES
        || (last.1 != 0 && now.saturating_sub(last.1) < 1_000_000)
    {
        return;
    }
    tracing::info!(
        contexts = %on.iter().map(|h| format!("{h:08X}")).collect::<Vec<_>>().join(" "),
        mouse_on_stick,
        title_asks_for_look = look_live_at(now),
        "activity controls: input contexts changed"
    );
    *last = (on, now, last.2 + 1);
}

/// Refreshes, from the input poll thread, whether an activity wants the mouse
/// on the right stick. `playing` is false in menus, on the map, on the weapon
/// wheel and while the keyboard drives or flies: the contexts are not looked
/// at then.
pub fn refresh_activity_stick(playing: bool) -> bool {
    let base = hud_query_base();
    if base == 0 || !playing || *ACTIVITY_STICK == ActivityStick::Off {
        ACTIVITY_STICK_CACHED.store(false, Ordering::Relaxed);
        return false;
    }
    let now = now_us();
    let mut wants = ACTIVITY_STICK_CACHED.load(Ordering::Relaxed);
    if now.saturating_sub(CONTEXT_SCAN_AT_US.load(Ordering::Relaxed)) >= CONTEXT_SCAN_US {
        CONTEXT_SCAN_AT_US.store(now, Ordering::Relaxed);
        let mut contexts = [0u32; CONTEXT_MAX_STACKS];
        // SAFETY: `IMAGE_BASE` is set only for the known build; `CONTROL_MGR` lies in its `.data`.
        let n = unsafe {
            active_contexts_at(base + CONTROL_MGR, crate::process_memory::copy, &mut contexts)
        };
        wants = wants_stick(&contexts[..n], *ACTIVITY_STICK, crate::vehicle::is_unarmed);
        note_activity_contexts(&contexts[..n], wants);
    }
    ACTIVITY_STICK_CACHED.store(wants, Ordering::Relaxed);
    ACTIVITY_STICK_CACHED_US.store(now, Ordering::Release);
    wants
}

fn cached_activity_stick() -> bool {
    let last = ACTIVITY_STICK_CACHED_US.load(Ordering::Acquire);
    last != 0
        && now_us().saturating_sub(last) <= RADIAL_HINT_MAX_AGE_US
        && ACTIVITY_STICK_CACHED.load(Ordering::Relaxed)
}

/// Converts raw mouse counts `(dx, dy)` into `[heading, pitch]` radians using
/// sensitivity `sens`, per-axis title zoom scales `zoom`, and Y-axis inversion.
/// World is Z-up, right-handed: `+dx` (right) turns clockwise (`-heading`),
/// `-dy` (up) raises pitch (`+pitch`).
fn look_turn(dx: i32, dy: i32, sens: f32, zoom: [f32; 2], invert_y: bool) -> [f32; 2] {
    let dh = -(dx as f32) * sens * zoom[0];
    let dp = if invert_y { dy as f32 } else { -(dy as f32) } * sens * zoom[1];
    [dh, dp]
}

/// Extrapolates a pad right-stick camera turn from the title's observed angular
/// rate `[rad/s]` over `elapsed_s`, scaled per axis by how far the stick stands
/// now compared to when the title last sampled it (`0` if released or reversed,
/// capped at `1.5x` if pushed further).
fn project_pad_turn(
    rate: [f32; 2],
    elapsed_s: f32,
    stick_then: [f32; 2],
    stick_now: [f32; 2],
) -> [f32; 2] {
    if !elapsed_s.is_finite() || elapsed_s <= 0.0 {
        return [0.0, 0.0];
    }
    let axis = |i: usize| {
        let r = rate[i];
        let then = stick_then[i];
        let now = stick_now[i];
        if !r.is_finite() || !then.is_finite() || !now.is_finite() {
            return 0.0;
        }
        if then.abs() < 0.05 || now * then <= 0.0 {
            return 0.0;
        }
        let scale = (now / then).clamp(0.0, 1.5);
        r * elapsed_s * scale
    };
    [axis(0), axis(1)]
}

/// Records the title's own `(dHeading, dPitch)` delta from `look_pull` (before
/// direct mouse counts are added) so Frame Warp can continue a held right-stick
/// turn smoothly between ticks.
fn note_title_pad_turn(block: usize, delta: [f32; 2]) {
    let now = now_us();
    let stick = crate::modules::gameinput::pad_right_stick();
    let mut tracker = WARP_LOOK.lock().unwrap_or_else(|e| e.into_inner());
    let same_camera = tracker.pad_block == block || tracker.pad_block == 0;
    if same_camera && tracker.pad_last_us != 0 {
        let dt_us = now.saturating_sub(tracker.pad_last_us);
        // Ignore blend-camera double-calls (< 1.5 ms) and stale pauses (> 100 ms).
        if dt_us >= BLEND_US && dt_us <= LIVE_US {
            let dt_s = dt_us as f32 * 1.0e-6;
            if delta[0].is_finite() && delta[1].is_finite() {
                tracker.pad_dt_s = dt_s;
                tracker.pad_rate = [delta[0] / dt_s, delta[1] / dt_s];
                tracker.pad_stick_then = stick;
                tracker.cum_pad[0] += f64::from(delta[0]);
                tracker.cum_pad[1] += f64::from(delta[1]);
            }
            tracker.pad_last_us = now;
            tracker.pad_block = block;
        } else if dt_us > LIVE_US {
            tracker.pad_dt_s = 0.0;
            tracker.pad_rate = [0.0, 0.0];
            tracker.pad_stick_then = stick;
            tracker.pad_last_us = now;
            tracker.pad_block = block;
        }
    } else {
        tracker.pad_block = block;
        tracker.pad_last_us = now;
        tracker.pad_dt_s = 0.0;
        tracker.pad_rate = [0.0, 0.0];
        tracker.pad_stick_then = stick;
    }
}

/// Returns the live mouse + pad look sample for Frame Warp, or `None` while
/// any menu, map, pause screen, radial wheel, pool aim, or F1 overlay is open
/// or the title has not polled the camera recently.
fn frame_warp_look_sample() -> Option<xiaohu_gpu::framewarp::LookSample> {
    if BASE.load(Ordering::Acquire) == 0 && !LOOK_OBSERVING.load(Ordering::Acquire) {
        return None;
    }
    if crate::settings::is_open()
        || crate::mapmouse::is_map_active()
        || is_menu_or_paused()
        || cached_radial_wheel_active()
        || cached_pool_aim_active()
        || is_vertical_list_menu_active()
    {
        return None;
    }
    let now = now_us();
    let last_look = LAST_LOOK_US.load(Ordering::Relaxed);
    if last_look == 0 || now.saturating_sub(last_look) >= LIVE_US {
        return None;
    }
    let mouse_active = camera_live() && mouse::mouse_captured();
    let zoom = LAST_ZOOM
        .each_ref()
        .map(|z| f32::from_bits(z.load(Ordering::Relaxed)));
    let mouse_pending = if mouse_active {
        let (dx, dy) = {
            let m = MOTION.lock().unwrap_or_else(|e| e.into_inner());
            (m.dx, m.dy)
        };
        look_turn(
            dx,
            dy,
            *CAMERA_SENS * mouse::camera_look_sensitivity(),
            zoom,
            mouse::look_invert_y(),
        )
    } else {
        [0.0, 0.0]
    };
    let stick_now = crate::modules::gameinput::pad_right_stick();
    let (mouse_cumulative, pad_turn) = {
        let tracker = WARP_LOOK.lock().unwrap_or_else(|e| e.into_inner());
        let pad_elapsed = if tracker.pad_last_us != 0 && tracker.pad_dt_s > 0.0 {
            let raw = now.saturating_sub(tracker.pad_last_us) as f32 * 1.0e-6;
            raw.min(tracker.pad_dt_s).min(0.05)
        } else {
            0.0
        };
        let pad = project_pad_turn(
            tracker.pad_rate,
            pad_elapsed,
            tracker.pad_stick_then,
            stick_now,
        );
        (tracker.cum_mouse, pad)
    };
    let pad_active = !mouse::right_stick_mouse_active()
        && (pad_turn[0] != 0.0
            || pad_turn[1] != 0.0
            || stick_now[0].abs() >= 0.05
            || stick_now[1].abs() >= 0.05
            || !mouse_active);
    Some(xiaohu_gpu::framewarp::LookSample {
        mouse_active,
        mouse_pending,
        mouse_cumulative,
        pad_active,
        pad_turn,
    })
}

/// What the tick that just ended used: the look turns its `look_pull` took
/// and where the player stands (for stamping frame builds in
/// `xiaohu_gpu::framewarp`, on the title's update thread).
fn frame_warp_stamp() -> xiaohu_gpu::framewarp::FrameStamp {
    let (mouse, pad) = {
        let tracker = WARP_LOOK.lock().unwrap_or_else(|e| e.into_inner());
        (tracker.pulled_cum, tracker.cum_pad)
    };
    let base = IMAGE_BASE.load(Ordering::Acquire);
    xiaohu_gpu::framewarp::FrameStamp {
        mouse: mouse.filter(|_| BASE.load(Ordering::Acquire) != 0),
        pad,
        // SAFETY: `IMAGE_BASE` is set only for the matched build's image.
        player: if base == 0 { None } else { unsafe { crate::vehicle::player_on_foot_at(base) } },
        first_person: crate::firstperson::in_view(),
    }
}

/// Raw mouse motion (counts), from `WM_INPUT` while the mouse is captured.
pub fn add_motion(dx: i32, dy: i32) {
    if BASE.load(Ordering::Relaxed) != 0 && (dx != 0 || dy != 0) {
        add_motion_at(dx, dy, now_us());
        if xiaohu_gpu::framewarp::asked() {
            let zoom = LAST_ZOOM
                .each_ref()
                .map(|z| f32::from_bits(z.load(Ordering::Relaxed)));
            let [dh, dp] = look_turn(
                dx,
                dy,
                *CAMERA_SENS * mouse::camera_look_sensitivity(),
                zoom,
                mouse::look_invert_y(),
            );
            if dh.is_finite() && dp.is_finite() {
                let mut tracker = WARP_LOOK.lock().unwrap_or_else(|e| e.into_inner());
                tracker.cum_mouse[0] += f64::from(dh);
                tracker.cum_mouse[1] += f64::from(dp);
            }
        }
    }
}

/// [`add_motion`] for a packet received at `now`: its counts and its stamp
/// go in together.
fn add_motion_at(dx: i32, dy: i32, now: u64) {
    let mut motion = MOTION.lock().unwrap_or_else(|e| e.into_inner());
    motion.dx = motion.dx.wrapping_add(dx);
    motion.dy = motion.dy.wrapping_add(dy);
    motion.last_us = now;
}

/// Drops motion not yet given to the camera (the mouse was let go), with its
/// stamp.
pub fn clear_motion() {
    *MOTION.lock().unwrap_or_else(|e| e.into_inner()) = Motion::NONE;
}

/// Whether the mouse turns the camera directly now: the hook is in, the
/// title asked for the camera recently (or recent motion crossed a short frame
/// hitch), no weapon / radio wheel is open, pool cue aiming is not active, no
/// activity wants the right stick ([`stick_context`]), and `right_stick_mouse`
/// (default Alt) is not held. Otherwise the mouse goes
/// to the right stick.
///
/// The 250 ms hitch grace deliberately does not query pause/shop menu or map
/// state on the camera hook. If one opens mid-hitch, direct motion can remain live
/// until that grace expires; radial-wheel, pool-aim, and right-stick suppression
/// remain immediate.
pub fn camera_live() -> bool {
    if BASE.load(Ordering::Relaxed) == 0 || mouse::right_stick_mouse_active() {
        return false;
    }
    look_live_at(now_us())
        && !cached_radial_wheel_active()
        && !cached_pool_aim_active()
        && !cached_activity_stick()
}

/// [`camera_live`]'s timing at `now`: the title asked for the camera within
/// [`LIVE_US`], or within [`HITCH_US`] with mouse motion in the last
/// [`LIVE_US`], or is still in the frame it last did ([`in_long_frame`]).
fn look_live_at(now: u64) -> bool {
    let last = LAST_LOOK_US.load(Ordering::Relaxed);
    let frame = LAST_LOOK_FRAME.load(Ordering::Relaxed);
    let (gap_us, motion_age_us) = motion_timing(now, last, || {
        MOTION.lock().unwrap_or_else(|e| e.into_inner()).last_us
    });
    last != 0 && (motion_fresh(gap_us, motion_age_us) || in_long_frame(gap_us, frame))
}

/// Whether the title, which asked for the camera `gap_us` ago at `frame`, has
/// not come to ask again because one frame takes that long. All motion since
/// is the player's turn of the camera then, however old.
fn in_long_frame(gap_us: u64, frame: u64) -> bool {
    gap_us < LONG_FRAME_US && crate::long_frame::still(frame)
}

/// Notes that the title asked for the camera at `now`; when it did last and
/// at which frame.
fn note_look(now: u64) -> (u64, u64) {
    let frame = LAST_LOOK_FRAME.swap(crate::long_frame::now(), Ordering::Relaxed);
    (LAST_LOOK_US.swap(now, Ordering::Relaxed), frame)
}

/// A normal look interval is live; after a hitch, recent physical motion is
/// required to keep camera control through a brief frame gap.
fn motion_timing(now: u64, last_look: u64, last_motion: impl FnOnce() -> u64) -> (u64, u64) {
    let gap_us = now.saturating_sub(last_look);
    let motion_age_us = if last_look == 0 || gap_us < LIVE_US {
        0
    } else {
        let last_motion = last_motion();
        if last_motion == 0 {
            u64::MAX
        } else {
            now.saturating_sub(last_motion)
        }
    };
    (gap_us, motion_age_us)
}

fn motion_fresh(gap_us: u64, motion_age_us: u64) -> bool {
    gap_us < LIVE_US || (gap_us < HITCH_US && motion_age_us < LIVE_US)
}

/// The motion since the last hand-out; repeated for the second camera that
/// asks within [`BLEND_US`]. Motion gathered while the camera was not asked
/// for is dropped unless it is fresh enough for the bounded hitch grace or all
/// of it fell into one long frame; stale
/// menu/map input therefore cannot jump the view when camera control resumes.
fn take_motion(block: usize) -> (i32, i32) {
    take_motion_at(block, now_us())
}

/// [`take_motion`] for a look at `now`.
fn take_motion_at(block: usize, now: u64) -> (i32, i32) {
    let (last, frame) = note_look(now);
    let mut latch = BLEND_LATCH.lock().unwrap_or_else(|e| e.into_inner());
    let (last_block, last_us, last_dx, last_dy) = *latch;
    if block != last_block && last_block != 0 && now.saturating_sub(last_us) < BLEND_US {
        return (last_dx, last_dy);
    }
    // Both counts leave with the stamp they are judged by, in one step: a
    // packet lands wholly before this hand-out or wholly after it. The stamp
    // stays for `camera_live`. Lock order: BLEND_LATCH, then MOTION (only
    // here are both held).
    let (dx, dy, last_motion) = {
        let mut motion = MOTION.lock().unwrap_or_else(|e| e.into_inner());
        let taken = (motion.dx, motion.dy, motion.last_us);
        (motion.dx, motion.dy) = (0, 0);
        taken
    };
    let (gap_us, motion_age_us) = motion_timing(now, last, || last_motion);
    let fresh = motion_fresh(gap_us, motion_age_us) || in_long_frame(gap_us, frame);
    let (dx, dy) = if last != 0 && fresh { (dx, dy) } else { (0, 0) };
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

    // Observe the title's own pad/stick turn written by `look_pull` BEFORE we
    // add direct mouse deltas, so Frame Warp works smoothly with a gamepad too.
    if xiaohu_gpu::framewarp::asked() {
        // SAFETY: `block` is the live `LookInputBlock` whose callee just filled `+0x00..+0x08`.
        let delta = unsafe {
            [
                (block as *const f32).read_unaligned(),
                (block as *const u8).add(4).cast::<f32>().read_unaligned(),
            ]
        };
        note_title_pad_turn(block as usize, delta);
    }

    // Observe-only mode (pad Frame Warp without M&K direct camera): never write to `block`.
    if BASE.load(Ordering::Relaxed) == 0 {
        note_look(now_us());
        return;
    }

    if !mouse::mouse_captured() {
        clear_motion();
        note_look(now_us());
        return;
    }
    if cached_radial_wheel_active()
        || cached_pool_aim_active()
        || cached_activity_stick()
        || mouse::right_stick_mouse_active()
    {
        clear_motion();
        return;
    }
    let (dx, dy) = take_motion(block as usize);
    if xiaohu_gpu::framewarp::asked() {
        let mut tracker = WARP_LOOK.lock().unwrap_or_else(|e| e.into_inner());
        tracker.pulled_cum = Some(tracker.cum_mouse);
    }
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
            LAST_ZOOM[0].store(sx.to_bits(), Ordering::Relaxed);
            LAST_ZOOM[1].store(sy.to_bits(), Ordering::Relaxed);
            let [dh, dp] = look_turn(dx, dy, sens, [sx, sy], invert_y);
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
    // SAFETY: the caller checked `entries` points at a table of `count` entries.
    let shown = unsafe { hud_part::<false>(base, entries, count, hash, &AtomicU32::new(NO_PLACE)) };
    shown.unwrap_or(false)
}

const NO_PLACE: u32 = u32::MAX;

/// The same, read as `SAFE` says ([`peek`]); `None` where that fails. `place`
/// is where the part stood in the table when it was looked for last, or
/// [`NO_PLACE`]: looked at first, it saves most of the reads.
unsafe fn hud_part<const SAFE: bool>(
    base: usize,
    entries: u64,
    count: usize,
    hash: u32,
    place: &AtomicU32,
) -> Option<bool> {
    // SAFETY: the caller's; each pointer is checked before it is read through.
    unsafe {
        let entry = |at: usize| entries + (at * 16) as u64;
        let (mut lo, mut hi) = (0usize, count);
        let mut mid = place.load(Ordering::Relaxed) as usize;
        if mid >= hi {
            mid = hi / 2;
        }
        while lo < hi {
            match peek::<SAFE, u32>(entry(mid))?.cmp(&hash) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    place.store(mid as u32, Ordering::Relaxed);
                    let comp = peek::<SAFE, u64>(entry(mid) + 8)?;
                    if !ptr_ok(comp) {
                        return Some(false);
                    }
                    let vtbl = peek::<SAFE, u64>(comp)?;
                    if !ptr_ok(vtbl)
                        || peek::<SAFE, u64>(vtbl + 0x28)? != (base + HUD_STD_STATE_VFN) as u64
                    {
                        return Some(false);
                    }
                    // At +0x38 a u16 that has to be 0, at +0x3a a byte: 2.
                    let [vis, state] = peek::<SAFE, [u32; 2]>(comp + 0x34)?;
                    return Some(
                        state & 0x00ff_ffff == 0x0002_0000 && ((vis & 2) != 0 || (vis & 1) == 0),
                    );
                }
            }
            mid = lo + (hi - lo) / 2;
        }
        Some(false)
    }
}

/// The HUD table, when it is there: `(entries, count)`.
unsafe fn hud_table<const SAFE: bool>(base: usize) -> Option<(u64, usize)> {
    // SAFETY: `base + UI_HUD_MGR` lies in the known build's `.data`; the
    // manager is checked before it is read through.
    unsafe {
        let mgr = ((base + UI_HUD_MGR) as *const u64).read_unaligned();
        if !ptr_ok(mgr) {
            return None;
        }
        let entries = peek::<SAFE, u64>(mgr + 0x20)?;
        let count = usize::from(peek::<SAFE, u16>(mgr + 0x28)?);
        ((1..=4096).contains(&count) && ptr_ok(entries)).then_some((entries, count))
    }
}

/// Whether the HUD shows its pause menu, its shop menu and its part "map", from
/// the image at `base` alone. `None` where the HUD is not there, or goes away
/// while it is read: the title takes it down on a thread of its own (a load, an
/// end), so each step goes through the kernel.
///
/// # Safety
/// `base` is the mapped 1.0.2.1 image.
pub(crate) unsafe fn menus_shown(base: usize) -> Option<[bool; 3]> {
    static PLACES: [AtomicU32; 3] = [const { AtomicU32::new(NO_PLACE) }; 3];
    let mut shown = [false; 3];
    // SAFETY: the caller's.
    unsafe {
        let (entries, count) = hud_table::<true>(base)?;
        let parts = [HUD_PAUSE_MENU, HUD_SHOP_MENU, HUD_MAP];
        for ((shown, part), place) in shown.iter_mut().zip(parts).zip(&PLACES) {
            *shown = hud_part::<true>(base, entries, count, part, place)?;
        }
    }
    Some(shown)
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
        if let Some((entries, count)) = hud_table::<false>(base) {
            return hud_comp_visible(base, entries, count, HUD_PAUSE_MENU)
                || hud_comp_visible(base, entries, count, HUD_SHOP_MENU);
        }
    }
    false
}
/// Classifies `(radial_wheel_active, HudMenuState)` from probe inputs so unit
/// tests can cover every fallback path without live title memory.
fn resolve_hud_state(
    hook_active: bool,
    pause_flag: bool,
    has_local_player: bool,
    table_result: Option<(bool, bool)>,
) -> (bool, HudMenuState) {
    if !hook_active {
        return (false, HudMenuState::Unavailable);
    }
    if pause_flag {
        return (false, HudMenuState::Open);
    }
    if !has_local_player {
        return (false, HudMenuState::Unknown);
    }
    match table_result {
        Some((_, true)) => (false, HudMenuState::Open),
        Some((wheel, false)) => (wheel, HudMenuState::Closed),
        None => (false, HudMenuState::Unknown),
    }
}

/// Queries `(radial_wheel_active, hud_menu_state)` from the title's HUD flags and table.
fn query_hud_state() -> (bool, HudMenuState) {
    let base = hud_query_base();
    if base == 0 {
        return resolve_hud_state(false, false, false, None);
    }
    // SAFETY: `IMAGE_BASE` is set only for the known build; the RVAs lie in its `.data`.
    unsafe {
        let pause_flag = *((base + UI_FRONTEND_ACTIVE) as *const u8) != 0
            || *((base + USER_PAUSE) as *const u8) != 0
            || *((base + MENU_PAUSE) as *const u8) != 0
            || *((base + SYS_PAUSE) as *const u8) != 0;
        if pause_flag {
            return resolve_hud_state(true, true, false, None);
        }
        let has_local_player = ((base + LOCAL_PLAYER) as *const u64).read_unaligned() != 0;
        if !has_local_player {
            return resolve_hud_state(true, false, false, None);
        }
        let table_result = hud_table::<false>(base).map(|(entries, count)| {
            let menu_or_shop = hud_comp_visible(base, entries, count, HUD_PAUSE_MENU)
                || hud_comp_visible(base, entries, count, HUD_SHOP_MENU);
            let wheel = !menu_or_shop && hud_comp_visible(base, entries, count, HUD_QUICK_SELECT);
            (wheel, menu_or_shop)
        });
        resolve_hud_state(true, false, true, table_result)
    }
}

/// Whether the title shows its weapon / equipment / radio wheel
/// (`hud_quick_select`), and no pause or shop menu.
pub fn is_radial_wheel_active() -> bool {
    query_hud_state().0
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
        if let Some((entries, count)) = hud_table::<false>(base) {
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
    let mnk = mouse::mnk_enabled();
    let warp_needed = xiaohu_gpu::framewarp::env_requested();
    if !mnk && !warp_needed {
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
    let direct_mouse = mnk && *WANTED;
    if !direct_mouse && !warp_needed {
        return;
    }
    let stub = match callhook::after_stub(look_returned) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!(error = %e, "mouse camera: no look hook (after_stub failed)");
            return;
        }
    };
    AFTER.store(stub, Ordering::Relaxed);
    xiaohu_gpu::framewarp::set_look_source(frame_warp_look_sample, frame_warp_stamp);
    // SAFETY: the caller's promise; `hook_entry` checks the 8-byte prologue again.
    match unsafe { callhook::hook_entry(base + LOOK_PULL, &LOOK_PULL_PROLOGUE, look_entered) } {
        Ok(()) => {
            if direct_mouse {
                BASE.store(base, Ordering::Release);
                tracing::info!(
                    at = format_args!("{:#x}", PREFERRED + LOOK_PULL),
                    radians_per_count = *CAMERA_SENS,
                    "mouse camera: direct 1:1 camera hook installed (XIAOHU_MOUSE_CAMERA=direct)"
                );
            } else {
                LOOK_OBSERVING.store(true, Ordering::Release);
                tracing::info!(
                    at = format_args!("{:#x}", PREFERRED + LOOK_PULL),
                    "frame warp: look hook installed in observe-only mode for gamepad camera turns"
                );
            }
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
        BASE, BUILD_1_0_2_1, HudMenuState, IMAGE_BASE, active, build_matches, camera_live,
        hud_query_base, note_hud_menu, parse_direct_camera, resolve_hud_state,
    };

    static TEST_STATE_LOCK: Mutex<()> = Mutex::new(());

    /// The timing tests' "now" (µs since `START`): they pass fixed times to the
    /// `_at` functions, so no assertion depends on the wall clock.
    const NOW: u64 = 10_000_000;

    struct SavedMotionState {
        last_look: u64,
        last_frame: u64,
        motion: super::Motion,
        blend: (usize, u64, i32, i32),
    }

    impl SavedMotionState {
        fn capture() -> Self {
            Self {
                last_look: super::LAST_LOOK_US.load(Ordering::SeqCst),
                last_frame: super::LAST_LOOK_FRAME.load(Ordering::SeqCst),
                motion: *super::MOTION.lock().unwrap_or_else(|e| e.into_inner()),
                blend: *super::BLEND_LATCH.lock().unwrap_or_else(|e| e.into_inner()),
            }
        }
    }

    impl Drop for SavedMotionState {
        fn drop(&mut self) {
            super::LAST_LOOK_US.store(self.last_look, Ordering::SeqCst);
            super::LAST_LOOK_FRAME.store(self.last_frame, Ordering::SeqCst);
            *super::MOTION.lock().unwrap_or_else(|e| e.into_inner()) = self.motion;
            *super::BLEND_LATCH.lock().unwrap_or_else(|e| e.into_inner()) = self.blend;
        }
    }

    /// The last look and the last motion as ages before [`NOW`], the counts
    /// waiting, and no second-camera latch.
    fn set_motion_state(last_look_age: u64, last_motion_age: Option<u64>, dx: i32, dy: i32) {
        super::LAST_LOOK_US.store(NOW - last_look_age, Ordering::SeqCst);
        *super::MOTION.lock().unwrap_or_else(|e| e.into_inner()) = super::Motion {
            dx,
            dy,
            last_us: last_motion_age.map_or(0, |age| NOW - age),
        };
        *super::BLEND_LATCH.lock().unwrap_or_else(|e| e.into_inner()) = (0, 0, 0, 0);
    }

    #[test]
    fn motion_fresh_preserves_recent_input_across_short_hitches_only() {
        assert!(super::motion_fresh(super::LIVE_US - 1, u64::MAX));
        assert!(super::motion_fresh(super::LIVE_US, super::LIVE_US - 1));
        assert!(super::motion_fresh(super::HITCH_US - 1, super::LIVE_US - 1));
        assert!(!super::motion_fresh(super::LIVE_US, super::LIVE_US));
        assert!(!super::motion_fresh(super::HITCH_US, 0));
        assert!(!super::motion_fresh(super::HITCH_US + 1, 0));
    }

    #[test]
    fn take_motion_preserves_fresh_counts_across_a_150ms_hitch_once() {
        let _input = super::mouse::test_lock();
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _saved = SavedMotionState::capture();
        set_motion_state(150_000, None, 0, 0);
        super::add_motion_at(17, -9, NOW - (super::LIVE_US - 1));

        assert!(super::look_live_at(NOW));
        assert_eq!(super::take_motion_at(0x1000, NOW), (17, -9));
        assert_eq!(super::take_motion_at(0x1000, NOW), (0, 0));
    }

    #[test]
    fn take_motion_drops_stale_or_missing_motion_stamps() {
        let _input = super::mouse::test_lock();
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _saved = SavedMotionState::capture();

        for (block, look_age, motion_age) in [
            (0x1000, 150_000, Some(super::LIVE_US)),
            (0x1001, 150_000, None),
            (0x1002, super::HITCH_US, Some(0)),
        ] {
            set_motion_state(look_age, motion_age, 17, -9);
            assert!(!super::look_live_at(NOW));
            assert_eq!(super::take_motion_at(block, NOW), (0, 0));
            assert_eq!(super::take_motion_at(block, NOW + 8_000), (0, 0));
        }
    }

    #[test]
    fn a_turn_made_in_one_long_frame_is_kept_and_one_made_in_a_menu_is_not() {
        use crate::long_frame::tests::{FRAME, with_frames};
        let _input = super::mouse::test_lock();
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _saved = SavedMotionState::capture();
        // Turned early in a frame of 400 ms, then the hand rested.
        let take = |look_age: u64, frames_since: u64| {
            let mut taken = (false, (0, 0));
            with_frames(100, || {
                set_motion_state(look_age, Some(look_age - 20_000), 17, -9);
                super::LAST_LOOK_FRAME.store(100, Ordering::SeqCst);
                FRAME.set(Some(100 + frames_since));
                taken = (super::look_live_at(NOW), super::take_motion_at(0x1000, NOW));
                assert_eq!(super::LAST_LOOK_FRAME.load(Ordering::SeqCst), 100 + frames_since);
            });
            taken
        };
        assert_eq!(take(400_000, 2), (true, (17, -9)));
        assert_eq!(take(400_000, 4), (false, (0, 0)), "the title went on without the camera");
        assert_eq!(take(super::LONG_FRAME_US, 0), (false, (0, 0)), "too long ago to be wanted");
    }

    #[test]
    fn clear_motion_resets_freshness_and_disables_hitch_camera_grace() {
        let _input = super::mouse::test_lock();
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _saved = SavedMotionState::capture();
        set_motion_state(150_000, Some(10_000), 17, -9);
        assert!(super::look_live_at(NOW));

        super::clear_motion();

        assert_eq!(
            *super::MOTION.lock().unwrap_or_else(|e| e.into_inner()),
            super::Motion::NONE
        );
        assert!(!super::look_live_at(NOW));
        assert_eq!(super::take_motion_at(0x1000, NOW), (0, 0));
    }

    #[test]
    fn a_packet_lands_wholly_before_or_after_a_hand_out() {
        let _input = super::mouse::test_lock();
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _saved = SavedMotionState::capture();

        set_motion_state(150_000, Some(200_000), 17, 0);
        super::add_motion_at(0, 9, NOW);
        assert_eq!(super::take_motion_at(0x1000, NOW), (17, 9));
        assert_eq!(
            super::take_motion_at(0x2000, NOW + super::BLEND_US - 1),
            (17, 9)
        );
        assert_eq!(super::take_motion_at(0x1000, NOW + 8_000), (0, 0));

        set_motion_state(150_000, Some(200_000), 17, 0);
        assert_eq!(super::take_motion_at(0x1000, NOW), (0, 0));
        super::add_motion_at(0, 9, NOW);
        assert_eq!(super::take_motion_at(0x1000, NOW + 8_000), (0, 9));
        assert_eq!(super::take_motion_at(0x1000, NOW + 16_000), (0, 0));
    }

    #[test]
    fn a_concurrent_packet_never_splits_a_hand_out() {
        let _input = super::mouse::test_lock();
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _saved = SavedMotionState::capture();

        let stop = std::sync::atomic::AtomicBool::new(false);
        let split = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    super::add_motion_at(0, 9, NOW);
                }
            });
            let split = (0..20_000).find_map(|_| {
                set_motion_state(150_000, Some(200_000), 17, 0);
                let taken = super::take_motion_at(0x1000, NOW);
                let whole = matches!(taken, (0, 0) | (17, 9..)) && taken.1 % 9 == 0;
                (!whole).then_some(taken)
            });
            stop.store(true, Ordering::Relaxed);
            split
        });
        assert_eq!(split, None, "a hand-out split a packet from its stamp");
    }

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
    fn activity_stick_setting_is_on_unless_told_otherwise() {
        use super::{ActivityStick, parse_activity_stick};
        for on in [None, Some(""), Some("1"), Some("on")] {
            assert_eq!(parse_activity_stick(on), ActivityStick::On, "{on:?}");
        }
        for off in ["0", " OFF ", "false", "no"] {
            assert_eq!(parse_activity_stick(Some(off)), ActivityStick::Off, "{off}");
        }
        assert_eq!(parse_activity_stick(Some("All")), ActivityStick::All);
        assert_eq!(parse_activity_stick(Some("tools")), ActivityStick::Tools);
    }

    #[test]
    fn only_activities_without_a_camera_take_the_mouse_unless_asked() {
        use super::{ActivityStick::*, wants_stick};
        let on_foot = crate::namehash::joaat("OnFoot");
        let armed = || Some(false);
        let unarmed = || Some(true);
        // Plain play, and pool, which has a rule of its own.
        assert!(!wants_stick(&[], On, unarmed));
        assert!(!wants_stick(&[on_foot, 0xb452_c1da], All, unarmed));
        // Turn, lock and script-stick activities with the look actions off:
        // whatever is in hand.
        for h in [0x1a77_3cee, 0x243f_5354, 0x479a_57fa, 0xf4fd_c93b, 0xd8f9_e406] {
            assert!(wants_stick(&[on_foot, h], On, armed), "{h:08x}");
            assert!(!wants_stick(&[on_foot, h], Off, unarmed), "{h:08x}");
        }
        // The look actions are on: the exact camera stays, unless asked for.
        for h in [0x2374_45ed, 0xab2b_3010, 0xdc45_d1f4] {
            assert!(!wants_stick(&[on_foot, h], On, unarmed), "{h:08x}");
            assert!(wants_stick(&[on_foot, h], Tools, unarmed), "{h:08x}");
            assert!(!wants_stick(&[on_foot, h], Tools, armed), "{h:08x}");
            assert!(!wants_stick(&[on_foot, h], Tools, || None), "{h:08x}");
            assert!(wants_stick(&[on_foot, h], All, armed), "{h:08x}");
        }
    }

    /// The table names contexts the title's own data has, each in a group that
    /// the log line covers.
    #[test]
    fn stick_contexts_are_the_titles() {
        for h in [
            0x1a77_3cee_u32, 0x2374_45ed, 0x243f_5354, 0x479a_57fa, 0xf4fd_c93b, 0xd8f9_e406,
            0xab2b_3010, 0xdc45_d1f4,
        ] {
            assert!(super::stick_context(h).is_some(), "{h:08x}");
            let c = crate::inputrules::context(h).unwrap_or_else(|| panic!("{h:08x} unknown"));
            assert!(super::ACTIVITY_GROUPS.contains(&c.group), "{h:08x} group {:08x}", c.group);
        }
    }

    #[test]
    fn active_contexts_are_the_tops_of_the_stacks() {
        use super::*;
        let mut ctrl = vec![0u8; CONTEXT_TABLE_OFF + 8];
        let mut table = vec![0u64; 4 * CONTEXT_RECORD_SIZE / 8];
        let base = table.as_mut_ptr() as usize;
        for (i, hash) in [0x11u32, 0xab2b_3010, 0x33].into_iter().enumerate() {
            let at = i * CONTEXT_RECORD_SIZE + CONTEXT_RECORD_HASH_OFF;
            // SAFETY: inside `table`, which holds four records.
            unsafe { ((base + at) as *mut u32).write_unaligned(hash) };
        }
        // Stack 0: two contexts, the second on top. Stack 1: empty. Stack 2:
        // its top has no record. Stack 3: one context.
        let two = [[0u64, 0], [1, 0]];
        let none = [[u64::from(u16::MAX), 0]];
        let one = [[2u64, 0]];
        let put = |ctrl: &mut [u8], i: usize, n: u32, at: usize| {
            let o = CONTEXT_STACK_OFF + i * CONTEXT_STACK_STRIDE;
            ctrl[o..o + 4].copy_from_slice(&n.to_le_bytes());
            ctrl[o + 4..o + 12].copy_from_slice(&(at as u64).to_le_bytes());
        };
        put(&mut ctrl, 0, 2, two.as_ptr() as usize);
        put(&mut ctrl, 2, 1, none.as_ptr() as usize);
        put(&mut ctrl, 3, 1, one.as_ptr() as usize);
        // Beyond the number of stacks: never read.
        put(&mut ctrl, 4, 1, one.as_ptr() as usize);
        ctrl[CONTEXT_STACKS_OFF..CONTEXT_STACKS_OFF + 4].copy_from_slice(&4u32.to_le_bytes());
        ctrl[CONTEXT_TABLE_OFF..CONTEXT_TABLE_OFF + 8].copy_from_slice(&(base as u64).to_le_bytes());

        let read = |at: usize, out: &mut [u8]| {
            // SAFETY: the test's own buffers.
            out.copy_from_slice(unsafe { std::slice::from_raw_parts(at as *const u8, out.len()) });
            true
        };
        let mut out = [0u32; CONTEXT_MAX_STACKS];
        // SAFETY: `ctrl` covers every offset read.
        let n = unsafe { active_contexts_at(ctrl.as_ptr() as usize, read, &mut out) };
        assert_eq!(out[..n], [0xab2b_3010, 0x33]);
        // The one that another covers is found too, but is no top one.
        let mut covered = Vec::new();
        // SAFETY: as above.
        let n = unsafe {
            super::contexts_at(ctrl.as_ptr() as usize, read, &mut out, |h| covered.push(h))
        };
        assert_eq!(out[..n], [0xab2b_3010, 0x33]);
        assert_eq!(covered, [0x11]);
        // A stack that went away meanwhile gives nothing, not a fault.
        // SAFETY: as above.
        let n = unsafe { active_contexts_at(ctrl.as_ptr() as usize, |_, _| false, &mut out) };
        assert_eq!(n, 0);
    }

    /// The HUD's table as the title keeps it, and taken away while it is read.
    #[cfg(windows)]
    #[test]
    fn the_huds_menus_are_read_without_a_fault_when_it_goes_away() {
        use std::sync::atomic::AtomicU32;
        let mut arena = vec![0u8; super::UI_HUD_MGR + 16];
        let base = arena.as_ptr() as usize;
        let vtbl: [u64; 6] = [0, 0, 0, 0, 0, (base + super::HUD_STD_STATE_VFN) as u64];
        // A part that is ready: shown, or (`vis` 1) not.
        let part = |vis: u32| {
            let mut comp = vec![0u64; 8];
            comp[0] = vtbl.as_ptr() as u64;
            // +0x34 the visibility, +0x38 a u16 of 0, +0x3a the byte 2.
            comp[6] = u64::from(vis) << 32;
            comp[7] = 0x0002_0000;
            comp
        };
        let (shown, hidden) = (part(2), part(1));
        let mut table: Vec<[u64; 2]> = (1..200u64).map(|i| [i * 0x0100_0001, 0]).collect();
        for (hash, comp) in [
            (super::HUD_PAUSE_MENU, &hidden),
            (super::HUD_SHOP_MENU, &shown),
            (super::HUD_MAP, &hidden),
        ] {
            table.push([u64::from(hash), comp.as_ptr() as u64]);
        }
        table.sort_unstable();
        let mut mgr = vec![0u64; 6];
        mgr[4] = table.as_ptr() as u64;
        mgr[5] = table.len() as u64;
        let put = |arena: &mut [u8], at: u64| {
            arena[super::UI_HUD_MGR..super::UI_HUD_MGR + 8].copy_from_slice(&at.to_le_bytes());
        };
        // SAFETY: `arena` covers the manager's slot; the rest is read through
        // the kernel, or is there.
        let menus = || unsafe { super::menus_shown(base) };
        assert_eq!(menus(), None, "no HUD");
        put(&mut arena, mgr.as_ptr() as u64);
        for _ in 0..2 {
            // The second time from the places noted in the first.
            assert_eq!(menus(), Some([false, true, false]));
        }
        // SAFETY: the table and its parts are there.
        let raw = |hash: u32| unsafe {
            super::hud_comp_visible(base, table.as_ptr() as u64, table.len(), hash)
        };
        assert!(raw(super::HUD_SHOP_MENU) && !raw(super::HUD_PAUSE_MENU) && !raw(0x7777));
        // A place that is another part's now is no answer.
        let place = AtomicU32::new(3);
        // SAFETY: as above.
        let found = unsafe {
            let at = table.as_ptr() as u64;
            super::hud_part::<true>(base, at, table.len(), super::HUD_SHOP_MENU, &place)
        };
        assert_eq!(found, Some(true));
        // The end of the address space, where nothing is ever mapped: the
        // table is gone, then the manager.
        mgr[4] = 0x7fff_ffff_0000;
        put(&mut arena, mgr.as_ptr() as u64);
        assert_eq!(menus(), None);
        put(&mut arena, 0x7fff_ffff_0000);
        assert_eq!(menus(), None);
    }

    #[test]
    fn camera_live_pauses_while_an_activity_has_the_stick() {
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let now = super::now_us();
        let base = super::BASE.swap(0x1000, Ordering::SeqCst);
        let look = super::LAST_LOOK_US.swap(now, Ordering::SeqCst);
        let wheel = super::RADIAL_WHEEL_CACHED.swap(false, Ordering::SeqCst);
        let wheel_us = super::RADIAL_WHEEL_CACHED_US.swap(now, Ordering::SeqCst);
        let on = super::ACTIVITY_STICK_CACHED.swap(true, Ordering::SeqCst);
        let on_us = super::ACTIVITY_STICK_CACHED_US.swap(now, Ordering::SeqCst);

        let during = super::camera_live();
        super::ACTIVITY_STICK_CACHED.store(false, Ordering::SeqCst);
        let after = super::camera_live();

        super::BASE.store(base, Ordering::SeqCst);
        super::LAST_LOOK_US.store(look, Ordering::SeqCst);
        super::RADIAL_WHEEL_CACHED.store(wheel, Ordering::SeqCst);
        super::RADIAL_WHEEL_CACHED_US.store(wheel_us, Ordering::SeqCst);
        super::ACTIVITY_STICK_CACHED.store(on, Ordering::SeqCst);
        super::ACTIVITY_STICK_CACHED_US.store(on_us, Ordering::SeqCst);
        assert!(!during, "the activity's stick gets the mouse");
        assert!(after, "the direct camera is back once the activity ends");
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
    fn frame_warp_look_turn_and_pad_projection_handle_hold_release_reversal_and_cap() {
        let near = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6;
        // Mouse right (+dx) turns clockwise (-heading), mouse up (-dy) raises pitch (+pitch).
        assert!(near(super::look_turn(10, -4, 0.001, [1.0, 0.5], false), [-0.01, 0.002]));
        assert!(near(super::look_turn(0, -4, 0.001, [1.0, 1.0], true), [0.0, -0.004]));

        // Pad held steady: rate * elapsed.
        assert!(near(
            super::project_pad_turn([2.0, -1.0], 0.02, [1.0, -0.5], [1.0, -0.5]),
            [0.04, -0.02]
        ));
        // Pad released or reversed: zero turn.
        assert!(near(
            super::project_pad_turn([2.0, -1.0], 0.02, [1.0, -0.5], [0.0, 0.5]),
            [0.0, 0.0]
        ));
        // Pad pushed further: capped at 1.5x.
        assert!(near(
            super::project_pad_turn([2.0, 0.0], 0.02, [0.4, 0.0], [1.0, 0.0]),
            [0.06, 0.0]
        ));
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

    #[test]
    fn resolve_hud_state_handles_unknown_table_and_uninstalled_hook() {
        assert_eq!(
            resolve_hud_state(false, false, false, None),
            (false, HudMenuState::Unavailable)
        );
        assert!(!HudMenuState::Unavailable.blocks_vehicle_overrides());

        assert_eq!(
            resolve_hud_state(true, true, false, None),
            (false, HudMenuState::Open)
        );
        assert!(HudMenuState::Open.blocks_vehicle_overrides());

        assert_eq!(
            resolve_hud_state(true, false, false, None),
            (false, HudMenuState::Unknown)
        );
        assert!(HudMenuState::Unknown.blocks_vehicle_overrides());

        assert_eq!(
            resolve_hud_state(true, false, true, None),
            (false, HudMenuState::Unknown)
        );

        assert_eq!(
            resolve_hud_state(true, false, true, Some((false, true))),
            (false, HudMenuState::Open)
        );
        assert_eq!(
            resolve_hud_state(true, false, true, Some((true, false))),
            (true, HudMenuState::Closed)
        );
        assert!(!HudMenuState::Closed.blocks_vehicle_overrides());
        assert_eq!(
            resolve_hud_state(true, false, true, Some((false, false))),
            (false, HudMenuState::Closed)
        );
    }

    /// The menu state is logged once per change: the first state, then only a
    /// different one.
    #[test]
    fn hud_menu_state_is_noted_only_when_it_changes() {
        let last = std::sync::atomic::AtomicU8::new(u8::MAX);
        assert!(note_hud_menu(&last, HudMenuState::Closed), "first state");
        assert!(!note_hud_menu(&last, HudMenuState::Closed), "same state");
        assert!(note_hud_menu(&last, HudMenuState::Open), "menu opened");
        assert!(note_hud_menu(&last, HudMenuState::Unknown), "HUD unreadable");
        assert!(
            !note_hud_menu(&last, HudMenuState::Unknown),
            "still unreadable"
        );
        assert!(note_hud_menu(&last, HudMenuState::Closed), "menu closed");
    }
}
