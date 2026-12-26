//! What the next freeze was, in every build.
//!
//! Two things the log could not say (both met in the owner's play of 26 Dec
//! 2026):
//!
//! - **A frame that lay on the card.** One frame took 525 ms, 517 of them
//!   "work on submissions": the card finished it 526 ms after it had all of it,
//!   and a driver call of ours stood meanwhile. What the card stood at, no line
//!   said. Now a frame the card has had for [`HELD`] and not finished is looked
//!   at there and then, by the thread that waits for it anyway: every queue's
//!   fence and what it stands at (`crate::queuestand`), the oldest submission in
//!   the air, what our own submission is doing, the card's memory. The line
//!   comes when the frame is done, at most one every [`EVERY_US`]. (One that is
//!   never done is the stall watcher's, `crate::stall`.)
//! - **Four stands that a long frame's line called "unnamed"** ([`Stand`]),
//!   because only heaps made on a frame's own thread were counted:
//!   `crate::long_frames` tells them now, with the longest stage of a
//!   submission ([`Stage`]).
//!
//! Cost: a submission three stores, three maxima and one clock read; a frame a
//! comparison and seven exchanges, and with frame generation but without the
//! tick's hold ([`frame_sent`]) a short lock; a bind two reads of the
//! processor's counter.
//! The rest runs only where something stood already. No line has a name of a
//! file, a program or a person in it.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

/// A frame the card has had this long and not finished. The usual is 15 to 50
/// ms, some 80 with a full queue.
pub(crate) const HELD: Duration = Duration::from_millis(150);
/// Between two lines.
const EVERY_US: u64 = 5_000_000;
/// Lines in a session.
const MOST_LINES: u32 = 500;

/// Where a thread of the frame can stand though nothing on its own path says
/// so. Running totals, threads' time: several at once can be more than the frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stand {
    /// A buffer with memory of its own (`CreateCommittedResource`), made on a
    /// frame's thread.
    Commit,
    /// A heap made on a background thread: the driver lets nobody else in.
    Background,
    /// The pass over the heap's buffer views (`crate::draw`).
    HeapPass,
    /// `SetPipelineState` calls of [`SLOW_BIND_US`] or more: the driver puts a
    /// shader it has compiled anew in place there.
    Bind,
}

pub(crate) const STANDS: usize = Stand::Bind as usize + 1;

pub(crate) const STAND_NAMES: [&str; STANDS] = [
    "buffers made with memory of their own",
    "heaps made on another thread",
    "the pass over the heap's buffer views",
    "slow pipeline binds in the driver",
];

const SLOW_BIND_US: u64 = 1_000;
/// Fewer ticks than a bind of [`SLOW_BIND_US`] has on any processor that runs
/// this (1 GHz and up): one comparison sorts out all the others.
const SLOW_BIND_TICKS: u64 = SLOW_BIND_US * 1_000;

static STOOD_US: [AtomicU64; STANDS] = [const { AtomicU64::new(0) }; STANDS];

pub(crate) fn add(stand: Stand, us: u64) {
    STOOD_US[stand as usize].fetch_add(us, Relaxed);
}

/// Since the start, by [`Stand`], in microseconds.
pub(crate) fn stood_us() -> [u64; STANDS] {
    std::array::from_fn(|i| STOOD_US[i].load(Relaxed))
}

/// A buffer with memory of its own is being made: kept until it is.
pub(crate) struct Committing(Option<std::time::Instant>);

/// Nothing on a background thread: no frame waits for that one.
pub(crate) fn committing() -> Committing {
    Committing((!crate::hitch::in_bg_alloc()).then(std::time::Instant::now))
}

impl Drop for Committing {
    fn drop(&mut self) {
        if let Some(began) = self.0 {
            add(Stand::Commit, began.elapsed().as_micros() as u64);
        }
    }
}

/// Right before a `SetPipelineState`; then [`bound`].
#[inline]
pub(crate) fn binds() -> u64 {
    crate::hitch_more::tsc()
}

#[inline]
pub(crate) fn bound(began: u64) {
    let ticks = crate::hitch_more::tsc().wrapping_sub(began);
    // (Read on two processors the second can be a little behind the first.)
    if (SLOW_BIND_TICKS..1 << 48).contains(&ticks) {
        slow_bind(ticks);
    }
}

#[cold]
#[inline(never)]
fn slow_bind(ticks: u64) {
    let Some(rate) = crate::hitch_more::tsc_rate_at(std::time::Instant::now()) else { return };
    let us = (ticks as f64 / rate) as u64;
    if us >= SLOW_BIND_US {
        add(Stand::Bind, us);
    }
}

