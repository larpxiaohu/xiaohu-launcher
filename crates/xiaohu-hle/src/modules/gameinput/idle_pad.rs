//! A pad nobody holds does not vibrate. The title sets the motors of the pad
//! it knows whatever the player plays with: one that lies on the desk while
//! the keyboard and mouse play rattles there at every shot and crash.
//!
//! A pad is idle while the keyboard or mouse was used last
//! ([`super::last_input`], which the button prompts follow too) and nothing on
//! the pad itself is held: whoever steers with a pad and aims with the mouse
//! keeps the motors. The first button or stick brings back what the title
//! asks for at that moment.

use std::sync::OnceLock;

use super::{LastInput, PADS};

/// `XIAOHU_RUMBLE_IDLE_PAD` (alias `VICTORY_RUMBLE_IDLE_PAD`, default off): a
/// pad vibrates even while the keyboard and mouse play.
fn idle_pads_rumble() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::asked_either("XIAOHU_RUMBLE_IDLE_PAD", "VICTORY_RUMBLE_IDLE_PAD").unwrap_or(false);
        tracing::info!(on, "pads: one that lies idle while the keyboard and mouse play still vibrates (XIAOHU_RUMBLE_IDLE_PAD)");
        on
    })
}

/// The host slots (a bit each) whose pads are idle now; `held`: those with
/// something held at the last poll.
pub(super) fn now(held: u8) -> u8 {
    if idle_pads_rumble() { 0 } else { idle(super::last_input(), held) }
}

fn idle(last: Option<LastInput>, held: u8) -> u8 {
    if last == Some(LastInput::KeyboardMouse) { !held & ((1 << PADS) - 1) } else { 0 }
}

/// One pad's motor levels: low frequency, high frequency.
type Levels = (u16, u16);

/// What the title asked of one pad's motors last, and what the host was told.
#[derive(Clone, Copy, Default)]
pub(super) struct Motors {
    asked: Levels,
    sent: Levels,
}

impl Motors {
    /// One look: `call` is what the title asked for since the last one. What
    /// to set on the host, if anything. A pad in use gets every call, as the
    /// title made it. An idle one is stopped once and gets only stops.
    pub(super) fn next(&mut self, call: Option<Levels>, idle: bool) -> Option<Levels> {
        if let Some(levels) = call {
            self.asked = levels;
        }
        let levels = if idle { Levels::default() } else { self.asked };
        let send = levels != self.sent || (call.is_some() && levels == self.asked);
        self.sent = levels;
        send.then_some(levels)
    }

    /// The levels the host was told last, if a motor runs.
    pub(super) fn running(&self) -> Option<Levels> {
        (self.sent != Levels::default()).then_some(self.sent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STOP: Levels = (0, 0);
    const SHOT: Levels = (9_000, 40_000);
    const ROAD: Levels = (3_000, 0);

    #[test]
    fn only_a_pad_with_nothing_held_is_idle_and_only_beside_the_keyboard_and_mouse() {
        assert_eq!(idle(Some(LastInput::KeyboardMouse), 0b0000), 0b1111);
        assert_eq!(idle(Some(LastInput::KeyboardMouse), 0b0101), 0b1010);
        for last in [None, Some(LastInput::Pad), Some(LastInput::PlayStationPad), Some(LastInput::NintendoPad)] {
            assert_eq!(idle(last, 0), 0, "{last:?}");
        }
    }

    #[test]
    fn a_pad_in_use_gets_every_call_and_nothing_else() {
        let mut motors = Motors::default();
        for call in [Some(SHOT), None, Some(SHOT), Some(STOP), Some(STOP), None, Some(ROAD)] {
            assert_eq!(motors.next(call, false), call);
        }
    }

    #[test]
    fn a_pad_laid_down_stops_once_and_then_gets_only_stops() {
        let mut motors = Motors::default();
        motors.next(Some(SHOT), false);
        assert_eq!(motors.next(None, true), Some(STOP));
        assert_eq!(motors.next(None, true), None);
        assert_eq!(motors.next(Some(SHOT), true), None);
        // The stop of a pad that came back passes, idle or not.
        assert_eq!(motors.next(Some(STOP), true), Some(STOP));
    }

    #[test]
    fn a_pad_picked_up_gets_what_the_title_asks_for_now() {
        let mut motors = Motors::default();
        motors.next(Some(SHOT), true);
        motors.next(Some(ROAD), true);
        assert_eq!(motors.next(None, false), Some(ROAD));
        assert_eq!(motors.next(None, false), None);
        motors.next(Some(STOP), true);
        assert_eq!(motors.next(None, false), None);
    }
}
