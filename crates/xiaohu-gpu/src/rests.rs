//! Blocks of the title's own work that are left out of single frames because
//! their last result still holds (default off, each part live).
//!
//! Licensed under GPL-3.0-or-later.
//!
//! Left out are dispatches, where they are recorded. The title's processor
//! side, every barrier it asks for and every value it writes or waits for stay
//! as they are, so its next list finds each texture in the layout it expects.
//! Whose turn it is to rest says `crate::turns`: one block a frame, in a ring
//! of odd length, so no block rests in two frames running and none of the
//! title's counts by 2, 4, 8 or 64 frames loses a step for good.
//!
//! What was chosen, read from recorded frames (seven frames of four runs, the
//! same in each):
//! - [`Part::SkyCube`]: `9938c251` sky radiance, 384x384; `cf7a9d32`,
//!   `bf59ac28` and `7ec32976`, the sky as a small cube around the camera. Their
//!   results are textures of their own, never UNDEFINED, one each: nobody reads
//!   an odd and an even one. The cube's four scratch textures lie in the shared
//!   pool; only these three programs read them, and they rest together.
//! - [`Part::SkyAmbient`]: `81e79f68`, `78c04f8d`, `e24dff38` and `98888f39`,
//!   ambient light of the sky, 32x32 and 128x128. Results as above.
//! - [`Part::LocalContrast`]: `fd465200`, the 30x17 grid of brightness for
//!   local contrast. As above.
//! - [`Part::ColourTable`]: `c381deae`, the 64x64x64 colour table, and
//!   `052a2316`, the 33x33x33 one of the grading. As above.
//!
//! What was looked at and runs in every frame:
//! - the clouds' light `a64f464c`: it writes an odd and an even buffer, each
//!   from the other. With one frame of three left out, every second write is
//!   one nobody reads on, so steps of its 64 would be lost;
//! - the light maps `5fae02b7`, `f7f9f225`, `e798cc38`: one texture is written
//!   twice a frame, first without the ambient light, for the clouds, then with
//!   it. Left out, the clouds would read the second and feed on their own light;
//! - the round sky picture `a7cfe758` (0.018 ms) and the 33x33x33 tables
//!   behind the grading (0.012 ms): their results lie in the shared pool, and
//!   to pin them costs more care than they give;
//! - `6b48bef1` sets the counts of the ambient light's tiles to nothing. It
//!   stays, so that a sibling of the programs behind it starts from nothing too;
//! - the base brightness beside the grid (`088013d3` and four blurs): the blur
//!   programs serve others as well.
//!
//! A program that comes after another of its part and reads its scratch
//! results is left out exactly when that one was: the answer is kept
//! ([`Behind`]), not asked again, so a frame that begins in between splits
//! nothing.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};

use crate::moment::Moment;
use crate::turns::Rest;

/// A part with a switch of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// `XIAOHU_REST_SKY_CUBE`.
    SkyCube,
    /// `XIAOHU_REST_SKY_AMBIENT`.
    SkyAmbient,
    /// `XIAOHU_REST_LOCAL_CONTRAST`.
    LocalContrast,
    /// `XIAOHU_REST_COLOUR_TABLE`.
    ColourTable,
}

const PARTS: [Part; 4] = [Part::SkyCube, Part::SkyAmbient, Part::LocalContrast, Part::ColourTable];

impl Part {
    /// The parts of a block rest in the same frame.
    const fn block(self) -> Rest {
        match self {
            Self::SkyCube | Self::SkyAmbient => Rest::SkyLight,
            Self::LocalContrast | Self::ColourTable => Rest::Post,
        }
    }

    /// The switch and its alias.
    const fn names(self) -> [&'static str; 2] {
        match self {
            Self::SkyCube => ["XIAOHU_REST_SKY_CUBE", "VICTORY_REST_SKY_CUBE"],
            Self::SkyAmbient => ["XIAOHU_REST_SKY_AMBIENT", "VICTORY_REST_SKY_AMBIENT"],
            Self::LocalContrast => ["XIAOHU_REST_LOCAL_CONTRAST", "VICTORY_REST_LOCAL_CONTRAST"],
            Self::ColourTable => ["XIAOHU_REST_COLOUR_TABLE", "VICTORY_REST_COLOUR_TABLE"],
        }
    }

