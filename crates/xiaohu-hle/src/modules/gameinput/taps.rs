//! Keep a sampled digital KB/M tap visible to one current-reading request
//! for this pad. With a 4-8 ms poll, a short press and release can both
//! precede the next title frame. Never replay taps on a later device or
//! after a long stall ([`KEEP_US`], and in one long frame of the title
//! [`KEEP_LONG_US`]); analog stick motion follows its own rules.
//!
//! [`PadTaps`] does the same for a host pad, whose short press was lost the
//! same way.
use super::PadState;

/// How long a press the title has not read is kept.
const KEEP_US: u64 = 100_000;
/// How long while the title is still in the frame of the press
/// ([`crate::long_frame`]): it reads once a frame, so in a frame longer than
/// [`KEEP_US`] a press was gone before the title could see it.
const KEEP_LONG_US: u64 = 1_000_000;

#[derive(Default)]
pub(super) struct Taps {
    previous: u16,
    pending: u16,
    pressed: [u64; 16],
    /// The title's frame at the press.
    frames: [u64; 16],
}

/// Whether an unread press made at `pressed` in the title's frame `frame` is
/// given up at `now`.
fn given_up(now: u64, pressed: u64, frame: u64) -> bool {
    let age = now.saturating_sub(pressed);
    age >= KEEP_LONG_US || (age >= KEEP_US && !crate::long_frame::still(frame))
}

fn bits(p: PadState) -> u16 {
    (p.buttons & 0x3fff) as u16
        | (u16::from(p.left_trigger > 0.5) << 14)
        | (u16::from(p.right_trigger > 0.5) << 15)
}

impl Taps {
    pub(super) fn poll(&mut self, mut keys: PadState, active: bool, now: u64) -> PadState {
        if !active {
            self.previous = 0;
            self.pending = 0;
            return keys;
        }
        let down = bits(keys);
        let rising = down & !std::mem::replace(&mut self.previous, down);
        self.pending |= rising;
        let mut check = self.pending;
        while check != 0 {
            let i = check.trailing_zeros() as usize;
            let bit = 1u16 << i;
            check &= !bit;
            if rising & bit != 0 {
                self.pressed[i] = now;
                self.frames[i] = crate::long_frame::now();
            } else if given_up(now, self.pressed[i], self.frames[i]) {
                self.pending &= !bit;
            }
        }
        keys.buttons |= u32::from(self.pending & 0x3fff);
        if self.pending & (1 << 14) != 0 {
            keys.left_trigger = 1.0;
        }
        if self.pending & (1 << 15) != 0 {
            keys.right_trigger = 1.0;
        }
        keys
    }

    pub(super) fn read(&mut self, pad: PadState) {
        self.pending &= !bits(pad);
    }
}

/// `XIAOHU_PAD_TAPS` (alias `VICTORY_PAD_TAPS`, default on): [`PadTaps`].
pub(super) fn pads() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::asked_either("XIAOHU_PAD_TAPS", "VICTORY_PAD_TAPS").unwrap_or(true);
        tracing::info!(on, "pads: a press shorter than a frame is kept until the title has read it (XIAOHU_PAD_TAPS)");
        on
    })
}

/// [`Taps`] for a host pad. The title reads the pad's newest state once a
/// frame, so in a long frame a press that is over by then was never seen. A
/// press the title has read ends when the player's does, and sticks and held
/// triggers are always as they are.
#[derive(Default)]
pub(super) struct PadTaps {
    taps: Taps,
    /// How far the left and the right trigger were pulled in the last press.
    peak: [f32; 2],
}

impl PadTaps {
    pub(super) fn poll(&mut self, pad: PadState, active: bool, now: u64) -> PadState {
        let before = self.taps.previous;
        let mut out = self.taps.poll(pad, active, now);
        let triggers = [
            (pad.left_trigger, &mut out.left_trigger),
            (pad.right_trigger, &mut out.right_trigger),
        ];
        for (i, (pulled, out)) in triggers.into_iter().enumerate() {
            if pulled > 0.5 {
                let new = before & (1 << (14 + i)) == 0;
                self.peak[i] = if new { pulled } else { self.peak[i].max(pulled) };
                *out = pulled;
            } else if *out > pulled {
                // Let go unread: as far as it was pulled, not all the way.
                *out = self.peak[i];
            }
        }
        out
    }

