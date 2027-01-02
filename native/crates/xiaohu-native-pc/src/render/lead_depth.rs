//! Another rule for when a tick may begin ([`super::lead`]): so much work lies in front of the card that it has some always, and no more.
//! `XIAOHU_NATIVE_LEAD=depth`; off until a run has shown what comes of it.
//!
//! The first rule adds up how early each frame's lists were, and moves by small parts of that. It gives back more quickly than it takes, reckons the end of
//! a frame from ends it reckoned before, and knows nothing of the pictures we make. This one keeps all the graphics queue was given in one row, ours too,
//! and goes by when the card really came to the end of each frame. A tick begins so long before its own frame's end as its way to the last list takes
//! ([`Depth::way`]) and as is to lie in front of the card then ([`Depth::depth`]): enough for the pause between two frames' lists and for the unevenness of
//! the way. Where the card stood all the same there is more at once ([`Depth::floor`]), and that goes slowly.
//!
//! In a model of the engine (recording as uneven as in the city) it loses less than a tenth of a millisecond against no wait at all, where
//! the first rule loses two thirds of one; what the player does is seen some 6 ms later than with that, and 25 sooner than without.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D12::ID3D12Fence;
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, GetCurrentThread, SetEvent, SetThreadPriority, SetWaitableTimer, THREAD_PRIORITY_HIGHEST,
    TIMER_ALL_ACCESS, WaitForMultipleObjects,
};

/// Of a frame's time so much is to lie in front of the card, but no less than this many milliseconds, and no more than so many times a frame's.
const SHARE: f64 = 0.6;
const LEAST: f64 = 6.0;
/// `XIAOHU_NATIVE_LEAD_DEPTH`: another one, 0.6 to 2. With more the card stands less and what the player does is seen later.
const CAP: f64 = 1.15;
/// The same with [`super::reflex::own_lead`]. With more than one frame's work in front of the card pictures were handed over unevenly: standing in the city on an RTX
/// 4070 (1 January 2027, against NVIDIA's own sleep in turns) 99 of 100 frames came within 25.4 ms with 1.15, and 22.6 with NVIDIA's; with 1.0 within 20.0, and 20.1
/// with NVIDIA's. A frame is 0.64 ms shorter than with NVIDIA's so, give or take 0.08, and the card through 0.4 ms later.
const OWN_CAP: f64 = 1.0;
/// More than the pause between two frames' lists by this (milliseconds).
const CUSHION: f64 = 1.5;
/// Lists that were there by less than this before the card wanted them were nearly late; it stood where it had nothing for so long; and a tick that waited less was
/// not held.
const NEARLY: f64 = 0.8;
const STOOD: f64 = 0.3;
const HELD: f64 = 0.3;
/// What is added where it stood goes by so much with each frame that is well, and is never more than this.
const GOES: f64 = 0.015;
const FLOOR: f64 = 8.0;
/// Under `lead_even` (`XIAOHU_NATIVE_PC_LEAD_EVEN=1`, off by itself): keeps `lead` at or below this multiple of `period` so `ahead = 2` in
/// [`Depth::left`] never collapses to zero and piles a 3rd frame into the engine's 2-frame ring (`Word::wait`: "asleep until the card was so far").
/// Smooth play runs at `1.67–1.75x period`; sawtooth bursts ran at `2.15–2.42x`.
const EVEN_LEAD_CAP: f64 = 1.85;
/// Lower ceiling for lean `floor` under `lead_even` so a transient CPU or driver burst cannot ratchet `depth` into the ring fence.
const EVEN_FLOOR: f64 = 4.0;
/// Under `lead_short` (`XIAOHU_NATIVE_PC_LEAD_SHORT=1`, off by itself): trims steady-state pre-arrival cushion and jitter-induced floor ratcheting
/// when the card is the limit without altering the picture.
const SHORT_CUSHION: f64 = 0.6;
const SHORT_FLOOR: f64 = 2.5;
const SHORT_LEAD_CAP: f64 = 1.80;
/// Maximum pre-arrival buffer (`lead - (period + first_way)`) allowed under `lead_short` once `way` and `span` are known.
const SHORT_BUFFER_MAX: f64 = 3.5;
/// Mild period-scaled lean stand budget under `lead_short` (`1.0%` of frame time, capped at `0.30 ms`: unchanged at 66 fps, `0.30 ms` at 33 fps).
const SHORT_STANDS_OF: f64 = 0.01;
const SHORT_STANDS_MOST: f64 = 0.30;
/// Phase-smoothing gain for the cadence anchor under `lead_short`, damping alternating ray-rest frame jitter (`+-2.5 ms`) before it ratchets `floor`.
const SHORT_PHASE: f64 = 0.35;
/// Spin tail when `Waker` (high-resolution waitable timer) is available under `lead_short`.
const SHORT_AWAKE: Duration = Duration::from_micros(150);
/// Under `lead_tight` (`XIAOHU_NATIVE_PC_LEAD_TIGHT=1`, off by itself): trims the intentional lean stand budget (`0.15 -> 0.04 ms`),
/// flexes `OWN_CAP` (`1.0 -> 1.15`) only when `floor` shows active standing, and preserves `floor` across brief CPU-pinched bursts.
const TIGHT_STANDS: f64 = 0.04;
const TIGHT_CAP: f64 = 1.15;
const TIGHT_FLEX_FLOOR: f64 = 0.5;
const TIGHT_FLEX_SPAN: f64 = 3.0;
/// Lean (`XIAOHU_NATIVE_LEAD_LEAN=0`: not): for so long the card may stand in a frame, on average. What lies in front of it goes up by a part of what it stood
/// beyond that, of so much at the most (a hitch says little), and down by a part of what it stood less; as far below the pause between two frames'
/// lists as this, and never below the last. `XIAOHU_NATIVE_LEAD_STANDS`: another time, 0.02 to 1. With more a tick begins later.
const STANDS: f64 = 0.15;
const FOLLOWS: f64 = 0.5;
const STOOD_MOST: f64 = 3.0;
const BELOW: f64 = -6.0;
const LEAN_LEAST: f64 = 3.0;
/// The lead goes to where it is to be by no more than this in a frame.
const UP: f64 = 1.0;
const DOWN: f64 = 0.25;
/// Longer is a hitch, of which nothing is learned, and longer still a pause, after which all begins anew.
const HITCH: f64 = 60.0;
const PAUSE: f64 = 250.0;
/// So many frames are looked at before a tick waits; and no tick waits longer than this, or this part of a frame.
const FIRST: u32 = 16;
const MOST: f64 = 25.0;
const MOST_OF: f64 = 0.75;
const FARTHEST: f64 = 100.0;
/// The end of a wait is not slept: Windows wakes a thread somewhat late.
const AWAKE: Duration = Duration::from_micros(500);
const NEAR: Duration = Duration::from_micros(100);

/// Whose ticks they are, where [`super::reflex::own_lead`] is wanted ([`Judge`]): ours once the card stood for so long a frame (milliseconds) with the driver's
/// sleep, over so many frames; the driver's again to be looked at anew once ours were held for so much of a frame's time, over so many. Measured on an RTX 4070,
/// 1 January 2027: with the driver's the card stood 1.6 to 2.0 ms a frame in the city, where its ticks were held for 0.3 of a frame, and 0.2 in a parked scene,
/// held for 0.5. There ours had nothing to win, and its frames came less evenly.
const GAPS: f64 = 0.6;
const GAPS_OVER: u32 = 120;
const ROOM: f64 = 0.45;
const ROOM_OVER: u32 = 300;
/// The frames under way when the ticks change hands are of neither.
const CHANGES: u32 = 16;
/// Each time the card stood again at once it is so much longer until the driver's sleep is looked at again: twice as long, and this many times at the most.
const PATIENCE: u32 = 16;

/// `XIAOHU_NATIVE_LEAD_GUARD=1` (off): where our own rule gives up ([`Guard`]). Limits nobody tells us of (NVIDIA's panel, RTSS, V-Sync from there) have the card
/// stand too, and a tick that begins sooner then is seen later and brings no frame more. So many frames are looked at; the card stood for so much longer than it may
/// (milliseconds a frame), and
const LOOKS: usize = 120;
const IDLE: f64 = 0.5;
/// what lies in front of it was made so much more without frames that came sooner by this, or most ticks could not be held at all,
const GROWN: f64 = 3.0;
const SOONER: f64 = 0.5;
/// or frames, eight at a time, were as even as this (a part of their length): 0.011 is the least a game without a limit had in any of 400 looks
/// (1 January 2027), and 0.006 to 0.013 came out with one in a model.
const EVEN: f64 = 0.01;
/// The driver has the ticks for so long then, twice as long each time it was for nothing to ask again, and so many times at the most.
const RESTS: Duration = Duration::from_secs(60);
const RESTS_MOST: u32 = 8;

/// What the graphics queue was given: a batch of the engine's lists, by its signal, or pictures of ours, by their number.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum What {
    Batch(u64),
    Pictures(u64),
}

struct Given {
    what: What,
    sent: Instant,
    /// The last of a frame: its number.
    ends: Option<u64>,
}

struct Frame {
    n: u64,
    began: Instant,
    built: Option<Instant>,
    /// How long it lay there built while the thread that draws was still at the one before, and how long its tick was held (milliseconds).
    waited: f64,
    held: f64,
    /// When the first and the last of it went to the card.
    given: Option<(Instant, Instant)>,
}

/// The last `N` of something.
struct Last<const N: usize> {
    all: [f64; N],
    n: usize,
    at: usize,
}

impl<const N: usize> Last<N> {
    const fn new() -> Last<N> {
        Last { all: [0.0; N], n: 0, at: 0 }
    }

    fn push(&mut self, x: f64) {
        self.all[self.at] = x;
        self.at = (self.at + 1) % N;
        self.n = (self.n + 1).min(N);
    }

    /// So many of a hundred are no greater.
    fn of_hundred(&self, part: usize) -> f64 {
        let mut all = self.all;
        let some = &mut all[..self.n];
        some.sort_by(f64::total_cmp);
        some.get(self.n.saturating_sub(1) * part / 100).copied().unwrap_or(0.0)
    }
}

/// Goes a part of the way to `to`; the first time all of it.
fn nears(is: &mut f64, to: f64, part: f64) {
    *is = if *is == 0.0 { to } else { *is + (to - *is) * part };
}

/// Who is to hold the ticks: the driver, whose way from the player's hand to the picture is the shorter one, unless the card stands with that.
struct Judge {
    /// Whose the frames are that are looked at, how many there were, and what they come to.
    ours: bool,
    frames: u32,
    sum: f64,
    patience: u32,
    /// The driver has the ticks back to be looked at.
    tried: bool,
}

impl Judge {
    const fn new() -> Judge {
        Judge { ours: false, frames: 0, sum: 0.0, patience: 1, tried: false }
    }

    /// The card is through with a frame whose tick was `ours`, held for `held`, where frames are `period` apart, and `stood` in it. At the end of a look:
    /// whether the ticks are to be ours from here on, and what it goes by (how long the card stood with the driver's, or for what part of a frame ours were held).
    fn says(&mut self, ours: bool, held: f64, period: f64, stood: f64) -> Option<(bool, f64)> {
        if self.ours != ours {
            (self.ours, self.frames, self.sum) = (ours, 0, 0.0);
        }
        self.frames += 1;
        if self.frames <= CHANGES {
            return None;
        }
        self.sum += if ours { held / period.max(1.0) } else { stood.min(STOOD_MOST) };
        let over = if ours { ROOM_OVER * self.patience } else { GAPS_OVER };
        if self.frames < CHANGES + over {
            return None;
        }
        let mean = self.sum / f64::from(over);
        (self.frames, self.sum) = (CHANGES, 0.0);
        if ours {
            self.tried = mean >= ROOM;
            return Some((!self.tried, mean));
        }
        let gaps = mean >= GAPS;
        if std::mem::take(&mut self.tried) {
            self.patience = if gaps { (2 * self.patience).min(PATIENCE) } else { 1 };
        }
        Some((gaps, mean))
    }
}

