//! A loading screen goes at a screen's rate, not at the card's.
//!
//! The title draws a still picture then, and without a limit of the player's it presents it 600 to
//! 1,700 times a second: the card gets hot and loud over nothing, and some coils whistle. With
//! `XIAOHU_LOADING_FPS` (off until its run) each present on a loading screen waits until the last
//! one is a 60th of a second old. A wait is a plain sleep: nothing spins.
//!
//! **What is a loading screen** is the title's own word for it, a byte it sets when the screen
//! comes and clears when it goes ([`watch`]). While that is set and yet a world is drawn, as at the
//! seam of the two, nothing waits. The last seconds before the world, a scene with a tip, come
//! after the title has cleared it: they are left at full speed.
//!
//! **Loading itself** has not been seen to hang on how often the picture is shown: nine starts
//! under a limit of 35 to 45 frames took no longer than those without one, and a player's own limit
//! acts there today. The run that proves this switch has to say it once more, which is why
//! it is off.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const USUAL_FPS: u32 = 60;
/// A world drawn so short a time ago is still there.
const WORLD_STAYS: Duration = Duration::from_millis(250);

/// The rate asked for: `None` where nothing is, for an off word and 0, [`USUAL_FPS`] for an on word
/// or what cannot be read, else the number between 30 and 240.
pub(crate) fn fps_of(value: Option<&str>) -> Option<u32> {
    let value = value.map(str::trim).filter(|v| !v.is_empty())?;
    let word = |words: &[&str]| xiaohu_core::switch::match_word(value, words).is_some();
    if word(&["0", "off", "false", "no"]) {
        return None;
    }
    match value.parse::<u32>() {
        Ok(fps) if fps > 1 => Some(fps.clamp(30, 240)),
        _ => Some(USUAL_FPS),
    }
}

/// `XIAOHU_LOADING_FPS` (alias `VICTORY_LOADING_FPS`, off): the time from one present of a loading
/// screen to the next; `None`: full speed, as before.
fn interval() -> Option<Duration> {
    static INTERVAL: OnceLock<Option<Duration>> = OnceLock::new();
    *INTERVAL.get_or_init(|| {
        let asked = ["XIAOHU_LOADING_FPS", "VICTORY_LOADING_FPS"]
            .iter()
            .filter_map(|name| std::env::var(name).ok())
            .find(|v| !v.trim().is_empty());
        fps_of(asked.as_deref()).map(|fps| Duration::from_secs(1) / fps)
    })
}

/// Whether a loading screen is held back at all in this run.
pub fn on() -> bool {
    interval().is_some()
}

/// Where the title says that a loading screen is up (a byte, not 0 while it is); 0: not known.
static SCREEN: AtomicUsize = AtomicUsize::new(0);

/// Tells where the title keeps its word for a loading screen.
///
/// # Safety
/// `at` is a byte that can be read for the rest of the run.
pub unsafe fn watch(at: usize) {
    SCREEN.store(at, Relaxed);
}

/// What the presents have shown so far.
struct Rest {
    /// The pass of the last world drawn, and when it was seen.
    pass: u64,
    drawn: Option<Instant>,
    /// The end of the last present's wait.
    last: Option<Instant>,
    /// The loading screen that is up.
    screen: Option<Screen>,
}

/// One loading screen: its first present, how many there were, and how many waited for how long.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Screen {
    since: Instant,
    presents: u64,
    held: u64,
    waited: Duration,
}

impl Rest {
    const fn new() -> Self {
        Self { pass: 0, drawn: None, last: None, screen: None }
    }

    /// A present at `now`; `pass` is the last one over a world. Until when the title's thread is to
    /// wait, and the loading screen that has gone with this present.
    fn present(
        &mut self,
        now: Instant,
        loading: bool,
        pass: u64,
        interval: Duration,
    ) -> (Option<Instant>, Option<Screen>) {
        if pass != self.pass {
            self.pass = pass;
            self.drawn = Some(now);
        }
        let last = self.last.replace(now);
        if !loading {
            return (None, self.screen.take());
        }
        let screen = self.screen.get_or_insert(Screen { since: now, presents: 0, held: 0, waited: Duration::ZERO });
        screen.presents += 1;
        if self.drawn.is_some_and(|at| now.saturating_duration_since(at) < WORLD_STAYS) {
            return (None, None);
        }
        (last.map(|last| last + interval).filter(|&until| until > now), None)
    }

    fn waited(&mut self, from: Instant, to: Instant) {
        self.last = Some(to);
        if let Some(screen) = &mut self.screen {
            screen.held += 1;
            screen.waited += to.saturating_duration_since(from);
        }
    }
}

