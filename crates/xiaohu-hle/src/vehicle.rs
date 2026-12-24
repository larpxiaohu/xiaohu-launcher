//! Opt-in vehicle and weapon-state helpers for mouse and keyboard, build 1.0.2.1 only
//! (RVAs from the preferred base `0x140000000`; the image's BLAKE3 hash is
//! checked, and the bytes of the one call hooked). Never installed when M&K is off.
//!
//! - Keyboard driving (`controls.ini` / `bindings.ini` `keyboard_driving = 1`, or
//!   `XIAOHU_KEYBOARD_DRIVING=1` / `VICTORY_KEYBOARD_DRIVING=1`): in the driver's
//!   seat of a car, boat or bike (not an aircraft), move up / down (W / S) drive
//!   gas / brake, Shift / Ctrl lean, Space is handbrake (yielding to X in cinematic
//!   camera for auto-drive), and LMB fires RB without RMB strobing the wheel.
//! - Pilot-seat flight keys (`flight_*` / `flight_gear` in `controls.ini`,
//!   bound by the Classic PC controls profile, unbound by default): in the
//!   pilot's seat of a plane or helicopter the keys send the title's aircraft
//!   pad inputs (W / S throttle, A / D rudder, numpad / IJKL pitch and roll, ...);
//!   [`seat`]'s `AircraftPilot` turns them on.
//! - Vehicle camera auto-center (`vehicle_auto_center = on|auto|off`, or
//!   `XIAOHU_VEHICLE_AUTO_CENTER` / `VICTORY_VEHICLE_AUTO_CENTER`, live-cycled
//!   with `F8`): for mouse and keyboard control, hooks the follow camera's
//!   auto-center update; `auto` holds the camera free for 1.5 s after mouse
//!   motion, `off` holds it while in a vehicle, and `on` keeps the title's
//!   default behaviour. Gamepad control keeps the title's own follow/auto-center
//!   setting.
//! - Equipped weapon hash read: used by opt-in `lmb_melee` and `ads_sensitivity`.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use xiaohu_loader::callhook::{self, Regs};

use crate::modules::gameinput::mouse::{self, AutoCenterMode, ControlsMode};
use crate::modules::gameinput::{self, LastInput};

/// The first 16 hex digits of build 1.0.2.1's BLAKE3 hash.
const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";

const UI_FRONTEND_ACTIVE: usize = 0x0984_8c01;
const USER_PAUSE: usize = 0x0abb_e2e0;
const MENU_PAUSE: usize = 0x0abb_e2e1;
const SYS_PAUSE: usize = 0x0744_6278;
const LOCAL_PLAYER: usize = 0x0ab5_6e38;

/// The follow camera's call to its auto-center update
/// (`0x1407c5ee1: call 0x140b69900`).
const AUTO_CENTER_CALL_SITE: usize = 0x007c_5ee1;
const AUTO_CENTER_UPDATE: usize = 0x00b6_9900;
/// The title's own camera settings for a car (its Camera page): follow speed
/// sideways, follow speed up and down, follow delay, each an `i32` of 0 to 10.
/// The auto-center update multiplies its springs by the speeds, so at 0 it
/// moves nothing: whoever is not held by us has the title's setting obeyed.
const FOLLOW_SETTINGS: [usize; 3] = [0x0a94_5174, 0x0a94_5178, 0x0a94_5184];
/// Camera director globals (`camInterface`).
const CAM_GAMEPLAY_DIRECTOR: usize = 0x099f_ece8;
const CAM_CINEMATIC_DIRECTOR: usize = 0x098c_1470;
const CAM_CINEMATIC_ALT_DIRECTOR: usize = 0x098c_1478;
const CAM_DOMINANT_DIRECTOR: usize = 0x098c_14e8;
/// `camBaseDirector::m_RenderState` (`0=rendering, 1=in, 2=out, 3=not rendering`).
const CAM_DIR_RENDER_STATE_OFF: u64 = 0x258;
const CAM_DIR_PAUSED_OFF: u64 = 0x25e;
/// In `auto` mode, hold the vehicle camera free for 1.5 s after mouse motion,
/// then let the title smoothly auto-center behind the vehicle.
const AUTO_CENTER_IDLE_DELAY_US: u64 = 1_500_000;

const ENTITY_TYPE_VEHICLE: u8 = 2;
const ENTITY_TYPE_PED: u8 = 3;
/// An entity's place in the world, packed ([`unpack_place`]).
const ENTITY_PLACE_OFF: u64 = 0x70;
const INVALID_HANDLE_IDX: u32 = 0x0001_ffff;
/// The vehicle's model info (`[veh + 0x20]`): `(u8 [+0x99] & 7) == 5` is a
/// vehicle's; `u32 [+0x1dc]` its type (`0=car, 1=plane, 2=quad, 5=heli,
/// 6=blimp, 7=bike, 8=bicycle, 9..=11=boat, 12..=13=train`).
const MODEL_TYPE_MASK: u8 = 0x07;
const MODEL_TYPE_VEHICLE: u8 = 5;
const VEH_MODEL_TYPE_OFF: u64 = 0x1dc;
const VEH_TYPE_AIRCRAFT_MASK: u32 = 0x62;
const VEH_TYPE_BOAT_MASK: u32 = 0x0e00;
/// The peds' component table: stride (u32), map (*u16), pools.
const PED_COMP_STRIDE: usize = 0x0abb_eecc;
const PED_COMP_MAP: usize = 0x0abb_eed8;
const PED_COMP_POOLS: usize = 0x0abb_eee8;
const PED_COMP_VEH_ALT: usize = 0x46;
const PED_COMP_VEHICLE: usize = 0x47;
const PED_COMP_WEAPON: usize = 0x4b;
const PED_WEAPON_HASH_OFF: u64 = 0x1714;
const WEAPON_UNARMED_HASH: u32 = 0xa271_9263;
const PED_IN_VEHICLE_BIT: u32 = 0x20;
/// The ped pool, and the entity pools' ped entry.
const PED_POOL: usize = 0x0abb_6918;
const ENTITY_POOL_PED: usize = 0x0abb_e7d8;
/// The per-entity-type component registry; `+0x77` the seat component's slot.
const GLOBAL_COMP_REGISTRY: usize = 0x0abb_f3b0;
const GLOBAL_COMP_REG_STRIDE: usize = 0x238;
const VEH_SEAT_COMP_SLOT_OFF: usize = 0x77;