/// What the thread that holds the submission lock is at. No clock of their own:
/// the submission reads one at each of these places.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    /// Not in a submission, but how long one stood ahead of the lock.
    Ahead,
    Preparing,
    /// The driver's `ExecuteCommandLists` and `Signal`, and our waits put on
    /// the queues around them.
    Sending,
}

pub(crate) const STAGES: usize = Stage::Sending as usize + 1;

pub(crate) const STAGE_NAMES: [&str; STAGES] =
    ["waiting for the submission lock", "preparing a submission", "handing a submission to the driver"];

/// The longest of each since the last present, in microseconds.
static LONGEST_US: [AtomicU64; STAGES] = [const { AtomicU64::new(0) }; STAGES];
/// The stage in the lowest two bits, since when (`crate::host::now_us`) above
/// it; 0: none.
static AT: AtomicU64 = AtomicU64::new(0);

fn packed(stage: Stage, since_us: u64) -> u64 {
    since_us << 2 | stage as u64
}

fn unpacked(at: u64, now_us: u64) -> Option<(&'static str, u64)> {
    (at != 0).then(|| (STAGE_NAMES[(at & 3) as usize % STAGES], now_us.saturating_sub(at >> 2)))
}

/// A submission got the lock at `now_us`, `ahead_us` after it was called.
pub(crate) fn prepares(ahead_us: u64, now_us: u64) {
    LONGEST_US[Stage::Ahead as usize].fetch_max(ahead_us, Relaxed);
    AT.store(packed(Stage::Preparing, now_us), Relaxed);
}

/// It is ready after `prepared_us` of work and goes to the driver at `now_us`.
pub(crate) fn sends(prepared_us: u64, now_us: u64) {
    LONGEST_US[Stage::Preparing as usize].fetch_max(prepared_us, Relaxed);
    AT.store(packed(Stage::Sending, now_us), Relaxed);
}

/// The driver has it, `took_us` after [`sends`].
pub(crate) fn sent(took_us: u64) {
    LONGEST_US[Stage::Sending as usize].fetch_max(took_us, Relaxed);
    AT.store(0, Relaxed);
}

/// Since the last call, by [`Stage`], in microseconds; once a present.
pub(crate) fn take_stages() -> [u64; STAGES] {
    std::array::from_fn(|i| LONGEST_US[i].swap(0, Relaxed))
}

/// How everything stood while the card did not finish a frame.
#[derive(Clone, Debug, Default)]
struct Look {
    at_us: u64,
    text: String,
}

#[derive(Debug, Default)]
struct Held {
    /// Taken in the frame that is still on the card.
    look: Option<Look>,
    said_us: Option<u64>,
    lines: u32,
    /// Held frames with no line of their own since the last line.
    more: u32,
}

impl Held {
    const fn new() -> Held {
        Held { look: None, said_us: None, lines: 0, more: 0 }
    }

    /// Whether a thread that waits for something sent at `since_us` should look:
    /// a look from before that says nothing of it, one since then is enough.
    fn wants(&self, since_us: u64) -> bool {
        self.lines < MOST_LINES && self.look.as_ref().is_none_or(|look| look.at_us < since_us)
    }

    /// The card finished a frame at `now_us`, `took_us` after it had all of it.
    /// Returns the line that is due; `then` says how everything stands now.
    fn landed(&mut self, now_us: u64, took_us: u64, then: impl FnOnce() -> String) -> Option<String> {
        let look = self.look.take();
        if took_us < HELD.as_micros() as u64 {
            return None;
        }
        if self.lines >= MOST_LINES || self.said_us.is_some_and(|said| now_us.saturating_sub(said) < EVERY_US) {
            self.more = self.more.saturating_add(1);
            return None;
        }
        self.said_us = Some(now_us);
        self.lines += 1;
        // (One left by a submission of an earlier frame says nothing of this one.)
        let from_us = now_us.saturating_sub(took_us);
        let look = look.filter(|look| look.at_us >= from_us);
        Some(text(took_us, std::mem::take(&mut self.more), look.as_ref().map(|l| (l.at_us - from_us, &*l.text)), &then()))
    }
}

