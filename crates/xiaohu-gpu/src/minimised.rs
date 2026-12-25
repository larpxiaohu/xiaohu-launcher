//! A minimized game goes on at the console's own rate and generates no frames.
//!
//! Nobody sees its pictures, and the console stops a game it does not show.
//! Here it drew on at full speed: a laptop loud and hot, or a desktop's card
//! busy beside whatever the player went to do. So with `XIAOHU_MINIMISED_FPS`
//! (off until its run), once the window has been
//! minimized for [`AFTER`], each present waits until the last one is a 30th of
//! a second old, and frame generation steps aside as it does for a frame that
//! is read back: it keeps what it has made, and the first frames after the way
//! back are generated again without anything being made anew.
//!
//! The game itself is not stopped: its clock, sound, scripts and saves go on as
//! on a slower card, and 30 is a rate it is made for. **Loading is left alone**:
//! the title presents some hundred frames a second then, and how fast it gets
//! on may hang on them. What it shows has to be a world, or a picture for which
//! nothing is read (a menu, the map), for [`SETTLED`] without a break
//! (`crate::loadwatch::settled`).
//!
//! Frames held like this say nothing of how fast the game or the card is. What
//! averages or judges the title's frames over time leaves them out ([`slowed`]),
//! or it would take a while to forget them just as the player looks again.
//!
//! Only a minimized window, not one behind another: many play on one screen and
//! read on the other, and a window can be watched by a recorder.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How long the window has to be minimized.
const AFTER: Duration = Duration::from_secs(2);
/// How long what is shown has to be no loading. Longer than the scene with a
/// tip (8 s), which is drawn as a world is while the real one still loads.
const SETTLED: Duration = Duration::from_secs(10);
/// The console's own rate.
const USUAL_FPS: u32 = 30;
/// A wait is made of such pieces: the window may come back meanwhile.
const PIECE: Duration = Duration::from_millis(8);

/// The rate asked for: `None` where nothing is, for an off word and 0,
/// [`USUAL_FPS`] for an on word or what cannot be read, else the number between 10
/// and 240. (Under Wine it is never to be on by itself: a window a handheld's shell
/// has laid aside may call itself minimized there and still be seen.)
pub(crate) fn fps_of(value: Option<&str>) -> Option<u32> {
    let value = value.map(str::trim).filter(|v| !v.is_empty())?;
    let word = |words: &[&str]| xiaohu_core::switch::match_word(value, words).is_some();
    if word(&["0", "off", "false", "no"]) {
        return None;
    }
    match value.parse::<u32>() {
        Ok(fps) if fps > 1 => Some(fps.clamp(10, 240)),
        _ => Some(USUAL_FPS),
    }
}

/// `XIAOHU_MINIMISED_FPS` (alias `VICTORY_MINIMISED_FPS`, off): the time from one
/// present to the next while minimized; `None`: full speed, as before.
fn interval() -> Option<Duration> {
    static INTERVAL: OnceLock<Option<Duration>> = OnceLock::new();
    *INTERVAL.get_or_init(|| {
        let asked = ["XIAOHU_MINIMISED_FPS", "VICTORY_MINIMISED_FPS"]
            .iter()
            .filter_map(|name| std::env::var(name).ok())
            .find(|v| !v.trim().is_empty());
        let fps = fps_of(asked.as_deref());
        tracing::info!(
            fps = fps.unwrap_or(0),
            "window: frames a second while it is minimized (XIAOHU_MINIMISED_FPS; 0: full speed)"
        );
        fps.map(|fps| Duration::from_secs(1) / fps)
    })
}

/// Whether a minimized game is slowed down at all in this run.
pub(crate) fn on() -> bool {
    interval().is_some()
}

/// What the presents have shown so far.
struct Rest {
    /// Since when the window is minimized, and since when nothing loads.
    minimized: Option<Instant>,
    settled: Option<Instant>,
    /// Since when it goes slower.
    resting: Option<Instant>,
    /// The end of the last present's wait.
    last: Option<Instant>,
}

