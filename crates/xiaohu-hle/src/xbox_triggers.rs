//! Xbox One / Series impulse trigger motors (`XIAOHU_XBOX_TRIGGER_RUMBLE=1`, alias
//! `VICTORY_XBOX_TRIGGER_RUMBLE`, off by default).
//!
//! XInput exposes only the left/right grip motors and drops the title's trigger rumble levels.
//! When enabled and exactly one Xbox controller is connected (XInput slot 0, not a PlayStation
//! HID pad, and a single `Windows.Gaming.Input.Gamepad`), this module drives all four motors
//! through `Windows.Gaming.Input`:
//! - The title's own `SetRumble` trigger levels (slots 2 and 3)
//! - Vehicle driving feedback sampled once per script update on build 1.0.2.1 (braking hum and
//!   15 Hz ABS pulses on the left trigger; launch wheel-spin, drift slip, upshift pulses, and
//!   damaged-engine tremor on the right trigger; impact and landing pulses on both triggers)
//!
//! Safety invariants (preventing stuck buzz or clicking):
//! - Off by default: zero threads, zero hooks, zero WGI queries, and exact unchanged XInput
//!   behavior while `XIAOHU_XBOX_TRIGGER_RUMBLE` is off.
//! - Xbox pads only: never claims DualSense/DualShock 4 or multi-pad sessions.
//! - Strength scale switch (`XIAOHU_XBOX_TRIGGER_SCALE`, default `1.0`, range `0.0..=2.0`) plus
//!   sub-threshold cut-off (`< 0.02` -> exact `0.0`).
//! - Watchdog TTLs (500 ms) on both title trigger levels and vehicle readings, plus immediate
//!   hard zero on F1 menu open, window focus loss, pad disconnect, and process exit / Ctrl+C
//!   via [`stop`]; a panic, which the game may outlive, has them rest ([`rest`]).

use std::cell::RefCell;
use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

use xiaohu_loader::callhook::{self, Regs};

/// First 16 hex digits of retail build 1.0.2.1's BLAKE3 digest.
const BUILD_1_0_2_1_PREFIX: &str = "b99f876b74d4a77f";

/// Script update entry RVA (`push r15; push r14; push rsi; push rdi; push rbp; push rbx; sub rsp, 0x28`).
const SCRIPT_UPDATE_RVA: usize = 0x4f6_77a0;
const SCRIPT_UPDATE_PROLOGUE: [u8; 12] = [
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28,
];

/// Read-only script native query specification (RVA in 1.0.2.1 + argument-guard hash).
#[derive(Clone, Copy)]
struct ScriptQuery {
    rva: usize,
    hash: u64,
}

const Q_PLAYER_PED: ScriptQuery = ScriptQuery {
    rva: 0x450_4480,
    hash: 0x6471_f11f_f69d_8a77,
};
const Q_PED_VEHICLE: ScriptQuery = ScriptQuery {
    rva: 0x4bf_5050,
    hash: 0xe5d1_5782_9f6b_52fe,
};
const Q_ENTITY_SPEED: ScriptQuery = ScriptQuery {
    rva: 0x3c0_a900,
    hash: 0x5acc_207e_0494_5aef,
};
const Q_ENTITY_SPEED_VEC: ScriptQuery = ScriptQuery {
    rva: 0x3c0_a880,
    hash: 0x95be_623a_0d24_f67e,
};
const Q_ENTITY_IN_AIR: ScriptQuery = ScriptQuery {
    rva: 0x3c0_ded0,
    hash: 0xb68d_ff49_7791_c813,
};
const Q_VEHICLE_ENGINE_HEALTH: ScriptQuery = ScriptQuery {
    rva: 0x4a8_65d0,
    hash: 0xbc4d_df7e_6f24_0053,
};

const ALL_QUERIES: [ScriptQuery; 6] = [
    Q_PLAYER_PED,
    Q_PED_VEHICLE,
    Q_ENTITY_SPEED,
    Q_ENTITY_SPEED_VEC,
    Q_ENTITY_IN_AIR,
    Q_VEHICLE_ENGINE_HEALTH,
];

/// Output refresh period (~83 Hz) and pad re-scan cadence.
const OUTPUT_PERIOD: Duration = Duration::from_millis(12);
const RESCAN_PERIOD: Duration = Duration::from_secs(2);
/// Watchdog lifetimes: if the title or script thread stops refreshing, trigger levels drop to 0.
const TITLE_TTL_MS: u64 = 500;
const VEHICLE_TTL_MS: u64 = 500;
/// Levels below this after scaling are forced to exact `0.0` so actuators never buzz at rest.
const ZERO_CUTOFF: f32 = 0.02;
/// Minimum perceptible motor drive once above [`ZERO_CUTOFF`].
const MOTOR_FLOOR: f32 = 0.08;

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static AFTER_STUB: AtomicUsize = AtomicUsize::new(0);
static SCRIPT_HOOKED: AtomicBool = AtomicBool::new(false);
static OWNS_SLOT0: AtomicBool = AtomicBool::new(false);
static STOPPED: AtomicBool = AtomicBool::new(false);
/// Until then ([`clock_ms`]) every motor is kept at zero ([`rest`]).
static REST_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
static FOCUSED: AtomicBool = AtomicBool::new(true);
static MENU_OPEN: AtomicBool = AtomicBool::new(false);

/// Latest title trigger levels (f32 bits) and timestamp (ms since module clock start).
static TITLE_LT: AtomicU32 = AtomicU32::new(0);
static TITLE_RT: AtomicU32 = AtomicU32::new(0);
static TITLE_TS_MS: AtomicU64 = AtomicU64::new(0);

/// Latest vehicle feedback trigger levels (f32 bits) and timestamp (ms since start).
static VEH_LT: AtomicU32 = AtomicU32::new(0);
static VEH_RT: AtomicU32 = AtomicU32::new(0);
static VEH_TS_MS: AtomicU64 = AtomicU64::new(0);

/// Latest grip motor speeds for slot 0 (`(low << 16) | high`).
static GRIP_MOTORS: AtomicU32 = AtomicU32::new(0);
/// Last diagnostic log timestamp (ms).
static LAST_LOG_MS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static SCRIPT_RETURNS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    static FEEDBACK_MODEL: RefCell<VehicleFeedbackModel> = RefCell::new(VehicleFeedbackModel::default());
}

static CLOCK_START: LazyLock<Instant> = LazyLock::new(Instant::now);

fn clock_ms() -> u64 {
    CLOCK_START.elapsed().as_millis() as u64 + 1
}

