//! The one place that says in which frame which piece of work may rest.
//!
//! Licensed under GPL-3.0-or-later.
//!
//! Some work of the title is meant for the console's 30 frames a second and
//! can be left out of some of ours: the nets for faces, the check of the light
//! caches, the water while none is in the picture. Each of these switches
//! knows for itself how old its last result may get. Left alone, all of them
//! rest in the same frame, and that frame is up to 1.8 ms shorter than its
//! neighbours, which is seen as uneven motion.
//!
//! So each asks here first ([`may_rest`]). Those that asked within the last
//! [`REMEMBER`] frames take turns, frame by frame: one frame, one owner, and
//! nobody else rests in it, whatever the order or the threads they ask on. One
//! that is alone has every frame. The age a result may have stays the asker's
//! own rule; being refused only means that the work is done, as without the
//! switch.
//!
//! Two of the five do not rest in single frames. The light caches do less in
//! EVERY frame (`crate::cache_turns`), so nothing differs between two frames;
//! they only follow [`full_rate`]. The puddle map is left out of nearly all
//! frames while the player stands, so what stands out is the frame that draws
//! it: that one is put where something else rests ([`fits_in`]).
//!
//! For half a second behind a cut or a load everything runs at the full rate
//! ([`full_rate`]): then the old light and the old shapes are wrong everywhere.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Work that is left out of single frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rest {
    /// `XIAOHU_FACE_NET_HZ`: all faces of a frame together.
    Faces,
    /// `XIAOHU_LIGHT_CHECK_HZ`: the checks of both caches together.
    LightCheck,
    /// `XIAOHU_WATER_UNSEEN_HZ`.
    Water,
}

const KINDS: usize = 3;

impl Rest {
    /// How many frames ahead of the one being recorded the work belongs to.
    /// The title queues its nets for faces while it works out the next frame
    /// (read in its code, not proven by a run); the others are asked for
    /// where they are recorded.
    const fn ahead(self) -> u64 {
        match self {
            Self::Faces => 1,
            Self::LightCheck | Self::Water => 0,
        }
    }
}

/// Frames after its last question for which one still has its turn.
const REMEMBER: u64 = 30;
/// Full rate behind a cut or a load.
const FULL_US: u64 = 500_000;
/// A frame this long is a load, not a frame rate.
const LONG_US: u64 = 250_000;

/// What is settled for one frame, at the first question about it.
#[derive(Debug, Clone, Copy)]
struct Settled {
    /// The frame's number plus one; 0: none.
    frame: u64,
    /// Who takes turns, a bit each.
    members: u8,
    rested: bool,
}

#[derive(Debug)]
struct Turns {
    /// The last few frames, each at its number modulo the length.
    settled: [Settled; 4],
    /// The last frame each asked about, plus one; 0: never.
    asked: [u64; KINDS],
    given: [u64; KINDS],
    refused: [u64; KINDS],
}

impl Turns {
    const fn new() -> Self {
        Self {
            settled: [Settled { frame: 0, members: 0, rested: false }; 4],
            asked: [0; KINDS],
            given: [0; KINDS],
            refused: [0; KINDS],
        }
    }

    /// What is settled for `frame`; settles it if this is the first question.
    /// None for a frame so old that its place has gone to a newer one.
    fn of(&mut self, frame: u64) -> Option<&mut Settled> {
        let key = frame + 1;
        let place = (frame % self.settled.len() as u64) as usize;
        let had = self.settled[place].frame;
        if had != key {
            // (A count that went back by far has started anew.)
            if had > key && had - key < 64 {
                return None;
            }
            let members = (0..KINDS)
                .filter(|&k| self.asked[k] != 0 && self.asked[k].abs_diff(key) <= REMEMBER)
                .fold(0u8, |bits, k| bits | (1 << k));
            self.settled[place] = Settled { frame: key, members, rested: false };
        }
        Some(&mut self.settled[place])
    }

    /// Whether `who` may rest in `frame`. The same answer however often it is
    /// asked, and yes to one of them at most.
    fn may_rest(&mut self, who: Rest, frame: u64) -> bool {
        let me = who as usize;
        let mine = self.of(frame).is_some_and(|settled| {
            let mine = owner(settled.members, frame) == Some(me);
            settled.rested |= mine;
            mine
        });
        // Behind the question: one that is new has its first turn in a frame
        // not settled yet.
        self.asked[me] = self.asked[me].max(frame + 1);
        if self.asked[me] > frame + 64 {
            self.asked[me] = frame + 1;
        }
        let count = if mine { &mut self.given[me] } else { &mut self.refused[me] };
        *count += 1;
        mine
    }

    /// Whether something small may be done in `frame` without standing out:
    /// something else rests in it, or nothing rests in these frames at all.
    fn fits_in(&mut self, frame: u64) -> bool {
        self.of(frame).is_none_or(|settled| settled.members == 0 || settled.rested)
    }
}

/// Whose turn `frame` is among `members`.
fn owner(members: u8, frame: u64) -> Option<usize> {
    let n = u64::from(members.count_ones());
    if n == 0 {
        return None;
    }
    (0..KINDS).filter(|k| members & (1 << k) != 0).nth((frame % n) as usize)
}

static TURNS: Mutex<Turns> = Mutex::new(Turns::new());
/// Frames the title's render thread has begun.
static BEGUN: AtomicU64 = AtomicU64::new(0);
/// Someone has asked: before that a frame's begin only counts.
static USED: AtomicBool = AtomicBool::new(false);
static LAST_BEGIN_US: AtomicU64 = AtomicU64::new(0);
/// Until when everything runs at the full rate.
static FULL_UNTIL_US: AtomicU64 = AtomicU64::new(0);

