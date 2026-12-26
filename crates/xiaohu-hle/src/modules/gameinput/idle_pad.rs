//! A pad nobody holds does not vibrate. The title sets the motors of the pad
//! it knows whatever the player plays with: one that lies on the desk while
//! the keyboard and mouse play rattles there at every shot and crash.
//!
//! A pad is idle while the keyboard or mouse was used last
//! ([`super::last_input`], which the button prompts follow too) and nothing on
//! the pad itself is held: whoever steers with a pad and aims with the mouse
//! keeps the motors. The first button or stick brings back what the title
//! asks for at that moment.
//!
//! Of two pads, the one that lies there while the other plays is idle too
//! ([`Used`]): the title sees one pad, and what it asks of it goes to all. With
//! `XIAOHU_ONE_PAD=0` the title has each pad for itself, and its own say.

use std::sync::OnceLock;

use super::{AXIS_HELD, AXIS_MOVE, AXIS_OFF_REST, LastInput, PADS, PadState};

/// Every host slot, a bit each.
pub(super) const ALL: u8 = (1 << PADS) - 1;

/// A pad untouched this long before the last use of another one lies idle.
/// One pad that Windows shows twice (as itself, and as the one a program makes
/// of it) is used in both places at once, so neither is ever idle for the other.
const LAID_DOWN_US: u64 = 3_000_000;

/// What [`super::Source::owners`] says of a slot whose pad has no id of its own:
/// XInput and SDL keep a pad on its slot for as long as it is there.
pub(super) const OF_THE_SLOT: u64 = u64::MAX;

/// Per host slot, its pad and when that was last played with (the poll's clock
/// in microseconds). The time is the pad's, not the slot's: it goes along to
/// another slot, and with the pad when that leaves.
#[derive(Default)]
pub(super) struct Used(
    [Option<(Who, u64)>; PADS],
    [Option<(u64, [f32; PadState::AXES])>; PADS],
);

/// A pad: its id, and its slot if the id is only [`OF_THE_SLOT`].
type Who = (u64, usize);

impl Used {
    /// A stick resting off centre at connection is not held. Unlike the
    /// prompt detector, keep the starting point while a light push is held
    /// still, so steering with the mouse in the other hand keeps the motors.
    pub(super) fn held(&mut self, pads: &[Option<PadState>; PADS], ids: [u64; PADS]) -> u8 {
        let mut held = 0;
        for (slot, entry) in self.1.iter_mut().enumerate() {
            let Some(pad) = pads[slot] else {
                *entry = None;
                continue;
            };
            if entry.is_some_and(|(id, _)| id != ids[slot]) {
                *entry = None;
            }
            let (_, rest) = entry.get_or_insert_with(|| (ids[slot], pad.axes()));
            if !pad.pressed() {
                continue;
            }
            let pushed = |(axis, start): (f32, f32)| {
                axis.abs() > AXIS_HELD || (axis.abs() > AXIS_OFF_REST && (axis - start).abs() > AXIS_MOVE)
            };
            if pad.buttons != 0 || pad.axes().into_iter().zip(*rest).any(pushed) {
                held |= 1 << slot;
            }
        }
        held
    }

    /// A poll at `now`, with the pads and their ids. Returns the slots (a bit
    /// each) whose pads lie there while another connected one is played with.
    pub(super) fn poll(&mut self, pads: &[Option<PadState>; PADS], ids: [u64; PADS], now: u64) -> u8 {
        let before = self.0;
        let kept: [Option<u64>; PADS] = std::array::from_fn(|slot| {
            pads[slot]?;
            let who = who(ids[slot], slot);
            before.iter().flatten().find(|(pad, _)| *pad == who).map(|&(_, used)| used)
        });
        // A pad that comes is as good as the one played with last: neither may
        // fall silent before somebody plays with the other for a while.
        let newest = kept.into_iter().flatten().max().unwrap_or(0);
        self.0 = std::array::from_fn(|slot| {
            let pad = pads[slot]?;
            let used = if played(&pad) { now } else { kept[slot].unwrap_or(newest) };
            Some((who(ids[slot], slot), used))
        });
        let newest = self.0.iter().flatten().map(|&(_, used)| used).max().unwrap_or(0);
        (0..PADS)
            .filter(|&slot| self.0[slot].is_some_and(|(_, used)| newest.saturating_sub(used) > LAID_DOWN_US))
            .fold(0, |all, slot| all | 1 << slot)
    }
}