/// A frame as [`Guard`] sees it (milliseconds): from the end of the one before to its own, how long the card stood in it and its tick was held, and what was added
/// in front of the card.
#[derive(Clone, Copy)]
struct Seen {
    long: f64,
    stood: f64,
    held: f64,
    floor: f64,
}

/// Takes the ticks from our own rule where it can win nothing. A limit we know of is none of its business ([`limited`]): that hands them over and takes them back
/// as it comes and goes, and no rest follows it.
struct Guard {
    all: [Seen; LOOKS],
    n: usize,
    /// Frames under way since the ticks changed hands.
    skips: u32,
    ours: bool,
    /// Since when the driver has them because of this, how many rests that is to be, and when we had them back.
    given: Option<Instant>,
    times: u32,
    back: Option<Instant>,
}

impl Guard {
    const fn new() -> Guard {
        Guard { all: [Seen { long: 0.0, stood: 0.0, held: 0.0, floor: 0.0 }; LOOKS], n: 0, skips: CHANGES, ours: false, given: None, times: 1, back: None }
    }

    /// Something else holds the frames back just now: what was looked at goes, and nothing is said.
    fn looks_away(&mut self) {
        (self.n, self.skips) = (0, CHANGES);
    }

    /// A frame is over whose tick was `ours` or not. `may`: so long the card may stand. What changes, if anything does: whether the ticks are ours from here on.
    fn sees(&mut self, ours: bool, frame: Seen, may: f64, now: Instant) -> Option<bool> {
        if self.ours != ours {
            self.ours = ours;
            self.looks_away();
        }
        // (The driver has them for another reason, and nothing is to be found out.)
        if !ours && self.given.is_none() {
            return None;
        }
        if self.skips > 0 {
            self.skips -= 1;
            return None;
        }
        self.all[self.n] = Seen { stood: frame.stood.min(STOOD_MOST), ..frame };
        self.n += 1;
        if self.n < LOOKS {
            return None;
        }
        self.n = 0;
        let held_back = self.mean(|f| f.stood) >= may + IDLE && (self.is_even() || (ours && self.is_vain()));
        match self.given {
            None if held_back => {
                // (Asked again and it was for nothing: longer now. It did well for a good while: as at first.)
                let soon = self.back.is_some_and(|back| now.saturating_duration_since(back) < RESTS);
                self.times = if soon { (2 * self.times).min(RESTS_MOST) } else { 1 };
                self.given = Some(now);
                Some(false)
            }
            Some(since) if !held_back && now.saturating_duration_since(since) >= RESTS * self.times => {
                (self.given, self.back) = (None, Some(now));
                Some(true)
            }
            _ => None,
        }
    }

    fn mean(&self, of: fn(&Seen) -> f64) -> f64 {
        self.all.iter().map(of).sum::<f64>() / LOOKS as f64
    }

    /// Frames of light and heavy work by turns are not even one by one, whoever holds them back; eight of them are.
    fn is_even(&self) -> bool {
        let mut eights: [f64; LOOKS / 8] = std::array::from_fn(|i| self.all[8 * i..8 * i + 8].iter().map(|f| f.long).sum::<f64>() / 8.0);
        eights.sort_by(f64::total_cmp);
        eights[eights.len() - 2] - eights[1] <= EVEN * self.mean(|f| f.long)
    }

    /// The card stands whatever is done: most ticks could not be held any more, or more and more was added (or all there may be) and the frames came no sooner.
    fn is_vain(&self) -> bool {
        let (first, last) = (&self.all[..LOOKS / 3], &self.all[LOOKS - LOOKS / 3..]);
        let long = |some: &[Seen]| some.iter().map(|f| f.long).sum::<f64>() / some.len() as f64;
        let least = |some: &[Seen]| some.iter().map(|f| f.floor).fold(f64::MAX, f64::min);
        let more = last[last.len() - 1].floor - least(first) >= GROWN || least(&self.all) >= FLOOR - SOONER;
        2 * self.all.iter().filter(|f| f.held < HELD).count() > LOOKS || (more && long(last) > long(first) - SOONER)
    }
}

/// Times in milliseconds.
struct Depth {
    row: VecDeque<Given>,
    frames: VecDeque<Frame>,
    /// The last batch the card is through with.
    through: u64,
    /// Since when it works on what is first in the row, or stands.
    works: Option<Instant>,
    stands: Option<Instant>,
    /// The first and the last that were given since the last frame's end.
    given: Option<(Instant, Instant)>,
    /// Since the last frame's end on the card: what it worked and stood, and how long what came next had been there when it was wanted, at the least.
    worked: f64,
    stood: f64,
    margin: f64,
    /// The last frame the card is through with, and when it was.
    last: Option<(u64, Instant)>,
    /// Phase-smoothed frame-end anchor used under `lead_short` to damp alternating GPU frame times.
    anchor: Option<Instant>,
    /// When the thread that draws was through with the last one.
    ended: Option<Instant>,
    periods: Last<16>,
    ways: Last<32>,
    /// What lies between two frames; from a tick's beginning to its last list, without what it lay there; from its first list to its last; what pictures take.
    period: f64,
    way: f64,
    span: f64,
    pictures: f64,
    /// By how much a way is longer now and then than it is as a rule.
    uneven: f64,
    floor: f64,
    /// How much is to lie in front of the card, and how long before its frame's end a tick begins.
    depth: f64,
    lead: f64,
    cap: f64,
    /// When something was added last: frames that began before that say nothing new. And the last frame that stood.
    changed: Option<Instant>,
    stand: Option<u64>,
    seen: u32,
    unheld: u32,
    /// Hitches one after the other.
    hitches: u32,
    /// A limit of the frame rate has the card stand: no tick waits on top of that, and nothing is added for it.
    limited: bool,
    /// [`lean`], and no pictures of ours: the depth follows what the card was seen to stand.
    lean: bool,
    /// For so long it may stand in a frame then ([`STANDS`]).
    stands_for: f64,
    /// Somebody else holds the ticks just now (our own lead takes turns with the driver's): what the card stands then says nothing of how much is to lie in front
    /// of it with ours.
    others: bool,
    /// See [`settles`]; and what the card works for a frame ([`leaves_time`]).
    other: u32,
    work: f64,
    /// Nothing is judged where a limit of the frame rate or the screen has the card stand. What was said last is told by the next tick ([`begins`]).
    judge: Judge,
    aside: bool,
    said: Option<Said>,
    /// Asked only with [`guards`]. What it said last is told by the next tick too.
    guard: Guard,
    guarded: bool,
    gives: Option<bool>,
}

/// What a look at the ticks came to: whether they are to be ours, whose they were, and what it goes by ([`Judge::says`]).
#[derive(Clone, Copy)]
struct Said {
    to_us: bool,
    were_ours: bool,
    by: f64,
}

static DEPTH: Mutex<Depth> = Mutex::new(Depth::new());
/// Frames, and in microseconds what the card worked and stood in them, how long ticks waited, how long before the end of the frame before they began and before
/// that of their own; how often something was added; and what pictures of ours took.
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
/// Frames whose tick lead was capped by `lead_even` since the last log line.
static EVEN_CAPPED: AtomicU64 = AtomicU64::new(0);
/// Frames where `lead_short` ran and frames where it capped `lead`, since the last log line.
static SHORT_COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Frames where `lead_tight` ran and frames where it flexed `cap` above `self.cap`, since the last log line.
static TIGHT_COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

#[inline]
fn lead_even() -> bool {
    // `lead_short` and `lead_even` both control frame lead and are never active together: `lead_short` wins.
    crate::engine::parts::LEAD_EVEN.on() && !lead_short()
}

#[inline]
fn lead_short() -> bool {
    crate::engine::parts::LEAD_SHORT.on()
}

#[inline]
fn lead_tight() -> bool {
    // (Generated pictures have a pace of their own, and nothing of this was measured with them.)
    crate::engine::parts::lead_tight_on() && !lead_short() && super::generate::to_a_frame() == 0
}

/// Applies [`EVEN_LEAD_CAP`] to `to` when `even` is active and `period` is known.
/// Never caps below `first_way + period + CUSHION + 0.5 * uneven + 2.0` when `first_way > 0.0`, so high-fps play
/// where CPU `way` exceeds `0.85 * period` (`70+ fps`, `period <= 14 ms`) is not starved of pre-arrival buffer.
/// Returns `(capped_to, was_capped)`.
fn cap_lead_for(to: f64, period: f64, first_way: f64, uneven: f64, even: bool) -> (f64, bool) {
    if !even || period <= 1.0 {
        return (to, false);
    }
    let need = if first_way > 0.0 { first_way + period + CUSHION + 0.5 * uneven + 2.0 } else { 0.0 };
    let limit = (EVEN_LEAD_CAP * period).max(need).min(FARTHEST);
    if to > limit { (limit, true) } else { (to, false) }
}

/// Applies [`EVEN_LEAD_CAP`] without a `first_way` floor (used by unit tests).
#[cfg(test)]
fn cap_lead(to: f64, period: f64, even: bool) -> (f64, bool) {
    cap_lead_for(to, period, 0.0, 0.0, even)
}

/// Applies `lead_short`'s tighter cap: at most `SHORT_LEAD_CAP * period` and (when `first_way > 0.0`) at most `period + first_way + SHORT_BUFFER_MAX`.
fn cap_short_lead(to: f64, period: f64, first_way: f64) -> (f64, bool) {
    if period <= 1.0 {
        return (to, false);
    }
    let mut limit = (SHORT_LEAD_CAP * period).min(FARTHEST);
    if first_way > 0.0 {
        limit = limit.min((period + first_way + SHORT_BUFFER_MAX).min(FARTHEST));
    }
    if to > limit { (limit, true) } else { (to, false) }
}

/// Advances a phase-smoothed frame-end anchor toward `now`, snapping on large shifts or skipped frames.
fn smooth_anchor(prev: Option<Instant>, now: Instant, period: f64, snap: bool) -> Instant {
    let Some(prev) = prev.filter(|_| !snap && period > 1.0) else { return now };
    let predicted = prev + time(period);
    let err = if now >= predicted { ms(now.duration_since(predicted)) } else { -ms(predicted.duration_since(now)) };
    if err.abs() > 0.5 * period {
        return now;
    }
    prev + time(period + SHORT_PHASE * err)
}

/// Whether this rule holds the ticks now.
pub(super) fn on() -> bool {
    let (by_word, by_own) = chosen();
    holds(by_word, by_own, super::reflex::makes_pictures())
}

/// Chosen by its own name it always does; with [`super::reflex::own_lead`] not while we make pictures: their pace was measured with the first rule alone.
fn holds(by_word: bool, by_own: bool, pictures: bool) -> bool {
    by_word || (by_own && !pictures)
}

/// Whether it comes and goes with the pictures we make.
pub(super) fn rests_beside_pictures() -> bool {
    let (by_word, by_own) = chosen();
    by_own && !by_word
}

