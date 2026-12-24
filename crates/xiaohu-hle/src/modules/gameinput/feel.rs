//! How a controller answers the player's hands: the sticks' sensitivity, curve
//! and dead zone, the triggers' dead zone, the strength of the vibration and of
//! the DualSense's trigger resistance.
//!
//! The rows are the "Controller" page's in the F1 menu and the launcher
//! (`crate::settings`), which read the switches (`XIAOHU_PAD_*`,
//! `XIAOHU_DS_TRIGGER_STRENGTH`) and hand every choice to [`ask`], at the start
//! and at once when it is changed. With every row at its default a reading and a
//! motor speed pass through bit for bit.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

use super::{PADS, PadState};

/// The left stick, the right one.
const LEFT: usize = 0;
const RIGHT: usize = 1;

static SENSITIVITY: [AtomicU32; 2] = [const { AtomicU32::new(100) }; 2];
static QUADRATIC: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
static DEAD: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
static TRIGGER_DEAD: AtomicU32 = AtomicU32::new(0);
static VIBRATION: AtomicU32 = AtomicU32::new(100);
static TRIGGER_STRENGTH: AtomicU32 = AtomicU32::new(100);

/// The rows whose choices are numbers in per cent ("off" is 0): a number
/// written by hand that is not in the list counts as the nearest that is.
pub const PERCENT_ROWS: [&str; 6] = [
    "pad_left_sens",
    "pad_left_dead",
    "pad_right_sens",
    "pad_right_dead",
    "pad_trigger_dead",
    "pad_vibration",
];

/// The number a choice of a [`PERCENT_ROWS`] row stands for.
pub fn percent(choice: &str) -> Option<u32> {
    if choice == "off" { Some(0) } else { choice.parse().ok() }
}

/// Puts a row's choice in effect. False for a row that is none of these.
pub fn ask(row: &str, choice: &str) -> bool {
    let number = |default: u32| percent(choice).unwrap_or(default);
    match row {
        "pad_left_sens" => SENSITIVITY[LEFT].store(number(100), Relaxed),
        "pad_right_sens" => SENSITIVITY[RIGHT].store(number(100), Relaxed),
        "pad_left_curve" => QUADRATIC[LEFT].store(choice == "quadratic", Relaxed),
        "pad_right_curve" => QUADRATIC[RIGHT].store(choice == "quadratic", Relaxed),
        "pad_left_dead" => DEAD[LEFT].store(number(0), Relaxed),
        "pad_right_dead" => DEAD[RIGHT].store(number(0), Relaxed),
        "pad_trigger_dead" => TRIGGER_DEAD.store(number(0), Relaxed),
        "pad_vibration" => VIBRATION.store(number(100), Relaxed),
        "ds_trigger_strength" => {
            let percent = match choice {
                "light" => 50,
                "strong" => 150,
                _ => 100,
            };
            TRIGGER_STRENGTH.store(percent, Relaxed);
        }
        _ => return false,
    }
    true
}

/// The vibration's strength in per cent.
pub(super) fn vibration() -> u32 {
    VIBRATION.load(Relaxed)
}

/// The strength of the DualSense's trigger resistance in per cent.
pub(super) fn trigger_strength() -> u32 {
    TRIGGER_STRENGTH.load(Relaxed)
}

/// A motor's speed at `percent` of what the title asked for.
pub(super) fn motor(speed: u16, percent: u32) -> u16 {
    if percent == 100 {
        return speed;
    }
    (u64::from(speed) * u64::from(percent) / 100).min(u64::from(u16::MAX)) as u16
}

/// One stick's answer: how far it reaches for the title, by how far it is pushed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stick {
    /// Per cent of the push.
    sensitivity: u32,
    /// Small moves smaller, a full push as far as ever.
    quadratic: bool,
    /// Per cent of the way that counts as rest.
    dead: u32,
}