/// The image, once it is known to be build 1.0.2.1 and a feature is on (0: off).
static BASE: AtomicUsize = AtomicUsize::new(0);
/// Read-only gameplay/vehicle state base for adaptive triggers & trigger trace
/// (does not flip `active()` / `keyboard_driving()`, and installs no hooks).
static TELEMETRY_BASE: AtomicUsize = AtomicUsize::new(0);
/// The image is build 1.0.2.1 and its base is known: the seat can be read.
static BUILD_OK: AtomicBool = AtomicBool::new(false);
static AC_AFTER: AtomicUsize = AtomicUsize::new(0);
static AC_HOOKED: AtomicBool = AtomicBool::new(false);
static AUTO_CENTER_MODE: AtomicU8 = AtomicU8::new(AutoCenterMode::On as u8);
static LAST_MOUSE_MOVE_US: AtomicU64 = AtomicU64::new(0);
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn now_us() -> u64 {
    START.elapsed().as_micros() as u64 + 1
}

/// Records live mouse motion for `vehicle_auto_center = auto` (1.5 s hold).
pub fn note_mouse_motion() {
    if AC_HOOKED.load(Ordering::Relaxed)
        && AUTO_CENTER_MODE.load(Ordering::Relaxed) == AutoCenterMode::Auto as u8
    {
        LAST_MOUSE_MOVE_US.store(now_us(), Ordering::Relaxed);
    }
}

/// As if the hook were installed, for a test in a process of its own.
#[cfg(all(windows, test))]
pub(crate) fn set_hooked_for_test() {
    AC_HOOKED.store(true, Ordering::Relaxed);
}

/// Whether the vehicle camera auto-center call hook is installed (`F8` cycling available).
pub fn auto_center_hook_active() -> bool {
    AC_HOOKED.load(Ordering::Relaxed)
}

/// Whether the title's camera is driven by keyboard or mouse input rather
/// than a gamepad. Vehicle auto-center override belongs to mouse and
/// keyboard controls; a gamepad keeps the title's Follow Speed setting.
fn keyboard_or_mouse_controls(controls: ControlsMode, last: Option<LastInput>) -> bool {
    controls != ControlsMode::Pad && matches!(last, None | Some(LastInput::KeyboardMouse))
}

fn should_bypass_auto_center_at(
    mode: AutoCenterMode,
    last_move_us: u64,
    now: u64,
    controls: ControlsMode,
    last: Option<LastInput>,
) -> bool {
    if !keyboard_or_mouse_controls(controls, last) {
        return false;
    }
    match mode {
        AutoCenterMode::Off => true,
        AutoCenterMode::On => false,
        AutoCenterMode::Auto => {
            last_move_us != 0 && now.saturating_sub(last_move_us) < AUTO_CENTER_IDLE_DELAY_US
        }
    }
}

pub(crate) fn should_bypass_auto_center() -> bool {
    let mode = AutoCenterMode::from_u8(AUTO_CENTER_MODE.load(Ordering::Relaxed));
    should_bypass_auto_center_at(
        mode,
        LAST_MOUSE_MOVE_US.load(Ordering::Relaxed),
        now_us(),
        mouse::controls_mode(),
        gameinput::camera_input(),
    )
}

/// Updates the live vehicle camera auto-center mode (used by the F1 Controls page).
pub fn set_auto_center_mode(mode: AutoCenterMode) {
    AUTO_CENTER_MODE.store(mode as u8, Ordering::Release);
}

/// Cycles vehicle camera auto-center mode live (`F8`: `auto -> off -> on -> auto`).
pub fn cycle_auto_center() -> AutoCenterMode {
    let mut cur = AUTO_CENTER_MODE.load(Ordering::Acquire);
    let next = loop {
        let next_mode = match AutoCenterMode::from_u8(cur) {
            AutoCenterMode::Auto => AutoCenterMode::Off,
            AutoCenterMode::Off => AutoCenterMode::On,
            AutoCenterMode::On => AutoCenterMode::Auto,
        };
        match AUTO_CENTER_MODE.compare_exchange_weak(
            cur,
            next_mode as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => break next_mode,
            Err(observed) => cur = observed,
        }
    };
    tracing::info!(
        mode = next.as_str(),
        "vehicle controls: camera auto-center cycled (F8)"
    );
    next
}

thread_local! {
    /// Auto-center updates under way on this thread, bypassed:
    /// `(real_ret, auto_center, heading, pitch)`.
    static AC_CALLS: RefCell<Vec<(u64, u64, f32, f32)>> = const { RefCell::new(Vec::new()) };
}

fn seat_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = xiaohu_core::switch::on("XIAOHU_SEAT_TRACE") || xiaohu_core::switch::on("VICTORY_SEAT_TRACE");
        tracing::info!(enabled, "XIAOHU_SEAT_TRACE");
        enabled
    })
}

/// Where the local player sits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Seat {
    #[default]
    None,
    Driver,
    BoatDriver,
    AircraftPilot,
    Passenger,
}

/// Read-only snapshot of gameplay/vehicle state for adaptive triggers and tracing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GameplayState {
    /// Whether build 1.0.2.1 telemetry is available.
    pub valid: bool,
    /// Active gameplay (not paused, not in frontend/map, local player present).
    pub in_play: bool,
    /// Vehicle seat (`None` on foot or out of play).
    pub seat: Seat,
    /// Cinematic / non-gameplay camera active (e.g. cutscenes, cinematic cam).
    pub cinematic: bool,
}

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

fn ptr_ok_u16(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 1) == 0
}

/// Whether build 1.0.2.1 vehicle/weapon state helpers are active (`BASE` set).
pub fn active() -> bool {
    BASE.load(Ordering::Acquire) != 0
}

/// Keyboard driving is active (the build is known and the option is enabled).
pub fn keyboard_driving() -> bool {
    BUILD_OK.load(Ordering::Acquire) && mouse::keyboard_driving_wanted()
}

/// Enables read-only gameplay/vehicle telemetry (`gameplay_state`) for build
/// 1.0.2.1 without installing any hook or changing M&K `active()` / `keyboard_driving()`.
///
/// # Safety
/// `base` is the mapped title image.
pub unsafe fn enable_telemetry(blake3_hex: &str, base: usize) {
    if blake3_hex.to_ascii_lowercase().starts_with(BUILD_1_0_2_1) {
        TELEMETRY_BASE.store(base, Ordering::Release);
    }
}

/// Turns on vehicle/weapon helpers when M&K is enabled and the image is
/// build 1.0.2.1 (`blake3_hex`). Leaves controller-only sessions untouched.
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if !mouse::mnk_enabled() {
        return;
    }
    let driving = mouse::keyboard_driving_wanted();
    let ac_mode = mouse::vehicle_auto_center_mode();
    let hook_auto_center = ac_mode != AutoCenterMode::On || crate::mousehook::active();
    let weapon_read = mouse::weapon_read_wanted();
    let flight_keys = mouse::flight_keys_wanted();
    if !blake3_hex.to_ascii_lowercase().starts_with(BUILD_1_0_2_1) {
        if driving || hook_auto_center || weapon_read || flight_keys {
            tracing::warn!(
                "vehicle controls: not for this build, keyboard driving and the auto-center switch stay off"
            );
        }
        return;
    }
    // Always record `BASE` for this build (when M&K is enabled) so keyboard
    // driving can be turned on live from the menu while playing: the seat is
    // read only when a feature that needs it is on.
    BASE.store(base, Ordering::Release);
    BUILD_OK.store(true, Ordering::Release);
    AUTO_CENTER_MODE.store(ac_mode as u8, Ordering::Release);
    if driving {
        tracing::info!(
            "vehicle controls: keyboard driving on (W / S are gas / brake at the wheel)"
        );
    }
    if hook_auto_center {
        // SAFETY: the caller's promise.
        unsafe { install_auto_center(base, ac_mode) };
    }
}

