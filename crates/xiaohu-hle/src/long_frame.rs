//! Whether one long frame is still under way.
//!
//! The mouse on the map ([`crate::mapmouse`]) and in the camera
//! ([`crate::mousehook`]) goes by what the title did in its last frame, and
//! took a quarter of a second without a sign of it for "the map is closed"
//! and "the camera is not asked for any more". One long frame looks the same
//! to a clock. The title's frames tell them apart: while it goes on without
//! map or camera they are counted on, in a long frame they stand still.
//! A short press the title has not read yet is kept by the same count
//! (`modules/gameinput/taps.rs`).

/// Fewer frames begun than this: still the frame of the sign. The count is
/// the submit thread's ([`xiaohu_gpu::frame::current`]), so while the title's
/// frame stands still it can go on by those already on their way, two or three.
const FRAMES: u64 = 4;

/// The count of frames to keep beside a sign of the title.
pub(crate) fn now() -> u64 {
    #[cfg(test)]
    if let Some(frame) = tests::FRAME.get() {
        return frame;
    }
    xiaohu_gpu::frame::current()
}

/// Whether the title is still at the frame, or just behind it, of a sign
/// whose [`now`] was `then`. Never with `XIAOHU_INPUT_LONG_FRAMES=0`.
pub(crate) fn still(then: u64) -> bool {
    on() && now().saturating_sub(then) < FRAMES
}

/// No frames are counted in the tests: only one that sets them has it on.
#[cfg(test)]
fn on() -> bool {
    tests::FRAME.get().is_some()
}

/// `XIAOHU_INPUT_LONG_FRAMES` (alias `VICTORY_INPUT_LONG_FRAMES`, default on).
#[cfg(not(test))]
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::asked_either("XIAOHU_INPUT_LONG_FRAMES", "VICTORY_INPUT_LONG_FRAMES").unwrap_or(true);
        tracing::info!(on, "input: a long frame does not close the map, drop the camera's turn or lose a short press (XIAOHU_INPUT_LONG_FRAMES)");
        on
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;

    thread_local! {
        /// The frame count this thread sees; `None`: the switch is off.
        pub(crate) static FRAME: Cell<Option<u64>> = const { Cell::new(None) };
    }

    /// Runs `test` with the switch on, at frame `at`.
    pub(crate) fn with_frames(at: u64, test: impl FnOnce()) {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                FRAME.set(None);
            }
        }
        let _reset = Reset;
        FRAME.set(Some(at));
        test();
    }

    #[test]
    fn a_frame_goes_on_until_some_are_begun_after_it() {
        assert!(!super::still(100), "off");
        with_frames(100, || {
            let then = super::now();
            assert_eq!([100, 103, 104, 5_000].map(|now| { FRAME.set(Some(now)); super::still(then) }), [true, true, false, false]);
        });
    }
}