impl Stick {
    const PLAIN: Self = Self { sensitivity: 100, quadratic: false, dead: 0 };

    fn of(side: usize) -> Self {
        Self {
            sensitivity: SENSITIVITY[side].load(Relaxed),
            quadratic: QUADRATIC[side].load(Relaxed),
            dead: DEAD[side].load(Relaxed),
        }
    }

    /// The push as a whole is shaped, not each axis alone, so the direction
    /// stays. Past the dead zone it begins at nothing: there is no jump at its
    /// edge. A corner (both axes near their ends) keeps its reach.
    fn shape(self, x: f32, y: f32) -> (f32, f32) {
        if self == Self::PLAIN {
            return (x, y);
        }
        let push = x.hypot(y);
        if !push.is_finite() || push == 0.0 {
            return (x, y);
        }
        let dead = self.dead.min(90) as f32 / 100.0;
        if push <= dead {
            return (0.0, 0.0);
        }
        let reach = push.min(1.0);
        let live = (reach - dead) / (1.0 - dead);
        let curved = if self.quadratic { live * live } else { live };
        let gain = (curved * self.sensitivity as f32 / 100.0).min(1.0) / reach;
        ((x * gain).clamp(-1.0, 1.0), (y * gain).clamp(-1.0, 1.0))
    }
}

/// A trigger's pull with its first `dead` per cent taken as rest.
fn pull(value: f32, dead: u32) -> f32 {
    if dead == 0 || !value.is_finite() {
        return value;
    }
    let dead = dead.min(90) as f32 / 100.0;
    ((value - dead) / (1.0 - dead)).clamp(0.0, 1.0)
}

fn shaped(mut pad: PadState, left: Stick, right: Stick, trigger_dead: u32) -> PadState {
    (pad.left_x, pad.left_y) = left.shape(pad.left_x, pad.left_y);
    (pad.right_x, pad.right_y) = right.shape(pad.right_x, pad.right_y);
    pad.left_trigger = pull(pad.left_trigger, trigger_dead);
    pad.right_trigger = pull(pad.right_trigger, trigger_dead);
    pad
}