/// # Safety
/// As [`install`].
unsafe fn install_auto_center(base: usize, mode: AutoCenterMode) {
    let stub = match callhook::after_stub(ac_returned) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!(error = %e, "vehicle controls: auto-center not hooked (after_stub failed)");
            return;
        }
    };
    AC_AFTER.store(stub, Ordering::Relaxed);
    // SAFETY: the caller's promise; `redirect_call` checks the 5 bytes are
    // that call before it writes anything.
    match unsafe {
        callhook::redirect_call(
            base + AUTO_CENTER_CALL_SITE,
            base + AUTO_CENTER_UPDATE,
            ac_entered,
        )
    } {
        Ok(()) => {
            AC_HOOKED.store(true, Ordering::Release);
            tracing::info!(
                mode = mode.as_str(),
                "vehicle controls: camera auto-center hook installed (F8 cycles auto/off/on)"
            );
        }
        Err(e) => {
            tracing::warn!(error = %e, "vehicle controls: auto-center call not hooked, the title's auto-center stays")
        }
    }
}

/// Before the auto-center update `(rcx = auto_center, dl = flag)`: when it is
/// to be bypassed, the heading / pitch it follows now are kept and its
/// return taken, so [`ac_returned`] can put them back.
unsafe extern "C" fn ac_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved volatile registers and stack return slot.
    let regs = unsafe { &mut *regs };
    let Ok(Some((h, p))) = std::panic::catch_unwind(|| auto_center_state(regs.rcx, regs.rdx))
    else {
        return;
    };
    AC_CALLS.with(|c| c.borrow_mut().push((regs.ret, regs.rcx, h, p)));
    regs.ret = AC_AFTER.load(Ordering::Relaxed) as u64;
}

unsafe extern "C" fn ac_returned(_rax: u64, slot: *mut u64) {
    let Some((ret, ac, h, p)) = AC_CALLS.with(|c| c.borrow_mut().pop()) else {
        crate::hook_return_lost("the vehicle camera auto-center hook (vehicle)");
    };
    // SAFETY: the after stub's return-address slot on the stack.
    unsafe { *slot = ret };
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: `ac` was checked in `auto_center_state` for this call.
        unsafe { hold(ac, h, p) };
    });
}

/// Notes the title's follow settings and says whether they are new. A log then
/// tells a camera that stays where it is by the title's setting (speed 0) from
/// one that we hold.
fn follow_settings_changed(last: &Mutex<Option<[i32; 3]>>, now: [i32; 3]) -> bool {
    last.lock().unwrap_or_else(|e| e.into_inner()).replace(now) != Some(now)
}

fn note_follow_settings() {
    static LAST: Mutex<Option<[i32; 3]>> = Mutex::new(None);
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    // SAFETY: `BASE` is set only for build 1.0.2.1; the three lie in its `.data`.
    let now = FOLLOW_SETTINGS.map(|at| unsafe { ((base + at) as *const i32).read_unaligned() });
    if follow_settings_changed(&LAST, now) {
        let [speed, speed_up_down, delay] = now;
        tracing::info!(
            speed,
            speed_up_down,
            delay,
            ours = AutoCenterMode::from_u8(AUTO_CENTER_MODE.load(Ordering::Relaxed)).as_str(),
            "vehicle controls: the game's own camera follow settings for cars (speed 0: it never centers)"
        );
    }
}

/// The heading / pitch the auto-center at `ac` follows, when its update is
/// to be bypassed (flag 0, the player in a vehicle).
fn auto_center_state(ac: u64, flag: u64) -> Option<(f32, f32)> {
    note_follow_settings();
    if !should_bypass_auto_center() || (flag & 0xff) != 0 || !ptr_ok(ac) || seat() == Seat::None {
        return None;
    }
    // SAFETY: `ac + 0xd8` / `ac + 0xe0` hold pointers to the current heading
    // and pitch (the auto-center's layout in 1.0.2.1), each checked.
    let (h, p) = unsafe {
        let h_ptr = ((ac + 0xd8) as *const u64).read_unaligned();
        let p_ptr = ((ac + 0xe0) as *const u64).read_unaligned();
        if !ptr_ok(h_ptr) || !ptr_ok(p_ptr) {
            return None;
        }
        (
            (h_ptr as *const f32).read_unaligned(),
            (p_ptr as *const f32).read_unaligned(),
        )
    };
    (h.is_finite() && p.is_finite()).then_some((h, p))
}

/// A damped spring (0x1c bytes) at rest at `val`.
///
/// # Safety
/// `spring` is one.
unsafe fn reset_spring(spring: *mut u8, val: f32) {
    // SAFETY: the caller's.
    unsafe {
        spring.cast::<f32>().write_unaligned(val);
        spring.add(0x04).cast::<f32>().write_unaligned(0.0);
        spring.add(0x10).cast::<f32>().write_unaligned(val);
        spring.add(0x18).cast::<f32>().write_unaligned(1.0);
    }
}

/// The auto-center's outputs held at `(h, p)`, its springs at rest.
///
/// # Safety
/// `ac` is the live auto-center whose update just returned.
unsafe fn hold(ac: u64, h: f32, p: f32) {
    let out = [h, p, 0.0f32, 0.0f32];
    // SAFETY: the caller's; the output pointer is checked before use.
    unsafe {
        let out_ptr = ((ac + 0xe8) as *const u64).read_unaligned();
        if ptr_ok(out_ptr) {
            (out_ptr as *mut [f32; 4]).write_unaligned(out);
        }
        let a = ac as *mut u8;
        a.add(0xf0).cast::<[f32; 4]>().write_unaligned(out);
        reset_spring(a.add(0x48), 0.0);
        reset_spring(a.add(0x64), 0.0);
        reset_spring(a.add(0x80), h);
        reset_spring(a.add(0x9c), p);
        a.add(0x178).cast::<f32>().write_unaligned(0.0);
    }
}

/// The title is in play: no front end, pause, shop menu or map, and a local player.
fn in_play(base: usize) -> bool {
    if crate::mapmouse::is_map_active() || crate::mousehook::is_menu_or_paused() {
        return false;
    }
    // SAFETY: `.data` globals of the 1.0.2.1 image.
    unsafe {
        *((base + UI_FRONTEND_ACTIVE) as *const u8) == 0
            && *((base + USER_PAUSE) as *const u8) == 0
            && *((base + MENU_PAUSE) as *const u8) == 0
            && *((base + SYS_PAUSE) as *const u8) == 0
            && ((base + LOCAL_PLAYER) as *const u64).read_unaligned() != 0
    }
}