/// `look`: how long the card had the frame then, and how everything stood.
fn text(took_us: u64, more: u32, look: Option<(u64, &str)>, then: &str) -> String {
    let ms = |us: u64| us as f64 / 1e3;
    let mut out = format!("the card held a frame: done {:.1} ms after the card had all of it", ms(took_us));
    if more != 0 {
        out += &format!(" ({more} more such since the last line)");
    }
    match look {
        Some((after_us, look)) => out += &format!("; {:.0} ms after it had it: {look}", ms(after_us)),
        // (Many short submissions, or the thread that sees the end came late itself.)
        None => out += "; no thread looked while it was held (no one submission stood so long, or its end was seen late)",
    }
    out + "; when it was done: " + then
}

static HELD_NOW: Mutex<Held> = Mutex::new(Held::new());

fn held_now() -> std::sync::MutexGuard<'static, Held> {
    HELD_NOW.lock().unwrap_or_else(|e| e.into_inner())
}

fn memory_text(used_and_budget: Option<(u64, u64)>) -> String {
    match used_and_budget {
        Some((used, budget)) => format!("card memory {} of {} MB", used >> 20, budget >> 20),
        None => "card memory not known".into(),
    }
}

/// Numbers of ours only; waits for no lock and asks the system nothing (a call
/// into it could stand where the card does): the memory is the last sample.
fn everything(with_flights: bool) -> String {
    let mut out = match crate::host::stand_look() {
        Some(look) => format!("{} ({})", look.numbers(), look.verdict()),
        None => "no host queues".into(),
    };
    // (Streamline's; ours, if there is one, is among the queues above.)
    if let Some((sent, finished)) = crate::slfg::present_stand() {
        out += &format!("; the present queue of frame generation sent {sent} finished {finished}");
    }
    if with_flights {
        out += "; ";
        out += &crate::host::stand_flights();
    }
    out += &match unpacked(AT.load(Relaxed), crate::host::now_us()) {
        Some((stage, us)) => format!("; our submitting thread: {stage} for {:.1} ms", us as f64 / 1e3),
        None => "; no submission of ours under way".into(),
    };
    out + "; " + &memory_text(crate::cardmem::last_used_and_budget())
}

/// A thread that waits for the card has waited [`HELD`] for what was sent at
/// `since_us` (`crate::host::now_us`): looks once, for the line of [`landed`].
#[cold]
#[inline(never)]
pub(crate) fn still_out(since_us: u64) {
    // Two threads can wait for one frame: one look is enough.
    if !held_now().wants(since_us) {
        return;
    }
    let at_us = crate::host::now_us();
    let text = everything(true);
    held_now().look = Some(Look { at_us, text });
}

/// The card is done with a frame, `took_us` after it had all of it.
#[inline]
pub(crate) fn landed(took_us: u64) {
    if took_us >= HELD.as_micros() as u64 {
        landed_late(took_us);
    }
}

#[cold]
#[inline(never)]
fn landed_late(took_us: u64) {
    let line = held_now().landed(crate::host::now_us(), took_us, || everything(false));
    if let Some(line) = line {
        tracing::warn!("{line}");
    }
}

/// Frames whose end nobody else sees. With frame generation the title's present
/// is not among those `crate::host` follows, and without the tick's hold (off
/// unless asked for) `crate::reflex::hold` waits for no frame. Of each its last
/// submission, and when all of it was sent.
struct Unwatched(VecDeque<(u64, u64)>);

/// More frames than are ever on their way.
const UNWATCHED_MOST: usize = 16;

impl Unwatched {
    fn sent(&mut self, submission: u64, now_us: u64) {
        if self.0.len() >= UNWATCHED_MOST {
            self.0.pop_front();
        }
        self.0.push_back((submission, now_us));
    }

    /// Submissions up to `last` are done: the longest a frame among them took.
    fn landed(&mut self, last: u64, now_us: u64) -> u64 {
        let mut longest = 0;
        while let Some(&(submission, sent_us)) = self.0.front() {
            if submission > last {
                break;
            }
            self.0.pop_front();
            longest = longest.max(now_us.saturating_sub(sent_us));
        }
        longest
    }
}

static UNWATCHED: Mutex<Unwatched> = Mutex::new(Unwatched(VecDeque::new()));

/// All of a frame has gone to the card and nothing else will see its end.
/// `started`, `finished`: the submissions so far; with none on its way there is
/// nothing to wait for.
pub(crate) fn frame_sent(started: u64, finished: u64) {
    if started > finished {
        UNWATCHED.lock().unwrap_or_else(|e| e.into_inner()).sent(started, crate::host::now_us());
    }
}