/// Whether Xbox impulse trigger motors are enabled (`XIAOHU_XBOX_TRIGGER_RUMBLE=1` /
/// `VICTORY_XBOX_TRIGGER_RUMBLE=1`). Read once at startup and logged once; off by default.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::on_either(
            "XIAOHU_XBOX_TRIGGER_RUMBLE",
            "VICTORY_XBOX_TRIGGER_RUMBLE",
        );
        tracing::info!(
            enabled = on,
            "Xbox trigger motors: {} (XIAOHU_XBOX_TRIGGER_RUMBLE)",
            if on { "on" } else { "off" }
        );
        on
    })
}

/// Strength scale multiplier (`XIAOHU_XBOX_TRIGGER_SCALE` / `VICTORY_XBOX_TRIGGER_SCALE`,
/// clamped to `0.0..=2.0`, default `1.0`).
pub fn strength_scale() -> f32 {
    static SCALE: OnceLock<f32> = OnceLock::new();
    *SCALE.get_or_init(|| {
        let raw = std::env::var("XIAOHU_XBOX_TRIGGER_SCALE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_XBOX_TRIGGER_SCALE")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            });
        let scale = parse_scale(raw.as_deref());
        if raw.is_some() {
            tracing::info!(
                scale,
                "Xbox trigger motors: strength scale (XIAOHU_XBOX_TRIGGER_SCALE)"
            );
        }
        scale
    })
}

/// Parses and clamps a strength scale string to `0.0..=2.0`, defaulting to `1.0` on invalid input.
pub fn parse_scale(raw: Option<&str>) -> f32 {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return 1.0;
    };
    match text.parse::<f32>() {
        Ok(v) if v.is_finite() => v.clamp(0.0, 2.0),
        _ => 1.0,
    }
}

fn test_cycle_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::on_either("XIAOHU_XBOX_TRIGGER_TEST", "VICTORY_XBOX_TRIGGER_TEST")
    })
}

fn telemetry_log_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::on_either("XIAOHU_XBOX_TRIGGER_LOG", "VICTORY_XBOX_TRIGGER_LOG")
    })
}

/// True while this module owns all four motors of XInput slot 0 via `Windows.Gaming.Input`.
/// Always `false` while `XIAOHU_XBOX_TRIGGER_RUMBLE` is off.
#[inline]
pub(crate) fn owns_slot(slot: usize) -> bool {
    slot == 0 && OWNS_SLOT0.load(Ordering::Acquire)
}

/// Records grip motor speeds (`0..=65535`) requested for slot 0 while WGI owns the pad.
pub(crate) fn set_grip_motors(low: u16, high: u16) {
    GRIP_MOTORS.store((u32::from(low) << 16) | u32::from(high), Ordering::Relaxed);
}

/// Records the title's trigger rumble request (`0.0..=1.0`) from `SetRumble`.
pub(crate) fn set_title_triggers(slot: usize, left: f32, right: f32) {
    if slot != 0 || !enabled() {
        return;
    }
    let lt = if left.is_finite() {
        left.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let rt = if right.is_finite() {
        right.clamp(0.0, 1.0)
    } else {
        0.0
    };
    TITLE_LT.store(lt.to_bits(), Ordering::Relaxed);
    TITLE_RT.store(rt.to_bits(), Ordering::Relaxed);
    TITLE_TS_MS.store(clock_ms(), Ordering::Release);
}

/// Updates focus and menu state from `gameinput::Hub::poll` so motors hard-zero on menu/blur.
pub(crate) fn note_context(focused: bool, menu_open: bool) {
    FOCUSED.store(focused, Ordering::Relaxed);
    MENU_OPEN.store(menu_open, Ordering::Relaxed);
}

/// Immediately hard-zeroes all four motors and shuts down the output loop for good (called on
/// exit or Ctrl+C). Touches no pad when the switch is off.
pub fn stop() {
    STOPPED.store(true, Ordering::Release);
    if !enabled() {
        return;
    }
    let was_owning = OWNS_SLOT0.swap(false, Ordering::AcqRel);
    TITLE_LT.store(0, Ordering::Relaxed);
    TITLE_RT.store(0, Ordering::Relaxed);
    VEH_LT.store(0, Ordering::Relaxed);
    VEH_RT.store(0, Ordering::Relaxed);
    GRIP_MOTORS.store(0, Ordering::Relaxed);
    if was_owning {
        hard_zero_pad();
    }
}

/// [`stop`] for a panic, which the process may outlive: all four motors are at zero for `rest`,
/// then the output loop goes on with what the title asks for.
pub(crate) fn rest(rest: Duration) {
    if !enabled() {
        return;
    }
    REST_UNTIL_MS.fetch_max(clock_ms() + rest.as_millis() as u64, Ordering::Relaxed);
    if OWNS_SLOT0.load(Ordering::Acquire) {
        hard_zero_pad();
    }
}

/// Whether [`stop`] ended the output loop.
#[cfg(test)]
pub(crate) fn stopped() -> bool {
    STOPPED.load(Ordering::Acquire)
}

/// Whether the motors are to be at zero at `now_ms`.
fn still(now_ms: u64) -> bool {
    STOPPED.load(Ordering::Acquire) || now_ms < REST_UNTIL_MS.load(Ordering::Relaxed)
}

/// Installs the optional build 1.0.2.1 script-update vehicle hook and starts the WGI output
/// thread when `XIAOHU_XBOX_TRIGGER_RUMBLE=1`. Returns immediately with zero side effects when off.
///
/// # Safety
/// `base` must be the mapped title image before title threads start.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if !enabled() {
        return;
    }
    if !cfg!(windows) {
        return;
    }
    let _ = strength_scale();
    let _ = clock_ms();
    STOPPED.store(false, Ordering::Release);
    #[cfg(windows)]
    crate::modules::gameinput::install_console_ctrl_handler();

    let _ = std::thread::Builder::new()
        .name("gameinput: xbox-triggers".into())
        .spawn(output_thread);

    if !blake3_hex
        .to_ascii_lowercase()
        .starts_with(BUILD_1_0_2_1_PREFIX)
    {
        tracing::info!(
            "Xbox trigger motors: forwarding title trigger rumble only (vehicle feedback requires build 1.0.2.1)"
        );
        return;
    }

    let img_size = pe_image_size(base);
    for q in ALL_QUERIES {
        // SAFETY: `verify_guard_hash` bounds-checks against `[base, base + img_size)`.
        let found = unsafe { verify_guard_hash(base, img_size, base + q.rva) };
        if found != Some(q.hash) {
            tracing::warn!(
                rva = format_args!("{:#x}", q.rva),
                "Xbox trigger motors: script query hash mismatch; vehicle feedback disabled"
            );
            return;
        }
    }

    let stub = match callhook::after_stub(on_script_updated) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!(error = %e, "Xbox trigger motors: after_stub failed; vehicle feedback disabled");
            return;
        }
    };
    AFTER_STUB.store(stub, Ordering::Relaxed);
    IMAGE_BASE.store(base, Ordering::Release);
    // SAFETY: mapped title image prior to title execution; prologue is checked by `hook_entry`.
    match unsafe {
        callhook::hook_entry(
            base + SCRIPT_UPDATE_RVA,
            &SCRIPT_UPDATE_PROLOGUE,
            on_script_updating,
        )
    } {
        Ok(()) => {
            SCRIPT_HOOKED.store(true, Ordering::Release);
            tracing::info!("Xbox trigger motors: vehicle feedback attached to script update");
        }
        Err(e) => {
            tracing::warn!(error = %e, "Xbox trigger motors: script update hook skipped; title rumble only");
        }
    }
}