unsafe fn seat_in(base: usize) -> Seat {
    // SAFETY: the 1.0.2.1 image's local player, then its entity state,
    // each pointer checked before it is read through.
    unsafe {
        let player = ((base + LOCAL_PLAYER) as *const u64).read_unaligned();
        if !ptr_ok(player) {
            Seat::None
        } else {
            let handle = ((player + 0x9c) as *const u32).read_unaligned();
            match vehicle_ped_is_in(base, player, handle) {
                None => Seat::None,
                Some(veh) if is_driver_of(base, veh, player) => {
                    classify_driver_seat(vehicle_model_type(veh))
                }
                Some(_) => Seat::Passenger,
            }
        }
    }
}

/// Read-only gameplay and vehicle snapshot for adaptive triggers & trigger trace.
pub fn gameplay_state() -> GameplayState {
    let base = {
        let b = TELEMETRY_BASE.load(Ordering::Acquire);
        if b != 0 { b } else { BASE.load(Ordering::Acquire) }
    };
    if base == 0 {
        return GameplayState::default();
    }
    let playing = in_play(base);
    if !playing {
        return GameplayState {
            valid: true,
            in_play: false,
            seat: Seat::None,
            cinematic: false,
        };
    }
    // SAFETY: `base` is verified build 1.0.2.1; every pointer read inside is validated.
    unsafe {
        let seat = seat_in(base);
        let (cinematic, _) = cinematic_camera_active_in(base);
        GameplayState {
            valid: true,
            in_play: true,
            seat,
            cinematic,
        }
    }
}

/// A place as the title's entities keep it: x, y and z, and in the fourth word
/// two signed 16-bit cells of 32 metres to add to x and y.
fn unpack_place(v: [f32; 4]) -> Option<[f64; 3]> {
    let cells = v[3].to_bits();
    let cell = |bits: u32| f64::from(bits as u16 as i16) * 32.0;
    let at = [
        f64::from(v[0]) + cell(cells),
        f64::from(v[1]) + cell(cells >> 16),
        f64::from(v[2]),
    ];
    at.iter().all(|v| v.is_finite()).then_some(at)
}

/// Where the local player stands, on foot and with the title's gameplay camera
/// drawing; `None` in a vehicle, in a cinematic camera or without a player.
///
/// # Safety
/// `base` is the mapped 1.0.2.1 image.
pub(crate) unsafe fn player_on_foot_at(base: usize) -> Option<[f64; 3]> {
    // SAFETY: the 1.0.2.1 image's local player, checked before it is read
    // through; its place is what the title's own `GET_ENTITY_COORDS` reads.
    unsafe {
        let player = ((base + LOCAL_PLAYER) as *const u64).read_unaligned();
        if !ptr_ok(player)
            || ((player + 0x30) as *const u8).read() != ENTITY_TYPE_PED
            || cinematic_camera_active_in(base).0
        {
            return None;
        }
        let handle = ((player + 0x9c) as *const u32).read_unaligned();
        if vehicle_ped_is_in(base, player, handle).is_some() {
            return None;
        }
        unpack_place(((player + ENTITY_PLACE_OFF) as *const [f32; 4]).read_unaligned())
    }
}

/// Whether the image is the build this file's addresses are for.
pub(crate) fn knows_build(blake3_hex: &str) -> bool {
    blake3_hex.to_ascii_lowercase().starts_with(BUILD_1_0_2_1)
}

/// What the title's frame says of the player (`xiaohu_gpu::moment`): in a
/// vehicle the vehicle's place, else the player's own.
///
/// # Safety
/// `base` is the mapped 1.0.2.1 image.
pub(crate) unsafe fn moment_input(base: usize) -> xiaohu_gpu::moment::Input {
    use xiaohu_gpu::moment::{Input, Ride};
    if !in_play(base) {
        return Input::default();
    }
    // SAFETY: the 1.0.2.1 image's local player and vehicle, each checked before
    // it is read through; the place as in `player_on_foot_at`.
    unsafe {
        let cinematic = cinematic_camera_active_in(base).0;
        let player = ((base + LOCAL_PLAYER) as *const u64).read_unaligned();
        if !ptr_ok(player) || ((player + 0x30) as *const u8).read() != ENTITY_TYPE_PED {
            return Input::default();
        }
        let handle = ((player + 0x9c) as *const u32).read_unaligned();
        let vehicle = vehicle_ped_is_in(base, player, handle);
        let ride = vehicle.map_or(Ride::Foot, |veh| Ride::Vehicle {
            drives: is_driver_of(base, veh, player),
            aircraft: classify_driver_seat(vehicle_model_type(veh)) == Seat::AircraftPilot,
        });
        let entity = vehicle.unwrap_or(player);
        let place = unpack_place(((entity + ENTITY_PLACE_OFF) as *const [f32; 4]).read_unaligned());
        Input { playing: true, cinematic, ride, place }
    }
}

/// Where the local player sits: none on foot, out of play, or when inactive.
pub fn seat() -> Seat {
    static LAST: AtomicU8 = AtomicU8::new(0);
    let base = BASE.load(Ordering::Acquire);
    let reason;
    let mut ped_handle = 0u32;
    let mut vehicle_handle = 0u32;
    let mut veh_type = None;
    let seat = if base == 0 {
        reason = "hook_not_installed";
        Seat::None
    } else if !in_play(base) {
        reason = "not_in_play";
        Seat::None
    } else if !seat_trace() {
        reason = "in_play";
        // SAFETY: BASE identifies the verified title build.
        unsafe { seat_in(base) }
    } else {
        // SAFETY: the 1.0.2.1 image's local player, then its entity state,
        // each pointer checked before it is read through.
        unsafe {
            let player = ((base + LOCAL_PLAYER) as *const u64).read_unaligned();
            if !ptr_ok(player) {
                reason = "invalid_local_player";
                Seat::None
            } else {
                ped_handle = ((player + 0x9c) as *const u32).read_unaligned();
                match vehicle_ped_is_in(base, player, ped_handle) {
                    None => {
                        reason = "no_vehicle_component_or_invalid_ped_handle";
                        Seat::None
                    }
                    Some(veh) => {
                        vehicle_handle = ((veh + 0x9c) as *const u32).read_unaligned();
                        veh_type = vehicle_model_type(veh);
                        if is_driver_of(base, veh, player) {
                            reason = "driver";
                            classify_driver_seat(veh_type)
                        } else {
                            reason = "not_driver_or_seat_component_unavailable";
                            Seat::Passenger
                        }
                    }
                }
            }
        }
    };
    let code = seat as u8;
    if LAST.swap(code, Ordering::Relaxed) != code {
        if !seat_trace() {
            tracing::debug!(?seat, "vehicle controls: seat changed");
            return seat;
        }
        tracing::debug!(
            ?seat,
            ?veh_type,
            reason,
            ped_handle = %format!("{ped_handle:#010x}"),
            vehicle_handle = %format!("{vehicle_handle:#010x}"),
            "vehicle controls: seat changed"
        );
    }
    seat
}