    pub(super) fn read(&mut self, pad: PadState) {
        self.taps.read(pad);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::gameinput::A;

    #[test]
    fn a_16ms_press_reaches_a_30fps_reader_once_on_its_own_device() {
        let neutral = PadState::default();
        let held = PadState {
            buttons: A,
            right_trigger: 1.,
            ..neutral
        };
        let mut slots: [Taps; 2] = Default::default();
        for slot in &mut slots {
            slot.poll(held, true, 8_000);
            assert_eq!(slot.poll(neutral, true, 24_000), held);
        }
        slots[1].read(held);
        assert_eq!(slots[1].poll(neutral, true, 32_000), neutral);
        let read = slots[0].poll(neutral, true, 32_000);
        assert_eq!(read, held);
        slots[0].read(read);
        assert_eq!(slots[0].poll(neutral, true, 40_000), neutral);
    }

    #[test]
    fn unread_edges_expire_independently_and_capture_changes_discard_them() {
        let mut t = Taps::default();
        let rest = PadState::default();
        t.poll(
            PadState {
                left_trigger: 1.,
                right_x: 0.8,
                ..rest
            },
            true,
            5,
        );
        let second = PadState { buttons: A, ..rest };
        t.poll(second, true, 80_005);
        assert_eq!(t.poll(rest, true, 100_005), second);
        assert_eq!(t.poll(rest, false, 105_005), rest);
        assert_eq!(t.poll(rest, true, 115_005), rest);
    }

    #[test]
    fn a_short_press_waits_for_the_end_of_a_long_frame() {
        use crate::long_frame::tests::{FRAME, with_frames};
        let rest = PadState::default();
        let held = PadState { buttons: A, ..rest };
        // Pressed at 0, let go at 60 ms, looked at every 4 ms until `until`.
        let pressed = |until: u64| {
            let mut t = Taps::default();
            for now in (0..=until).step_by(4_000) {
                t.poll(if now < 60_000 { held } else { rest }, true, now);
            }
            t
        };
        // Without a count of frames (or with the switch off): 100 ms.
        assert_eq!(pressed(96_000).poll(rest, true, 99_999), held);
        assert_eq!(pressed(96_000).poll(rest, true, 100_000), rest);
        with_frames(100, || {
            // The title reads it at the end of its frame of 300 ms, once.
            let mut t = pressed(296_000);
            assert_eq!(t.poll(rest, true, 300_000), held);
            t.read(held);
            assert_eq!(t.poll(rest, true, 304_000), rest);
            // The title goes on and does not ask: gone.
            let mut t = pressed(296_000);
            FRAME.set(Some(104));
            assert_eq!(t.poll(rest, true, 300_000), rest);
            FRAME.set(Some(100));
            // Nor is it kept through a long stall.
            assert_eq!(pressed(996_000).poll(rest, true, 999_999), held);
            assert_eq!(pressed(996_000).poll(rest, true, 1_000_000), rest);
        });
    }

    #[test]
    fn a_pads_unread_pull_keeps_its_depth_and_a_held_one_is_as_it_is() {
        let pull = |left_trigger: f32| PadState { left_trigger, left_x: left_trigger / 2., ..Default::default() };
        let mut t = PadTaps::default();
        for (now, pulled) in [(5_000, 0.3), (10_000, 0.6), (15_000, 0.8), (20_000, 0.7)] {
            assert_eq!(t.poll(pull(pulled), true, now), pull(pulled));
        }
        // Let go before the title read it: the deepest pull, the stick as it is.
        let kept = PadState { left_trigger: 0.8, ..pull(0.1) };
        assert_eq!(t.poll(pull(0.1), true, 25_000), kept);
        t.read(kept);
        assert_eq!(t.poll(pull(0.1), true, 30_000), pull(0.1));
        // One the title has read ends with the player's.
        assert_eq!(t.poll(pull(0.9), true, 35_000), pull(0.9));
        t.read(pull(0.9));
        assert_eq!(t.poll(pull(0.2), true, 40_000), pull(0.2));
        // Not after a long stall, and not while the input is not the title's.
        t.poll(pull(0.9), true, 45_000);
        assert_eq!(t.poll(pull(0.0), true, 145_000), pull(0.0));
        t.poll(pull(0.9), true, 150_000);
        assert_eq!(t.poll(pull(0.0), false, 155_000), pull(0.0));
        assert_eq!(t.poll(pull(0.0), true, 160_000), pull(0.0));
    }
}