    /// Its word in `XIAOHU_AT`.
    const fn word(self) -> &'static str {
        match self {
            Self::SkyCube => "rest_sky_cube",
            Self::SkyAmbient => "rest_sky_ambient",
            Self::LocalContrast => "rest_local_contrast",
            Self::ColourTable => "rest_colour_table",
        }
    }

    const fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// What a program is to its part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// It asks whether the part rests. The bits are the programs behind it
    /// that go with its answer.
    Asks(Part, u8),
    /// It goes with the answer of the one before it: its bit in [`Behind`].
    Behind(u8),
}

const CUBE_JOIN: u8 = 1;
const CUBE_APPLY: u8 = 2;
const AMBIENT_32: u8 = 4;
const AMBIENT_16: u8 = 8;
const AMBIENT_MAP: u8 = 16;

fn step(hash: &str) -> Option<Step> {
    Some(match hash {
        "9938c251a313fe28" => Step::Asks(Part::SkyCube, 0),
        "cf7a9d328289d2a8" => Step::Asks(Part::SkyCube, CUBE_JOIN | CUBE_APPLY),
        "bf59ac28a62312e6" => Step::Behind(CUBE_JOIN),
        "7ec32976ba4a1227" => Step::Behind(CUBE_APPLY),
        "81e79f687ae84943" => Step::Asks(Part::SkyAmbient, AMBIENT_32 | AMBIENT_16 | AMBIENT_MAP),
        "78c04f8d197a2904" => Step::Behind(AMBIENT_32),
        "e24dff38794241ab" => Step::Behind(AMBIENT_16),
        "98888f39b68dbfde" => Step::Behind(AMBIENT_MAP),
        "fd46520032208bed" => Step::Asks(Part::LocalContrast, 0),
        "c381deaed1adb29e" | "052a2316a03b9ba1" => Step::Asks(Part::ColourTable, 0),
        _ => return None,
    })
}

/// The programs still to be left out behind one that was. Each takes its own
/// bit away, so none is left for a later frame that goes another way. One for
/// each list being recorded (`crate::draw::State`): the title records lists of
/// two frames at a time, and a chain stays within one.
#[derive(Debug, Default)]
pub(crate) struct Behind(AtomicU8);

impl Behind {
    /// Nothing is to be left out behind what the list has so far.
    pub(crate) fn is_clear(&self) -> bool {
        self.0.load(Relaxed) == 0
    }
}

/// Whether the program is left out. `rests`: whether a part does so now, asked
/// at most once.
fn goes(Behind(behind): &Behind, step: Step, rests: impl FnOnce(Part) -> bool) -> bool {
    match step {
        Step::Asks(part, bits) => {
            let out = rests(part);
            if out {
                behind.fetch_or(bits, Relaxed);
            } else {
                behind.fetch_and(!bits, Relaxed);
            }
            out
        }
        Step::Behind(bit) => (behind.load(Relaxed) & bit) != 0 && (behind.fetch_and(!bit, Relaxed) & bit) != 0,
    }
}

const UNREAD: u8 = 0;
/// The switch says nothing: as the brain says ([`follow`]).
const UNSAID: u8 = 1;
const OFF: u8 = 2;
const ON: u8 = 3;
static SAID: [AtomicU8; PARTS.len()] = [const { AtomicU8::new(UNREAD) }; PARTS.len()];
static FOLLOWS: AtomicBool = AtomicBool::new(false);

/// The parts that may rest, a bit each, and [`SETTLED`] once the switches are
/// read.
static LIVE: AtomicU8 = AtomicU8::new(0);
const SETTLED: u8 = 0x80;

/// The parts that are on when the switches say `said`.
fn live_of(said: [u8; PARTS.len()], follows: bool) -> u8 {
    PARTS
        .into_iter()
        .zip(said)
        .filter(|&(_, said)| said == ON || (said == UNSAID && follows))
        .fold(0, |bits, (part, _)| bits | part.bit())
}

fn settle() -> u8 {
    for (part, said) in PARTS.into_iter().zip(&SAID) {
        if said.load(Relaxed) == UNREAD {
            let [name, alias] = part.names();
            let read = match xiaohu_core::switch::asked_either(name, alias) {
                None => UNSAID,
                Some(false) => OFF,
                Some(true) => ON,
            };
            if said.compare_exchange(UNREAD, read, Relaxed, Relaxed).is_ok() && read == ON {
                tracing::info!("rests: {part:?} may rest in one frame of three ({name})");
            }
        }
    }
    let live = live_of(std::array::from_fn(|i| SAID[i].load(Relaxed)), FOLLOWS.load(Relaxed));
    if live != 0 {
        // What tells a cutscene, a menu or a cut from play ([`open`]).
        crate::moment::want();
    }
    LIVE.store(live | SETTLED, Relaxed);
    live
}