/// By its own name, and by [`super::reflex::own_lead`].
fn chosen() -> (bool, bool) {
    static CHOSEN: OnceLock<(bool, bool)> = OnceLock::new();
    *CHOSEN.get_or_init(|| {
        let by_word = xiaohu_native_core::switch::word("XIAOHU_NATIVE_LEAD", &["depth"]).is_some();
        let by_own = super::reflex::own_lead_there() && !super::card::maker().is_some_and(|m| m != super::driver_profile::NVIDIA);
        if by_word || by_own {
            tracing::info!(
                "lead: ticks go by how much lies in front of the card, up to {} times a frame's time{}",
                cap_for(by_own && !by_word),
                if by_word { "" } else { ", but not while we make pictures (XIAOHU_NATIVE_REFLEX_OWN_LEAD)" }
            );
        }
        (by_word, by_own)
    })
}

/// No more in front of the card than it is seen to need, for less input delay: with [`super::reflex::own_lead`] by itself (`XIAOHU_NATIVE_LEAD_LEAN=0`: six tenths
/// of a frame), with the rule's own name only if asked (`=1`).
fn lean() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        const SWITCH: &str = "XIAOHU_NATIVE_LEAD_LEAN";
        let on = if rests_beside_pictures() { xiaohu_native_core::switch::default_on(SWITCH) } else { xiaohu_native_core::switch::on(SWITCH) };
        if on {
            tracing::info!("lead: lean, the card may stand {} ms a frame for ticks that begin later (XIAOHU_NATIVE_LEAD_LEAN)", may_stand());
        }
        on
    })
}

fn may_stand() -> f64 {
    static MAY: OnceLock<f64> = OnceLock::new();
    *MAY.get_or_init(|| stands_of(std::env::var("XIAOHU_NATIVE_LEAD_STANDS").ok().as_deref()))
}

fn stands_of(said: Option<&str>) -> f64 {
    said.and_then(|text| text.trim().parse::<f64>().ok()).filter(|n| n.is_finite()).map_or(STANDS, |n| n.clamp(0.02, 1.0))
}

fn cap() -> f64 {
    static CAPPED: OnceLock<f64> = OnceLock::new();
    *CAPPED.get_or_init(|| cap_for(rests_beside_pictures()))
}

/// What somebody said, or what it is by itself: with our `own` lead, or by the rule's own name.
fn cap_for(own: bool) -> f64 {
    cap_of(std::env::var("XIAOHU_NATIVE_LEAD_DEPTH").ok().as_deref(), if own { OWN_CAP } else { CAP })
}

fn cap_of(said: Option<&str>, usual: f64) -> f64 {
    said.and_then(|text| text.trim().parse::<f64>().ok()).filter(|n| n.is_finite()).map_or(usual, |n| n.clamp(0.6, 2.0))
}

fn depth() -> MutexGuard<'static, Depth> {
    let cap = cap();
    let mut d = DEPTH.lock().unwrap_or_else(PoisonError::into_inner);
    d.cap = cap;
    d
}

/// Whether so many frames a second at the most are what holds frames of `period` milliseconds back; `was`: whether it did. (As [`super::hold`] has it.)
fn binds(most: Option<u32>, period: f64, was: bool) -> bool {
    most.is_some_and(|most| most > 0 && period > 1.0 && 1000.0 / f64::from(most) * if was { 1.02 } else { 1.05 } >= period)
}

/// The card stands with the driver's sleep, so the ticks are ours ([`Judge`]).
static GAPPY: AtomicBool = AtomicBool::new(false);

/// `XIAOHU_NATIVE_LEAD_GAPS=1` (off by itself): with [`super::reflex::own_lead`] the ticks are ours only while the card was seen to stand with the driver's. In play
/// they changed hands seven times in 270 s with that, and the delay with them.
fn judges() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_LEAD_GAPS"))
}

/// The driver has the ticks since our own rule won nothing ([`Guard`]).
static GIVEN_UP: AtomicBool = AtomicBool::new(false);

/// `XIAOHU_NATIVE_LEAD_GUARD=1` (off by itself: it has not run yet): whether [`Guard`] is asked. Not with [`judges`], not while our own lead takes turns, and not
/// while the benchmark or "Tune my PC" measures: who holds the ticks is not to change in the middle of that.
fn guards() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = xiaohu_native_core::switch::on("XIAOHU_NATIVE_LEAD_GUARD") && rests_beside_pictures();
        asked && !judges() && !crate::engine::parts::OWN_LEAD.turns() && !crate::scene::bench::runs()
    })
}

/// Our own rule gave up, and the driver is to look within a frame too as long (`render/reflex.rs`, `WITHIN`): a PC that cannot keep up looks much like a limit,
/// and the driver's plain sleep loses most there.
pub(super) fn gave_up() -> bool {
    GIVEN_UP.load(Relaxed)
}

/// Whether [`super::reflex::own_lead`] has anything to win just now.
pub(super) fn wins() -> bool {
    if judges() { GAPPY.load(Relaxed) } else { !gave_up() }
}

/// Tells what [`Guard`] said.
fn gives(ours: bool) {
    if GIVEN_UP.swap(!ours, Relaxed) == ours {
        let what = if ours { "our own rule holds the ticks again" } else { "the card stands whatever our own rule does, as with a limit of the frame rate from outside: the driver holds the ticks" };
        tracing::info!("lead: {what} (XIAOHU_NATIVE_LEAD_GUARD)");
    }
}

/// What was learned stays when the ticks change hands: each goes on from where it was, and the look at them too.
pub(super) fn changes_hands() -> bool {
    (judges() || guards()) && rests_beside_pictures()
}

/// Tells what was judged, and the log where that is new.
fn tells(said: Said) {
    static TOLD: AtomicBool = AtomicBool::new(false);
    let told = TOLD.swap(true, Relaxed);
    if GAPPY.swap(said.to_us, Relaxed) == said.to_us && told {
        return;
    }
    let why = if said.were_ours { format!("our ticks were held for {:.2} of a frame", said.by) } else { format!("the card stood {:.2} ms a frame with the driver's sleep", said.by) };
    tracing::info!("lead: {why}: {} (XIAOHU_NATIVE_LEAD_GAPS)", if said.to_us { "our own rule holds the ticks" } else { "the driver holds them" });
}

/// So many ticks in a row have to say otherwise before the driver gets the ticks, or we have them again.
const SETTLED: u32 = 90;
/// A limit of the frame rate holds the frames back ([`limited`]).
static LIMITED: AtomicBool = AtomicBool::new(false);

/// Whether a limit of the frame rate leaves the card far more time than it needs, and has for a while. That limit waits behind the tick, and this rule holds no
/// tick on top of it: the frames would pile up before it as with Reflex off. So [`super::reflex::own_lead`] leaves the ticks to the driver as long. (Not where
/// the limit is just above what the card can do: with the driver the card would stand, and the rate would not be reached.)
pub(super) fn limited() -> bool {
    LIMITED.load(Relaxed)
}

/// How much more time than it works for a frame a limit has to leave the card before the driver gets the ticks, and how much it may leave it before we have them
/// back. With [`guards`] sooner: a limit that only just binds has our rule hold nothing, and the frames pile up before it.
fn room() -> [f64; 2] {
    if guards() { [1.08, 1.04] } else { [1.15, 1.1] }
}

/// Whether so many frames a second at the most leave a card that works so long for each (milliseconds) that much time (`room`); `was`: whether they did. It goes by the
/// work and not by what lies between two frames: that is another once the driver holds the ticks, and the two would hand them to each other for ever.
fn leaves_time(most: Option<u32>, work: f64, was: bool, room: [f64; 2]) -> bool {
    most.is_some_and(|most| most > 0 && work > 1.0 && 1000.0 / f64::from(most) >= work * room[usize::from(was)])
}