/// What a present changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Turn {
    Nothing,
    Slower,
    /// Full speed again, after so long.
    Back(Duration),
}

impl Rest {
    const fn new() -> Self {
        Self {
            minimized: None,
            settled: None,
            resting: None,
            last: None,
        }
    }

    /// A present at `now`. The title's thread is to wait until the time given.
    fn present(
        &mut self,
        now: Instant,
        minimized: bool,
        settled: bool,
        interval: Duration,
    ) -> (Turn, Option<Instant>) {
        let since = |kept: &mut Option<Instant>, holds: bool, long: Duration| {
            *kept = holds.then(|| kept.unwrap_or(now));
            kept.is_some_and(|since| now.saturating_duration_since(since) >= long)
        };
        let long_minimized = since(&mut self.minimized, minimized, AFTER);
        let long_settled = since(&mut self.settled, settled, SETTLED);
        let was = self.resting;
        let last = self.last.replace(now);
        if !(long_minimized && long_settled) {
            self.resting = None;
            let back = was.map(|since| Turn::Back(now.saturating_duration_since(since)));
            return (back.unwrap_or(Turn::Nothing), None);
        }
        self.resting = Some(was.unwrap_or(now));
        let until = last
            .map(|last| last + interval)
            .filter(|&until| until > now);
        (
            if was.is_none() {
                Turn::Slower
            } else {
                Turn::Nothing
            },
            until,
        )
    }
}

static REST: Mutex<Rest> = Mutex::new(Rest::new());
static RESTING: AtomicBool = AtomicBool::new(false);

/// Whether frame generation steps aside for the frame being presented. Not for
/// the first one after the window came back.
pub(crate) fn rests() -> bool {
    RESTING.load(Relaxed) && crate::host::shown_minimized()
}

/// Whether a wait of ours lies in the time since the title's last present: also
/// for the first present after the window came back, until its end.
pub(crate) fn slowed() -> bool {
    RESTING.load(Relaxed)
}

/// At the end of each present of the title's, on its thread, with no lock of
/// ours held.
pub(crate) fn presented() {
    let Some(interval) = interval() else { return };
    let (minimized, settled) = (crate::host::shown_minimized(), crate::loadwatch::settled());
    let (turn, until) = REST.lock().unwrap_or_else(|e| e.into_inner()).present(
        Instant::now(),
        minimized,
        settled,
        interval,
    );
    match turn {
        Turn::Nothing => {}
        Turn::Slower => {
            RESTING.store(true, Relaxed);
            tracing::info!(
                every_ms = interval.as_millis() as u64,
                "window: minimized, the game goes on slower and generates no frames until it is back \
                 (XIAOHU_MINIMISED_FPS=0: at full speed)"
            );
        }
        Turn::Back(after) => {
            RESTING.store(false, Relaxed);
            tracing::info!(
                after_s = after.as_secs(),
                minimized,
                "window: the game goes on at full speed again"
            );
        }
    }
    if let Some(until) = until {
        let began = Instant::now();
        wait(until, Instant::now, std::thread::sleep, || {
            !crate::host::shown_minimized()
        });
        let end = Instant::now();
        // A card at rest behind our wait is no processor at its limit.
        crate::reflex::note_paced_us(end.saturating_duration_since(began).as_micros() as u64);
        REST.lock().unwrap_or_else(|e| e.into_inner()).last = Some(end);
    }
}

