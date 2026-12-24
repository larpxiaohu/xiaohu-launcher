//! Raw mouse motion and keyboard stand-in for FoxHound mode (`VICTORY_MNK=foxhound`).
//!
//! Pure FoxHound `controls.txt` mode with zero GPU crate dependencies:
//! - Hot-reloads `%LOCALAPPDATA%\victory\controls.txt` (or `VICTORY_CONTROLS_FILE`) every 500 ms
//! - Smooths raw mouse velocity with 8 ms attack / 12 ms return (or 25 ms when `VICTORY_INPUT_FAST=0`)
//! - Maps velocity through [`foxhound::mouse_stick`] (`deadzone`, `curve`, `full_at`, `sensitivity`, `invert_y`)
//! - Reads live mouse buttons (`0x01`, `0x02`, `0x04`, `0x05`, `0x06`) via `GetAsyncKeyState` ORed with WndProc latches

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use super::foxhound::{self as fox, Controls};
use super::{
    A, B, DOWN, KeyState, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};

static MOUSE_MOVED: [AtomicI32; 2] = [const { AtomicI32::new(0) }; 2];
/// Lock-free snapshots updated by `current_controls()` so `mousehook::look_returned`
/// never locks `CACHE` or performs 500 ms disk reloads on the title's camera thread.
static FOX_INIT: AtomicBool = AtomicBool::new(false);
static FOX_SENS_BITS: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static FOX_INVERT_Y: AtomicBool = AtomicBool::new(false);

pub(crate) fn look_sensitivity() -> f32 {
    if !FOX_INIT.load(Ordering::Acquire) {
        let _ = current_controls();
    }
    f32::from_bits(FOX_SENS_BITS.load(Relaxed)).max(0.05)
}

pub(crate) fn look_invert_y() -> bool {
    if !FOX_INIT.load(Ordering::Acquire) {
        let _ = current_controls();
    }
    FOX_INVERT_Y.load(Relaxed)
}

pub(crate) fn mouse_moved(dx: i32, dy: i32) {
    MOUSE_MOVED[0].fetch_add(dx, Relaxed);
    MOUSE_MOVED[1].fetch_add(dy, Relaxed);
}

pub(crate) fn clear_motion() {
    MOUSE_MOVED[0].store(0, Relaxed);
    MOUSE_MOVED[1].store(0, Relaxed);
    if let Some(m) = MOTION.get()
        && let Ok(mut g) = m.lock()
    {
        *g = Motion::default();
    }
}

#[derive(Default)]
struct Motion {
    velocity: [f32; 2],
    last: Option<Instant>,
}

static MOTION: OnceLock<Mutex<Motion>> = OnceLock::new();

pub(crate) fn current_controls() -> Controls {
    #[derive(Default)]
    struct Cache {
        checked: Option<Instant>,
        stamp: Option<SystemTime>,
        reads: u64,
        controls: Controls,
    }
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if cache
        .checked
        .is_none_or(|t| t.elapsed() >= Duration::from_millis(500))
    {
        cache.checked = Some(Instant::now());
        if let Ok(path) = fox::file() {
            let stamp = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
            if (cache.reads == 0 || stamp != cache.stamp)
                && let Ok(bytes) = std::fs::read(&path)
            {
                let text = super::mouse::decode_controls(&bytes);
                cache.controls = Controls::parse(&text);
                cache.stamp = stamp;
                cache.reads += 1;
                tracing::info!(
                    path = %path.display(),
                    reloads = cache.reads - 1,
                    mouse = cache.controls.mouse,
                    sensitivity = cache.controls.sensitivity,
                    deadzone = cache.controls.deadzone,
                    curve = cache.controls.curve,
                    full_at = cache.controls.full_at,
                    "foxhound controls.txt loaded"
                );
            }
        }
    }
    FOX_SENS_BITS.store(cache.controls.sensitivity.max(0.05).to_bits(), Relaxed);
    FOX_INVERT_Y.store(cache.controls.invert_y, Relaxed);
    FOX_INIT.store(true, Ordering::Release);
    cache.controls.clone()
}

/// Whether `vk` is one of the left stick's keys (entries 16 to 19, as
/// [`fox_pad`] reads them).
pub(super) fn walks_with(vk: u8) -> bool {
    vk != 0 && current_controls().keys[16..20].iter().any(|keys| keys.contains(&vk))
}

pub(crate) fn fox_capture() -> bool {
    if crate::settings::is_open() || crate::mapmouse::is_map_active() {
        return false;
    }
    current_controls().mouse
}

fn mouse_smooth_seconds(moving: bool, fast: bool) -> f32 {
    if !fast {
        0.025
    } else if moving {
        0.008
    } else {
        0.012
    }
}

fn fox_pad(c: &Controls, held: impl Fn(u8) -> bool, stick: (f32, f32)) -> PadState {
    let pressed = c
        .keys
        .map(|keys| keys.into_iter().any(|vk| vk != 0 && held(vk)));
    let bits = [
        MENU,
        VIEW,
        A,
        B,
        X,
        Y,
        UP,
        DOWN,
        LEFT,
        RIGHT,
        LEFT_SHOULDER,
        RIGHT_SHOULDER,
        LEFT_STICK,
        RIGHT_STICK,
    ];
    let on = |i: usize| u8::from(pressed[i]) as f32;
    let look = (on(23) - on(22), on(20) - on(21));
    let (right_x, right_y) = if stick.0.hypot(stick.1) > look.0.hypot(look.1) {
        stick
    } else {
        look
    };
    PadState {
        buttons: bits
            .into_iter()
            .zip(pressed)
            .filter_map(|(b, p)| p.then_some(b))
            .fold(0, |a, b| a | b),
        left_trigger: on(14),
        right_trigger: on(15),
        left_x: on(19) - on(18),
        left_y: on(16) - on(17),
        right_x,
        right_y,
    }
}

