//! `XIAOHU_PAD_FOCUS_ONLY` (alias `VICTORY_PAD_FOCUS_ONLY`, default off): the
//! pads are the title's only while its window is in front. Behind another one
//! they rest, for the F1 menu too, and do not vibrate, as the keyboard and the
//! mouse rest there anyway.
//!
//! Off, because many play on a television while another window is the active
//! one. What it takes away goes nowhere: no button waits for the return.

use std::sync::OnceLock;

use super::{PADS, PadState};

/// Whether the switch is on.
pub(super) fn on() -> bool {
    #[cfg(test)]
    if let Some(on) = tests::ON.get() {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on =
            xiaohu_core::switch::asked_either("XIAOHU_PAD_FOCUS_ONLY", "VICTORY_PAD_FOCUS_ONLY")
                .unwrap_or(false);
        tracing::info!(
            on,
            "pads: at rest while another window is in front (XIAOHU_PAD_FOCUS_ONLY)"
        );
        on
    })
}

/// Whether the pads rest now: what is pressed on them is then no use of them
/// either, not for the button prompts, the mouse or the vibration.
pub(super) fn away() -> bool {
    on() && !super::host::focused()
}

/// A trigger let go: below this.
const TRIGGER_REST: f32 = 0.25;

/// What was held on each pad while another window was in front: it is not the
/// title's until it has been let go (the A that closed that window would
/// otherwise be a press in the game).
#[derive(Default)]
pub(super) struct FrontOnly([Held; PADS]);

#[derive(Clone, Copy, Default)]
struct Held {
    buttons: u32,
    triggers: [bool; 2],
}

impl FrontOnly {
    /// One poll's pads, with the title's window in `front` or not.
    pub(super) fn poll(&mut self, pads: &mut [Option<PadState>; PADS], front: bool) {
        for (held, pad) in self.0.iter_mut().zip(pads) {
            let Some(pad) = pad else {
                *held = Held::default();
                continue;
            };
            if !front {
                *held = Held {
                    buttons: pad.buttons,
                    triggers: [pad.left_trigger, pad.right_trigger]
                        .map(|pull| pull >= TRIGGER_REST),
                };
                *pad = PadState::default();
                continue;
            }
            held.buttons &= pad.buttons;
            pad.buttons &= !held.buttons;
            for (held, pull) in held
                .triggers
                .iter_mut()
                .zip([&mut pad.left_trigger, &mut pad.right_trigger])
            {
                *held &= *pull >= TRIGGER_REST;
                if *held {
                    *pull = 0.0;
                }
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::cell::Cell;

    use super::super::{A, B};
    use super::*;

    thread_local! {
        /// What [`super::on`] says on this thread; `None`: the real thing.
        pub(in super::super) static ON: Cell<Option<bool>> = const { Cell::new(None) };
    }

    #[test]
    fn a_pad_rests_behind_another_window_and_what_was_held_there_is_let_go_first() {
        let mut gate = FrontOnly::default();
        let mut poll = |pad: PadState, front: bool| {
            let mut pads = [Some(pad), None, None, None];
            gate.poll(&mut pads, front);
            pads[0].expect("the pad stays connected")
        };
        let held = PadState {
            buttons: A,
            right_trigger: 1.0,
            left_x: 0.8,
            ..Default::default()
        };
        assert_eq!(poll(held, true), held, "in front nothing is changed");
        assert_eq!(poll(held, false), PadState::default());
        // Back in front: the stick at once, the rest once it was let go.
        let more = PadState {
            buttons: A | B,
            ..held
        };
        assert_eq!(
            poll(more, true),
            PadState {
                buttons: B,
                right_trigger: 0.0,
                ..held
            }
        );
        assert_eq!(poll(PadState::default(), true), PadState::default());
        assert_eq!(poll(more, true), more);
    }
}