/// The relay has landed the submissions up to `last`.
pub(crate) fn submissions_landed(last: u64) {
    let took_us = {
        let mut frames = UNWATCHED.lock().unwrap_or_else(|e| e.into_inner());
        if frames.0.is_empty() {
            return;
        }
        frames.landed(last, crate::host::now_us())
    };
    landed(took_us);
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000;

    fn looked(at_us: u64) -> Option<Look> {
        Some(Look { at_us, text: "copy sent 9 finished 8".into() })
    }

    #[test]
    fn a_held_frame_is_told_with_the_look_taken_while_it_was_held() {
        let mut held = Held { look: looked(1_150 * MS), ..Held::new() };
        let line = held.landed(1_526 * MS, 526 * MS, || "copy sent 9 finished 9".into()).unwrap();
        assert_eq!(
            line,
            "the card held a frame: done 526.0 ms after the card had all of it; 150 ms after it had it: copy sent 9 \
             finished 8; when it was done: copy sent 9 finished 9"
        );
        assert!(held.look.is_none());
    }

    #[test]
    fn a_usual_frame_says_nothing_and_drops_the_look() {
        let mut held = Held { look: looked(10 * MS), ..Held::new() };
        assert_eq!(held.landed(200 * MS, 149 * MS, || unreachable!("nothing to tell")), None);
        assert!(held.look.is_none() && held.more == 0);
    }

    #[test]
    fn one_line_in_five_seconds_and_the_others_are_counted() {
        let mut held = Held::new();
        assert!(held.landed(1_000 * MS, 200 * MS, String::new).is_some());
        for at in [1_300, 1_600, 5_999] {
            assert_eq!(held.landed(at * MS, 200 * MS, || unreachable!("not due")), None);
        }
        let line = held.landed(6_000 * MS, 200 * MS, String::new).unwrap();
        assert!(line.contains(" (3 more such since the last line); no thread looked while it was held ("), "{line}");
        held.lines = MOST_LINES;
        assert_eq!(held.landed(60_000 * MS, 200 * MS, || unreachable!("told enough")), None);
    }

    /// The relay waits for submissions of every frame: what it saw before this
    /// one went to the card is not this one's.
    #[test]
    fn a_look_from_before_the_frame_is_not_told() {
        let mut held = Held { look: looked(500 * MS), ..Held::new() };
        let line = held.landed(1_000 * MS, 200 * MS, String::new).unwrap();
        assert!(line.contains("; no thread looked while it was held ("), "{line}");
    }

    /// The relay looked at a submission; the frame sent 10 ms later needs a look
    /// of its own. One that lies in the frame is enough for both threads.
    #[test]
    fn a_look_from_before_the_frame_does_not_keep_it_from_its_own() {
        let mut held = Held::new();
        assert!(held.wants(0));
        held.look = looked(150 * MS);
        assert!(held.wants(160 * MS));
        assert!(!held.wants(150 * MS) && !held.wants(100 * MS));
        held.lines = MOST_LINES;
        assert!(!held.wants(160 * MS), "nothing will be told any more");
    }

    /// Frame generation without the hold: the frame's end is the relay's to see.
    #[test]
    fn a_frame_nobody_waits_for_ends_with_its_last_submission() {
        let mut frames = Unwatched(VecDeque::new());
        frames.sent(7, 100 * MS);
        frames.sent(12, 130 * MS);
        assert_eq!(frames.landed(6, 200 * MS), 0);
        assert_eq!(frames.landed(9, 400 * MS), 300 * MS);
        assert_eq!(frames.landed(20, 626 * MS), 496 * MS);
        assert_eq!(frames.landed(30, 9_000 * MS), 0);
        for i in 0..40 {
            frames.sent(i, i);
        }
        assert_eq!(frames.0.len(), UNWATCHED_MOST);
    }

    #[test]
    fn a_stage_is_packed_with_its_time() {
        assert_eq!(unpacked(0, 7), None);
        assert_eq!(unpacked(packed(Stage::Sending, 5_000), 145_000), Some((STAGE_NAMES[2], 140_000)));
        assert_eq!(unpacked(packed(Stage::Preparing, 9_000), 8_000), Some((STAGE_NAMES[1], 0)));
    }

    #[test]
    fn the_memory_is_told_in_megabytes() {
        assert_eq!(memory_text(Some((9_155 << 20, 10_203 << 20))), "card memory 9155 of 10203 MB");
        assert_eq!(memory_text(None), "card memory not known");
    }
}