fn live() -> u8 {
    let live = LIVE.load(Relaxed);
    if live & SETTLED == 0 { settle() } else { live & !SETTLED }
}

/// Whether any program can be left out of this list now. Two loads: asked for
/// every dispatch.
#[inline]
pub(crate) fn any(Behind(behind): &Behind) -> bool {
    live() != 0 || behind.load(Relaxed) != 0
}

/// Turns a part on or off, on any frame.
pub fn ask(part: Part, on: bool) {
    SAID[part as usize].store(if on { ON } else { OFF }, Relaxed);
    settle();
    tracing::info!(on, "rests: {part:?} may rest in one frame of three ({})", part.names()[0]);
}

/// The same by its word in `XIAOHU_AT`. False if there is no such word.
pub(crate) fn ask_by_word(word: &str, value: &str) -> bool {
    let Some(part) = PARTS.into_iter().find(|part| part.word() == word) else { return false };
    let on = match value {
        "1" | "on" => true,
        "0" | "off" => false,
        _ => return false,
    };
    ask(part, on);
    true
}

/// The brain lets blocks rest, or no longer does: the parts whose own switch
/// says nothing go with it, and so do the wind and the small light cache's
/// budget (`crate::cache_turns`).
pub fn follow(on: bool) {
    if FOLLOWS.swap(on, Relaxed) != on {
        if on {
            crate::moment::want();
        }
        settle();
    }
}

/// Whether the brain lets blocks rest ([`follow`]).
pub fn follows() -> bool {
    FOLLOWS.load(Relaxed)
}

/// Whether the brain was asked for as the program started: hooks that can only
/// be placed then are placed for it.
pub fn brain_at_start() -> bool {
    crate::brain::asked_at_start()
}

/// Whether the guard's answer lets work rest ([`crate::moment::guard`]).
fn lets(guard: Option<u32>) -> bool {
    guard == Some(0)
}

/// Whether work may rest at all: not in a cutscene, a menu or Photo Mode, not
/// where nothing is known of the moment, and not for half a second behind any
/// of these, a cut or a load. The guard settles its answer once, before
/// anything of the frame is recorded.
pub fn open() -> bool {
    lets(crate::moment::guard()) && !crate::turns::full_rate()
}

/// The grid of [`Part::LocalContrast`] lies on the screen, 64 pixels of it to a
/// cell: it may be a frame old only while the picture moves by much less than
/// a cell in one. Degrees a second turned (at 47 frames and 60 degrees of view
/// 14 pixels a frame) and metres a second moved.
const CALM_TURN: f32 = 20.0;
const CALM_SPEED: f32 = 12.0;

fn calm(moment: Option<Moment>) -> bool {
    moment.is_some_and(|m| m.turn <= CALM_TURN && m.speed <= CALM_SPEED)
}

fn rests(part: Part) -> bool {
    if live() & part.bit() == 0 || !open() {
        return false;
    }
    // Asked even if the part then runs, so that the block keeps its turn.
    let turn = crate::turns::may_rest(part.block());
    let out = turn && (part != Part::LocalContrast || calm(crate::moment::now()));
    if out {
        static FIRST: [std::sync::Once; PARTS.len()] = [const { std::sync::Once::new() }; PARTS.len()];
        FIRST[part as usize].call_once(|| tracing::info!("rests: {part:?} rested in a frame (first time)"));
    }
    out
}

