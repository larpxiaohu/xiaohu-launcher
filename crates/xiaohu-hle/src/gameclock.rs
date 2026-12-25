//! The title's game clock against the wall clock (build 1.0.2.1 only).
//!
//! The title steps its game timer (and with it vehicles, peds, animation,
//! the day clock) by the real frame time, but never by less than one frame
//! of its frame-rate setting: its timer step (`+0x2226040`) takes
//! `max(real, least)`, clamped to 1/15 s, where the settings apply
//! (`+0x22434a0`) makes `least = 1 / frame-rate setting` (30 on this build).
//! A console title never draws faster than its setting, so that is exact
//! there. Here frames may be shorter than the setting: with "uncapped" the
//! title is told 59 (`least` = 16.95 ms) while frames take 10 ms at 100 fps,
//! so each of them still moves the game on 16.95 ms and the game runs 1.7
//! times too fast; a host cap above the title's setting does the same.
//!
//! - `XIAOHU_GAME_CLOCK_LOG=1`: every 5 s, one line with the wall time, the
//!   title's frames and game time in that window and their ratio (`speed`;
//!   1.00 = real time, 0 while paused), the least step and the day clock.
//!   Reads only.
//! - `XIAOHU_REAL_GAME_TIME=1`: use zero as the timer minimum at the read.
//!   Each update uses its measured interval, including short frames under a cap.
//!   The update steps one more timer (`+0xa958358`) by itself while the game is
//!   paused, with a read of the same minimum of its own: that one is zero too.
//! - `XIAOHU_TIMER_CARRY` and `XIAOHU_SHORT_STEPS`: what else ran at the wrong
//!   pace, in `crate::movesteps`.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The least game-timer step in seconds (`f32`), written by the settings apply.
const LEAST_STEP: usize = 0x684_9844;
/// Byte: the timer takes the least step (set at the timer's start).
const LEAST_ON: usize = 0x745_3CC0;
/// The game timer: milliseconds `u32` at +0, frames `u32` at +4, last step
/// in seconds `f32` at +0xC.
const GAME_TIMER: usize = 0xABB_EF40;
const GAME_STEP: usize = GAME_TIMER + 0xC;
/// Byte: the game is paused (its timer stands).
const PAUSED: usize = 0xABB_E2E0;
/// The time scale used in the last update (`f32`, 1 = normal, less = slow motion).
const TIME_SCALE: usize = 0x6DF_5B80;
/// The in-game clock: eight `i32` (weekday, day, month, year, hour, minute, second, ms).
const DAY_CLOCK: usize = 0xAB5_CDC0;

const MINIMUM_READ: usize = 0x222_605A;
const LOAD_MINIMUM: [u8; 8] = [0xC5, 0xFA, 0x10, 0x25, 0xE2, 0x37, 0x62, 0x04];
// vxorps xmm4,xmm4,xmm4 followed by four nops. Preserves flags.
const ZERO_MINIMUM: [u8; 8] = [0xC5, 0xD8, 0x57, 0xE4, 0x90, 0x90, 0x90, 0x90];

/// The same minimum where the update steps the timer at `+0xa958358` while the
/// game is paused. The least step of 1/3000 s right behind it stays, and the
/// step is divided by only after that.
const PAUSED_MINIMUM_READ: usize = 0x222_6854;
const LOAD_PAUSED_MINIMUM: [u8; 8] = [0xC5, 0xFA, 0x10, 0x0D, 0xE8, 0x2F, 0x62, 0x04];
// vxorps xmm1,xmm1,xmm1 followed by four nops. Preserves flags.
const ZERO_PAUSED_MINIMUM: [u8; 8] = [0xC5, 0xF0, 0x57, 0xC9, 0x90, 0x90, 0x90, 0x90];

/// One title instruction verified before anything is read:
/// `(rva, len, disp_offset, opcode_prefix, expected_target, description)`.
type Use = (usize, usize, usize, &'static [u8], usize, &'static str);