/// Shapes the host's pads of one poll, after the layer's own menu has read them.
pub(super) fn shape(pads: &mut [Option<PadState>; PADS]) {
    let (left, right, dead) = (Stick::of(LEFT), Stick::of(RIGHT), TRIGGER_DEAD.load(Relaxed));
    if (left, right, dead) == (Stick::PLAIN, Stick::PLAIN, 0) {
        return;
    }
    for pad in pads.iter_mut().flatten() {
        *pad = shaped(*pad, left, right, dead);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(got: (f32, f32), want: (f32, f32)) {
        assert!((got.0 - want.0).abs() < 1e-5 && (got.1 - want.1).abs() < 1e-5, "{got:?}, not {want:?}");
    }

    const CURVE: Stick = Stick { quadratic: true, ..Stick::PLAIN };

    fn sensitivity(percent: u32) -> Stick {
        Stick { sensitivity: percent, ..Stick::PLAIN }
    }

    fn dead(percent: u32) -> Stick {
        Stick { dead: percent, ..Stick::PLAIN }
    }

    #[test]
    fn at_the_defaults_a_reading_passes_bit_for_bit() {
        for (x, y) in [(0.0, -0.0), (0.0123, -0.4), (1.0, 1.0), (-0.7, 0.7001), (f32::NAN, 0.5)] {
            let (a, b) = Stick::PLAIN.shape(x, y);
            assert_eq!((a.to_bits(), b.to_bits()), (x.to_bits(), y.to_bits()));
            assert_eq!(pull(x, 0).to_bits(), x.to_bits());
        }
        for speed in [0, 1, 32_767, u16::MAX] {
            assert_eq!(motor(speed, 100), speed);
        }
    }

    #[test]
    fn the_quadratic_curve_softens_small_moves_and_keeps_the_ends() {
        near(CURVE.shape(0.5, 0.0), (0.25, 0.0));
        near(CURVE.shape(0.0, -0.2), (0.0, -0.04));
        near(CURVE.shape(-1.0, 0.0), (-1.0, 0.0));
        near(CURVE.shape(0.9, 0.9), (0.9, 0.9));
    }

    #[test]
    fn sensitivity_goes_no_further_than_a_full_push() {
        near(sensitivity(50).shape(1.0, 0.0), (0.5, 0.0));
        near(sensitivity(150).shape(0.4, -0.2), (0.6, -0.3));
        near(sensitivity(200).shape(0.8, 0.0), (1.0, 0.0));
        near(sensitivity(200).shape(1.0, -1.0), (1.0, -1.0));
    }

    #[test]
    fn the_dead_zone_is_rest_and_has_no_step_at_its_edge() {
        let stick = dead(20);
        assert_eq!(stick.shape(0.1, -0.1), (0.0, 0.0));
        assert_eq!(stick.shape(0.2, 0.0), (0.0, 0.0));
        let (just, _) = stick.shape(0.201, 0.0);
        assert!(just > 0.0 && just < 0.01, "{just}");
        near(stick.shape(0.6, 0.0), (0.5, 0.0));
        near(stick.shape(0.0, -1.0), (0.0, -1.0));
        assert_eq!(pull(0.1, 10), 0.0);
        assert!((pull(0.55, 10) - 0.5).abs() < 1e-5);
        assert_eq!(pull(1.0, 10), 1.0);
    }

    #[test]
    fn every_setting_keeps_direction_range_and_order() {
        for sensitivity in [50, 100, 130, 200] {
            for quadratic in [false, true] {
                for dead in [0, 5, 30] {
                    let stick = Stick { sensitivity, quadratic, dead };
                    for degrees in (0..360).step_by(15) {
                        let (sin, cos) = (degrees as f32).to_radians().sin_cos();
                        // To the edge of the square a stick may report.
                        let edge = 1.0 / sin.abs().max(cos.abs());
                        let mut last = 0.0;
                        for step in 0..=50 {
                            let push = edge * step as f32 / 50.0;
                            let (x, y) = stick.shape(cos * push, sin * push);
                            assert!(x.abs() <= 1.0 && y.abs() <= 1.0, "{stick:?} {degrees} {push}: {x} {y}");
                            assert!((x * sin - y * cos).abs() < 1e-4, "{stick:?} turned at {degrees} {push}");
                            let out = x * cos + y * sin;
                            assert!(out + 1e-5 >= last, "{stick:?} fell back at {degrees} {push}");
                            last = out;
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_motor_takes_its_share_and_stops_at_its_most() {
        assert_eq!(motor(40_000, 50), 20_000);
        assert_eq!(motor(40_000, 0), 0);
        assert_eq!(motor(60_000, 150), u16::MAX);
        assert_eq!(motor(0, 150), 0);
    }

    #[test]
    fn a_pad_is_shaped_stick_by_stick_and_its_buttons_are_left() {
        let pad = PadState {
            buttons: 0x2A,
            left_trigger: 0.05,
            right_trigger: 1.0,
            left_x: 0.5,
            left_y: 0.0,
            right_x: 0.0,
            right_y: 0.5,
        };
        let out = shaped(pad, CURVE, sensitivity(150), 10);
        assert_eq!((out.buttons, out.left_trigger, out.right_trigger), (0x2A, 0.0, 1.0));
        near((out.left_x, out.left_y), (0.25, 0.0));
        near((out.right_x, out.right_y), (0.0, 0.75));
    }

    #[test]
    fn a_choice_stands_for_its_number() {
        assert_eq!(percent("off"), Some(0));
        assert_eq!(percent("120"), Some(120));
        assert_eq!(percent("quadratic"), None);
        assert!(!ask("fps_pill", "on"));
    }
}