fn pe_image_size(base: usize) -> usize {
    // SAFETY: mapped PE image retains DOS and NT headers.
    unsafe {
        let e_lfanew = ((base + 0x3c) as *const u32).read_unaligned() as usize;
        ((base + e_lfanew + 0x50) as *const u32).read_unaligned() as usize
    }
}

/// Inspects a script handler's argument-count guard (`cmp dword ptr [rcx+0x10], 0; js <target>`)
/// and extracts the 64-bit immediate hash loaded at the branch target.
///
/// # Safety
/// `[base, base + size)` must be readable memory.
unsafe fn verify_guard_hash(base: usize, size: usize, entry: usize) -> Option<u64> {
    let end = base.checked_add(size)?;
    let slice = |addr: usize, len: usize| -> Option<&[u8]> {
        (addr >= base && addr.checked_add(len)? <= end)
            .then(|| unsafe { std::slice::from_raw_parts(addr as *const u8, len) })
    };
    let head = slice(entry, 64)?;
    let guard_pos =
        (0..head.len().saturating_sub(10)).find(|&i| head[i..i + 4] == [0x83, 0x79, 0x10, 0x00])?;
    let mut branch_addr = None;
    for j in guard_pos + 4..(guard_pos + 16).min(head.len().saturating_sub(1)) {
        if head[j] == 0x78 {
            branch_addr = Some((entry + j + 2).wrapping_add_signed(isize::from(head[j + 1] as i8)));
            break;
        }
        if j + 6 <= head.len() && head[j] == 0x0f && head[j + 1] == 0x88 {
            let disp = i32::from_le_bytes([head[j + 2], head[j + 3], head[j + 4], head[j + 5]]);
            branch_addr = Some((entry + j + 6).wrapping_add_signed(disp as isize));
            break;
        }
    }
    let body = slice(branch_addr?, 26)?;
    (0..16)
        .find(|&j| body[j] == 0x48 && (0xb8..=0xbf).contains(&body[j + 1]))
        .map(|j| u64::from_le_bytes(body[j + 2..j + 10].try_into().unwrap()))
        .filter(|&h| h != 0)
}

unsafe extern "C" fn on_script_updating(regs: *mut Regs) {
    // SAFETY: `callhook` provides valid register snapshot and return slot.
    let regs = unsafe { &mut *regs };
    SCRIPT_RETURNS.with(|stack| stack.borrow_mut().push(regs.ret));
    regs.ret = AFTER_STUB.load(Ordering::Relaxed) as u64;
}

unsafe extern "C" fn on_script_updated(_rax: u64, slot: *mut u64) {
    let Some(ret) = SCRIPT_RETURNS.with(|stack| stack.borrow_mut().pop()) else {
        crate::hook_return_lost("script update hook (xbox_triggers)");
    };
    // SAFETY: return-address slot owned by `after_stub`.
    unsafe { *slot = ret };
    if STOPPED.load(Ordering::Acquire) || !OWNS_SLOT0.load(Ordering::Acquire) {
        return;
    }
    let _ = std::panic::catch_unwind(sample_vehicle_on_script_thread);
}

#[repr(C, align(16))]
struct NativeCallCtx {
    args_ptr: *mut u64,
    ret_ptr: *mut u64,
    arg_count: i32,
    reserved: u32,
    _pad: u64,
    args: [u64; 32],
    ret: [u64; 4],
}

const _: () = {
    assert!(std::mem::offset_of!(NativeCallCtx, arg_count) == 0x10);
    assert!(std::mem::offset_of!(NativeCallCtx, args) == 0x20);
    assert!(std::mem::offset_of!(NativeCallCtx, ret) == 0x120);
};

/// Invokes a hash-verified read-only script query on the title's script thread.
///
/// # Safety
/// Must be called on the title's script thread after `install` verified the query hashes.
unsafe fn invoke_query(query: ScriptQuery, args: &[u64]) -> [u64; 4] {
    let mut ctx = NativeCallCtx {
        args_ptr: std::ptr::null_mut(),
        ret_ptr: std::ptr::null_mut(),
        arg_count: args.len() as i32,
        reserved: 0,
        _pad: 0,
        args: [0; 32],
        ret: [0; 4],
    };
    ctx.args[..args.len()].copy_from_slice(args);
    ctx.args_ptr = ctx.args.as_mut_ptr();
    ctx.ret_ptr = ctx.ret.as_mut_ptr();
    let func: extern "system" fn(*mut NativeCallCtx) =
        // SAFETY: verified script query entry point in mapped title image.
        unsafe { std::mem::transmute(IMAGE_BASE.load(Ordering::Acquire) + query.rva) };
    func(&mut ctx);
    ctx.ret
}