const USES: [Use; 7] = [
    (0x224_35EA, 8, 4, &[0xC5, 0xFA, 0x11, 0x05], LEAST_STEP, "the settings apply's least-step write"),
    (0x222_605A, 8, 4, &[0xC5, 0xFA, 0x10, 0x25], LEAST_STEP, "the timer step's least-step read"),
    (0x222_604D, 7, 2, &[0x80, 0x3D], LEAST_ON, "the timer step's least-step test"),
    (0x222_673B, 6, 2, &[0x8B, 0x05], GAME_TIMER, "the update's game timer read"),
    (0x222_68F7, 8, 4, &[0xC5, 0xFA, 0x10, 0x05], GAME_STEP, "the update's game step read"),
    (0x222_66AD, 8, 4, &[0xC5, 0x7A, 0x11, 0x05], TIME_SCALE, "the update's time scale write"),
    (0x222_6710, 7, 3, &[0x40, 0x8A, 0x3D], PAUSED, "the update's pause read"),
];

static BASE: AtomicUsize = AtomicUsize::new(0);

fn flag(name: &str) -> bool {
    std::env::var(name)
        .or_else(|_| std::env::var(name.replacen("XIAOHU_", "VICTORY_", 1)))
        .is_ok_and(|v| v.trim() == "1")
}

/// Checks every site's instruction reaches the expected global.
///
/// # Safety
/// `base..base + size` must be readable (the mapped title image).
unsafe fn checks(base: usize, size: usize) -> Result<(), String> {
    for (at, len, disp, op, want, what) in USES {
        let got = (at.checked_add(len).is_some_and(|end| end <= size))
            // SAFETY: inside `0..size` of the caller's image.
            .then(|| unsafe { std::slice::from_raw_parts((base + at) as *const u8, len) })
            .filter(|b| b.starts_with(op))
            .map(|b| target(at, len, &b[disp..disp + 4]));
        if got != Some(want) {
            return Err(format!("{what} at title+{at:#x} does not reach title+{want:#x} ({got:x?})"));
        }
    }
    Ok(())
}

fn target(at: usize, len: usize, disp: &[u8]) -> usize {
    let d = i32::from_le_bytes([disp[0], disp[1], disp[2], disp[3]]);
    (at as i64 + len as i64 + i64::from(d)) as usize
}