unsafe fn director_rendering(dir: u64, dominant: u64) -> bool {
    if !ptr_ok(dir) {
        return false;
    }
    if dir == dominant {
        return true;
    }
    // SAFETY: `dir` is a pointer-checked `camBaseDirector*` from `.data`.
    unsafe {
        let render_state = ((dir + CAM_DIR_RENDER_STATE_OFF) as *const u32).read_unaligned();
        let paused = ((dir + CAM_DIR_PAUSED_OFF) as *const u8).read();
        paused == 0 && render_state < 3
    }
}

unsafe fn cinematic_camera_active_in(base: usize) -> (bool, &'static str) {
    // SAFETY: caller guarantees `base` points to the validated v1.0.2.1 image
    // (or a test arena covering all director pointer slots).
    unsafe {
        let dominant = ((base + CAM_DOMINANT_DIRECTOR) as *const u64).read_unaligned();
        let gameplay = ((base + CAM_GAMEPLAY_DIRECTOR) as *const u64).read_unaligned();
        let cin_a = ((base + CAM_CINEMATIC_DIRECTOR) as *const u64).read_unaligned();
        let cin_b = ((base + CAM_CINEMATIC_ALT_DIRECTOR) as *const u64).read_unaligned();
        if director_rendering(cin_a, dominant) {
            (true, "cinematic_1470")
        } else if director_rendering(cin_b, dominant) {
            (true, "cinematic_1478")
        } else if ptr_ok(dominant) && ptr_ok(gameplay) && dominant != gameplay {
            (true, "non_gameplay")
        } else {
            (false, "gameplay")
        }
    }
}

/// Returns `true` when the title's Cinematic Camera (or another non-gameplay camera
/// director) is rendering.
pub fn is_cinematic_camera_active() -> bool {
    static LAST: AtomicBool = AtomicBool::new(false);
    let base = BASE.load(Ordering::Acquire);
    let (active, director) = if base == 0 || !in_play(base) {
        (false, "inactive")
    } else {
        // SAFETY: `BASE` is set only for build 1.0.2.1; all director globals lie in `.data`.
        unsafe { cinematic_camera_active_in(base) }
    };
    if LAST.swap(active, Ordering::Relaxed) != active {
        // Info for the same reason as the seat line above: the change-only
        // camera state is what vehicle input reports need from a
        // release log bundle, and it fires once per toggle, not per frame.
        tracing::info!(cinematic = active, director, "vehicle controls: cinematic camera changed");
    }
    active
}

/// # Safety
/// `map` and `pools` may be any values.
unsafe fn ecs_slot_ptr_with_size(
    ent_idx: usize,
    stride: usize,
    map: u64,
    pools: u64,
    comp_id: usize,
) -> Option<(u64, u64)> {
    if ent_idx == INVALID_HANDLE_IDX as usize
        || !(1..=512).contains(&stride)
        || comp_id >= stride
        || !ptr_ok_u16(map)
        || !ptr_ok(pools)
    {
        return None;
    }
    // SAFETY: pointer-shaped tables, the component below the stride.
    unsafe {
        let slot = (map as *const u16)
            .add(ent_idx * stride + comp_id)
            .read_unaligned();
        if slot == 0xffff {
            return None;
        }
        let pool_base = ((pools + (comp_id * 16) as u64) as *const u64).read_unaligned();
        let elem_size = ((pools + (comp_id * 16 + 8) as u64) as *const u64).read_unaligned();
        if !ptr_ok(pool_base) || !(1..=0x4_0000).contains(&elem_size) {
            return None;
        }
        let comp = pool_base.checked_add(u64::from(slot).checked_mul(elem_size)?)?;
        ptr_ok(comp).then_some((comp, elem_size))
    }
}

/// # Safety
/// `map` and `pools` may be any values.
unsafe fn ecs_slot_ptr(
    ent_idx: usize,
    stride: usize,
    map: u64,
    pools: u64,
    comp_id: usize,
) -> Option<u64> {
    // SAFETY: forwarded to `ecs_slot_ptr_with_size`.
    unsafe { ecs_slot_ptr_with_size(ent_idx, stride, map, pools, comp_id).map(|(ptr, _)| ptr) }
}

/// # Safety
/// `base` is the 1.0.2.1 image.
unsafe fn ped_comp_with_size(base: usize, ped_handle: u32, comp_id: usize) -> Option<(u64, u64)> {
    if (ped_handle & 0x003e_0000) != 0x0006_0000 {
        return None;
    }
    // SAFETY: `.data` globals of the image.
    unsafe {
        let stride = ((base + PED_COMP_STRIDE) as *const u32).read_unaligned() as usize;
        let map = ((base + PED_COMP_MAP) as *const u64).read_unaligned();
        let pools = ((base + PED_COMP_POOLS) as *const u64).read_unaligned();
        ecs_slot_ptr_with_size(
            (ped_handle & INVALID_HANDLE_IDX) as usize,
            stride,
            map,
            pools,
            comp_id,
        )
    }
}

/// # Safety
/// `base` is the 1.0.2.1 image.
unsafe fn ped_comp(base: usize, ped_handle: u32, comp_id: usize) -> Option<u64> {
    // SAFETY: forwarded to `ped_comp_with_size`.
    unsafe { ped_comp_with_size(base, ped_handle, comp_id).map(|(ptr, _)| ptr) }
}

/// # Safety
/// `base` is the 1.0.2.1 image.
unsafe fn ped_from_pool_ref(base: usize, ped_ref: u32) -> Option<u64> {
    let idx = ped_ref & INVALID_HANDLE_IDX;
    if idx == INVALID_HANDLE_IDX {
        return None;
    }
    // SAFETY: the ped pool (a `.data` global), its fields pointer-checked.
    unsafe {
        let mut pool = ((base + PED_POOL) as *const u64).read_unaligned();
        if !ptr_ok(pool) {
            pool = ((base + ENTITY_POOL_PED) as *const u64).read_unaligned();
        }
        if !ptr_ok(pool) {
            return None;
        }
        let storage = (pool as *const u64).read_unaligned();
        let elem_size = u64::from(((pool + 0x08) as *const u32).read_unaligned());
        let flags_ptr = ((pool + 0x28) as *const u64).read_unaligned();
        let occ_mask = ((pool + 0x30) as *const u32).read_unaligned();
        if !ptr_ok(storage)
            || !ptr_ok(flags_ptr)
            || occ_mask == 0
            || !(1..=0x4_0000).contains(&elem_size)
        {
            return None;
        }
        let flag = ((flags_ptr + u64::from(idx) * 4) as *const u32).read_unaligned();
        if (flag & occ_mask) != occ_mask || (flag & 0x07fe_0000) != (ped_ref & 0xfffe_0000) {
            return None;
        }
        let ped = storage.checked_add(u64::from(idx).checked_mul(elem_size)?)?;
        (ptr_ok(ped) && ((ped + 0x30) as *const u8).read() == ENTITY_TYPE_PED).then_some(ped)
    }
}