/// Whether it is limited now, when it `was` and a tick says that it `is`; `other`: how many in a row said otherwise.
fn settles(was: bool, is: bool, other: &mut u32) -> bool {
    *other = if is == was { 0 } else { *other + 1 };
    if *other >= SETTLED {
        *other = 0;
        return is;
    }
    was
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn time(ms: f64) -> Duration {
    Duration::from_secs_f64(ms.max(0.0) / 1000.0)
}

impl Depth {
    const fn new() -> Depth {
        Depth {
            row: VecDeque::new(),
            frames: VecDeque::new(),
            through: 0,
            works: None,
            stands: None,
            given: None,
            worked: 0.0,
            stood: 0.0,
            margin: f64::MAX,
            last: None,
            anchor: None,
            ended: None,
            periods: Last::new(),
            ways: Last::new(),
            period: 0.0,
            way: 0.0,
            span: 0.0,
            pictures: 0.0,
            uneven: 0.0,
            floor: 0.0,
            depth: 12.0,
            lead: 24.0,
            cap: CAP,
            changed: None,
            stand: None,
            seen: 0,
            unheld: 0,
            hitches: 0,
            limited: false,
            lean: false,
            stands_for: STANDS,
            others: false,
            other: 0,
            work: 0.0,
            judge: Judge::new(),
            aside: false,
            said: None,
            guard: Guard::new(),
            guarded: false,
            gives: None,
        }
    }

    /// The graphics queue is given something.
    fn sent(&mut self, what: What, now: Instant) {
        // (What a batch waits for in the middle does not make it two.)
        if let What::Batch(n) = what {
            if n <= self.through {
                return;
            }
            if self.row.back().is_some_and(|g| g.what == what) {
                self.given = Some((self.given.map_or(now, |(first, _)| first), now));
                return;
            }
        }
        // (Nobody was told of an end for so long: the card is gone, or the tellers are.)
        if self.row.len() >= 256 {
            self.row.clear();
            (self.works, self.stands) = (None, None);
        }
        if self.row.is_empty() {
            if let Some(since) = self.stands.take() {
                let dry = ms(now.saturating_duration_since(since));
                if dry < PAUSE {
                    self.stood += dry;
                    self.margin = self.margin.min(-dry);
                } else {
                    (self.worked, self.stood, self.margin) = (0.0, 0.0, f64::MAX);
                }
            }
            self.works = Some(now);
        }
        self.given = Some((self.given.map_or(now, |(first, _)| first), now));
        self.row.push_back(Given { what, sent: now, ends: None });
    }

    /// The card is through with that, and with all before it. Whether a frame ended.
    fn done(&mut self, what: What, now: Instant) -> bool {
        let is_it = |g: &Given| match (g.what, what) {
            (What::Batch(a), What::Batch(b)) | (What::Pictures(a), What::Pictures(b)) => a <= b,
            _ => false,
        };
        let Some(last) = self.row.iter().rposition(is_it) else { return false };
        let mut ended = false;
        for i in 0..=last {
            let Some(g) = self.row.pop_front() else { break };
            if let What::Batch(n) = g.what {
                self.through = self.through.max(n);
            }
            // (Several that are heard of at once: nobody knows more than when the last was over.)
            if i == last || g.ends.is_some() {
                let worked = ms(now.saturating_duration_since(self.works.unwrap_or(g.sent)));
                self.works = Some(now);
                self.worked += worked;
                if last == 0 && matches!(g.what, What::Pictures(_)) && worked > 0.0 && worked < MOST {
                    nears(&mut self.pictures, worked, 0.1);
                    COUNTS[7].fetch_add((worked * 1000.0) as u64, Relaxed);
                }
            }
            if let Some(frame) = g.ends {
                self.frame(frame, now);
                ended = true;
            }
        }
        match self.row.front() {
            Some(next) => self.margin = self.margin.min(ms(now.saturating_duration_since(next.sent))),
            None => (self.works, self.stands) = (None, Some(now)),
        }
        ended
    }

    /// The last that was given was the last of `frame`. Whether the card is through with it already.
    fn whole(&mut self, frame: u64) -> bool {
        let given = self.given.take();
        if let Some(f) = self.frames.iter_mut().find(|f| f.n == frame) {
            f.given = given;
        }
        match (self.row.back_mut(), self.stands) {
            // (A frame that gave the card nothing has no end of its own there.)
            (Some(g), _) if given.is_some() && g.ends.is_none() => {
                g.ends = Some(frame);
                false
            }
            (None, Some(since)) if given.is_some() => {
                self.frame(frame, since);
                true
            }
            _ => false,
        }
    }

    /// The card was through with `frame` at `now`.
    fn frame(&mut self, frame: u64, now: Instant) {
        let (worked, stood) = (std::mem::take(&mut self.worked), std::mem::take(&mut self.stood));
        let margin = std::mem::replace(&mut self.margin, f64::MAX);
        let since = self.last.map(|(_, at)| ms(now.saturating_duration_since(at)));
        let pause = worked > PAUSE || since.is_some_and(|since| since > PAUSE);
        // (Frames that no tick made, as while the game loads, have numbers too, and later ones than some that are still to come. They say nothing here.)
        let place = self.frames.iter().position(|f| f.n == frame);
        if pause || place.is_none() {
            if pause {
                self.forgets();
            }
            return;
        }
        // (Those before it never came.)
        let skipped = place.unwrap_or(0);
        self.frames.drain(..skipped);
        let Some(this) = self.frames.pop_front() else { return };
        self.last = Some((frame, now));
        if self.seen >= FIRST && since.is_some_and(|since| since > HITCH.max(2.0 * self.period)) {
            self.anchor = Some(now);
            // (Several one after the other are no hitch: it is slow now.)
            self.hitches += 1;
            if self.hitches >= 4 {
                self.forgets();
            }
            return;
        }
        self.hitches = 0;
        if let Some(since) = since.filter(|&since| since > 1.0) {
            self.periods.push(since);
            let usual = self.periods.of_hundred(50);
            nears(&mut self.period, if self.periods.n >= 4 { since.clamp(0.8 * usual, 1.25 * usual) } else { since }, 0.125);
        } else if self.period == 0.0 && worked > 1.0 {
            self.period = worked;
        }
        self.anchor = Some(smooth_anchor(self.anchor, now, self.period, skipped > 0 || self.seen < FIRST));
        nears(&mut self.work, worked, 0.05);
        self.learns(&this, now, stood, margin);
        self.seen = self.seen.saturating_add(1);
        if self.guarded && self.aside {
            self.guard.looks_away();
        } else if let Some(long) = since.filter(|_| self.guarded) {
            let seen = Seen { long, stood, held: this.held, floor: self.floor };
            if let Some(ours) = self.guard.sees(!self.others, seen, self.stands_for, now) {
                // (What was added for nothing is not what the next tick of ours begins with.)
                (self.gives, self.floor) = (Some(ours), self.floor.min(0.0));
            }
        }
        if !self.aside {
            let ours = !self.others;
            self.said = self.judge.says(ours, this.held, self.period, stood).map(|(to_us, by)| Said { to_us, were_ours: ours, by }).or(self.said);
        }
        // (The log's line is of the frames whose ticks were ours.)
        if self.others {
            return;
        }
        COUNTS[5].fetch_add(now.saturating_duration_since(this.began).as_micros() as u64, Relaxed);
        for (count, ms) in COUNTS.iter().zip([0.001, worked, stood]) {
            count.fetch_add((ms * 1000.0) as u64, Relaxed);
        }
    }

    /// All that was learned is of another time.
    fn forgets(&mut self) {
        let new = Depth::new();
        (self.last, self.anchor, self.stands, self.periods, self.ways) = (None, None, None, new.periods, new.ways);
        (self.period, self.way, self.span, self.pictures, self.uneven, self.floor) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        (self.depth, self.lead, self.changed, self.stand) = (new.depth, new.lead, None, None);
        (self.seen, self.unheld, self.hitches) = (0, 0, 0);
    }

    fn learns(&mut self, f: &Frame, now: Instant, stood: f64, margin: f64) {
        let (even, short, tight) = (lead_even(), lead_short(), lead_tight());
        let (even_capped, short_capped, tight_flexed) = self.learns_with_all(f, now, stood, margin, even, short, tight);
        if even_capped {
            EVEN_CAPPED.fetch_add(1, Relaxed);
        }
        if short {
            SHORT_COUNTS[0].fetch_add(1, Relaxed);
            if short_capped {
                SHORT_COUNTS[1].fetch_add(1, Relaxed);
            }
        }
        if tight {
            TIGHT_COUNTS[0].fetch_add(1, Relaxed);
            if tight_flexed {
                TIGHT_COUNTS[1].fetch_add(1, Relaxed);
            }
        }
    }

    #[cfg(test)]
    fn learns_with(&mut self, f: &Frame, now: Instant, stood: f64, margin: f64, even: bool) -> bool {
        self.learns_with_all(f, now, stood, margin, even, false, false).0
    }

    #[cfg(test)]
    fn learns_with_options(&mut self, f: &Frame, now: Instant, stood: f64, margin: f64, even: bool, short: bool) -> (bool, bool) {
        let (e, s, _) = self.learns_with_all(f, now, stood, margin, even, short, false);
        (e, s)
    }

    fn learns_with_all(&mut self, f: &Frame, now: Instant, stood: f64, margin: f64, even: bool, short: bool, tight: bool) -> (bool, bool, bool) {
        // Never active together: `lead_short` wins over `lead_even` and `lead_tight`.
        let even = even && !short;
        let tight = tight && !short;
        let floor_max = if short { SHORT_FLOOR } else if even { EVEN_FLOOR } else { FLOOR };
        let stands_for = if short {
            self.stands_for.max((self.period * SHORT_STANDS_OF).min(SHORT_STANDS_MOST))
        } else if tight {
            self.stands_for.min(TIGHT_STANDS)
        } else {
            self.stands_for
        };
        if let Some((first, last)) = f.given {
            // (What it lay there is the thread's that draws: a tick that began later would have had it as soon.)
            let way = (ms(last.saturating_duration_since(f.began)) - f.waited).clamp(0.0, FARTHEST);
            // (Behind a hitch there are frames that lay there for as long.)
            let usual = self.ways.of_hundred(50);
            let way = if self.ways.n >= 4 && usual > 0.0 { way.clamp(0.5 * usual, 1.5 * usual) } else { way };
            self.ways.push(way);
            nears(&mut self.way, way, 0.1);
            nears(&mut self.span, ms(last.saturating_duration_since(first)).min(FARTHEST), 0.1);
        }
        self.uneven = if self.ways.n >= 8 { (self.ways.of_hundred(90) - self.ways.of_hundred(50)).clamp(0.0, 8.0) } else { 0.0 };
        if !self.lean {
            self.floor = self.floor.max(0.0);
        }
        let mut more = None;
        if self.others {
            self.unheld = 0;
        } else if f.held < HELD {
            // (A tick that nobody held began as soon as it could: the processor is what is slow.)
            self.unheld = self.unheld.saturating_add(1);
            if self.unheld >= 60 {
                let decay = if tight {
                    if stood >= stands_for { 0.0 } else { GOES }
                } else {
                    0.1
                };
                self.floor = (self.floor - decay).max(self.floor.min(0.0));
            }
        } else if self.seen >= FIRST && !self.limited {
            self.unheld = 0;
            if self.lean {
                self.floor = (self.floor + FOLLOWS * (stood.min(STOOD_MOST) - stands_for)).clamp(BELOW, floor_max);
                COUNTS[6].fetch_add((stood > stands_for).into(), Relaxed);
            }
            let new = !self.lean && self.changed.is_none_or(|at| f.began >= at);
            if new && stood >= STOOD {
                let again = self.stand.is_some_and(|before| f.n.saturating_sub(before) <= 16);
                let by = if again { stood.clamp(0.8, 4.0) } else { (0.5 * stood).clamp(0.4, 2.0) };
                (more, self.stand) = (Some(by), Some(f.n));
                self.adds(by, now, floor_max);
            } else if new && margin < NEARLY {
                self.adds((0.25 * (NEARLY - margin)).clamp(0.05, 0.4), now, floor_max);
            } else if !self.lean && stood < STOOD && margin >= NEARLY {
                self.floor = (self.floor - GOES).max(0.0);
            }
        }
        if (even || short) && self.floor > floor_max {
            self.floor = floor_max;
        }
        let cushion = if short { SHORT_CUSHION } else { CUSHION };
        let pause = (self.period - self.span).max(0.0) + cushion + 0.5 * self.uneven;
        let tail = (SHARE * self.period + 0.6 * self.uneven + 0.5 * self.pictures).max(LEAST);
        let deep = if self.lean { (pause + self.floor).max(LEAN_LEAST) } else { pause.max(tail) + self.floor };
        let eff_cap = if tight && self.floor > TIGHT_FLEX_FLOOR && self.cap < TIGHT_CAP {
            let flex = ((self.floor - TIGHT_FLEX_FLOOR) / TIGHT_FLEX_SPAN).clamp(0.0, 1.0);
            self.cap + flex * (TIGHT_CAP - self.cap)
        } else {
            self.cap
        };
        let tight_flexed = tight && eff_cap > self.cap && deep > self.cap * self.period;
        self.depth = deep.min(eff_cap * self.period);
        let first_way = if self.way > 0.0 && self.span > 0.0 { (self.way - self.span).max(0.0) } else { 0.0 };
        let (to, mut even_capped) = cap_lead_for((self.way + self.depth).min(FARTHEST), self.period, first_way, self.uneven, even);
        let (to, mut short_capped) = if short { cap_short_lead(to, self.period, first_way) } else { (to, false) };
        self.lead = match more {
            _ if self.seen < FIRST => to,
            Some(by) => self.lead.max((self.lead + by).min(to)),
            None => self.lead + (to - self.lead).clamp(-DOWN, UP),
        };
        if even && self.period > 1.0 {
            let (clamped, hit) = cap_lead_for(self.lead, self.period, first_way, self.uneven, true);
            if hit {
                self.lead = clamped;
                even_capped = true;
            }
        }
        if short && self.period > 1.0 {
            let (clamped, hit) = cap_short_lead(self.lead, self.period, first_way);
            if hit {
                self.lead = clamped;
                short_capped = true;
            }
        }
        (even_capped, short_capped, tight_flexed)
    }

    fn adds(&mut self, by: f64, now: Instant, floor_max: f64) {
        (self.floor, self.changed) = ((self.floor + by).min(floor_max), Some(now));
        COUNTS[6].fetch_add(1, Relaxed);
    }

    /// The longest a tick may wait now.
    fn most(&self) -> Duration {
        if self.seen >= FIRST && self.period > 1.0 && !self.limited { time((MOST_OF * self.period).min(MOST)) } else { Duration::ZERO }
    }

    /// How long the tick of `frame` is still to wait.
    fn left(&self, frame: u64, now: Instant) -> Duration {
        self.left_with(frame, now, lead_short())
    }

    fn left_with(&self, frame: u64, now: Instant, short: bool) -> Duration {
        let Some((_, raw_at)) = self.last else { return Duration::ZERO };
        if self.seen < FIRST || self.period <= 1.0 || self.limited || ms(now.saturating_duration_since(raw_at)) > PAUSE {
            return Duration::ZERO;
        }
        let at = if short { self.anchor.unwrap_or(raw_at) } else { raw_at };
        // (The card has those of the frames that began, and this one behind them.)
        let ahead = (self.frames.iter().filter(|f| f.n < frame).count() + 1).min(5);
        let from = ahead as f64 * self.period - self.lead;
        if from <= 0.0 { Duration::ZERO } else { (at + time(from)).saturating_duration_since(now) }
    }
}

// ---- The wait ------------------------------------------------------------------------------------------------------------------------------

/// What a waiting tick sleeps on: a time, or that the card came to the end of a frame.
struct Waker {
    timer: HANDLE,
    news: HANDLE,
}

// SAFETY: handles of the process, never closed.
unsafe impl Send for Waker {}
// SAFETY: as above.
unsafe impl Sync for Waker {}

static WAKER: OnceLock<Option<Waker>> = OnceLock::new();

impl Waker {
    fn new() -> Option<Waker> {
        // SAFETY: plain creations.
        unsafe {
            let timer = CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0).ok()?;
            Some(Waker { timer, news: CreateEventW(None, false, false, None).ok()? })
        }
    }

    /// Sleeps so long, or until there is news. Whether there was.
    fn sleeps(&self, long: Duration) -> Option<bool> {
        // (In steps of 100 nanoseconds, and below nought: from now on.)
        let due = -i64::try_from(long.as_nanos() / 100).ok()?;
        // SAFETY: handles of ours; the time is there for the call.
        unsafe {
            SetWaitableTimer(self.timer, &due, 0, None, None, false).ok()?;
            Some(WaitForMultipleObjects(&[self.news, self.timer], false, 1000) == WAIT_OBJECT_0)
        }
    }
}