fn real_game_time_enabled_from(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> bool {
    let non_blank = |v: &&std::ffi::OsStr| v.to_str().is_none_or(|s| !s.trim().is_empty());
    let picked = primary.filter(non_blank).or_else(|| alias.filter(non_blank));
    xiaohu_core::switch::default_on_value("XIAOHU_REAL_GAME_TIME", picked)
}

/// Starts the probe and / or the fix when asked (build 1.0.2.1 only); logs
/// one line saying what happened.
///
/// # Safety
/// `base..base + size` must be the mapped title image before any title thread executes.
pub unsafe fn install(blake3_hex: &str, base: usize, size: usize) {
    let log = flag("XIAOHU_GAME_CLOCK_LOG");
    // On by default (`0`, `off`, `false`, `no` turns it off).
    let fix = real_game_time_enabled_from(
        std::env::var_os("XIAOHU_REAL_GAME_TIME").as_deref(),
        std::env::var_os("VICTORY_REAL_GAME_TIME").as_deref(),
    );
    // On by default: the steps in whole milliseconds add up to the timer's total.
    let carry = xiaohu_core::switch::asked_either("XIAOHU_TIMER_CARRY", "VICTORY_TIMER_CARRY").unwrap_or(true);
    let short_steps = xiaohu_core::switch::on_either("XIAOHU_SHORT_STEPS", "VICTORY_SHORT_STEPS");
    if !log && !fix && !carry && !short_steps {
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BUILD) {
        tracing::warn!("game clock: XIAOHU_GAME_CLOCK_LOG / XIAOHU_REAL_GAME_TIME / XIAOHU_TIMER_CARRY / XIAOHU_SHORT_STEPS left out: not for this game build (1.0.2.1 only)");
        return;
    }
    if carry {
        // SAFETY: the caller's mapped image, no title thread runs yet.
        match unsafe { crate::movesteps::carry_milliseconds(base, size) } {
            Ok(()) => tracing::info!("game clock: what a frame leaves of a millisecond counts in the next step (XIAOHU_TIMER_CARRY=1)"),
            Err(e) => tracing::warn!("game clock: XIAOHU_TIMER_CARRY left out: {e}"),
        }
    }
    if short_steps || log {
        // SAFETY: as above.
        match unsafe { crate::movesteps::follow(base, size, short_steps) } {
            Ok(()) if short_steps => tracing::info!("game clock: movements with a least step follow shorter frames (XIAOHU_SHORT_STEPS=1)"),
            Ok(()) => {}
            Err(e) => tracing::warn!("game clock: the frame's last timer step is not followed as asked (XIAOHU_SHORT_STEPS / XIAOHU_GAME_CLOCK_LOG): {e}"),
        }
    }
    if !log && !fix {
        return;
    }
    // SAFETY: the caller's mapped image.
    if let Err(why) = unsafe { checks(base, size) } {
        tracing::warn!("game clock: XIAOHU_GAME_CLOCK_LOG / XIAOHU_REAL_GAME_TIME left out: {why}");
        return;
    }
    if fix {
        // SAFETY: inside the image `checks` went through (the timer step's sites lie on both sides
        // of it), the bytes are compared, and the title has not started.
        let paused =
            unsafe { xiaohu_loader::callhook::patch_bytes(base + PAUSED_MINIMUM_READ, &LOAD_PAUSED_MINIMUM, &ZERO_PAUSED_MINIMUM) };
        if let Err(e) = paused {
            tracing::warn!("game clock: the paused timer keeps its minimum: {e}");
        }
    }
    let patched = if fix {
        // SAFETY: checks verified the instruction bounds and the title has not started.
        match unsafe { xiaohu_loader::callhook::patch_bytes(base + MINIMUM_READ, &LOAD_MINIMUM, &ZERO_MINIMUM) } {
            Ok(()) => {
                tracing::info!("game clock: using measured frame time at the timer minimum read");
                true
            }
            Err(e) => {
                tracing::warn!("game clock: timer minimum patch failed: {e}");
                false
            }
        }
    } else {
        false
    };
    if !log {
        return;
    }
    BASE.store(base, Relaxed);
    tracing::info!("game clock: logging game time against wall time every 5 s (XIAOHU_GAME_CLOCK_LOG=1)");
    let spawned = std::thread::Builder::new()
        .name("xiaohu-gameclock".to_owned())
        .spawn(move || watch(patched));
    if let Err(e) = spawned {
        tracing::warn!("game clock: thread not started: {e}");
    }
}

/// Reads a global of the title.
///
/// # Safety
/// `rva` must be one of the verified globals above.
unsafe fn at<T: Copy>(rva: usize) -> T {
    // SAFETY: the caller's verified global of the mapped image.
    unsafe { std::ptr::read_volatile((BASE.load(Relaxed) + rva) as *const T) }
}

struct Window {
    wall: Instant,
    game_ms: u32,
    frames: u32,
    /// `crate::movesteps::counted` when the window began.
    counted: (u32, u32),
    /// Wall time the title's pause byte was set.
    paused: Duration,
}

fn effective_minimum(configured: f32, enabled: bool, patched: bool) -> f32 {
    if enabled && !patched { configured } else { 0.0 }
}

fn watch(patched: bool) {
    let tick = Duration::from_millis(10);
    let mut window: Option<Window> = None;
    let mut last = Instant::now();
    loop {
        std::thread::sleep(tick);
        let now = Instant::now();
        // SAFETY: verified globals.
        let (game_ms, frames, paused): (u32, u32, u8) =
            unsafe { (at(GAME_TIMER), at(GAME_TIMER + 4), at(PAUSED)) };
        let w = window.get_or_insert_with(|| Window {
            wall: now,
            game_ms,
            frames,
            counted: crate::movesteps::counted(),
            paused: Duration::ZERO,
        });
        if paused != 0 {
            w.paused += now - last;
        }
        last = now;
        let wall = now - w.wall;
        if wall < Duration::from_secs(5) {
            continue;
        }
        // SAFETY: verified globals.
        let (scale, step, clock): (f32, f32, [i32; 8]) =
            unsafe { (at(TIME_SCALE), at(GAME_STEP), at(DAY_CLOCK)) };
        // SAFETY: both globals were checked at install time.
        let (least, enabled): (f32, u8) = unsafe { (at(LEAST_STEP), at(LEAST_ON)) };
        let effective = effective_minimum(least, enabled != 0, patched);
        let dframes = frames.wrapping_sub(w.frames);
        let dgame = game_ms.wrapping_sub(w.game_ms);
        let secs = wall.as_secs_f64();
        let running = (wall.saturating_sub(w.paused)).as_secs_f64();
        let (total, steps) = crate::movesteps::counted();
        let (total, steps) = (total.wrapping_sub(w.counted.0), steps.wrapping_sub(w.counted.1));
        let per = |v: f64, n: u32| if n == 0 { 0.0 } else { v / f64::from(n) };
        tracing::info!(
            wall_s = format_args!("{secs:.2}"),
            paused_s = format_args!("{:.2}", w.paused.as_secs_f64()),
            title_frames = dframes,
            fps = format_args!("{:.1}", f64::from(dframes) / secs),
            frame_ms = format_args!("{:.2}", per(secs * 1000.0, dframes)),
            game_ms = dgame,
            game_ms_per_frame = format_args!("{:.2}", per(f64::from(dgame), dframes)),
            speed = format_args!("{:.3}", if running > 0.0 { f64::from(dgame) / (running * 1000.0) } else { 0.0 }),
            timers = format_args!("{:.3}", per(f64::from(steps), total)),
            effective_least_ms = format_args!("{:.2}", effective * 1000.0),
            configured_least_ms = format_args!("{:.2}", least * 1000.0),
            last_step_ms = format_args!("{:.2}", step * 1000.0),
            time_scale = format_args!("{scale:.3}"),
            day_clock = format_args!("{:02}:{:02}:{:02}", clock[4], clock[5], clock[6]),
            "game clock: game time against wall time (speed 1.000 = real time)"
        );
        window = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_reports_effective_minimum() {
        let setting = 1.0 / 30.0;
        assert_eq!(effective_minimum(setting, true, true), 0.0);
        assert_eq!(effective_minimum(setting, false, false), 0.0);
        assert_eq!(effective_minimum(setting, true, false), setting);
    }

    /// The title's bytes at each site (build 1.0.2.1) reach the named global.
    #[test]
    fn retail_bytes_reach_their_globals() {
        let retail: [(usize, &[u8]); 7] = [
            (0x224_35EA, &[0xC5, 0xFA, 0x11, 0x05, 0x52, 0x62, 0x60, 0x04]),
            (0x222_605A, &[0xC5, 0xFA, 0x10, 0x25, 0xE2, 0x37, 0x62, 0x04]),
            (0x222_604D, &[0x80, 0x3D, 0x6C, 0xDC, 0x22, 0x05, 0x00]),
            (0x222_673B, &[0x8B, 0x05, 0xFF, 0x87, 0x99, 0x08]),
            (0x222_68F7, &[0xC5, 0xFA, 0x10, 0x05, 0x4D, 0x86, 0x99, 0x08]),
            (0x222_66AD, &[0xC5, 0x7A, 0x11, 0x05, 0xCB, 0xF4, 0xBC, 0x04]),
            (0x222_6710, &[0x40, 0x8A, 0x3D, 0xC9, 0x7B, 0x99, 0x08]),
        ];
        let mut image = vec![0u8; 0x225_0000];
        for ((at, bytes), (uat, len, disp, op, want, what)) in retail.into_iter().zip(USES) {
            assert_eq!(at, uat, "{what}");
            assert_eq!(bytes.len(), len, "{what}");
            assert!(bytes.starts_with(op), "{what}");
            assert_eq!(target(at, len, &bytes[disp..disp + 4]), want, "{what}");
            image[at..at + len].copy_from_slice(bytes);
        }
        // SAFETY: `image` is a readable buffer of its length.
        unsafe {
            assert!(checks(image.as_ptr() as usize, image.len()).is_ok());
            assert!(checks(image.as_ptr() as usize, 0x100).is_err());
        }
        image[0x224_35EA] = 0x90;
        // SAFETY: as above.
        unsafe { assert!(checks(image.as_ptr() as usize, image.len()).is_err()) };
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn patched_minimum_uses_each_measured_frame_across_settings_changes() {
        use windows_sys::Win32::System::Memory::{
            VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ,
        };
        if !std::arch::is_x86_feature_detected!("avx") { return; }

        // Windows x64 puts elapsed seconds in xmm0 and the setting in xmm1.
        // Seed xmm4 from xmm1, execute the production patch, return max(xmm0,xmm4).
        let mut code = vec![0xc5, 0xf8, 0x28, 0xe1];
        code.extend_from_slice(&ZERO_MINIMUM);
        code.extend_from_slice(&[0xc5, 0xfa, 0x5f, 0xc4, 0xc3]);
        // SAFETY: private zeroed page. Nothing else can execute or modify it.
        unsafe {
            let page = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READ);
            assert!(!page.is_null());
            xiaohu_loader::callhook::patch_bytes(page as usize, &vec![0; code.len()], &code).unwrap();
            let step: extern "system" fn(f32, f32) -> f32 = std::mem::transmute(page);
            for (elapsed, setting) in [(0.012, 1.0 / 30.0), (0.021333, 1.0 / 60.0), (0.0005, 1.0 / 30.0)] {
                assert_eq!(step(elapsed, setting), elapsed);
            }
            assert_ne!(VirtualFree(page, 0, MEM_RELEASE), 0);
        }
    }

    #[test]
    fn timer_patch_replaces_only_the_verified_minimum_load() {
        let (rva, len, disp, prefix, global, _) = USES[1];
        assert_eq!(rva, MINIMUM_READ);
        assert_eq!(len, ZERO_MINIMUM.len());
        assert!(LOAD_MINIMUM.starts_with(prefix));
        assert_eq!(target(rva, len, &LOAD_MINIMUM[disp..]), global);
        assert_eq!(global, LEAST_STEP);
    }

    #[test]
    fn the_paused_timers_patch_replaces_only_its_minimum_load() {
        // vmovss xmm1, [least step], as at the timer step but for the register.
        assert_eq!(LOAD_PAUSED_MINIMUM[..4], [0xC5, 0xFA, 0x10, 0x0D]);
        assert_eq!(target(PAUSED_MINIMUM_READ, 8, &LOAD_PAUSED_MINIMUM[4..]), LEAST_STEP);
        // Between two sites `checks` verifies, so inside the image.
        assert!(USES.iter().any(|u| u.0 < PAUSED_MINIMUM_READ) && USES.iter().any(|u| u.0 > PAUSED_MINIMUM_READ + 8));
    }

    /// The title's step of the paused timer behind the load (`+0x222685c` to
    /// `+0x222689c`), in its order of compares and blends.
    #[test]
    fn a_paused_step_is_the_measured_one_without_the_minimum() {
        let most = 1.0f32 / 15.0;
        let floor = 1.0f32 / 3000.0;
        let step = |real: f32, least: f32| {
            let held = if real < least { least } else { most.min(real) };
            let floored = if held < floor { floor } else { most.min(held) };
            most.min(floored)
        };
        assert_eq!(step(1.0 / 200.0, 1.0 / 59.0), 1.0 / 59.0, "3.4 times too fast at 200 frames a second");
        for real in [1.0 / 200.0, 1.0 / 120.0, 1.0 / 40.0] {
            assert_eq!(step(real, 0.0), real);
        }
        assert_eq!(step(0.0, 0.0), floor, "never zero: the title divides by it");
        assert_eq!(step(0.5, 0.0), most);
    }

    #[test]
    fn real_game_time_defaults_on_and_parses_off_words_and_precedence() {
        use std::ffi::OsStr;

        // Unset or blank keeps default ON.
        assert!(real_game_time_enabled_from(None, None));
        assert!(real_game_time_enabled_from(Some(OsStr::new("  ")), None));

        // Common off words disable it.
        for off in ["0", "off", "OFF", "false", "False", "no", "NO", " off ", "\"0\""] {
            assert!(
                !real_game_time_enabled_from(Some(OsStr::new(off)), None),
                "{off:?} should turn XIAOHU_REAL_GAME_TIME off"
            );
            assert!(
                !real_game_time_enabled_from(None, Some(OsStr::new(off))),
                "{off:?} via VICTORY_REAL_GAME_TIME should turn it off"
            );
        }

        // Common on words enable it.
        for on in ["1", "on", "ON", "true", "yes"] {
            assert!(
                real_game_time_enabled_from(Some(OsStr::new(on)), Some(OsStr::new("0"))),
                "XIAOHU_REAL_GAME_TIME={on:?} should beat VICTORY_REAL_GAME_TIME=0"
            );
        }
        assert!(!real_game_time_enabled_from(
            Some(OsStr::new("off")),
            Some(OsStr::new("1"))
        ));
    }
}