fn sample_vehicle_on_script_thread() {
    if !SCRIPT_HOOKED.load(Ordering::Acquire) {
        return;
    }
    let now = clock_ms();
    // SAFETY: running on script thread after `install` verified all 6 script queries.
    let sample = unsafe {
        let ped = invoke_query(Q_PLAYER_PED, &[]);
        if ped[0] == 0 && ped[1] == 0 {
            VehicleSample::default()
        } else {
            let veh = invoke_query(Q_PED_VEHICLE, &[ped[0], ped[1], 0]);
            if veh[0] == 0 && veh[1] == 0 {
                VehicleSample::default()
            } else {
                let speed =
                    f32::from_bits(invoke_query(Q_ENTITY_SPEED, &[veh[0], veh[1]])[0] as u32);
                let vec_ret = invoke_query(Q_ENTITY_SPEED_VEC, &[veh[0], veh[1], 1]);
                let local_x = f32::from_bits(vec_ret[0] as u32);
                let local_y = f32::from_bits((vec_ret[0] >> 32) as u32);
                let local_z = f32::from_bits(vec_ret[1] as u32);
                let airborne = invoke_query(Q_ENTITY_IN_AIR, &[veh[0], veh[1]])[0] != 0;
                let eng_raw = f32::from_bits(
                    invoke_query(Q_VEHICLE_ENGINE_HEALTH, &[veh[0], veh[1]])[0] as u32,
                );
                let engine_health = (eng_raw / 1000.0).clamp(0.0, 1.0);
                let (brake, throttle) = read_xinput_slot0_triggers();
                VehicleSample {
                    valid: true,
                    airborne,
                    speed: if speed.is_finite() {
                        speed.max(0.0)
                    } else {
                        0.0
                    },
                    local_velocity: [
                        if local_x.is_finite() { local_x } else { 0.0 },
                        if local_y.is_finite() { local_y } else { 0.0 },
                        if local_z.is_finite() { local_z } else { 0.0 },
                    ],
                    engine_health,
                    throttle,
                    brake,
                    now_ms: now,
                }
            }
        }
    };

    let tuning = FeedbackTuning::with_scale(strength_scale());
    let (lt, rt) = FEEDBACK_MODEL.with(|m| m.borrow_mut().step(&sample, &tuning));
    VEH_LT.store(lt.to_bits(), Ordering::Relaxed);
    VEH_RT.store(rt.to_bits(), Ordering::Relaxed);
    VEH_TS_MS.store(now, Ordering::Release);

    if telemetry_log_enabled() {
        let prev = LAST_LOG_MS.load(Ordering::Relaxed);
        if now.saturating_sub(prev) >= 1000
            && LAST_LOG_MS
                .compare_exchange(prev, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            tracing::info!(
                in_vehicle = sample.valid,
                speed = format_args!("{:.1}", sample.speed),
                airborne = sample.airborne,
                engine = format_args!("{:.2}", sample.engine_health),
                lt = format_args!("{lt:.2}"),
                rt = format_args!("{rt:.2}"),
                "Xbox trigger motors: telemetry"
            );
        }
    }
}

#[cfg(windows)]
fn read_xinput_slot0_triggers() -> (f32, f32) {
    use windows_sys::Win32::UI::Input::XboxController::{XINPUT_STATE, XInputGetState};
    let mut state = XINPUT_STATE::default();
    // SAFETY: plain stack-allocated XInput state struct.
    if unsafe { XInputGetState(0, &mut state) } != 0 {
        return (0.0, 0.0);
    }
    (
        f32::from(state.Gamepad.bLeftTrigger) / 255.0,
        f32::from(state.Gamepad.bRightTrigger) / 255.0,
    )
}

#[cfg(not(windows))]
fn read_xinput_slot0_triggers() -> (f32, f32) {
    (0.0, 0.0)
}

/// Snapshot of runtime signals fed into [`resolve_output_levels`].
#[derive(Clone, Copy, Debug, Default)]
pub struct OutputSnapshot {
    pub stopped: bool,
    pub focused: bool,
    pub menu_open: bool,
    pub grip_low: f32,
    pub grip_high: f32,
    pub title_lt: f32,
    pub title_rt: f32,
    pub title_ts_ms: u64,
    pub vehicle_lt: f32,
    pub vehicle_rt: f32,
    pub vehicle_ts_ms: u64,
}

/// Pure output resolver enforcing hard-zero on stop/blur/menu, watchdog TTLs, scaling, and
/// sub-threshold cut-off. Returns `[left_grip, right_grip, left_trigger, right_trigger]`.
pub fn resolve_output_levels(snap: &OutputSnapshot, now_ms: u64, scale: f32) -> [f64; 4] {
    if snap.stopped || !snap.focused || snap.menu_open {
        return [0.0; 4];
    }
    let grip_low = snap.grip_low.clamp(0.0, 1.0);
    let grip_high = snap.grip_high.clamp(0.0, 1.0);

    let title_fresh =
        snap.title_ts_ms != 0 && now_ms.saturating_sub(snap.title_ts_ms) <= TITLE_TTL_MS;
    let veh_fresh =
        snap.vehicle_ts_ms != 0 && now_ms.saturating_sub(snap.vehicle_ts_ms) <= VEHICLE_TTL_MS;

    let t_lt = if title_fresh {
        scale_trigger_level(snap.title_lt, scale)
    } else {
        0.0
    };
    let t_rt = if title_fresh {
        scale_trigger_level(snap.title_rt, scale)
    } else {
        0.0
    };
    let v_lt = if veh_fresh { snap.vehicle_lt } else { 0.0 };
    let v_rt = if veh_fresh { snap.vehicle_rt } else { 0.0 };

    [
        f64::from(grip_low),
        f64::from(grip_high),
        f64::from(t_lt.max(v_lt).clamp(0.0, 1.0)),
        f64::from(t_rt.max(v_rt).clamp(0.0, 1.0)),
    ]
}

/// Scales a raw trigger level by `scale`, forcing values below [`ZERO_CUTOFF`] to exact `0.0`.
pub fn scale_trigger_level(level: f32, scale: f32) -> f32 {
    if !level.is_finite() || !scale.is_finite() || level <= 0.0 || scale <= 0.0 {
        return 0.0;
    }
    let scaled = level * scale;
    if scaled < ZERO_CUTOFF {
        return 0.0;
    }
    scaled.clamp(0.0, 1.0)
}

/// 12-second motor test sequence (`XIAOHU_XBOX_TRIGGER_TEST=1`):
/// LT -> RT -> both triggers -> grips -> all four -> silence.
pub fn test_cycle_levels(now_ms: u64, scale: f32) -> [f64; 4] {
    let t = f64::from(scale.clamp(0.0, 1.0));
    match now_ms % 12_000 {
        0..2_000 => [0.0, 0.0, t, 0.0],
        2_000..4_000 => [0.0, 0.0, 0.0, t],
        4_000..6_000 => [0.0, 0.0, t, t],
        6_000..8_000 => [0.5, 0.5, 0.0, 0.0],
        8_000..10_000 => [1.0, 1.0, t, t],
        _ => [0.0, 0.0, 0.0, 0.0],
    }
}

