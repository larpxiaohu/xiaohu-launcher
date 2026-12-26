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
//! The blocks with no rate of their own ([`Rest::by_thirds`]) rest in one frame
//! of three when they are alone, and with others only in a ring of odd length
//! ([`ring`]). The title's own caches write by odd and even frames and count
//! through 4, 8 and 64 steps of them: a ring that shares no factor with these
//! leaves none of the steps out for good.
//!
//! For half a second behind a cut or a load everything runs at the full rate
//! ([`full_rate`]): then the old light and the old shapes are wrong everywhere.
//!
//! With `XIAOHU_BRAIN` on nobody takes turns by who asks. The beat is always
//! three frames long, which shares no factor with the 2, 4, 8 and 64 frames
//! many of the title's histories count by, and `crate::brain` says beforehand
//! which blocks rest in which third ([`plan`]): a function of the frame's
//! number alone, so that one that asks a frame ahead gets the answer the frame
//! itself will see. A block rests in one frame of three, never in two that
//! follow each other. The plan changes only as the render thread begins a
//! frame, and asking takes no lock.

use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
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
    /// The light of the sky for rays, paint and shade (`crate::rests`).
    SkyLight,
    /// The grid for local contrast and the colour table (`crate::rests`).
    Post,
    /// `XIAOHU_WIND_HZ`: neither grid of wind steps.
    Wind,
}

pub(crate) const KINDS: usize = 6;
/// A mask of blocks has this many bits in [`plan`]'s word.
const MASK_BITS: u32 = 20;
const _: () = assert!(KINDS <= MASK_BITS as usize);

impl Rest {
    /// Every block, each at the place of its own number.
    pub(crate) const ALL: [Self; KINDS] =
        [Self::Faces, Self::LightCheck, Self::Water, Self::SkyLight, Self::Post, Self::Wind];