/// Whether the dispatch of the program `hash` is left out of this frame. Ask
/// once for each, and [`any`] before.
pub(crate) fn left_out(behind: &Behind, hash: &str) -> bool {
    step(hash).is_some_and(|step| goes(behind, step, rests))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUBE: [&str; 3] = ["cf7a9d328289d2a8", "bf59ac28a62312e6", "7ec32976ba4a1227"];
    const AMBIENT: [&str; 4] = ["81e79f687ae84943", "78c04f8d197a2904", "e24dff38794241ab", "98888f39b68dbfde"];

    fn run(behind: &Behind, programs: &[&str], rests: bool) -> Vec<bool> {
        programs.iter().map(|hash| goes(behind, step(hash).unwrap(), |_| rests)).collect()
    }

    #[test]
    fn those_behind_go_with_the_first() {
        let behind = Behind::default();
        for programs in [&CUBE[..], &AMBIENT[..]] {
            assert!(run(&behind, programs, true).iter().all(|out| *out));
            assert!(run(&behind, programs, false).iter().all(|out| !*out));
        }
        assert_eq!(behind.0.load(Relaxed), 0);
    }

    #[test]
    fn an_answer_that_changes_in_between_splits_nothing() {
        let behind = Behind::default();
        // The first rests, then the next frame begins: the answer would be no.
        assert!(goes(&behind, step(CUBE[0]).unwrap(), |_| true));
        assert!(run(&behind, &CUBE[1..], false).iter().all(|out| *out));
        // And the other way round.
        assert!(!goes(&behind, step(CUBE[0]).unwrap(), |_| false));
        assert!(run(&behind, &CUBE[1..], true).iter().all(|out| !*out));
    }

    #[test]
    fn lists_of_two_frames_do_not_answer_for_each_other() {
        let (this, next) = (Behind::default(), Behind::default());
        assert!(goes(&this, step(CUBE[0]).unwrap(), |_| true));
        // The next frame begins on another thread, and runs all of it.
        assert!(run(&next, &CUBE, false).iter().all(|out| !*out));
        assert!(run(&this, &CUBE[1..], false).iter().all(|out| *out));
    }

    #[test]
    fn one_without_its_first_runs() {
        let behind = Behind::default();
        assert!(run(&behind, &CUBE, true).iter().all(|out| *out));
        // A frame in which another program stands in for the first.
        assert!(run(&behind, &CUBE[1..], true).iter().all(|out| !*out));
        // What a frame that broke off left over goes with the next first.
        assert!(goes(&behind, step(CUBE[0]).unwrap(), |_| true));
        assert!(!goes(&behind, step(CUBE[0]).unwrap(), |_| false));
        assert_eq!(behind.0.load(Relaxed), 0);
    }

    #[test]
    fn what_must_run_in_every_frame_is_not_known_here() {
        for hash in [
            // The clouds' light, which writes two buffers by turns.
            "a64f464c720ebaed",
            // One texture written twice a frame.
            "5fae02b711504eee",
            "f7f9f22551967b84",
            // In the shared pool.
            "a7cfe758751c20aa",
            "f76d0645aef65f3a",
            "0560ac646b358460",
            "497f59fd986aaebb",
            // Clears the counts others add to.
            "6b48bef1005f4f2f",
            // Lights of the scene, read in the same frame.
            "6a62009bc6a4146e",
        ] {
            assert_eq!(step(hash), None, "{hash}");
        }
    }

    #[test]
    fn a_switch_of_its_own_wins_over_the_brain() {
        assert_eq!(live_of([UNSAID; 4], false), 0);
        assert_eq!(live_of([UNSAID; 4], true), 0b1111);
        assert_eq!(live_of([OFF, UNSAID, ON, UNSAID], true), 0b1110);
        assert_eq!(live_of([OFF, UNSAID, ON, UNSAID], false), 0b0100);
        assert_eq!(live_of([ON; 4], false), 0b1111);
    }

    #[test]
    fn nothing_rests_outside_play_or_unknown() {
        use crate::guard::sign::{CUT, CUTSCENE, HELD, MENU, PHOTO};
        assert!(lets(Some(0)));
        assert!(!lets(None));
        for sign in [CUTSCENE, MENU, PHOTO, CUT, HELD] {
            assert!(!lets(Some(sign)));
        }
    }

    #[test]
    fn the_grid_on_the_screen_rests_only_while_the_picture_is_calm() {
        let at = |turn, speed| calm(Some(Moment { playing: true, turn, speed, ..Moment::default() }));
        assert!(at(0.0, 0.0) && at(15.0, 5.0));
        assert!(!at(60.0, 0.0) && !at(0.0, 30.0));
        assert!(!calm(None));
    }

    #[test]
    fn the_parts_stand_at_their_own_places() {
        assert_eq!(PARTS.map(Part::block), [Rest::SkyLight, Rest::SkyLight, Rest::Post, Rest::Post]);
        for (i, part) in PARTS.into_iter().enumerate() {
            assert_eq!(part as usize, i);
        }
        assert!(!ask_by_word("rest_nothing", "1"));
        assert!(!ask_by_word("rest_sky_cube", "maybe"));
    }
}