#[cfg(windows)]
fn find_single_xbox_pad() -> Option<windows::Gaming::Input::Gamepad> {
    use windows_sys::Win32::UI::Input::XboxController::{XINPUT_STATE, XInputGetState};
    if crate::modules::gameinput::host_slot0_is_playstation() {
        return None;
    }
    let mut connected_mask = 0u8;
    for slot in 0..4u32 {
        let mut state = XINPUT_STATE::default();
        // SAFETY: plain out struct.
        if unsafe { XInputGetState(slot, &mut state) == 0 } {
            connected_mask |= 1u8 << slot;
        }
    }
    // Only engage when exactly one Xbox pad is connected on XInput slot 0.
    if connected_mask != 0b0001 {
        return None;
    }
    let list = windows::Gaming::Input::Gamepad::Gamepads().ok()?;
    if list.Size().ok()? != 1 {
        return None;
    }
    list.GetAt(0).ok()
}

#[cfg(windows)]
fn write_vibration(pad: &windows::Gaming::Input::Gamepad, levels: [f64; 4]) {
    use windows::Gaming::Input::GamepadVibration;
    let _ = pad.SetVibration(GamepadVibration {
        LeftMotor: levels[0],
        RightMotor: levels[1],
        LeftTrigger: levels[2],
        RightTrigger: levels[3],
    });
}

#[cfg(windows)]
fn hard_zero_pad() {
    if let Some(pad) = find_single_xbox_pad() {
        write_vibration(&pad, [0.0; 4]);
    }
}

#[cfg(not(windows))]
fn hard_zero_pad() {}

#[cfg(windows)]
fn output_thread() {
    /// Hands the grips back to XInput, also where this thread ends by a panic.
    struct HandBack;
    impl Drop for HandBack {
        fn drop(&mut self) {
            OWNS_SLOT0.store(false, Ordering::Release);
        }
    }
    let _hand_back = HandBack;
    let mut active_pad: Option<windows::Gaming::Input::Gamepad> = None;
    let mut last_scan = Instant::now()
        .checked_sub(RESCAN_PERIOD)
        .unwrap_or_else(Instant::now);
    let mut last_sent = [0.0f64; 4];
    let mut logged_wait = false;
    let scale = strength_scale();
    let test_mode = test_cycle_enabled();

    while !STOPPED.load(Ordering::Acquire) {
        std::thread::sleep(OUTPUT_PERIOD);
        if STOPPED.load(Ordering::Acquire) {
            break;
        }

        if last_scan.elapsed() >= RESCAN_PERIOD {
            last_scan = Instant::now();
            let found = find_single_xbox_pad();
            match (&active_pad, &found) {
                (None, Some(_)) => {
                    tracing::info!(
                        scale,
                        "Xbox trigger motors: driving single Xbox pad via Windows.Gaming.Input"
                    );
                    logged_wait = false;
                    last_sent = [0.0; 4];
                }
                (Some(old), None) => {
                    write_vibration(old, [0.0; 4]);
                    last_sent = [0.0; 4];
                    tracing::info!(
                        "Xbox trigger motors: single Xbox pad unavailable; grips returned to XInput"
                    );
                }
                _ => {}
            }
            if active_pad.is_none()
                && found.is_none()
                && !logged_wait
                && crate::modules::gameinput::xinput_pad_present()
            {
                logged_wait = true;
                tracing::info!(
                    "Xbox trigger motors: waiting for exactly one Xbox pad visible to Windows.Gaming.Input"
                );
            }
            active_pad = found;
            OWNS_SLOT0.store(active_pad.is_some(), Ordering::Release);
        }

        let Some(pad) = active_pad.as_ref() else {
            continue;
        };

        let now = clock_ms();
        let levels = if test_mode && !still(now) {
            test_cycle_levels(now, scale)
        } else {
            let grip = GRIP_MOTORS.load(Ordering::Relaxed);
            let snap = OutputSnapshot {
                stopped: still(now),
                focused: FOCUSED.load(Ordering::Relaxed),
                menu_open: MENU_OPEN.load(Ordering::Relaxed),
                grip_low: f32::from((grip >> 16) as u16) / 65535.0,
                grip_high: f32::from(grip as u16) / 65535.0,
                title_lt: f32::from_bits(TITLE_LT.load(Ordering::Relaxed)),
                title_rt: f32::from_bits(TITLE_RT.load(Ordering::Relaxed)),
                title_ts_ms: TITLE_TS_MS.load(Ordering::Acquire),
                vehicle_lt: f32::from_bits(VEH_LT.load(Ordering::Relaxed)),
                vehicle_rt: f32::from_bits(VEH_RT.load(Ordering::Relaxed)),
                vehicle_ts_ms: VEH_TS_MS.load(Ordering::Acquire),
            };
            resolve_output_levels(&snap, now, scale)
        };

        // Avoid redundant zero packets once already cleanly zeroed, while always refreshing
        // active vibration and always writing the transition back to exact zero.
        let all_zero = levels == [0.0; 4];
        if !all_zero || last_sent != [0.0; 4] {
            write_vibration(pad, levels);
            last_sent = levels;
        }
    }

    if let Some(pad) = active_pad.as_ref() {
        write_vibration(pad, [0.0; 4]);
    }
}

#[cfg(not(windows))]
fn output_thread() {}

/// One reading of the player's current vehicle state.
#[derive(Clone, Copy, Debug, Default)]
pub struct VehicleSample {
    pub valid: bool,
    pub airborne: bool,
    /// Total scalar speed in m/s.
    pub speed: f32,
    /// Velocity in vehicle-local axes: `[lateral, forward, vertical]` (m/s).
    pub local_velocity: [f32; 3],
    /// Normalized engine health (`0.0..=1.0`).
    pub engine_health: f32,
    /// Right trigger pull (`0.0..=1.0`).
    pub throttle: f32,
    /// Left trigger pull (`0.0..=1.0`).
    pub brake: f32,
    /// Monotonic sample timestamp in milliseconds.
    pub now_ms: u64,
}

/// Tuning parameters for the vehicle trigger feedback model.
#[derive(Clone, Copy, Debug)]
pub struct FeedbackTuning {
    pub scale: f32,
    pub brake_hum_gain: f32,
    pub abs_freq_hz: f32,
    pub abs_min_brake: f32,
    pub abs_gain: f32,
    pub abs_min_decel: f32,
    pub abs_min_slip_deg: f32,
    pub launch_min_throttle: f32,
    pub launch_gain: f32,
    pub launch_min_speed: f32,
    pub launch_max_speed: f32,
    pub drift_min_deg: f32,
    pub drift_gain: f32,
    pub drift_min_speed: f32,
    pub shift_gain: f32,
    pub damage_gain: f32,
    pub impact_gain: f32,
    pub landing_gain: f32,
    pub motor_floor: f32,
    pub max_level: f32,
}