/// # Safety
/// `base` is the 1.0.2.1 image; `player` a checked pointer.
unsafe fn vehicle_ped_is_in(base: usize, player: u64, ped_handle: u32) -> Option<u64> {
    // SAFETY: the player checked a ped, then its vehicle components.
    unsafe {
        if ((player + 0x30) as *const u8).read() != ENTITY_TYPE_PED {
            return None;
        }
        if let Some(comp) = ped_comp(base, ped_handle, PED_COMP_VEHICLE) {
            let flags = ((comp + 0x10) as *const u32).read_unaligned();
            let veh = ((comp + 0x898) as *const u64).read_unaligned();
            if flags & PED_IN_VEHICLE_BIT != 0
                && ptr_ok(veh)
                && ((veh + 0x30) as *const u8).read() == ENTITY_TYPE_VEHICLE
            {
                return Some(veh);
            }
        }
        if let Some(comp) = ped_comp(base, ped_handle, PED_COMP_VEH_ALT)
            && ((comp + 0xdb2) as *const u8).read() & 1 != 0
        {
            let veh = ((comp + 0xda0) as *const u64).read_unaligned();
            if ptr_ok(veh) && ((veh + 0x30) as *const u8).read() == ENTITY_TYPE_VEHICLE {
                return Some(veh);
            }
        }
        None
    }
}

/// # Safety
/// `base` is the 1.0.2.1 image.
unsafe fn veh_seat_comp(base: usize, veh_handle: u32) -> Option<u64> {
    if (veh_handle & 0x003e_0000) != 0x0004_0000 {
        return None;
    }
    let ent_idx = (veh_handle & INVALID_HANDLE_IDX) as usize;
    let type_idx = ((veh_handle >> 17) & 0x1f) as usize;
    // SAFETY: the registry, in the image's `.data` (32 entries).
    unsafe {
        let reg = base + GLOBAL_COMP_REGISTRY + type_idx * GLOBAL_COMP_REG_STRIDE;
        let stride = ((reg + 0x14) as *const u32).read_unaligned() as usize;
        let comp_slot = ((reg + VEH_SEAT_COMP_SLOT_OFF) as *const u8).read() as usize;
        if comp_slot == 0xff {
            return None;
        }
        let map = ((reg + 0x20) as *const u64).read_unaligned();
        let pools = ((reg + 0x30) as *const u64).read_unaligned();
        ecs_slot_ptr(ent_idx, stride, map, pools, comp_slot)
    }
}

/// # Safety
/// `base` is the 1.0.2.1 image; `veh` a checked vehicle.
unsafe fn is_driver_of(base: usize, veh: u64, player: u64) -> bool {
    // SAFETY: the vehicle's seat manager (`seat_comp + 0x40`) and its driver's ped.
    unsafe {
        let veh_handle = ((veh + 0x9c) as *const u32).read_unaligned();
        let Some(seat_comp) = veh_seat_comp(base, veh_handle) else {
            return false;
        };
        let seat_mgr = seat_comp + 0x40;
        let driver_seat = (seat_mgr as *const u8).read() as usize;
        if driver_seat > 0x0f {
            return false;
        }
        let ped_ref = ((seat_mgr + 0x44 + (driver_seat * 4) as u64) as *const u32).read_unaligned();
        ped_from_pool_ref(base, ped_ref) == Some(player)
    }
}

fn classify_driver_seat(veh_type: Option<u32>) -> Seat {
    match veh_type {
        Some(t) if t <= 31 && (VEH_TYPE_AIRCRAFT_MASK >> t) & 1 != 0 => Seat::AircraftPilot,
        Some(t) if t <= 31 && (VEH_TYPE_BOAT_MASK >> t) & 1 != 0 => Seat::BoatDriver,
        _ => Seat::Driver,
    }
}

/// # Safety
/// `veh` may be any value.
unsafe fn vehicle_model_type(veh: u64) -> Option<u32> {
    let veh = veh & !0x0f;
    if !ptr_ok(veh) {
        return None;
    }
    // SAFETY: the vehicle's model info, pointer-checked.
    unsafe {
        let model_info = ((veh + 0x20) as *const u64).read_unaligned();
        if !ptr_ok(model_info)
            || ((model_info + 0x99) as *const u8).read() & MODEL_TYPE_MASK != MODEL_TYPE_VEHICLE
        {
            return None;
        }
        Some(((model_info + VEH_MODEL_TYPE_OFF) as *const u32).read_unaligned())
    }
}

/// # Safety
/// `base` must point to a validated build 1.0.2.1 image (or synthetic test arena
/// covering `.data` slots `LOCAL_PLAYER` and `PED_COMP_*`).
unsafe fn equipped_weapon_hash_in(base: usize) -> Option<u32> {
    // SAFETY: caller guarantees `base` has valid `.data` slots; all dereferenced
    // pointers pass `ptr_ok`, entity type, and `elem_size` bounds checks.
    unsafe {
        let player = ((base + LOCAL_PLAYER) as *const u64).read_unaligned();
        if !ptr_ok(player) || ((player + 0x30) as *const u8).read() != ENTITY_TYPE_PED {
            return None;
        }
        let ped_handle = ((player + 0x9c) as *const u32).read_unaligned();
        let (comp, elem_size) = ped_comp_with_size(base, ped_handle, PED_COMP_WEAPON)?;
        if elem_size < PED_WEAPON_HASH_OFF + 4 {
            return None;
        }
        Some(((comp + PED_WEAPON_HASH_OFF) as *const u32).read_unaligned())
    }
}

/// Build 1.0.2.1's equipment test at RVA 0x36ab4ab uses slot zero
/// of ped component 0x19, then searches the equipped item's tag array.
/// Equipment can disappear on another thread, so copy the changing links
/// through the kernel. Only the wheel/zoom binding requests this lookup.
pub(crate) fn binoculars_equipped() -> bool {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !in_play(base) {
        return false;
    }
    fn read<const N: usize>(addr: u64) -> Option<[u8; N]> {
        let mut bytes = [0; N];
        crate::process_memory::copy(addr as usize, &mut bytes).then_some(bytes)
    }
    let ptr = |addr| read(addr).map(u64::from_le_bytes).filter(|p| ptr_ok(*p));
    let tags = || {
        let player = ptr((base + LOCAL_PLAYER) as u64)?;
        let handle = u32::from_le_bytes(read(player + 0x9c)?);
        // SAFETY: BASE is published only for the validated title build.
        let (comp, size) = unsafe { ped_comp_with_size(base, handle, 0x19) }?;
        if size < 0x90 {
            return None;
        }
        let slot = ptr(comp + 0x88)?;
        let item = ptr(slot + 0x20)?;
        let info = ptr(item + 0x28)?;
        let definition = ptr(info + 0x10)?;
        let header: [u8; 12] = read(definition + 0x374)?;
        let count = u32::from_le_bytes(header[..4].try_into().ok()?) as usize;
        let data = u64::from_le_bytes(header[4..].try_into().ok()?);
        if !ptr_ok(data) || !(1..=128).contains(&count) {
            return None;
        }
        let mut bytes = [0u8; 128 * 4];
        let bytes = &mut bytes[..count * 4];
        crate::process_memory::copy(data as usize, bytes).then(|| {
            bytes.chunks_exact(4).any(|tag| tag == 0xed83_53cdu32.to_le_bytes())
        })
    };
    tags().unwrap_or(false)
}