    /// Its name in the log and in `XIAOHU_AT="3000 block=<name>"`.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Faces => "faces",
            Self::LightCheck => "check",
            Self::Water => "water",
            Self::SkyLight => "sky",
            Self::Post => "post",
            Self::Wind => "wind",
        }
    }

    /// What a frame in which it rests is shorter by at the card, in ms, until
    /// it has been measured in play (`crate::brain`). For the first two: three
    /// times what they gave a frame on average, resting in one of three;
    /// for the others the time of their own programs.
    pub(crate) const fn prior_ms(self) -> f32 {
        match self {
            Self::Faces => 0.12,
            Self::LightCheck => 0.26,
            Self::Water => 0.57,
            Self::SkyLight => 0.21,
            Self::Post => 0.11,
            Self::Wind => 0.26,
        }
    }

    pub(crate) const fn bit(self) -> u32 {
        1 << self as u32
    }

    /// Whether it needs a ring that shares no factor with the title's own
    /// counts of frames ([`ring`]).
    const fn by_thirds(self) -> bool {
        matches!(self, Self::SkyLight | Self::Post | Self::Wind)
    }

    /// How many frames ahead of the one being recorded the work belongs to.
    /// The title queues its nets for faces while it works out the next frame
    /// (read in its code, not proven by a run); the others are asked for
    /// where they are recorded.
    const fn ahead(self) -> u64 {
        match self {
            // The wind takes its turn there too (called through a pointer
            // beside the draws' making; as little proven).
            Self::Faces | Self::Wind => 1,
            Self::LightCheck | Self::Water | Self::SkyLight | Self::Post => 0,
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

/// The members ([`Settled::members`]) that go by [`Rest::by_thirds`].
const BY_THIRDS: u8 = {
    let all = [Rest::Faces, Rest::LightCheck, Rest::Water, Rest::SkyLight, Rest::Post, Rest::Wind];
    assert!(all.len() == KINDS);
    let (mut bits, mut k) = (0u8, 0);
    while k < all.len() {
        if all[k].by_thirds() {
            bits |= 1 << all[k] as u8;
        }
        k += 1;
    }
    bits
};

/// After how many frames the turns begin again. With one of [`BY_THIRDS`]
/// among them an odd number and three at least: in what is left over nobody
/// rests. Without, one frame for each, as ever.
fn ring(members: u8) -> u64 {
    let n = u64::from(members.count_ones());
    if members & BY_THIRDS == 0 { n } else { (n | 1).max(3) }
}

/// Whose turn `frame` is among `members`.
fn owner(members: u8, frame: u64) -> Option<usize> {
    if members == 0 {
        return None;
    }
    (0..KINDS).filter(|k| members & (1 << k) != 0).nth((frame % ring(members)) as usize)
}

/// Frames in the beat of a [`plan`].
pub(crate) const BEAT: usize = 3;
/// In a plan's word: something may rest at all.
const MAY: u64 = 1 << 63;
/// The bits of one third in it.
const MASK: u64 = (1 << MASK_BITS) - 1;

/// The word that says which blocks (a [`Rest::bit`] each) rest in which third
/// of the frames, by the frame's number modulo [`BEAT`].
pub(crate) const fn plan(thirds: [u32; BEAT]) -> u64 {
    MAY | (thirds[0] as u64 & MASK)
        | ((thirds[1] as u64 & MASK) << MASK_BITS)
        | ((thirds[2] as u64 & MASK) << (2 * MASK_BITS))
}

/// The blocks that rest in `frame` by `plan`; none by the word 0.
pub(crate) const fn resting_in(plan: u64, frame: u64) -> u32 {
    if plan & MAY == 0 {
        return 0;
    }
    let third = (frame % BEAT as u64) as u32;
    ((plan >> (third * MASK_BITS)) & MASK) as u32
}

/// Whether something small stands out in `frame` by `plan`, when `asked` are
/// the blocks that asked lately: something rests in these frames, but not in
/// this one.
fn stands_out(plan: u64, asked: u32, frame: u64) -> bool {
    let rests = |frame: u64| resting_in(plan, frame) & asked != 0;
    !rests(frame) && (rests(frame + 1) || rests(frame + 2))
}

/// The plan in force ([`plan`]), written by the render thread as a frame
/// begins, and the last frame each block asked about, plus one (0: never).
/// Both only with the brain on.
static PLAN: AtomicU64 = AtomicU64::new(0);
static ASKED: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];

/// Puts `plan` in force; 0: nothing rests.
pub(crate) fn publish(plan: u64) {
    PLAN.store(plan, Relaxed);
}

/// The blocks that asked within [`REMEMBER`] frames of `frame`.
pub(crate) fn asked_lately(frame: u64) -> u32 {
    Rest::ALL.iter().fold(0, |asked, who| {
        let at = ASKED[*who as usize].load(Relaxed);
        if at != 0 && at.abs_diff(frame + 1) <= REMEMBER { asked | who.bit() } else { asked }
    })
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
pub(crate) fn recording() -> u64 {
    // (With it comes what was settled for the frame: [`frame_begins`].)
    match BEGUN.load(Acquire) {
        0 => crate::frame::current(),
        begun => begun,
    }
}

/// The title's render thread begins a frame.
pub fn frame_begins() {
    // (The render thread alone counts.)
    let begun = BEGUN.load(Relaxed) + 1;
    if USED.load(Relaxed) {
        let now = now_us();
        let last = LAST_BEGIN_US.swap(now, Relaxed);
        let long = if crate::brain::plans() { crate::brain::LONG_US } else { LONG_US };
        if last != 0 && now.saturating_sub(last) >= long {
            cut();
        }
    }
    crate::brain::decide(begun);
    crate::unseen::frame_begins(begun);
    crate::tight_cull::frame_begins(begun);
    // Last: who sees the new number, and may ask a frame ahead of it, sees the
    // cut and the plan of this frame too, not those of the one before.
    BEGUN.store(begun, Release);
    crate::tick_trace::frame_began();
}

/// The picture has nothing to do with the one before it: a cut of the camera
/// or a load. Everything runs at the full rate for half a second, also what
/// asks for the first time only behind it.
pub fn cut() {
    FULL_UNTIL_US.store(now_us() + FULL_US, Relaxed);
}

/// Whether nothing may be saved now: half a second behind a cut or a load, and
/// while the guard is closed (`crate::guard`).
pub fn full_rate() -> bool {
    if !USED.load(Relaxed) {
        USED.store(true, Relaxed);
    }
    now_us() < FULL_UNTIL_US.load(Relaxed) || crate::guard::closed()
}

/// Whether `who`, which could rest by its own rule, may do so in this frame.
pub fn may_rest(who: Rest) -> bool {
    // First: when its rests end there is a cut before that is to be seen here.
    let plans = crate::brain::plans();
    if full_rate() {
        return false;
    }
    let frame = recording() + who.ahead();
    if plans {
        ASKED[who as usize].store(frame + 1, Relaxed);
        if who.ahead() != 0 && !in_play(crate::moment::now()) {
            return false;
        }
        return resting_in(PLAN.load(Relaxed), frame) & who.bit() != 0;
    }
    let mut turns = TURNS.lock().unwrap_or_else(|e| e.into_inner());
    let mine = turns.may_rest(who, frame);
    let given: u64 = turns.given.iter().sum();
    let said = (mine && given.is_multiple_of(2_000)).then_some((turns.given, turns.refused));
    drop(turns);
    if let Some((given, refused)) = said {
        tracing::info!(
            ?given,
            ?refused,
            "turns: rests given and refused so far (faces, light check, unseen water, sky light, post, wind)"
        );
    }
    mine
}

/// For what is asked for in the title's game tick, a frame ahead of the render
/// thread and its guard: whether that tick is one of play. Not known: no.
fn in_play(moment: Option<crate::moment::Moment>) -> bool {
    moment.is_some_and(|m| m.playing && !m.cinematic && !m.jumped)
}

/// Whether something small that is due may be done in this frame without
/// standing out ([`Turns::fits_in`]). Ask again in the next one if not, and
/// not for ever.
pub fn fits_in() -> bool {
    let plans = crate::brain::plans();
    if full_rate() {
        return true;
    }
    if plans {
        let frame = recording();
        return !stands_out(PLAN.load(Relaxed), asked_lately(frame), frame);
    }
    TURNS.lock().unwrap_or_else(|e| e.into_inner()).fits_in(recording())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Those with a rate of their own.
    const ALL: [Rest; 3] = [Rest::Faces, Rest::LightCheck, Rest::Water];

    /// (The clock is everybody's: other tests ask their own [`Turns`].)
    #[test]
    fn a_cut_before_the_first_question_counts() {
        USED.store(false, Relaxed);
        cut();
        assert!(full_rate() && !may_rest(Rest::Water) && fits_in());
    }

    #[test]
    fn never_two_in_one_frame_whatever_the_order() {
        let mut turns = Turns::new();
        let mut had = [0u32; ALL.len()];
        for frame in 0..900u64 {
            let mut resting = 0;
            for i in 0..ALL.len() {
                let who = ALL[(i + (frame * 7 % 5) as usize) % ALL.len()];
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

    #[test]
    fn a_plans_word_gives_back_its_thirds() {
        let thirds = [0b001, 0b110, 0xF_FFFF];
        for frame in 0..30u64 {
            assert_eq!(resting_in(plan(thirds), frame), thirds[(frame % 3) as usize]);
            assert_eq!(resting_in(0, frame), 0);
        }
        for (i, who) in Rest::ALL.into_iter().enumerate() {
            assert_eq!(who as usize, i, "{}", who.name());
            assert_eq!(who.bit(), 1 << i);
            assert!(who.prior_ms() > 0.0);
        }
    }

    /// What many of the title's histories count by must never fall in step
    /// with the beat: in each phase of 2, 4, 8 and 64 frames each block runs
    /// two times of three.
    #[test]
    fn every_block_runs_in_all_phases_of_2_4_8_64() {
        let third = |t: u32| Rest::ALL.iter().filter(|who| **who as u32 % 3 == t).fold(0, |mask, who| mask | who.bit());
        let word = plan([0, 1, 2].map(third));
        for who in Rest::ALL {
            for length in [2u64, 4, 8, 64] {
                for phase in 0..length {
                    let ran = (0..3u64)
                        .filter(|n| resting_in(word, phase + n * length) & who.bit() == 0)
                        .count();
                    assert_eq!(ran, 2, "{} in phase {phase} of {length}", who.name());
                }
            }
        }
    }

    /// The nets for faces are queued for the frame after the one being recorded.
    #[test]
    fn faces_a_frame_ahead_get_the_same_slot() {
        let word = plan([Rest::Water.bit(), Rest::Faces.bit(), Rest::LightCheck.bit()]);
        for recorded in 0..60u64 {
            let asked = recorded + Rest::Faces.ahead();
            assert_eq!(asked, recorded + 1);
            assert_eq!(resting_in(word, asked) & Rest::Faces.bit() != 0, asked % 3 == 1);
        }
    }

    /// The frames of `0..960`, settled ones only, in which `who` rests while
    /// all of `members` ask in every frame.
    fn rests_of(who: Rest, members: &[Rest]) -> Vec<u64> {
        let mut turns = Turns::new();
        let mut had = Vec::new();
        for frame in 0..960u64 {
            let mut resting = 0;
            for &m in members {
                let rests = turns.may_rest(m, frame);
                resting += u32::from(rests);
                if rests && m == who && frame >= 3 {
                    had.push(frame);
                }
            }
            assert!(resting <= 1);
        }
        had
    }

    #[test]
    fn a_block_alone_rests_in_one_frame_of_three() {
        for who in [Rest::SkyLight, Rest::Post, Rest::Wind] {
            let had = rests_of(who, &[who]);
            assert!(had.windows(2).all(|w| w[1] - w[0] == 3), "{who:?}");
        }
    }

    /// The first tick of a cutscene is ahead of the render thread's guard.
    #[test]
    fn what_is_asked_in_the_tick_rests_in_play_alone() {
        use crate::moment::Moment;
        let play = Moment { playing: true, ..Moment::default() };
        assert!(in_play(Some(play)));
        assert!(!in_play(None));
        assert!(!in_play(Some(Moment::default())));
        assert!(!in_play(Some(Moment { cinematic: true, ..play })));
        assert!(!in_play(Some(Moment { jumped: true, ..play })));
    }

    #[test]
    fn by_a_plan_small_work_goes_where_something_rests() {
        let word = plan([0b001, 0b010, 0]);
        let said = |plan: u64, asked: u32| [0, 1, 2].map(|frame| stands_out(plan, asked, frame));
        assert_eq!(said(word, 0b111), [false, false, true]);
        // Only what asks counts, and where nothing rests nothing stands out.
        assert_eq!(said(word, 0b010), [true, false, true]);
        assert_eq!(said(word, 0b100), [false; 3]);
        assert_eq!(said(0, 0b111), [false; 3]);
    }

    /// Nobody asked for the brain: it plans nothing, and nothing is noted for it.
    #[test]
    fn brain_off_is_as_before() {
        assert!(!crate::brain::on() && !crate::brain::plans());
        frame_begins();
        may_rest(Rest::Water);
        fits_in();
        assert_eq!(asked_lately(recording()), 0);
        assert_eq!(PLAN.load(Relaxed), 0);
        assert_eq!(resting_in(PLAN.load(Relaxed), recording()), 0);
    }

    #[test]
    fn every_block_runs_in_all_steps_of_2_4_8_and_64() {
        let sets: [&[Rest]; 5] = [
            &[Rest::SkyLight],
            &[Rest::SkyLight, Rest::Post],
            &[Rest::SkyLight, Rest::Post, Rest::Wind],
            &[Rest::SkyLight, Rest::Post, Rest::Wind, Rest::LightCheck],
            &[Rest::SkyLight, Rest::Post, Rest::Wind, Rest::LightCheck, Rest::Faces, Rest::Water],
        ];
        for members in sets {
            for &who in members {
                let had = rests_of(who, members);
                assert!(!had.is_empty(), "{who:?} of {members:?}");
                assert!(had.windows(2).all(|w| w[1] - w[0] >= 3), "{who:?} twice in three frames");
                for steps in [2u64, 4, 8, 64] {
                    for step in 0..steps {
                        assert!(
                            (3..960).any(|f| f % steps == step && !had.contains(&f)),
                            "{who:?}: step {step} of {steps}"
                        );
                        // And in none of them does it always run.
                        assert!(had.iter().any(|f| f % steps == step), "{who:?}: step {step} of {steps} never rests");
                    }
                }
            }
        }
    }

    #[test]
    fn without_a_block_the_ring_is_as_it_was() {
        for members in 1u8..8 {
            assert_eq!(ring(members), u64::from(members.count_ones()));
        }
        assert_eq!(BY_THIRDS, 0b11_1000);
        assert_eq!([0b1000u8, 0b1_1000, 0b11_1000, 0b11_1001, 0b11_1111].map(ring), [3, 3, 3, 5, 7]);
    }
}