impl FeedbackTuning {
    pub fn with_scale(scale: f32) -> Self {
        Self {
            scale,
            brake_hum_gain: 0.14,
            abs_freq_hz: 15.0,
            abs_min_brake: 0.55,
            abs_gain: 0.25,
            abs_min_decel: 3.0,
            abs_min_slip_deg: 6.0,
            launch_min_throttle: 0.75,
            launch_gain: 0.45,
            launch_min_speed: 1.0,
            launch_max_speed: 22.0,
            drift_min_deg: 8.0,
            drift_gain: 0.55,
            drift_min_speed: 4.0,
            shift_gain: 0.28,
            damage_gain: 0.22,
            impact_gain: 0.60,
            landing_gain: 0.55,
            motor_floor: MOTOR_FLOOR,
            max_level: 1.0,
        }
    }
}

/// Linearly decaying transient pulse over `[start_ms, end_ms)`.
#[derive(Clone, Copy, Debug, Default)]
struct DecayPulse {
    start_ms: u64,
    end_ms: u64,
    peak: f32,
}

impl DecayPulse {
    fn trigger(now_ms: u64, duration_ms: u64, peak: f32) -> Self {
        Self {
            start_ms: now_ms,
            end_ms: now_ms.saturating_add(duration_ms),
            peak,
        }
    }

    fn value(&self, now_ms: u64) -> f32 {
        if self.end_ms <= self.start_ms || now_ms >= self.end_ms {
            return 0.0;
        }
        let frac =
            (now_ms.saturating_sub(self.start_ms)) as f32 / (self.end_ms - self.start_ms) as f32;
        self.peak * (1.0 - frac.clamp(0.0, 1.0))
    }
}

fn estimate_gear(speed_mps: f32) -> u32 {
    if speed_mps < 5.0 {
        1
    } else if speed_mps < 12.0 {
        2
    } else if speed_mps < 22.0 {
        3
    } else if speed_mps < 35.0 {
        4
    } else {
        5
    }
}

/// Pure stateful physics-to-trigger feedback model.
#[derive(Clone, Copy, Debug, Default)]
pub struct VehicleFeedbackModel {
    initialized: bool,
    prev_ms: u64,
    prev_speed: f32,
    prev_forward: f32,
    prev_vertical: f32,
    smoothed_long_accel: f32,
    was_airborne: bool,
    prev_gear: u32,
    abs_phase: f32,
    damage_phase: f32,
    shift_pulse: DecayPulse,
    impact_pulse: DecayPulse,
    landing_pulse: DecayPulse,
}

impl VehicleFeedbackModel {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Computes `(left_trigger, right_trigger)` in `0.0..=1.0` from `sample` and `tuning`.
    pub fn step(&mut self, sample: &VehicleSample, tuning: &FeedbackTuning) -> (f32, f32) {
        if !sample.valid {
            self.reset();
            return (0.0, 0.0);
        }
        let [lateral, forward, vertical] = sample.local_velocity;
        if !self.initialized {
            *self = Self {
                initialized: true,
                prev_ms: sample.now_ms,
                prev_speed: sample.speed.max(0.0),
                prev_forward: forward,
                prev_vertical: vertical,
                was_airborne: sample.airborne,
                prev_gear: estimate_gear(sample.speed.max(0.0)),
                ..Self::default()
            };
            return (0.0, 0.0);
        }

        let mut dt = sample.now_ms.saturating_sub(self.prev_ms) as f32 / 1000.0;
        if dt <= 0.0001 || dt > 0.15 {
            dt = 1.0 / 60.0;
        }
        self.prev_ms = sample.now_ms;

        let speed = sample.speed.max(0.0);
        let slip_deg = lateral.abs().atan2(forward.abs().max(2.5)).to_degrees();
        let raw_accel = ((forward - self.prev_forward) / dt).clamp(-60.0, 60.0);
        self.smoothed_long_accel += (raw_accel - self.smoothed_long_accel) * 0.25;

        // Impacts (sudden speed drop while grounded) and landings (airborne -> grounded).
        let speed_drop = self.prev_speed - speed;
        if !sample.airborne && speed_drop > 5.0 {
            let intensity = (speed_drop / 20.0).clamp(0.3, 1.0);
            self.impact_pulse =
                DecayPulse::trigger(sample.now_ms, 250, tuning.impact_gain * intensity);
        }
        if self.was_airborne && !sample.airborne {
            let impact_v = (self.prev_vertical.abs() / 12.0).clamp(0.3, 1.0);
            self.landing_pulse =
                DecayPulse::trigger(sample.now_ms, 180, tuning.landing_gain * impact_v);
        }

        // Estimated gear upshift pulse on right trigger while accelerating on the ground.
        let gear = estimate_gear(speed);
        if !sample.airborne && gear > self.prev_gear && sample.throttle > 0.4 {
            self.shift_pulse = DecayPulse::trigger(sample.now_ms, 110, tuning.shift_gain);
        }
        self.prev_gear = gear;

        let mut left = 0.0f32;
        let mut right = 0.0f32;

        if !sample.airborne {
            // Left trigger: gentle brake hum + 15 Hz ABS modulation under hard braking.
            if sample.brake > 0.1 && speed > 1.5 {
                left = left.max(tuning.brake_hum_gain * sample.brake);
                let decel = (-self.smoothed_long_accel).max(0.0);
                if sample.brake >= tuning.abs_min_brake
                    && (decel >= tuning.abs_min_decel || slip_deg >= tuning.abs_min_slip_deg)
                {
                    self.abs_phase = (self.abs_phase + TAU * tuning.abs_freq_hz * dt) % TAU;
                    let pulse = 0.5 + 0.5 * self.abs_phase.sin();
                    let decel_factor = (decel / 15.0).clamp(0.35, 1.0);
                    left = left
                        .max(tuning.abs_gain * sample.brake * decel_factor * (0.4 + 0.6 * pulse));
                }
            }

            // Right trigger: launch wheel-spin rumble at low/mid speed under heavy throttle.
            if sample.throttle >= tuning.launch_min_throttle
                && speed >= tuning.launch_min_speed
                && speed <= tuning.launch_max_speed
                && self.smoothed_long_accel > 2.5
            {
                let speed_fade = 1.0
                    - ((speed - tuning.launch_min_speed)
                        / (tuning.launch_max_speed - tuning.launch_min_speed))
                        .clamp(0.0, 1.0);
                let accel_factor = (self.smoothed_long_accel / 12.0).clamp(0.25, 1.0);
                right = right.max(tuning.launch_gain * sample.throttle * speed_fade * accel_factor);
            }

            // Right trigger: drift / lateral slip feedback.
            if speed >= tuning.drift_min_speed && slip_deg >= tuning.drift_min_deg {
                let slip_factor = ((slip_deg - tuning.drift_min_deg) / 30.0).clamp(0.0, 1.0);
                right = right.max(tuning.drift_gain * slip_factor);
            }

            // Right trigger: rough low-frequency tremor when engine health is heavily damaged.
            if sample.engine_health < 0.45 && speed > 0.5 {
                let sev = ((0.45 - sample.engine_health) / 0.45).clamp(0.0, 1.0);
                self.damage_phase = (self.damage_phase + TAU * 9.0 * dt) % TAU;
                let wave = 0.5 + 0.5 * self.damage_phase.sin();
                right = right.max(tuning.damage_gain * sev * (0.45 + 0.55 * wave));
            }
        }

        right = right.max(self.shift_pulse.value(sample.now_ms));
        let shared_hit = self
            .impact_pulse
            .value(sample.now_ms)
            .max(self.landing_pulse.value(sample.now_ms));
        left = left.max(shared_hit);
        right = right.max(shared_hit);

        self.prev_speed = speed;
        self.prev_forward = forward;
        self.prev_vertical = vertical;
        self.was_airborne = sample.airborne;

        (shape_motor(left, tuning), shape_motor(right, tuning))
    }
}