fn now_us() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// The frame being recorded. The render thread's own count: the one of
/// `crate::frame` moves on the submit thread, in the middle of a recording.
/// Without the hook that moves it, that one all the same.
fn recording() -> u64 {
    match BEGUN.load(Relaxed) {
        0 => crate::frame::current(),
        begun => begun,
    }
}

/// The title's render thread begins a frame.
pub fn frame_begins() {
    BEGUN.fetch_add(1, Relaxed);
    if !USED.load(Relaxed) {
        return;
    }
    let now = now_us();
    let last = LAST_BEGIN_US.swap(now, Relaxed);
    if last != 0 && now.saturating_sub(last) >= LONG_US {
        cut();
    }
}

/// The picture has nothing to do with the one before it: a cut of the camera
/// or a load. Everything runs at the full rate for half a second.
pub fn cut() {
    if USED.load(Relaxed) {
        FULL_UNTIL_US.store(now_us() + FULL_US, Relaxed);
    }
}

/// Whether nothing may be saved now: half a second behind a cut or a load.
pub fn full_rate() -> bool {
    if !USED.load(Relaxed) {
        USED.store(true, Relaxed);
    }
    now_us() < FULL_UNTIL_US.load(Relaxed)
}

/// Whether `who`, which could rest by its own rule, may do so in this frame.
pub fn may_rest(who: Rest) -> bool {
    if full_rate() {
        return false;
    }
    let frame = recording() + who.ahead();
    let mut turns = TURNS.lock().unwrap_or_else(|e| e.into_inner());
    let mine = turns.may_rest(who, frame);
    let given: u64 = turns.given.iter().sum();
    let said = (mine && given.is_multiple_of(2_000)).then_some((turns.given, turns.refused));
    drop(turns);
    if let Some((given, refused)) = said {
        tracing::info!(?given, ?refused, "turns: rests given and refused so far (faces, light check, unseen water)");
    }
    mine
}

/// Whether something small that is due may be done in this frame without
/// standing out ([`Turns::fits_in`]). Ask again in the next one if not, and
/// not for ever.
pub fn fits_in() -> bool {
    full_rate() || TURNS.lock().unwrap_or_else(|e| e.into_inner()).fits_in(recording())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Rest; KINDS] = [Rest::Faces, Rest::LightCheck, Rest::Water];

    #[test]
    fn never_two_in_one_frame_whatever_the_order() {
        let mut turns = Turns::new();
        let mut had = [0u32; KINDS];
        for frame in 0..900u64 {
            let mut resting = 0;
            for i in 0..KINDS {
                let who = ALL[(i + (frame * 7 % 5) as usize) % KINDS];
                // Not everyone asks in every frame.
                if (frame + who as u64) % 4 == 3 {
                    continue;
                }
                let first = turns.may_rest(who, frame);
                assert_eq!(first, turns.may_rest(who, frame), "two answers in frame {frame}");
                if first {
                    resting += 1;
                    had[who as usize] += 1;
                }
            }
            assert!(resting <= 1, "{resting} rest in frame {frame}");
        }
        assert!(had.iter().all(|n| *n > 150), "{had:?}");
    }

    #[test]
    fn one_asked_a_frame_ahead_shares_the_turns_of_that_frame() {
        let mut turns = Turns::new();
        let mut rested = [0u32; 200];
        for frame in 0..198u64 {
            for (who, ahead) in [(Rest::Faces, 1), (Rest::Water, 0), (Rest::LightCheck, 0)] {
                rested[(frame + ahead) as usize] += u32::from(turns.may_rest(who, frame + ahead));
            }
        }
        assert!(rested.iter().all(|n| *n <= 1));
        assert!(rested[10..190].iter().all(|n| *n == 1), "each frame has its owner");
    }

    #[test]
    fn alone_it_has_every_frame_but_the_first() {
        let mut turns = Turns::new();
        assert!(!turns.may_rest(Rest::Water, 10));
        assert!((11..100).all(|frame| turns.may_rest(Rest::Water, frame)));
        // Another one joins: they share. It leaves: all of them again.
        assert!(!turns.may_rest(Rest::Faces, 99));
        let shared = (100..200).filter(|&f| turns.may_rest(Rest::Water, f) | !turns.may_rest(Rest::Faces, f)).count();
        assert_eq!(shared, 50);
        let alone: Vec<bool> = (200..300).map(|frame| turns.may_rest(Rest::Water, frame)).collect();
        assert!(alone[30..].iter().all(|r| *r));
    }

    #[test]
    fn a_frame_long_gone_is_no_ones_and_a_count_that_starts_anew_is_taken() {
        let mut turns = Turns::new();
        for frame in 5_000..5_010 {
            turns.may_rest(Rest::Water, frame);
        }
        assert!(!turns.may_rest(Rest::Water, 5_001));
        assert!(turns.may_rest(Rest::Water, 5_010));
        assert!(!turns.may_rest(Rest::Water, 1));
        assert!((2..50).all(|frame| turns.may_rest(Rest::Water, frame)));
    }

    #[test]
    fn small_work_goes_where_something_rests() {
        let mut turns = Turns::new();
        // Nothing rests at all.
        assert!(turns.fits_in(1));
        turns.may_rest(Rest::Water, 1);
        turns.may_rest(Rest::Faces, 1);
        for frame in 2..10 {
            assert!(!turns.fits_in(frame));
            let water = turns.may_rest(Rest::Water, frame);
            assert_eq!(turns.fits_in(frame), water);
        }
    }
}