fn news() {
    if let Some(Some(waker)) = WAKER.get() {
        // SAFETY: an event of ours. (With nobody waiting the next wait ends at once and asks again.)
        let _ = unsafe { SetEvent(waker.news) };
    }
}

fn waits_for(left: Duration) {
    let began = Instant::now();
    let waker = WAKER.get_or_init(Waker::new).as_ref();
    let awake = if waker.is_some() && lead_short() { SHORT_AWAKE } else { AWAKE };
    if let Some(long) = left.checked_sub(awake) {
        match waker.and_then(|waker| waker.sleeps(long)) {
            Some(true) => return,
            Some(false) => {}
            None => std::thread::sleep(long),
        }
    }
    while began.elapsed() < left {
        std::hint::spin_loop();
    }
}

// ---- What is told, as in [`super::lead`] ---------------------------------------------------------------------------------------------------

pub(super) fn sent(n: u64) {
    depth().sent(What::Batch(n), Instant::now());
}

pub(super) fn done(n: u64) {
    if depth().done(What::Batch(n), Instant::now()) {
        news();
    }
}

/// The list that makes pictures of ours went to the graphics queue, with signal `n` on `fence` behind it. (On the thread that gives it all else.)
pub(super) fn pictures(fence: &ID3D12Fence, n: u64) {
    static NUMBER: AtomicU64 = AtomicU64::new(0);
    static MADE: OnceLock<Option<mpsc::Sender<(ID3D12Fence, u64, u64)>>> = OnceLock::new();
    let number = NUMBER.fetch_add(1, Relaxed) + 1;
    depth().sent(What::Pictures(number), Instant::now());
    let made = MADE.get_or_init(|| {
        let (to, from) = mpsc::channel();
        let begun = std::thread::Builder::new().name("pc-lead".into()).spawn(move || watches(&from));
        // (Without it they are over with the next batch.)
        begun.inspect_err(|e| tracing::warn!("lead: nobody watches for the pictures we make: {e}")).ok().map(|_| to)
    });
    if let Some(made) = made {
        let _ = made.send((fence.clone(), n, number));
    }
}

/// Waits for the card, one list after the other.
fn watches(made: &mpsc::Receiver<(ID3D12Fence, u64, u64)>) {
    // SAFETY: this thread's own priority: that of the one that tells of the batches.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    while let Ok((fence, n, number)) = made.recv() {
        // SAFETY: a live fence. (Without an event the call itself waits; a card that is gone lets it go.)
        let through = unsafe {
            if fence.GetCompletedValue() < n && fence.SetEventOnCompletion(n, HANDLE::default()).is_err() {
                continue;
            }
            fence.GetCompletedValue()
        };
        if through != u64::MAX && depth().done(What::Pictures(number), Instant::now()) {
            news();
        }
    }
}

pub(super) fn whole(frame: u64) {
    if frame != 0 && depth().whole(frame) {
        news();
    }
}

pub(super) fn anew() {
    *depth() = Depth::new();
    GIVEN_UP.store(false, Relaxed);
    news();
}

/// How long the last tick was held: its frame, and milliseconds.
static HELD_LAST: Mutex<(u64, f64)> = Mutex::new((0, 0.0));

pub(super) fn begins(frame: u64) {
    let (of, long) = *HELD_LAST.lock().unwrap_or_else(PoisonError::into_inner);
    let others = !super::reflex::ours();
    // (Asked before the lock, as in [`waits`].)
    let (most, refresh, guarded, may, room) = (super::frames::most(), super::refresh::interval() > 0, guards(), may_stand(), room());
    let mut d = depth();
    let was = LIMITED.load(Relaxed);
    let is = leaves_time(most, d.work, was, room);
    LIMITED.store(settles(was, is, &mut d.other), Relaxed);
    // (The frames of before the change that are still to come are learned from as the newer ones: a handful of three hundred.)
    d.others = others;
    d.aside = refresh || LIMITED.load(Relaxed) || binds(most, d.period, d.aside);
    if guarded {
        // (For who looks on while the driver holds the ticks: [`waits`] is not asked then.)
        (d.guarded, d.stands_for) = (true, may);
    }
    let (said, given) = (d.said.take(), d.gives.take());
    d.frames.push_back(Frame { n: frame, began: Instant::now(), built: None, waited: 0.0, held: if of == frame { long } else { 0.0 }, given: None });
    while d.frames.len() > 16 {
        d.frames.pop_front();
    }
    drop(d);
    if let Some(ours) = given {
        gives(ours);
    }
    if let Some(said) = said.filter(|_| judges() && changes_hands()) {
        tells(said);
    }
}

pub(super) fn built(frame: u64) {
    if let Some(f) = depth().frames.iter_mut().find(|f| f.n == frame) {
        f.built = Some(Instant::now());
    }
}

pub(super) fn drawn(frame: u64) {
    let mut d = depth();
    let ended = d.ended;
    if let Some(f) = d.frames.iter_mut().find(|f| f.n == frame) {
        f.waited = f.built.zip(ended).map_or(0.0, |(built, ended)| ms(ended.saturating_duration_since(built)));
    }
}

pub(super) fn ended() {
    depth().ended = Some(Instant::now());
}

pub(super) fn waits(frame: u64) {
    let began = Instant::now();
    // (Asked before the lock: those have locks of their own.)
    let generated = super::generate::to_a_frame() > 0;
    let (frames, refresh, lean) = (super::frames::most(), super::refresh::interval() > 0 && !generated, lean() && !generated);
    let most = {
        let mut d = depth();
        d.limited = refresh || binds(frames, d.period, d.limited);
        (d.lean, d.stands_for) = (lean, may_stand());
        d.most()
    };
    if most.is_zero() {
        return;
    }
    let until = began + most;
    loop {
        let now = Instant::now();
        let left = depth().left(frame, now).min(until.saturating_duration_since(now));
        if left <= NEAR {
            break;
        }
        waits_for(left);
    }
    let waited = began.elapsed();
    *HELD_LAST.lock().unwrap_or_else(PoisonError::into_inner) = (frame, ms(waited));
    let before = {
        let d = depth();
        (d.lead - d.period).max(0.0)
    };
    COUNTS[3].fetch_add(waited.as_micros() as u64, Relaxed);
    COUNTS[4].fetch_add((before * 1000.0) as u64, Relaxed);
}