/// Applies strength scale, cuts sub-threshold noise to exact `0.0`, lifts above-cutoff levels
/// to `motor_floor`, and clamps to `max_level`.
pub fn shape_motor(raw: f32, tuning: &FeedbackTuning) -> f32 {
    if !raw.is_finite() || !tuning.scale.is_finite() || raw <= 0.0 || tuning.scale <= 0.0 {
        return 0.0;
    }
    let scaled = raw * tuning.scale;
    if scaled < ZERO_CUTOFF {
        return 0.0;
    }
    scaled.max(tuning.motor_floor).clamp(0.0, tuning.max_level)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn driving_sample(
        now_ms: u64,
        speed: f32,
        forward: f32,
        lateral: f32,
        throttle: f32,
        brake: f32,
    ) -> VehicleSample {
        VehicleSample {
            valid: true,
            airborne: false,
            speed,
            local_velocity: [lateral, forward, 0.0],
            engine_health: 1.0,
            throttle,
            brake,
            now_ms,
        }
    }

    fn run_seq(samples: &[VehicleSample], scale: f32) -> Vec<(f32, f32)> {
        let mut model = VehicleFeedbackModel::default();
        let tuning = FeedbackTuning::with_scale(scale);
        samples.iter().map(|s| model.step(s, &tuning)).collect()
    }

    #[test]
    fn parse_scale_clamps_range_and_handles_invalid_text() {
        assert_eq!(parse_scale(None), 1.0);
        assert_eq!(parse_scale(Some("")), 1.0);
        assert_eq!(parse_scale(Some("0")), 0.0);
        assert_eq!(parse_scale(Some("0.5")), 0.5);
        assert_eq!(parse_scale(Some("2.5")), 2.0);
        assert_eq!(parse_scale(Some("-1.0")), 0.0);
        assert_eq!(parse_scale(Some("NaN")), 1.0);
        assert_eq!(parse_scale(Some("invalid")), 1.0);
    }

    #[test]
    fn scale_and_shape_hard_cut_sub_threshold_and_zero_scale() {
        let zero = FeedbackTuning::with_scale(0.0);
        assert_eq!(shape_motor(0.8, &zero), 0.0);
        assert_eq!(scale_trigger_level(0.8, 0.0), 0.0);

        let unity = FeedbackTuning::with_scale(1.0);
        assert_eq!(shape_motor(0.015, &unity), 0.0);
        assert_eq!(scale_trigger_level(0.015, 1.0), 0.0);
        assert_eq!(shape_motor(0.03, &unity), MOTOR_FLOOR);
        assert_eq!(shape_motor(3.0, &unity), 1.0);
    }

    #[test]
    fn on_foot_first_sample_and_steady_cruise_are_silent() {
        assert_eq!(run_seq(&[VehicleSample::default()], 1.0), [(0.0, 0.0)]);
        assert_eq!(
            run_seq(&[driving_sample(0, 20.0, 20.0, 0.0, 0.8, 0.0)], 1.0),
            [(0.0, 0.0)]
        );
        let cruise: Vec<_> = (0..40)
            .map(|i| driving_sample(i * 16, 18.0, 18.0, 0.0, 0.35, 0.0))
            .collect();
        assert!(run_seq(&cruise, 1.0).iter().all(|&out| out == (0.0, 0.0)));
    }

    #[test]
    fn braking_and_abs_drive_left_trigger_only() {
        let light: Vec<_> = (0..8)
            .map(|i| driving_sample(i * 16, 18.0, 18.0, 0.0, 0.0, 0.4))
            .collect();
        assert_eq!(*run_seq(&light, 1.0).last().unwrap(), (MOTOR_FLOOR, 0.0));

        let hard: Vec<_> = (0..35)
            .map(|i| {
                driving_sample(
                    i * 16,
                    32.0 - i as f32 * 0.8,
                    32.0 - i as f32 * 0.8,
                    0.0,
                    0.0,
                    1.0,
                )
            })
            .collect();
        let outs = run_seq(&hard, 1.0);
        let left_vals: Vec<f32> = outs.iter().skip(4).map(|o| o.0).collect();
        let (lo, hi) = left_vals
            .iter()
            .fold((f32::MAX, 0.0f32), |(a, b), &v| (a.min(v), b.max(v)));
        assert!(
            hi > 0.18 && hi - lo > 0.03,
            "expected ABS pulse: {left_vals:?}"
        );
        assert!(outs.iter().all(|o| o.1 == 0.0));
    }

    #[test]
    fn drift_launch_and_damage_drive_right_trigger_only() {
        let drift: Vec<_> = (0..10)
            .map(|i| driving_sample(i * 16, 16.0, 10.0, 8.0, 0.5, 0.0))
            .collect();
        let last_drift = *run_seq(&drift, 1.0).last().unwrap();
        assert_eq!(last_drift.0, 0.0);
        assert!(last_drift.1 > 0.2, "{last_drift:?}");

        let launch: Vec<_> = (0..10)
            .map(|i| {
                driving_sample(
                    i * 16,
                    2.0 + i as f32 * 0.5,
                    2.0 + i as f32 * 0.5,
                    0.0,
                    1.0,
                    0.0,
                )
            })
            .collect();
        let last_launch = *run_seq(&launch, 1.0).last().unwrap();
        assert_eq!(last_launch.0, 0.0);
        assert!(last_launch.1 > 0.1, "{last_launch:?}");
    }

    #[test]
    fn impact_and_landing_pulse_both_triggers_and_decay_to_zero() {
        let mut seq: Vec<_> = (0..4)
            .map(|i| driving_sample(i * 16, 25.0, 25.0, 0.0, 0.0, 0.0))
            .collect();
        seq.push(driving_sample(64, 5.0, 5.0, 0.0, 0.0, 0.0)); // 20 m/s sudden impact
        seq.push(driving_sample(400, 5.0, 5.0, 0.0, 0.0, 0.0)); // past 250 ms pulse
        let outs = run_seq(&seq, 1.0);
        assert!(outs[4].0 > 0.5 && outs[4].1 > 0.5, "{:?}", outs[4]);
        assert_eq!(outs[5], (0.0, 0.0));

        // Airborne touchdown landing pulse
        let land_seq = [
            VehicleSample {
                valid: true,
                airborne: true,
                speed: 15.0,
                local_velocity: [0.0, 15.0, -10.0],
                engine_health: 1.0,
                throttle: 0.0,
                brake: 0.0,
                now_ms: 0,
            },
            VehicleSample {
                valid: true,
                airborne: false,
                speed: 15.0,
                local_velocity: [0.0, 15.0, 0.0],
                engine_health: 1.0,
                throttle: 0.0,
                brake: 0.0,
                now_ms: 16,
            },
            VehicleSample {
                valid: true,
                airborne: false,
                speed: 15.0,
                local_velocity: [0.0, 15.0, 0.0],
                engine_health: 1.0,
                throttle: 0.0,
                brake: 0.0,
                now_ms: 300,
            },
        ];
        let land_outs = run_seq(&land_seq, 1.0);
        assert!(land_outs[1].0 > 0.3 && land_outs[1].1 > 0.3);
        assert_eq!(land_outs[2], (0.0, 0.0));
    }

    #[test]
    fn resolve_output_enforces_hard_zero_on_stop_menu_blur_and_ttl_expiry() {
        let active = OutputSnapshot {
            stopped: false,
            focused: true,
            menu_open: false,
            grip_low: 0.5,
            grip_high: 0.25,
            title_lt: 0.6,
            title_rt: 0.4,
            title_ts_ms: 1000,
            vehicle_lt: 0.2,
            vehicle_rt: 0.8,
            vehicle_ts_ms: 1000,
        };
        assert_eq!(
            resolve_output_levels(&active, 1100, 1.0),
            [0.5, 0.25, 0.6f32 as f64, 0.8f32 as f64]
        );

        // Watchdog TTL expired (> 500 ms without refresh): triggers hard-zero while grips remain.
        assert_eq!(
            resolve_output_levels(&active, 2000, 1.0),
            [0.5, 0.25, 0.0, 0.0]
        );

        // Menu open, unfocused, or stopped -> immediate hard zero on ALL 4 motors.
        assert_eq!(
            resolve_output_levels(
                &OutputSnapshot {
                    menu_open: true,
                    ..active
                },
                1100,
                1.0
            ),
            [0.0; 4]
        );
        assert_eq!(
            resolve_output_levels(
                &OutputSnapshot {
                    focused: false,
                    ..active
                },
                1100,
                1.0
            ),
            [0.0; 4]
        );
        assert_eq!(
            resolve_output_levels(
                &OutputSnapshot {
                    stopped: true,
                    ..active
                },
                1100,
                1.0
            ),
            [0.0; 4]
        );
    }

    #[test]
    fn after_a_panic_the_motors_rest_and_the_output_goes_on() {
        let levels = |now| {
            let asked = OutputSnapshot {
                stopped: still(now),
                focused: true,
                grip_low: 0.5,
                title_rt: 1.0,
                title_ts_ms: now,
                ..OutputSnapshot::default()
            };
            resolve_output_levels(&asked, now, 1.0)
        };
        assert_eq!(levels(9_000), [0.5, 0.0, 0.0, 1.0]);
        REST_UNTIL_MS.store(10_000, Ordering::Relaxed);
        assert_eq!(levels(9_999), [0.0; 4]);
        assert_eq!(levels(10_000), [0.5, 0.0, 0.0, 1.0]);
        REST_UNTIL_MS.store(0, Ordering::Relaxed);
    }

    #[test]
    fn test_cycle_covers_every_motor_and_ends_silent() {
        assert_eq!(test_cycle_levels(0, 1.0), [0.0, 0.0, 1.0, 0.0]);
        assert_eq!(test_cycle_levels(2_500, 1.0), [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(test_cycle_levels(4_500, 0.5), [0.0, 0.0, 0.5, 0.5]);
        assert_eq!(test_cycle_levels(6_500, 1.0), [0.5, 0.5, 0.0, 0.0]);
        assert_eq!(test_cycle_levels(8_500, 1.0), [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(test_cycle_levels(10_500, 1.0), [0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn verify_guard_hash_reads_short_and_near_branch_targets() {
        let mut short_code = vec![0x83, 0x79, 0x10, 0x00, 0x78, 0x02, 0xc3, 0xc3, 0x48, 0xb8];
        short_code.extend(0xAABB_CCDD_EEFF_0011u64.to_le_bytes());
        short_code.resize(128, 0xcc);
        let base = short_code.as_ptr() as usize;
        // SAFETY: synthetic buffer acts as mapped image.
        assert_eq!(
            unsafe { verify_guard_hash(base, short_code.len(), base) },
            Some(0xAABB_CCDD_EEFF_0011)
        );

        let plain = vec![0xc3u8; 128];
        let pbase = plain.as_ptr() as usize;
        // SAFETY: synthetic buffer acts as mapped image.
        assert_eq!(
            unsafe { verify_guard_hash(pbase, plain.len(), pbase) },
            None
        );
    }
}