fn who(id: u64, slot: usize) -> Who {
    (id, if id == OF_THE_SLOT { slot } else { 0 })
}

/// Whether somebody plays with the pad: a button, a trigger pulled at all, or a
/// stick past half way. A worn stick that rests off its middle is no use.
fn played(pad: &PadState) -> bool {
    pad.buttons != 0
        || pad.left_trigger > 0.1
        || pad.right_trigger > 0.1
        || [pad.left_x, pad.left_y, pad.right_x, pad.right_y].iter().any(|axis| axis.abs() > 0.5)
}

/// `XIAOHU_RUMBLE_IDLE_PAD` (alias `VICTORY_RUMBLE_IDLE_PAD`, default off): a
/// pad vibrates even while the keyboard and mouse, or another pad, play.
fn idle_pads_rumble() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::asked_either("XIAOHU_RUMBLE_IDLE_PAD", "VICTORY_RUMBLE_IDLE_PAD").unwrap_or(false);
        tracing::info!(on, "pads: one that lies idle while the keyboard and mouse or another pad play still vibrates (XIAOHU_RUMBLE_IDLE_PAD)");
        on
    })
}

/// The host slots (a bit each) whose pads are idle now; `held`: those with
/// something held at the last poll, `lying`: what [`Used::poll`] said then. That
/// one goes whatever is held: it knows a worn stick, off its middle for good,
/// from one somebody plays with.
pub(super) fn now(held: u8, lying: u8) -> u8 {
    if idle_pads_rumble() { 0 } else { idle(super::last_input(), held, lying) }
}