/// Returns the local player's currently equipped weapon hash from ECS component
/// `0x4b` (`+0x1714`), or `None` when out of play or on unsupported builds.
pub fn equipped_weapon_hash() -> Option<u32> {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || !in_play(base) {
        return None;
    }
    // SAFETY: `BASE` is set only for build 1.0.2.1 and `in_play` verified active gameplay.
    unsafe { equipped_weapon_hash_in(base) }
}

/// Returns `Some(true)` when the local player is unarmed (`WEAPON_UNARMED`),
/// `Some(false)` when holding a weapon, or `None` when unknown / out of play.
pub fn is_unarmed() -> Option<bool> {
    static LAST: AtomicU8 = AtomicU8::new(u8::MAX);
    let unarmed = equipped_weapon_hash().map(|h| h == WEAPON_UNARMED_HASH);
    let code = match unarmed {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    if LAST.swap(code, Ordering::Relaxed) != code {
        tracing::debug!(?unarmed, "vehicle controls: local player unarmed state changed");
    }
    unarmed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_u64(buf: &mut [u8], off: usize, val: u64) {
        buf[off..off + 8].copy_from_slice(&val.to_ne_bytes());
    }

    fn write_u32(buf: &mut [u8], off: usize, val: u32) {
        buf[off..off + 4].copy_from_slice(&val.to_ne_bytes());
    }

    #[test]
    fn helicopter_model_uses_aircraft_controls() {
        // vehicle_model_type clears the vehicle pointer's low four flag bits.
        #[repr(align(16))]
        struct Vehicle([u8; 0x30]);

        let mut vehicle = Vehicle([0; 0x30]);
        let mut model = [0u32; 0x80];
        model[0x99 / 4] = u32::from_ne_bytes([0, MODEL_TYPE_VEHICLE, 0, 0]);
        write_u64(&mut vehicle.0, 0x20, model.as_ptr() as u64);
        for (vehicle_type, aircraft) in [(0, false), (1, true), (5, true), (6, true), (9, false)] {
            model[VEH_MODEL_TYPE_OFF as usize / 4] = vehicle_type;
            // SAFETY: vehicle and model cover the offsets read by vehicle_model_type.
            let seat = classify_driver_seat(unsafe { vehicle_model_type(vehicle.0.as_ptr() as u64) });
            assert_eq!(seat == Seat::AircraftPilot, aircraft);
        }
    }

    #[test]
    fn classify_driver_seat_separates_aircraft_boats_and_land_vehicles() {
        for air in [1, 5, 6] {
            assert_eq!(classify_driver_seat(Some(air)), Seat::AircraftPilot);
        }
        for boat in [9, 10, 11] {
            assert_eq!(classify_driver_seat(Some(boat)), Seat::BoatDriver);
        }
        for land in [0, 2, 7, 8, 12, 13] {
            assert_eq!(classify_driver_seat(Some(land)), Seat::Driver);
        }
        assert_eq!(classify_driver_seat(None), Seat::Driver);
        assert_eq!(classify_driver_seat(Some(99)), Seat::Driver);
    }

    #[test]
    fn auto_center_mode_delays_for_1_5s_and_cycles() {
        let kbm = (ControlsMode::Auto, Some(LastInput::KeyboardMouse));
        assert!(!should_bypass_auto_center_at(
            AutoCenterMode::On,
            100,
            200,
            kbm.0,
            kbm.1
        ));
        assert!(should_bypass_auto_center_at(
            AutoCenterMode::Off,
            0,
            10_000_000,
            kbm.0,
            kbm.1
        ));
        // Auto mode: no mouse motion yet -> allow centering.
        assert!(!should_bypass_auto_center_at(
            AutoCenterMode::Auto,
            0,
            500_000,
            kbm.0,
            kbm.1
        ));
        // Within 1.5 s of mouse motion -> hold camera free.
        assert!(should_bypass_auto_center_at(
            AutoCenterMode::Auto,
            1_000_000,
            2_499_999,
            kbm.0,
            kbm.1
        ));
        // At/after 1.5 s idle -> smoothly auto-center.
        assert!(!should_bypass_auto_center_at(
            AutoCenterMode::Auto,
            1_000_000,
            2_500_000,
            kbm.0,
            kbm.1
        ));
        AUTO_CENTER_MODE.store(AutoCenterMode::On as u8, Ordering::SeqCst);
        assert_eq!(cycle_auto_center(), AutoCenterMode::Auto);
        assert_eq!(cycle_auto_center(), AutoCenterMode::Off);
        assert_eq!(cycle_auto_center(), AutoCenterMode::On);
    }

    #[test]
    fn the_titles_follow_settings_are_noted_when_they_change() {
        let last = Mutex::new(None);
        assert!(follow_settings_changed(&last, [0, 0, 0]), "the first look");
        assert!(!follow_settings_changed(&last, [0, 0, 0]));
        assert!(follow_settings_changed(&last, [10, 0, 0]), "switched on in the game's menu");
        assert!(!follow_settings_changed(&last, [10, 0, 0]));
    }

    #[test]
    fn auto_center_bypass_applies_to_mouse_and_keyboard_only() {
        for controls in [ControlsMode::Auto, ControlsMode::Mnk] {
            assert!(keyboard_or_mouse_controls(controls, None));
            assert!(keyboard_or_mouse_controls(
                controls,
                Some(LastInput::KeyboardMouse)
            ));
        }
        assert!(!keyboard_or_mouse_controls(ControlsMode::Pad, None));
        assert!(!keyboard_or_mouse_controls(
            ControlsMode::Pad,
            Some(LastInput::KeyboardMouse)
        ));
        for last in [
            Some(LastInput::Pad),
            Some(LastInput::PlayStationPad),
            Some(LastInput::NintendoPad),
        ] {
            for controls in [ControlsMode::Auto, ControlsMode::Mnk, ControlsMode::Pad] {
                assert!(
                    !keyboard_or_mouse_controls(controls, last),
                    "{controls:?} {last:?}"
                );
            }
        }
        // The controller keeps the title's follow settings even when the
        // keyboard/mouse option holds the camera.
        for mode in [
            AutoCenterMode::On,
            AutoCenterMode::Auto,
            AutoCenterMode::Off,
        ] {
            for controls in [ControlsMode::Auto, ControlsMode::Mnk] {
                for last in [
                    Some(LastInput::Pad),
                    Some(LastInput::PlayStationPad),
                    Some(LastInput::NintendoPad),
                ] {
                    assert!(!should_bypass_auto_center_at(mode, 1, 2, controls, last));
                }
            }
        }
    }

    #[test]
    fn cinematic_camera_active_matches_dominant_director_pointer() {
        let mut arena = vec![0u8; CAM_GAMEPLAY_DIRECTOR + 16];
        let base = arena.as_ptr() as usize;
        let mut cin_a = vec![0u64; 0x60];
        let mut cin_b = vec![0u64; 0x60];
        let gameplay = vec![0u64; 0x60];
        let other = vec![0u64; 0x60];
        let set_rs = |dir: &mut Vec<u64>, val: u32| {
            // SAFETY: `dir` holds 0x60 u64s (0x300 bytes), covering `+0x258`.
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(dir.as_mut_ptr().cast::<u8>(), dir.len() * 8)
            };
            write_u32(bytes, CAM_DIR_RENDER_STATE_OFF as usize, val);
        };
        set_rs(&mut cin_a, 3);
        set_rs(&mut cin_b, 3);
        let cin_a_ptr = cin_a.as_ptr() as u64;
        let cin_b_ptr = cin_b.as_ptr() as u64;
        let game_ptr = gameplay.as_ptr() as u64;
        let other_ptr = other.as_ptr() as u64;
        unsafe {
            assert!(!cinematic_camera_active_in(base).0);
            write_u64(&mut arena, CAM_GAMEPLAY_DIRECTOR, game_ptr);
            write_u64(&mut arena, CAM_CINEMATIC_DIRECTOR, cin_a_ptr);
            write_u64(&mut arena, CAM_CINEMATIC_ALT_DIRECTOR, cin_b_ptr);
            write_u64(&mut arena, CAM_DOMINANT_DIRECTOR, game_ptr);
            assert!(!cinematic_camera_active_in(base).0);
            write_u64(&mut arena, CAM_DOMINANT_DIRECTOR, cin_a_ptr);
            assert_eq!(cinematic_camera_active_in(base), (true, "cinematic_1470"));
            write_u64(&mut arena, CAM_DOMINANT_DIRECTOR, cin_b_ptr);
            assert_eq!(cinematic_camera_active_in(base), (true, "cinematic_1478"));
            write_u64(&mut arena, CAM_DOMINANT_DIRECTOR, game_ptr);
            set_rs(&mut cin_b, 1);
            assert_eq!(cinematic_camera_active_in(base), (true, "cinematic_1478"));
            set_rs(&mut cin_b, 3);
            write_u64(&mut arena, CAM_DOMINANT_DIRECTOR, other_ptr);
            assert_eq!(cinematic_camera_active_in(base), (true, "non_gameplay"));
            write_u64(&mut arena, CAM_GAMEPLAY_DIRECTOR, 0);
            write_u64(&mut arena, CAM_CINEMATIC_DIRECTOR, 0x100);
            write_u64(&mut arena, CAM_CINEMATIC_ALT_DIRECTOR, 0x100);
            write_u64(&mut arena, CAM_DOMINANT_DIRECTOR, 0x100);
            assert!(!cinematic_camera_active_in(base).0);
        }
    }

    #[test]
    fn an_entitys_place_is_its_offset_in_a_cell_of_32_metres() {
        // Cells -74 and -178, as the title's camera records hold them at this place.
        let cells = f32::from_bits(0xff4e_ffb6);
        let at = unpack_place([-26.76, 30.90, 3.79, cells]).expect("finite");
        for (got, want) in at.into_iter().zip([-2394.76, -5665.10, 3.79]) {
            assert!((got - want).abs() < 1e-4, "{got} {want}");
        }
        assert_eq!(unpack_place([f32::NAN, 0.0, 0.0, cells]), None);
    }

    #[test]
    fn equipped_weapon_hash_detects_unarmed_and_pistol() {
        let mut arena = vec![0u8; PED_COMP_POOLS + 16];
        let mut player = vec![0u8; 0x100];
        player[0x30] = ENTITY_TYPE_PED;
        let ped_idx = 1usize;
        let ped_handle = 0x0046_0000 | ped_idx as u32;
        write_u32(&mut player, 0x9c, ped_handle);

        let stride = PED_COMP_WEAPON + 2;
        let mut comp_map = vec![0xffffu16; (ped_idx + 1) * stride];
        comp_map[ped_idx * stride + PED_COMP_WEAPON] = 0;

        let elem_size = 0x1930usize;
        let mut comp_pool = vec![0u8; elem_size];
        write_u32(&mut comp_pool, PED_WEAPON_HASH_OFF as usize, WEAPON_UNARMED_HASH);

        let mut pools = vec![0u64; stride * 2];
        pools[PED_COMP_WEAPON * 2] = comp_pool.as_ptr() as u64;
        pools[PED_COMP_WEAPON * 2 + 1] = elem_size as u64;

        write_u64(&mut arena, LOCAL_PLAYER, player.as_ptr() as u64);
        write_u32(&mut arena, PED_COMP_STRIDE, stride as u32);
        write_u64(&mut arena, PED_COMP_MAP, comp_map.as_ptr() as u64);
        write_u64(&mut arena, PED_COMP_POOLS, pools.as_ptr() as u64);

        let base = arena.as_ptr() as usize;
        // SAFETY: `arena` covers all `.data` globals read by `equipped_weapon_hash_in`.
        unsafe {
            assert_eq!(equipped_weapon_hash_in(base), Some(WEAPON_UNARMED_HASH));
            write_u32(&mut comp_pool, PED_WEAPON_HASH_OFF as usize, 0xd5dc_4865);
            assert_eq!(equipped_weapon_hash_in(base), Some(0xd5dc_4865));
        }
    }

    /// Keyboard driving follows the menu at once, and only on the supported build.
    #[test]
    fn keyboard_driving_follows_the_setting_live() {
        let _lock = mouse::test_lock();
        let was_ok = BUILD_OK.load(Ordering::Relaxed);
        let was_driving = mouse::swap_keyboard_driving_for_test(true);

        BUILD_OK.store(false, Ordering::Release);
        assert!(!keyboard_driving());

        BUILD_OK.store(true, Ordering::Release);
        assert!(keyboard_driving());

        mouse::swap_keyboard_driving_for_test(false);
        assert!(!keyboard_driving());

        BUILD_OK.store(was_ok, Ordering::Release);
        mouse::swap_keyboard_driving_for_test(was_driving);
    }
}