static REST: Mutex<Rest> = Mutex::new(Rest::new());

/// At the end of each present of the title's, on its thread, with no lock of ours held.
pub(crate) fn presented() {
    let Some(interval) = interval() else { return };
    let screen = SCREEN.load(Relaxed);
    if screen == 0 {
        return;
    }
    // SAFETY: readable for the run (`watch`); the title writes the byte in one piece.
    let loading = unsafe { (screen as *const u8).read_volatile() } != 0;
    let now = Instant::now();
    let (until, gone) =
        REST.lock().unwrap_or_else(|e| e.into_inner()).present(now, loading, crate::draw::last_heap_pass(), interval);
    if let Some(gone) = gone {
        tracing::info!(
            seconds = format_args!("{:.1}", now.saturating_duration_since(gone.since).as_secs_f32()),
            pictures = gone.presents,
            held = gone.held,
            waited_s = format_args!("{:.1}", gone.waited.as_secs_f32()),
            "loading screen: gone; its pictures were held back (XIAOHU_LOADING_FPS=0: at full speed)"
        );
    }
    if let Some(until) = until {
        std::thread::sleep(until.saturating_duration_since(now));
        let end = Instant::now();
        // A card at rest behind our wait is no processor at its limit.
        crate::reflex::note_paced_us(end.saturating_duration_since(now).as_micros() as u64);
        REST.lock().unwrap_or_else(|e| e.into_inner()).waited(now, end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Duration = Duration::from_micros(16_667);
    const MS: Duration = Duration::from_millis(1);

    /// Presents a millisecond of work apart for `secs`; `world`: each draws one.
    fn play(rest: &mut Rest, at: &mut Instant, secs: u64, loading: bool, world: bool) -> (u64, Option<Screen>) {
        let (mut presents, mut gone) = (0, None);
        let end = *at + Duration::from_secs(secs);
        while *at < end {
            *at += MS;
            presents += 1;
            let pass = rest.pass + u64::from(world);
            let (until, g) = rest.present(*at, loading, pass, FRAME);
            gone = gone.or(g);
            if let Some(until) = until {
                let from = std::mem::replace(at, until);
                rest.waited(from, until);
            }
        }
        (presents, gone)
    }

    #[test]
    fn a_loading_screen_goes_at_60_and_play_is_left_alone() {
        let (mut rest, mut at) = (Rest::new(), Instant::now());
        assert_eq!(play(&mut rest, &mut at, 5, false, false), (5_000, None), "a menu");
        let (shown, gone) = play(&mut rest, &mut at, 10, true, false);
        assert!((595..=605).contains(&shown), "ten seconds at 60: {shown}");
        assert_eq!(gone, None);
        let (shown, gone) = play(&mut rest, &mut at, 5, false, true);
        assert_eq!(shown, 5_000, "the world");
        let gone = gone.expect("said once it is gone");
        assert!((595..=605).contains(&gone.presents) && gone.held + 1 >= gone.presents);
        assert!(gone.waited > Duration::from_secs(9) && gone.waited < Duration::from_secs(10));
        assert_eq!(play(&mut rest, &mut at, 1, false, true).1, None, "not again");
    }

    #[test]
    fn a_world_drawn_under_a_loading_screen_is_not_held() {
        let (mut rest, mut at) = (Rest::new(), Instant::now());
        assert_eq!(play(&mut rest, &mut at, 2, true, true).0, 2_000);
        let (shown, _) = play(&mut rest, &mut at, 2, true, false);
        assert!((350..=360).contains(&shown), "a quarter of a second, then at 60: {shown}");
    }

    #[test]
    fn a_picture_that_took_longer_anyway_does_not_wait() {
        let (mut rest, start) = (Rest::new(), Instant::now());
        for n in 0..5 {
            assert_eq!(rest.present(start + FRAME * n, true, 0, FRAME).0, None);
        }
        assert_eq!(rest.present(start + FRAME * 4 + MS, true, 0, FRAME).0, Some(start + FRAME * 5));
    }

    #[test]
    fn the_rate_is_asked_for_and_60_unless_a_number_is_named() {
        for off in [None, Some(" "), Some("0"), Some("off"), Some(" No "), Some("FALSE")] {
            assert_eq!(fps_of(off), None, "{off:?}");
        }
        for on in ["1", "on", "yes", "slow"] {
            assert_eq!(fps_of(Some(on)), Some(60), "{on}");
        }
        assert_eq!(fps_of(Some("120")), Some(120));
        assert_eq!(fps_of(Some("5")), Some(30));
        assert_eq!(fps_of(Some("1000")), Some(240));
    }
}