pub(super) fn line() -> Option<String> {
    let [frames, worked, stood, waited, before, own, more, ours] = COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
    let even_capped = EVEN_CAPPED.swap(0, Relaxed);
    let [short_active, short_capped] = SHORT_COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
    let [tight_active, tight_flexed] = TIGHT_COUNTS.each_ref().map(|c| c.swap(0, Relaxed));
    let each = |us: u64| us as f64 / 1000.0 / frames.max(1) as f64;
    let d = depth();
    let even_note = if even_capped > 0 || crate::engine::parts::LEAD_EVEN.is_in_place() {
        format!("; lead_even: capped {even_capped} of {frames} frames")
    } else {
        String::new()
    };
    let short_note = if short_active > 0 || crate::engine::parts::LEAD_SHORT.is_in_place() {
        format!("; lead_short: active {short_active} of {frames} frames ({short_capped} capped)")
    } else {
        String::new()
    };
    let tight_note = if tight_active > 0 || crate::engine::parts::LEAD_TIGHT.is_in_place() {
        format!("; lead_tight: active {tight_active} of {frames} frames ({tight_flexed} cap-flexed)")
    } else {
        String::new()
    };
    (frames > 0).then(|| {
        format!(
            "lead: {frames} frames; in each the card worked {:.1} ms and stood {:.2}, its tick waited {:.1} ms and began {:.1} ms before the card was through with the one before, and {:.1} ms before it was through with its own; by depth: {:.1} ms are to lie in front of the card ({:.1} for having stood, the way uneven by {:.1}), more was added {more} times; {:.1} ms of the work was on pictures of ours{even_note}{short_note}{tight_note}",
            each(worked),
            each(stood),
            each(waited),
            each(before),
            each(own),
            d.depth,
            d.floor,
            d.uneven,
            each(ours)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn begun(n: u64, began: Instant, held: f64) -> Frame {
        Frame { n, began, built: None, waited: 0.0, held, given: None }
    }

    #[test]
    fn our_own_lead_lets_go_while_pictures_are_made_and_the_rule_by_name_does_not() {
        // By name, by our own lead, with pictures of ours: whether this rule holds.
        for (by_word, by_own, pictures, is) in [
            (false, false, false, false),
            (false, true, false, true),
            (false, true, true, false),
            (true, false, true, true),
            (true, true, true, true),
        ] {
            assert_eq!(holds(by_word, by_own, pictures), is, "{by_word} {by_own} {pictures}");
        }
        // It is switched off and on again in play, and is as before each time.
        assert_eq!([false, true, false, true].map(|pictures| holds(false, true, pictures)), [true, false, true, false]);
    }

    #[test]
    fn while_the_driver_holds_the_ticks_nothing_is_learned_of_what_ours_need() {
        let start = Instant::now();
        let at = |ms: f64| start + time(ms);
        // Lists that came 2 ms late, of ticks nobody of ours held: for a hundred frames and more.
        let floor_after = |others: bool| {
            let mut d = Depth::new();
            (d.lean, d.others, d.floor, d.seen, d.period) = (true, others, 2.5, FIRST, 16.0);
            for n in 1..=120u64 {
                let from = 16.0 * n as f64;
                let f = Frame { n, began: at(from), built: None, waited: 0.0, held: 0.0, given: Some((at(from + 8.0), at(from + 14.0))) };
                d.learns(&f, at(from + 30.0), 2.0, -2.0);
            }
            (d.floor, d.way.round())
        };
        assert_eq!(floor_after(true), (2.5, 14.0), "the way is learned, and the floor is as it was");
        assert!(floor_after(false).0 < 0.5, "a tick that began as soon as it could needs none");
    }

    /// Frames of 14.4 ms and pictures of 1.6 behind them, whose lists come 4 ms late in every tenth and 8 in every twenty-fifth: the card hardly ever stands,
    /// and a tick does not begin earlier than it needs for that.
    #[test]
    fn a_card_whose_lists_come_unevenly_hardly_stands() {
        let start = Instant::now();
        let at = |ms: f64| start + time(ms);
        let mut d = Depth::new();
        let (mut tick, mut card, mut batch, mut from, mut stood) = (0.0f64, 0.0f64, 0u64, 0.0, 0.0);
        // What happens when: 0 a batch is sent, 1 done, 2 pictures are sent, 3 done, 4 the frame is whole.
        let mut coming: Vec<(f64, u8, u64)> = Vec::new();
        for f in 1..=300u64 {
            let came = tick;
            let most = ms(d.most());
            loop {
                coming.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                let past = coming.partition_point(|e| e.0 <= tick);
                for (t, what, n) in coming.drain(..past) {
                    match what {
                        0 => d.sent(What::Batch(n), at(t)),
                        1 => _ = d.done(What::Batch(n), at(t)),
                        2 => d.sent(What::Pictures(n), at(t)),
                        3 => _ = d.done(What::Pictures(n), at(t)),
                        _ => _ = d.whole(n),
                    }
                }
                let left = ms(d.left(f, at(tick))).min((came + most - tick).max(0.0));
                if left <= 0.1 {
                    break;
                }
                tick += left.min(0.5);
            }
            d.frames.push_back(begun(f, at(tick), tick - came));
            let late = if f % 25 == 0 { 8.0 } else if f % 10 == 0 { 4.0 } else { 0.0 };
            for (after, takes) in [(13.0, 5.0), (17.0 + late * 0.5, 5.0), (21.0 + late, 4.4)] {
                batch += 1;
                let sent = tick + after;
                stood += if f > 100 { f64::max(sent - card, 0.0) } else { 0.0 };
                card = card.max(sent) + takes;
                coming.extend([(sent, 0, batch), (card, 1, batch)]);
            }
            let sent = tick + 22.0 + late;
            stood += if f > 100 { f64::max(sent - card, 0.0) } else { 0.0 };
            card = card.max(sent) + 1.6;
            coming.extend([(sent, 2, f), (sent + 0.01, 4, f), (card, 3, f)]);
            if f == 100 {
                from = card;
            }
            tick += 12.8;
        }
        let each = (card - from) / 200.0;
        assert!(each < 16.3 && stood / 200.0 < 0.15 && d.lead < 40.0, "{each} ms a frame, it stood {} in each, a lead of {}", stood / 200.0, d.lead);
    }

    /// Two threads tell of one queue: pictures that are heard of behind the next batch are over with that, and once.
    #[test]
    fn pictures_that_are_heard_of_late_are_no_time_the_card_stood() {
        let start = Instant::now();
        let at = |ms: f64| start + time(ms);
        let mut d = Depth::new();
        d.frames.push_back(begun(1, at(0.0), 2.0));
        d.sent(What::Batch(1), at(10.0));
        d.sent(What::Pictures(1), at(15.0));
        assert!(!d.whole(1));
        d.sent(What::Batch(2), at(20.0));
        assert!(d.done(What::Batch(2), at(28.0)));
        assert_eq!((d.last.map(|l| l.0), d.stood), (Some(1), 0.0));
        assert!(!d.done(What::Pictures(1), at(29.0)));
    }

    #[test]
    fn nothing_is_learned_of_a_hitch_and_all_begins_anew_behind_a_pause() {
        let start = Instant::now();
        let at = |ms: f64| start + time(ms);
        let mut d = Depth::new();
        let one = |d: &mut Depth, n: u64, sent: f64, done: f64| {
            d.frames.push_back(begun(n, at(sent - 10.0), 2.0));
            d.sent(What::Batch(n), at(sent));
            d.whole(n);
            d.done(What::Batch(n), at(done));
        };
        (1..=25u64).for_each(|n| one(&mut d, n, n as f64 * 16.0 - 10.0, n as f64 * 16.0));
        let before = (d.period, d.floor);
        one(&mut d, 26, 410.0, 470.0);
        assert_eq!((d.period, d.floor, d.last.map(|l| l.0)), (before.0, before.1, Some(26)));
        assert!(d.seen >= FIRST);
        one(&mut d, 27, 760.0, 775.0);
        assert_eq!((d.seen, d.left(28, at(780.0)), d.most()), (0, Duration::ZERO, Duration::ZERO));
        assert_eq!((d.period, d.floor, d.periods.n, d.ways.n), (0.0, 0.0, 0, 0));
        // Slow for good is no hitch.
        (0..25u64).for_each(|n| one(&mut d, 30 + n, 1000.0 + n as f64 * 16.0, 1010.0 + n as f64 * 16.0));
        assert!((d.period - 16.0).abs() < 0.5, "{}", d.period);
        (0..25u64).for_each(|n| one(&mut d, 60 + n, 1500.0 + n as f64 * 100.0, 1590.0 + n as f64 * 100.0));
        assert!((d.period - 100.0).abs() < 1.0, "{}", d.period);
    }

    /// A present that no tick made has a later number than two frames that are still to come: those count all the same.
    #[test]
    fn a_frame_no_tick_made_takes_nothing_from_those_that_come() {
        let start = Instant::now();
        let at = |ms: f64| start + time(ms);
        let mut d = Depth::new();
        d.frames.extend([begun(100, at(0.0), 2.0), begun(101, at(16.0), 2.0)]);
        for (batch, frame) in [(1, 102), (2, 100), (3, 101)] {
            d.sent(What::Batch(batch), at(10.0 + batch as f64 * 16.0));
            d.whole(frame);
            assert!(d.done(What::Batch(batch), at(20.0 + batch as f64 * 16.0)));
        }
        assert_eq!((d.seen, d.last.map(|l| l.0), d.frames.len()), (2, Some(101), 0));
    }

    /// What the card is given in several calls under one signal goes to the last of them, a frame without work leaves the end of the one before alone, and
    /// pictures that are heard of first count for all that ran before them.
    #[test]
    fn what_one_frame_gave_is_told_from_the_next() {
        let start = Instant::now();
        let at = |ms: f64| start + time(ms);
        let mut d = Depth::new();
        d.frames.push_back(begun(1, at(-0.0), 2.0));
        d.sent(What::Batch(1), at(0.0));
        d.sent(What::Batch(1), at(8.0));
        d.whole(1);
        assert_eq!(d.frames[0].given, Some((at(0.0), at(8.0))));
        d.whole(2);
        d.sent(What::Pictures(1), at(9.0));
        assert!(d.done(What::Pictures(1), at(17.0)));
        assert_eq!((d.last.map(|l| l.0), d.period.round()), (Some(1), 17.0));
    }

    #[test]
    fn a_limit_of_the_frame_rate_is_no_reason_for_more() {
        assert_eq!([(Some(40), 25.0, false), (Some(40), 26.0, false), (Some(40), 26.0, true), (Some(60), 25.0, false), (None, 25.0, true)].map(|(most, period, was)| binds(most, period, was)), [true, true, false, false, false]);
        let start = Instant::now();
        let at = |ms: f64| start + time(ms);
        let mut d = Depth { limited: true, ..Depth::new() };
        for n in 1..=40u64 {
            d.frames.push_back(begun(n, at(n as f64 * 25.0 - 12.0), 2.0));
            d.sent(What::Batch(n), at(n as f64 * 25.0));
            d.whole(n);
            d.done(What::Batch(n), at(n as f64 * 25.0 + 10.0));
        }
        assert_eq!((d.floor, d.most(), d.left(41, at(1011.0))), (0.0, Duration::ZERO, Duration::ZERO));
    }

    #[test]
    fn the_driver_gets_the_ticks_once_a_limit_has_held_for_a_while() {
        let (mut is, mut other) = (false, 0);
        // A minute's light places for a second each are no reason; a limit that stays is, and is over as slowly.
        for n in 0..1000 {
            is = settles(is, n % 120 < 60, &mut other);
            assert!(!is, "{n}");
        }
        other = 0;
        let after = (1..200).find(|_| {
            is = settles(is, true, &mut other);
            is
        });
        assert_eq!((after, other), (Some(SETTLED), 0));
        let over = (1..200).find(|_| {
            is = settles(is, false, &mut other);
            !is
        });
        assert_eq!(over, Some(SETTLED));
        // 60 frames a second are just above what a card with 14.7 ms of work does, and far below one with 10; none, or nothing known, is no limit.
        assert_eq!([(Some(60), 14.7), (Some(60), 10.0), (Some(30), 14.7), (None, 10.0), (Some(0), 10.0), (Some(60), 0.0)].map(|(most, work)| leaves_time(most, work, false, [1.15, 1.1])), [false, true, true, false, false, false]);
        assert_eq!([false, true].map(|was| leaves_time(Some(60), 14.8, was, [1.15, 1.1])), [false, true]);
    }

    /// The card stands because the processor is slow: beginning sooner is not to be had.
    #[test]
    fn where_no_tick_was_held_nothing_is_added() {
        let start = Instant::now();
        let at = |ms: f64| start + time(ms);
        for (held, more) in [(0.0, false), (3.0, true)] {
            let mut d = Depth { seen: FIRST, ..Depth::new() };
            for (n, [began, sent, done]) in [(1, [0.0, 10.0, 20.0]), (2, [15.0, 25.0, 35.0])] {
                d.frames.push_back(begun(n, at(began), held));
                d.sent(What::Batch(n), at(sent));
                d.whole(n);
                assert!(d.done(What::Batch(n), at(done)));
            }
            assert_eq!(d.floor > 0.0, more, "{held}: {}", d.floor);
        }
    }

    #[test]
    fn how_deep_it_may_be_can_be_said_and_has_bounds() {
        assert_eq!([None, Some(""), Some("x"), Some("NaN")].map(|said| cap_of(said, CAP)), [CAP; 4]);
        assert_eq!((cap_of(None, OWN_CAP), cap_of(Some("1.15"), OWN_CAP)), (1.0, 1.15));
        assert_eq!([Some("0.9"), Some(" 9 "), Some("0")].map(|said| cap_of(said, CAP)), [0.9, 2.0, 0.6]);
        assert_eq!([None, Some("x"), Some("0.2"), Some("0"), Some("5")].map(stands_of), [STANDS, STANDS, 0.2, 0.02, 1.0]);
    }

    /// Without generated pictures (19 ms GPU frame, 10 ms spread-out lists and uneven spikes): the card stays fed and `pictures` stays 0.
    #[test]
    fn without_generated_pictures_a_card_stays_fed() {
        let start = Instant::now();
        let at = |ms: f64| start + time(ms);
        let mut d = Depth::new();
        let (mut tick, mut card, mut batch, mut from, mut stood) = (0.0f64, 0.0f64, 0u64, 0.0, 0.0);
        let mut coming: Vec<(f64, u8, u64)> = Vec::new();
        for f in 1..=300u64 {
            let came = tick;
            let most = ms(d.most());
            loop {
                coming.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                let past = coming.partition_point(|e| e.0 <= tick);
                for (t, what, n) in coming.drain(..past) {
                    match what {
                        0 => d.sent(What::Batch(n), at(t)),
                        1 => _ = d.done(What::Batch(n), at(t)),
                        _ => _ = d.whole(n),
                    }
                }
                let left = ms(d.left(f, at(tick))).min((came + most - tick).max(0.0));
                if left <= 0.1 {
                    break;
                }
                tick += left.min(0.5);
            }
            d.frames.push_back(begun(f, at(tick), tick - came));
            let late = if f % 25 == 0 { 6.0 } else if f % 10 == 0 { 3.0 } else { 0.0 };
            for (after, takes) in [(5.0, 6.0), (9.0 + late * 0.5, 6.5), (13.0 + late, 6.5)] {
                batch += 1;
                let sent = tick + after;
                stood += if f > 100 { f64::max(sent - card, 0.0) } else { 0.0 };
                card = card.max(sent) + takes;
                coming.extend([(sent, 0, batch), (card, 1, batch)]);
            }
            coming.push((tick + 13.0 + late + 0.01, 2, f));
            if f == 100 {
                from = card;
            }
            tick += 12.0;
        }
        let each = (card - from) / 200.0;
        assert!(each < 19.3 && stood / 200.0 < 0.15 && d.pictures == 0.0 && d.lead < 45.0, "{each} ms a frame, stood {}, lead {}", stood / 200.0, d.lead);
    }

    /// 900 frames of 19 ms whose lists come late now and then: how long one takes, and from its tick to its end on the card.
    fn uneven_frames(lean: bool) -> (f64, f64) {
        let start = Instant::now();
        let at = |ms: f64| start + time(ms);
        let mut d = Depth { lean, ..Depth::new() };
        let (mut tick, mut card, mut batch, mut from, mut age) = (0.0f64, 0.0f64, 0u64, 0.0, 0.0);
        let mut coming: Vec<(f64, u8, u64)> = Vec::new();
        for f in 1..=900u64 {
            let came = tick;
            let most = ms(d.most());
            loop {
                coming.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                let past = coming.partition_point(|e| e.0 <= tick);
                for (t, what, n) in coming.drain(..past) {
                    match what {
                        0 => d.sent(What::Batch(n), at(t)),
                        1 => _ = d.done(What::Batch(n), at(t)),
                        _ => _ = d.whole(n),
                    }
                }
                let left = ms(d.left(f, at(tick))).min((came + most - tick).max(0.0));
                if left <= 0.1 {
                    break;
                }
                tick += left.min(0.5);
            }
            d.frames.push_back(begun(f, at(tick), tick - came));
            let late = if f % 25 == 0 { 6.0 } else if f % 10 == 0 { 3.0 } else { 0.0 };
            for (after, takes) in [(5.0, 6.0), (9.0 + late * 0.5, 6.5), (13.0 + late, 6.5)] {
                batch += 1;
                let sent = tick + after;
                card = card.max(sent) + takes;
                coming.extend([(sent, 0, batch), (card, 1, batch)]);
            }
            coming.push((tick + 13.0 + late + 0.01, 2, f));
            if f == 300 {
                from = card;
            } else if f > 300 {
                age += card - tick;
            }
            tick += 12.0;
        }
        ((card - from) / 600.0, age / 600.0)
    }

    #[test]
    fn a_lean_lead_sees_the_player_sooner_and_costs_hardly_anything() {
        let ((frame, age), (lean_frame, lean_age)) = (uneven_frames(false), uneven_frames(true));
        assert!(lean_frame < frame + STANDS + 0.1 && lean_age < age - 0.5, "{frame} ms a frame and {age} from tick to end; lean {lean_frame} and {lean_age}");
    }

    /// What the lean rule took away below the pause is not kept by the other one, and a slow processor does not bring it back.
    #[test]
    fn a_floor_below_nought_is_the_lean_rules_alone() {
        let now = Instant::now();
        let f = begun(1, now, 0.0);
        let mut d = Depth { lean: true, floor: -2.0, unheld: 100, seen: FIRST, period: 16.0, ..Depth::new() };
        d.learns(&f, now, 0.0, 5.0);
        assert_eq!(d.floor, -2.0);
        d.lean = false;
        d.learns(&f, now, 0.0, 5.0);
        assert_eq!(d.floor, 0.0);
    }

    /// Whatever was added for having stood: with our own lead no more than one frame's work lies in front of the card.
    #[test]
    fn with_our_own_lead_no_more_than_a_frame_lies_in_front_of_the_card() {
        let now = Instant::now();
        let depth = |cap: f64, floor: f64| {
            let mut d = Depth { lean: true, cap, floor, seen: FIRST, period: 16.0, ..Depth::new() };
            // (The card stood for just what it may: the floor stays.)
            d.learns(&begun(1, now, 4.0), now, STANDS, 5.0);
            d.depth
        };
        assert!((depth(OWN_CAP, FLOOR) - 16.0).abs() < 1e-9 && (depth(CAP, FLOOR) - 1.15 * 16.0).abs() < 1e-9);
        // Where less is wanted than that, both are the same.
        assert_eq!(depth(OWN_CAP, -5.0), depth(CAP, -5.0));
    }

    /// Frames one after the other for a guard, each `(long, stood, held, floor)` by its number: after how many it says something, and what.
    fn watches_over(g: &mut Guard, at: &mut f64, ours: bool, frames: u32, of: impl Fn(u32) -> [f64; 4]) -> Option<(u32, bool)> {
        static START: OnceLock<Instant> = OnceLock::new();
        let start = *START.get_or_init(Instant::now);
        (1..=frames).find_map(|n| {
            let [long, stood, held, floor] = of(n);
            *at += long;
            g.sees(ours, Seen { long, stood, held, floor }, 0.15, start + time(*at)).map(|to_us| (n, to_us))
        })
    }

    /// Uneven by some milliseconds, and never the same way for long.
    fn uneven(n: u32) -> f64 {
        [0.0, 2.1, -1.4, 0.6, 3.0, -2.2, 1.1, -0.5, 2.6, -1.9, 0.3][(n as usize * n as usize + n as usize / 7) % 11]
    }

    const AT_ONCE: u32 = CHANGES + LOOKS as u32;
    const MINUTE: u32 = 60_000 / 16;

    #[test]
    fn our_rule_keeps_the_ticks_while_the_card_is_fed() {
        let (mut g, mut at) = (Guard::new(), 0.0);
        // The city for ten minutes: the card stands for what it may, now and then for more; what was added comes and goes.
        let city = |n: u32| [16.0 + uneven(n), if n % 9 == 0 { 1.4 } else { 0.0 }, 4.0, 1.5 + uneven(n)];
        assert_eq!(watches_over(&mut g, &mut at, true, 10 * MINUTE, city), None);
        // A parked scene, as even as one can be, but fed.
        assert_eq!(watches_over(&mut g, &mut at, true, MINUTE, |n| [14.0 + 0.1 * f64::from(n % 2), 0.1, 8.0, -1.0]), None);
        // The card stands for more, but what was added helps, for frames come sooner: no reason to give up.
        assert_eq!(watches_over(&mut Guard::new(), &mut 0.0, true, AT_ONCE, |n| [18.0 - 0.02 * f64::from(n) + uneven(n), 1.2, 4.0, 0.03 * f64::from(n)]), None);
    }

    /// A limit from NVIDIA's panel or RTSS: frames of light and heavy work by turns, 16.67 ms apart on average, and the card stands. The driver has the ticks after
    /// two seconds, and keeps them as long as the limit is there.
    #[test]
    fn a_limit_nobody_told_us_of_gives_the_ticks_to_the_driver_for_good() {
        let light = |n: u32| if n % 2 == 0 { 0.5 } else { -0.5 };
        // Held, and even; not held any more, and uneven; held, and more and more was added for nothing.
        let (mut g, mut at) = (Guard::new(), 0.0);
        assert_eq!(watches_over(&mut g, &mut at, true, MINUTE, |n| [16.67 + light(n), 2.5, 6.0, 1.0]), Some((AT_ONCE, false)));
        assert_eq!(watches_over(&mut g, &mut at, false, 30 * MINUTE, |n| [16.67 + light(n), 2.5, 0.0, 0.0]), None);
        let others: [fn(u32) -> [f64; 4]; 3] =
            [|n| [24.0 + 2.0 * uneven(n), 1.8, 0.0, 0.0], |n| [20.0 + uneven(n), 1.8, 3.0, (0.1 * f64::from(n)).min(FLOOR)], |n| [20.0 + uneven(n), 1.8, 3.0, FLOOR]];
        for of in others {
            assert_eq!(watches_over(&mut Guard::new(), &mut 0.0, true, MINUTE, of), Some((AT_ONCE, false)));
        }
    }

    /// The player goes to another window and comes back, again and again: a limit of ours holds the frames meanwhile, and no rest follows it.
    #[test]
    fn a_limit_we_know_of_is_forgotten_as_soon_as_it_is_gone() {
        let (mut g, mut at) = (Guard::new(), 0.0);
        let held_back = |n: u32| [33.0 + uneven(n), 3.0, 0.0, 0.0];
        for _ in 0..20 {
            // (It is known with its first frame ([`binds`]), and nobody looks until the driver has the ticks.)
            (0..SETTLED).for_each(|_| g.looks_away());
            assert_eq!(watches_over(&mut g, &mut at, false, 400, held_back), None);
            assert_eq!(watches_over(&mut g, &mut at, true, 1000, |n| [16.0 + uneven(n), 0.1, 4.0, 0.0]), None);
        }
        assert!(g.given.is_none() && g.times == 1);
        // The card works 15 ms for a frame: 60 a second only just bind, and count with the guard alone.
        assert_eq!([[1.15, 1.1], [1.08, 1.04]].map(|room| leaves_time(Some(60), 15.0, false, room)), [false, true]);
    }

    #[test]
    fn the_ticks_change_hands_ever_less_often() {
        let (mut g, mut at) = (Guard::new(), 0.0);
        let vain = |n: u32| [16.0 + uneven(n), 2.0, 0.0, 0.0];
        let mut rests = Vec::new();
        for _ in 0..5 {
            assert!(matches!(watches_over(&mut g, &mut at, true, MINUTE, vain), Some((_, false))));
            let from = at;
            assert!(matches!(watches_over(&mut g, &mut at, false, 20 * MINUTE, vain), Some((_, true))));
            rests.push(((at - from) / 60_000.0).floor() as u32);
        }
        assert_eq!(rests, [1, 2, 4, 8, 8], "minutes");
        // It does well for two minutes: a limit after that is the first one again.
        assert_eq!(watches_over(&mut g, &mut at, true, 2 * MINUTE, |n| [16.0 + uneven(n), 0.1, 4.0, 0.0]), None);
        assert!(watches_over(&mut g, &mut at, true, MINUTE, vain).is_some() && g.times == 1);
        // While the driver has them for another reason (generated pictures, V-Sync, "boost") nothing is said.
        assert_eq!(watches_over(&mut Guard::new(), &mut 0.0, false, MINUTE, vain), None);
    }

    /// So many frames until something is said, and what.
    fn looks(j: &mut Judge, ours: bool, held: f64, stood: f64) -> (u32, bool) {
        (1..20_000).find_map(|n| j.says(ours, held, 16.0, stood).map(|(to_us, _)| (n, to_us))).expect("it says something")
    }

    #[test]
    fn the_ticks_are_ours_only_where_the_card_stands_with_the_drivers() {
        let mut j = Judge::new();
        // The parked scene: the driver keeps them, look after look.
        assert_eq!(looks(&mut j, false, 0.0, 0.2), (CHANGES + GAPS_OVER, false));
        assert_eq!(looks(&mut j, false, 0.0, 0.2), (GAPS_OVER, false));
        // The city: ours, and they stay so while they are held for a quarter of a frame.
        assert_eq!(looks(&mut j, false, 0.0, 1.6), (GAPS_OVER, true));
        assert_eq!(looks(&mut j, true, 4.0, 0.05), (CHANGES + ROOM_OVER, true));
        // Room again: the driver has them back, and keeps them where the card does not stand.
        assert_eq!(looks(&mut j, true, 8.8, 0.02), (ROOM_OVER, false));
        assert_eq!((looks(&mut j, false, 0.0, 0.2), j.patience), ((CHANGES + GAPS_OVER, false), 1));
    }

    #[test]
    fn where_the_card_stands_again_at_once_the_ticks_change_hands_ever_less_often() {
        let mut j = Judge::new();
        looks(&mut j, false, 0.0, 1.0);
        let after: Vec<u32> = (0..6)
            .map(|_| {
                let (n, to_us) = looks(&mut j, true, 8.8, 0.0);
                assert!(!to_us && looks(&mut j, false, 0.0, 1.0).1);
                (n - CHANGES) / ROOM_OVER
            })
            .collect();
        assert_eq!(after, [1, 2, 4, 8, 16, 16]);
    }

    /// One hitch is no reason, and the frames of before a change say nothing.
    #[test]
    fn a_hitch_and_frames_under_way_give_the_ticks_to_nobody() {
        let mut j = Judge::new();
        for n in 1..=CHANGES + GAPS_OVER {
            let said = j.says(false, 0.0, 16.0, if n <= CHANGES || n == 50 { 40.0 } else { 0.2 });
            assert_eq!(said.map(|(ours, _)| ours), (n == CHANGES + GAPS_OVER).then_some(false), "{n}");
        }
    }

    #[test]
    fn so_many_of_a_hundred() {
        let mut last = Last::<4>::new();
        assert_eq!(last.of_hundred(50), 0.0);
        [5.0, 1.0, 9.0, 3.0, 7.0].iter().for_each(|&x| last.push(x));
        assert_eq!([0, 50, 100].map(|part| last.of_hundred(part)), [1.0, 3.0, 9.0]);
    }

    #[test]
    fn lead_even_caps_runaway_lead_and_floor_while_leaving_smooth_play_alone() {
        let start = Instant::now();
        let at = |ms: f64| start + time(ms);
        // Smooth 45 fps play (1.67x period) is untouched by lead_even.
        assert_eq!(cap_lead(35.8, 21.4, true), (35.8, false));
        // Runaway 2.42x period (56.9 ms at 23.5 ms period) is capped to 1.85x period (43.475 ms), keeping ahead=2 positive.
        let (capped, hit) = cap_lead(56.9, 23.5, true);
        assert!(hit && (capped - EVEN_LEAD_CAP * 23.5).abs() < 1e-9);
        assert_eq!(cap_lead(56.9, 23.5, false), (56.9, false));

        // Live-toggle: a Depth already ratcheted to 56.9 ms and floor 7.8 ms clamps immediately when lead_even turns on,
        // so ahead=2 still waits instead of piling a 3rd frame into the 2-frame ring.
        let mut d = Depth::new();
        (d.lean, d.cap, d.period, d.way, d.span, d.floor, d.lead, d.seen) = (true, OWN_CAP, 23.5, 22.0, 9.0, 7.8, 56.9, FIRST + 10);
        d.last = Some((100, at(0.0)));
        d.frames.push_back(begun(101, at(0.0), 4.0));
        // Without lead_even, ahead=2 has from = 47.0 - 56.9 < 0 (no wait -> 3rd frame slams into Word::wait).
        assert_eq!(d.left(102, at(0.0)), Duration::ZERO);
        let f = Frame { n: 101, began: at(0.0), built: None, waited: 0.0, held: 8.0, given: Some((at(13.0), at(22.0))) };
        assert!(d.learns_with(&f, at(22.0), 2.5, -2.0, true));
        assert!(d.floor <= EVEN_FLOOR + 1e-9, "floor={}", d.floor);
        assert!((d.lead - EVEN_LEAD_CAP * 23.5).abs() < 1e-9, "lead={}", d.lead);
        assert!(d.left(102, at(0.0)) >= Duration::from_millis(3), "ahead=2 must stay paced");

        // High-fps play (75 fps, period=13.0 ms, way=17.0 ms, span=6.0 ms -> first_way=11.0 ms, uneven=1.5 ms):
        // 1.85 * period = 24.05 ms would starve the GPU; cap_lead_for preserves first_way + period + CUSHION + 0.5*uneven + 2.0 (28.25 ms).
        let (hi, hi_hit) = cap_lead_for(27.5, 13.0, 11.0, 1.5, true);
        assert!(!hi_hit && (hi - 27.5).abs() < 1e-9, "high-fps lead must not be starved: hi={hi} hit={hi_hit}");
        let (hi_cap, hi_cap_hit) = cap_lead_for(35.0, 13.0, 11.0, 1.5, true);
        assert!(hi_cap_hit && (hi_cap - 28.25).abs() < 1e-9, "runaway high-fps lead still caps at 28.25: {hi_cap}");
    }

    #[test]
    fn lead_short_damps_alternating_gpu_jitter_and_trims_pre_arrival_lead() {
        let start = Instant::now();
        let at = |ms: f64| start + time(ms);
        // Alternating 20 / 25 ms GPU frames (mean 22.5 ms, midpoint 22.5*n - 1.25, +-1.25 ms raw swing):
        // smooth_anchor damps steady-state phase swing to ~+-0.27 ms (< 0.4 ms).
        let mut anchor = Some(at(0.0));
        let mut now_ms = 0.0;
        let mut max_err = 0.0f64;
        for n in 1..=40u32 {
            now_ms += if n % 2 == 0 { 25.0 } else { 20.0 };
            let next = smooth_anchor(anchor, at(now_ms), 22.5, false);
            anchor = Some(next);
            if n > 10 {
                let midpoint = 22.5 * f64::from(n) - 1.25;
                max_err = max_err.max((ms(next.duration_since(start)) - midpoint).abs());
            }
        }
        assert!(max_err < 0.4, "smoothed anchor error={max_err}");
        // Large shift (>0.5*period) or explicit snap resets immediately to now.
        assert_eq!(smooth_anchor(Some(at(100.0)), at(140.0), 22.5, false), at(140.0));
        assert_eq!(smooth_anchor(Some(at(100.0)), at(123.0), 22.5, true), at(123.0));

        // At 33 fps (30.3 ms period, 18.0 ms way, 6.0 ms span -> 12.0 ms first_way): caps pre-arrival buffer to SHORT_BUFFER_MAX (3.5 ms).
        let (capped, hit) = cap_short_lead(48.5, 30.3, 12.0);
        assert!(hit && (capped - (30.3 + 12.0 + SHORT_BUFFER_MAX)).abs() < 1e-9, "capped={capped}");
        // Without known first_way, falls back to SHORT_LEAD_CAP * period.
        let (capped_no_way, hit_no_way) = cap_short_lead(56.0, 30.3, 0.0);
        assert!(hit_no_way && (capped_no_way - SHORT_LEAD_CAP * 30.3).abs() < 1e-9);

        // Live-toggle: a Depth inflated to 41.5 ms at 24.2 ms period (onv-fight) clamps immediately when lead_short turns on.
        let mut d = Depth::new();
        (d.lean, d.cap, d.period, d.way, d.span, d.floor, d.lead, d.seen) = (true, OWN_CAP, 24.2, 18.0, 6.3, 3.3, 41.5, FIRST + 10);
        d.last = Some((100, at(0.0)));
        d.anchor = Some(at(0.5));
        let f = Frame { n: 101, began: at(0.0), built: None, waited: 0.0, held: 12.0, given: Some((at(11.7), at(18.0))) };
        let (even_hit, short_hit) = d.learns_with_options(&f, at(18.0), 0.15, 4.0, true, true);
        assert!(!even_hit && short_hit);
        assert!(d.floor <= SHORT_FLOOR + 1e-9, "floor={}", d.floor);
        assert!(d.lead <= 24.2 + (18.0 - 6.3) + SHORT_BUFFER_MAX + 1e-6, "lead={}", d.lead);
        // left_with uses the smoothed anchor when short=true and raw last when short=false.
        d.frames.push_back(begun(101, at(0.0), 12.0));
        assert!(d.left_with(102, at(0.0), true) > d.left_with(102, at(0.0), false));
    }

    #[test]
    fn lead_tight_trims_lean_stand_flexes_cap_when_standing_and_keeps_floor_while_pinched() {
        let start = Instant::now();
        let at = |ms: f64| start + time(ms);
        let f_held = Frame { n: 101, began: at(0.0), built: None, waited: 0.0, held: 2.0, given: Some((at(6.0), at(12.0))) };

        // 1. Lean stand budget tightens (0.15 -> 0.04 ms): at stood = 0.12 ms, default lowers floor while lead_tight raises it.
        let (mut d_def, mut d_tight) = (Depth::new(), Depth::new());
        for d in [&mut d_def, &mut d_tight] {
            (d.lean, d.cap, d.period, d.way, d.span, d.floor, d.seen) = (true, OWN_CAP, 13.4, 12.0, 6.0, 0.0, FIRST + 10);
        }
        d_def.learns_with_all(&f_held, at(12.0), 0.12, 1.0, false, false, false);
        let (_, _, flexed_smooth) = d_tight.learns_with_all(&f_held, at(12.0), 0.12, 1.0, false, false, true);
        assert!(d_def.floor < 0.0 && d_tight.floor > 0.0, "def={} tight={}", d_def.floor, d_tight.floor);
        // Smooth scene (floor <= 0.5): cap does not flex above OWN_CAP.
        assert!(!flexed_smooth);

        // 2. Standing uneven city scene (floor = 5.0, period = 13.4): default clips depth at 13.4, lead_tight flexes smoothly to 1.15 * 13.4.
        let (mut d_def, mut d_tight) = (Depth::new(), Depth::new());
        for d in [&mut d_def, &mut d_tight] {
            (d.lean, d.cap, d.period, d.way, d.span, d.floor, d.seen) = (true, OWN_CAP, 13.4, 12.0, 5.0, 5.0, FIRST + 10);
        }
        d_def.learns_with_all(&f_held, at(12.0), 0.50, -0.5, false, false, false);
        let (_, _, flexed) = d_tight.learns_with_all(&f_held, at(12.0), 0.50, -0.5, false, false, true);
        assert!(flexed, "cap must flex when floor > TIGHT_FLEX_FLOOR and deep > period");
        assert!((d_def.depth - 13.4).abs() < 1e-6 && d_tight.depth > 14.5 && d_tight.depth <= 1.15 * 13.4 + 1e-6);

        // 3. Brief CPU-pinched burst (unheld >= 60): while GPU is actively standing, lead_tight preserves floor instead of wiping by 0.1/frame.
        let f_unheld = Frame { n: 102, began: at(13.4), built: None, waited: 0.0, held: 0.0, given: Some((at(19.4), at(25.4))) };
        let (mut d_def, mut d_tight) = (Depth::new(), Depth::new());
        for d in [&mut d_def, &mut d_tight] {
            (d.lean, d.cap, d.period, d.floor, d.unheld, d.seen) = (true, OWN_CAP, 13.4, 3.0, 65, FIRST + 10);
        }
        d_def.learns_with_all(&f_unheld, at(25.4), 0.50, -0.5, false, false, false);
        d_tight.learns_with_all(&f_unheld, at(25.4), 0.50, -0.5, false, false, true);
        assert!((d_def.floor - 2.9).abs() < 1e-9 && (d_tight.floor - 3.0).abs() < 1e-9);
    }
}