/// Waits until `until`, in pieces, and no longer once the window is `back`.
fn wait(
    until: Instant,
    now: impl Fn() -> Instant,
    sleep: impl Fn(Duration),
    back: impl Fn() -> bool,
) {
    loop {
        let left = until.saturating_duration_since(now());
        if left.is_zero() || back() {
            return;
        }
        sleep(left.min(PIECE));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const FRAME: Duration = Duration::from_millis(33);

    /// Presents every `ms` for `secs`; how many of them were told to wait, and the turns.
    fn play(
        rest: &mut Rest,
        at: &mut Instant,
        (secs, ms): (u64, u64),
        minimized: bool,
        settled: bool,
    ) -> (u64, Vec<Turn>) {
        let (mut waits, mut turns) = (0, Vec::new());
        let end = *at + Duration::from_secs(secs);
        while *at < end {
            *at += Duration::from_millis(ms);
            let (turn, until) = rest.present(*at, minimized, settled, FRAME);
            if let Some(until) = until {
                waits += 1;
                *at = until;
                rest.last = Some(until);
            }
            if turn != Turn::Nothing {
                turns.push(turn);
            }
        }
        (waits, turns)
    }

    #[test]
    fn a_minimized_game_slows_down_after_a_moment_and_is_back_at_once() {
        let (mut rest, mut at) = (Rest::new(), Instant::now());
        assert_eq!(play(&mut rest, &mut at, (20, 10), false, true), (0, vec![]));
        assert_eq!(
            play(&mut rest, &mut at, (1, 10), true, true),
            (0, vec![]),
            "not for a glance away"
        );
        let (waits, turns) = play(&mut rest, &mut at, (11, 10), true, true);
        assert_eq!(turns, [Turn::Slower], "said once");
        assert!(
            (290..=310).contains(&waits),
            "ten seconds of 33 ms: {waits}"
        );
        // The first present after it.
        at += Duration::from_millis(10);
        let (turn, until) = rest.present(at, false, true, FRAME);
        assert!(matches!(turn, Turn::Back(_)));
        assert_eq!(until, None);
    }

    #[test]
    fn a_minimized_game_loads_at_full_speed() {
        let (mut rest, mut at) = (Rest::new(), Instant::now());
        // The start, some hundred frames a second.
        assert_eq!(play(&mut rest, &mut at, (60, 1), true, false), (0, vec![]));
        // The scene with a tip looks like a world for 8 s.
        assert_eq!(play(&mut rest, &mut at, (8, 10), true, true), (0, vec![]));
        assert_eq!(play(&mut rest, &mut at, (5, 1), true, false), (0, vec![]));
        assert_eq!(
            play(&mut rest, &mut at, (12, 10), true, true).1,
            [Turn::Slower]
        );
        // A journey begins while it is minimized.
        let (waits, turns) = play(&mut rest, &mut at, (5, 1), true, false);
        assert_eq!(waits, 0);
        assert!(matches!(turns[..], [Turn::Back(_)]));
    }

    #[test]
    fn a_frame_that_took_longer_anyway_does_not_wait() {
        let (mut rest, mut at) = (Rest::new(), Instant::now());
        assert_eq!(
            play(&mut rest, &mut at, (20, 40), true, true),
            (0, vec![Turn::Slower])
        );
    }

    #[test]
    fn a_wait_ends_with_its_time_or_when_the_window_is_back() {
        let start = Instant::now();
        let waited = |back_after: u64| {
            let now = Cell::new(start);
            wait(
                start + FRAME,
                || now.get(),
                |piece| now.set(now.get() + piece),
                || now.get() >= start + Duration::from_millis(back_after),
            );
            now.get() - start
        };
        assert_eq!(waited(1000), FRAME);
        assert_eq!(waited(10), PIECE * 2);
        assert_eq!(waited(0), Duration::ZERO);
    }

    #[test]
    fn the_rate_is_asked_for_and_30_unless_a_number_is_named() {
        assert_eq!(fps_of(None), None, "only when asked for");
        assert_eq!(fps_of(Some(" ")), None);
        for off in ["0", "off", " No ", "FALSE"] {
            assert_eq!(fps_of(Some(off)), None, "{off}");
        }
        for on in ["1", "on", "yes", "fast"] {
            assert_eq!(fps_of(Some(on)), Some(30), "{on}");
        }
        assert_eq!(fps_of(Some("15")), Some(15));
        assert_eq!(fps_of(Some("3")), Some(10));
        assert_eq!(fps_of(Some("1000")), Some(240));
    }
}