fn sampled_pad(
    c: &Controls,
    keys: &[KeyState],
    stick: (f32, f32),
    mouse_held: impl Fn(u8) -> bool,
) -> PadState {
    let has = |vk| keys.iter().any(|k| k.virtual_key == vk);
    fox_pad(
        c,
        |vk| match vk {
            1 | 2 | 4..=6 => mouse_held(vk),
            0x10 => has(0x10) || has(0xA0) || has(0xA1),
            0x11 => has(0x11) || has(0xA2) || has(0xA3),
            0x12 => has(0x12) || has(0xA4) || has(0xA5),
            _ => has(vk),
        },
        stick,
    )
}

pub(super) fn sample(keys: &[KeyState]) -> PadState {
    let c = current_controls();
    let [dx, dy] = MOUSE_MOVED.each_ref().map(|v| v.swap(0, Relaxed));
    let mut m = MOTION
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !super::mouse::foreground_is_ours() || crate::settings::is_open() {
        *m = Motion::default();
        super::mouse::clear_key_latch();
        return PadState::default();
    }
    let keys = super::mouse::poll_keys_with_latch(keys);
    let keys = keys.as_ref();
    let on_map = crate::mapmouse::is_map_active();
    let (wheel_open, hud_menu) = crate::mousehook::refresh_hud_state_cache();
    let _ = crate::mousehook::refresh_activity_stick(
        c.mouse && !on_map && !wheel_open && !hud_menu.blocks_vehicle_overrides(),
    );
    let now = Instant::now();
    let dt = m
        .last
        .replace(now)
        .map_or(0.008, |t| now.duration_since(t).as_secs_f32())
        .clamp(0.001, 0.1);
    let fast = super::fast_input();
    let stick = if c.mouse && !on_map && !crate::mousehook::camera_live() {
        for (v, d) in m.velocity.iter_mut().zip([dx, dy]) {
            let seconds = mouse_smooth_seconds(d != 0, fast);
            *v += (d as f32 / dt - *v) * (dt / seconds.max(f32::EPSILON)).min(1.0);
        }
        fox::mouse_stick(m.velocity[0], m.velocity[1], &c)
    } else {
        m.velocity = [0.0; 2];
        (0.0, 0.0)
    };
    let mut pad = sampled_pad(&c, keys, stick, |vk| {
        !on_map && super::mouse::mouse_button_held(vk)
    });
    if on_map {
        let map = crate::mapmouse::pad();
        for (pressed, bit) in [
            (map.a, A),
            (map.b, B),
            (map.x, X),
            (map.left_shoulder, LEFT_SHOULDER),
            (map.right_shoulder, RIGHT_SHOULDER),
        ] {
            if pressed {
                pad.buttons |= bit;
            }
        }
        if map.left_trigger {
            pad.left_trigger = 1.0;
        }
        if map.right_trigger {
            pad.right_trigger = 1.0;
        }
    }
    pad
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn either_foxhound_key_presses_the_same_button() {
        let c = Controls::default();
        for key in [0x0D, 0x20] {
            assert_eq!(fox_pad(&c, |vk| vk == key, (0.0, 0.0)).buttons, A);
        }
    }

    #[test]
    fn look_keys_reach_pad_with_mouse_idle() {
        let keys = [KeyState {
            virtual_key: b'L',
            ..Default::default()
        }];
        let pad = sampled_pad(&Controls::default(), &keys, (0.0, 0.0), |_| false);
        assert_eq!(pad.right_x, 1.0);
    }

    #[test]
    fn mouse_buttons_drive_triggers_and_stick_click() {
        let c = Controls::default();
        let pad = sampled_pad(&c, &[], (0.0, 0.0), |vk| vk == 0x01 || vk == 0x04);
        assert_eq!(pad.right_trigger, 1.0);
        assert_eq!(pad.left_trigger, 0.0);
        assert_eq!(pad.buttons & RIGHT_STICK, RIGHT_STICK);
    }

    #[test]
    fn mouse_smooth_defaults_and_fast_mode() {
        assert_eq!(mouse_smooth_seconds(true, false), 0.025);
        assert_eq!(mouse_smooth_seconds(false, false), 0.025);
        assert_eq!(mouse_smooth_seconds(true, true), 0.008);
        assert_eq!(mouse_smooth_seconds(false, true), 0.012);
    }

    #[test]
    fn key_latch_short_tap_registers_once_in_foxhound_backend() {
        let _guard = super::super::mouse::KEY_LATCH_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        super::super::mouse::clear_key_latch();
        let c = Controls::default();
        // FoxHound binds `ls` to [F, 0x10 (Shift)]. Latching LShift (0xA0)
        // must register LEFT_STICK once when host::keys() is empty, then clear.
        super::super::mouse::latch_key_down_for_test(0xA0);
        let p1 = super::super::mouse::poll_keys_with_latch(&[]);
        assert_eq!(
            sampled_pad(&c, &p1, (0.0, 0.0), |_| false).buttons,
            LEFT_STICK
        );
        let p2 = super::super::mouse::poll_keys_with_latch(&[]);
        assert_eq!(sampled_pad(&c, &p2, (0.0, 0.0), |_| false).buttons, 0);

        // Focus loss / menu open clear drops unread latched taps.
        super::super::mouse::latch_key_down_for_test(0x0D);
        super::super::mouse::clear_key_latch();
        let p3 = super::super::mouse::poll_keys_with_latch(&[]);
        assert_eq!(sampled_pad(&c, &p3, (0.0, 0.0), |_| false).buttons, 0);
    }
}