pub(super) fn idle(last: Option<LastInput>, held: u8, lying: u8) -> u8 {
    let untouched = if last == Some(LastInput::KeyboardMouse) { ALL & !held } else { 0 };
    lying | untouched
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
        assert_eq!(idle(Some(LastInput::KeyboardMouse), 0b0000, 0), 0b1111);
        assert_eq!(idle(Some(LastInput::KeyboardMouse), 0b0101, 0), 0b1010);
        for last in [None, Some(LastInput::Pad), Some(LastInput::PlayStationPad), Some(LastInput::NintendoPad)] {
            assert_eq!(idle(last, 0, 0), 0, "{last:?}");
            assert_eq!(idle(last, 0b0001, 0), 0, "{last:?}");
            assert_eq!(idle(last, 0b0001, 0b0001), 0b0001, "{last:?}: a worn stick holds nothing");
        }
    }

    const SECOND: u64 = 1_000_000;

    #[test]
    fn a_lone_worn_stick_does_not_vibrate_until_pushed() {
        let mut used = Used::default();
        let mut motors = Motors::default();
        let mut poll = |left_x, call| {
            let pad = PadState { left_x, ..Default::default() };
            let held = used.held(&[Some(pad), None, None, None], XBOX);
            let idle = idle(Some(LastInput::KeyboardMouse), held, 0);
            motors.next(call, idle & 1 != 0)
        };
        for x in [0.35, 0.36, 0.34, 0.35] {
            assert_eq!(poll(x, Some(SHOT)), None);
        }
        assert_eq!(poll(0.47, None), Some(SHOT));
        assert_eq!(poll(0.47, Some(ROAD)), Some(ROAD));
        assert_eq!(poll(0.35, None), Some(STOP));
        assert_eq!(poll(0.9, Some(SHOT)), Some(SHOT));
    }

    #[test]
    fn of_two_pads_the_one_left_lying_is_idle_until_it_is_picked_up() {
        let rest = Some(PadState::default());
        let press = Some(PadState { buttons: super::super::A, ..Default::default() });
        // A worn stick: a third of the way off its middle, for good.
        let worn = Some(PadState { left_x: 0.35, ..Default::default() });
        let mut used = Used::default();
        let mut poll = |pads: [Option<PadState>; 2], second: u64| {
            used.poll(&[pads[0], pads[1], None, None], XBOX, second * SECOND)
        };
        assert_eq!(poll([worn, rest], 1), 0, "nobody has played yet: both");
        assert_eq!(poll([worn, press], 10), 0b0001, "slot 1 plays");
        assert!(worn.is_some_and(|pad| pad.pressed()), "it counts as held all the same");
        // A long scene without a touch changes nothing.
        assert_eq!(poll([worn, rest], 90), 0b0001);
        // The other hand: at once in the pad picked up, out of the one laid
        // down as soon as that one has rested for a while.
        assert_eq!(poll([press, rest], 91), 0b0010);
        // A light pull of a trigger is play as well.
        let light = Some(PadState { right_trigger: 0.3, ..Default::default() });
        assert_eq!(poll([rest, light], 95), 0b0001);
    }

    /// Four pads of XInput's.
    const XBOX: [u64; PADS] = [OF_THE_SLOT; PADS];

    #[test]
    fn a_pad_that_wakes_is_not_silenced_by_one_that_is_gone_or_lies_there() {
        let rest = Some(PadState::default());
        let press = Some(PadState { buttons: super::super::A, ..Default::default() });
        let mut used = Used::default();
        assert_eq!(used.poll(&[press, None, None, None], XBOX, 60 * SECOND), 0);
        // It is switched off, and another one wakes on the next slot: alone.
        assert_eq!(used.poll(&[None, rest, None, None], XBOX, 80 * SECOND), 0);
        // One that wakes beside a pad laid down long ago: both, until it plays.
        assert_eq!(used.poll(&[None, press, None, None], XBOX, 90 * SECOND), 0);
        assert_eq!(used.poll(&[rest, rest, None, None], XBOX, 200 * SECOND), 0);
        assert_eq!(used.poll(&[press, rest, None, None], XBOX, 201 * SECOND), 0b0010);
    }

    #[test]
    fn the_time_goes_with_a_pad_that_changes_its_slot() {
        let rest = Some(PadState::default());
        let press = Some(PadState { buttons: super::super::A, ..Default::default() });
        let mut used = Used::default();
        // Two PlayStation pads, the second one lies there; an Xbox pad comes,
        // and each of the others is on the next slot.
        let two = [7, 8, OF_THE_SLOT, OF_THE_SLOT];
        let three = [OF_THE_SLOT, 7, 8, OF_THE_SLOT];
        assert_eq!(used.poll(&[press, rest, None, None], two, 60 * SECOND), 0b0010);
        assert_eq!(used.poll(&[rest, rest, rest, None], three, 61 * SECOND), 0b0100);
        // The Xbox pad was not played with: it lies there once another is.
        assert_eq!(used.poll(&[rest, press, rest, None], three, 70 * SECOND), 0b0101);
        // It goes, and they are back where they were.
        assert_eq!(used.poll(&[rest, rest, None, None], two, 80 * SECOND), 0b0010);
    }

    #[test]
    fn a_pad_that_windows_shows_twice_is_never_idle_for_itself() {
        let rest = Some(PadState::default());
        let press = Some(PadState { right_trigger: 1.0, ..Default::default() });
        let mut used = Used::default();
        // The second place hears of each press and release a poll later.
        for round in 1..50 {
            let at = round * 2 * SECOND;
            assert_eq!(used.poll(&[press, rest, None, None], XBOX, at), 0, "{round}");
            assert_eq!(used.poll(&[press, press, None, None], XBOX, at + 4_000), 0, "{round}");
            assert_eq!(used.poll(&[rest, press, None, None], XBOX, at + 8_000), 0, "{round}");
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
