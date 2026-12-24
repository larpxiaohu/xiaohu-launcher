//! Pipelines the host refused for want of memory, and when they are made
//! again.
//!
//! The PC or the card is out of memory for a moment, a pipeline a draw asked
//! for is refused through every short wait (`super::super::host`), and "none"
//! is kept as the answer: what is drawn with it was missing until the game was
//! started again. Such a pipeline is remembered here instead. The pipelines'
//! progress thread looks at the list ([`tick`]) and hands a few at a time to
//! the ordinary workers ([`super::try_again`]), after a pause that grows
//! ([`PAUSES_S`]) and only while there is memory again ([`has_room`]). Once
//! one is made, draws find it where they find every other.
//!
//! Only a refusal for memory counts. A pipeline the driver calls invalid,
//! one whose shader does not translate and one left out on purpose stay out.
//!
//! One made ahead that nothing asked for is not remembered: it goes back to
//! those not queued, and its first draw makes it (`Pending::make_with`).

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use super::Pending;

/// The pauses, in seconds, before each new try of one pipeline. After the
/// last of them it is given up: about 25 minutes of a PC that has room by
/// its own figures and still refuses.
const PAUSES_S: [u64; 10] = [5, 10, 20, 40, 80, 160, 300, 300, 300, 300];

/// Handed to the workers at once, at most.
const AT_ONCE: usize = 2;

/// Memory Windows can still give this process, at least, for a try: what the
/// workers ask for before they compile side by side
/// (`super::pace_worker_compile`).
const ROOM: u64 = 1536 << 20;

/// How many refusals and how many returns are each said in a line of their
/// own; past it, every power of two.
const SAID: u64 = 32;

/// How a new try ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Made,
    /// Refused for want of memory again.
    NoMemory,
    /// Refused for another reason, or its making did not come to an end.
    Cannot,
}

/// What becomes of a pipeline after a try.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Then {
    /// Not one of the list.
    Unknown,
    Back { tries: u32, missing: Duration },
    Waits { tries: u32, pause: Duration },
    GivenUp { tries: u32 },
}

#[derive(Clone, Copy)]
struct Counts {
    refused: u64,
    back: u64,
    given_up: u64,
    tries: u64,
}

struct Refused<T> {
    id: usize,
    what: T,
    tries: u32,
    since: Instant,
    due: Instant,
    /// With the workers now.
    under_way: bool,
}

/// The refused pipelines (`T`; numbers in the tests) and the rules for them.
struct List<T> {
    left: Vec<Refused<T>>,
    /// Nothing is tried before it: one was refused again a moment ago.
    quiet_until: Option<Instant>,
    counts: Counts,
}

impl<T: Clone> List<T> {
    const fn new() -> Self {
        List {
            left: Vec::new(),
            quiet_until: None,
            counts: Counts { refused: 0, back: 0, given_up: 0, tries: 0 },
        }
    }

    /// Remembers one refused at `now`; false if it is on the list already.
    fn add(&mut self, id: usize, what: T, now: Instant) -> bool {
        if self.left.iter().any(|r| r.id == id) {
            return false;
        }
        self.counts.refused += 1;
        self.left.push(Refused {
            id,
            what,
            tries: 0,
            since: now,
            due: now + Duration::from_secs(PAUSES_S[0]),
            under_way: false,
        });
        true
    }

    /// The ones to try at `now`, longest due first: those whose pause is
    /// over, [`AT_ONCE`] under way at most, none without `room` (asked only
    /// when one is due; waiting for it costs no try).
    fn due(&mut self, now: Instant, room: impl FnOnce() -> bool) -> Vec<T> {
        let under_way = self.left.iter().filter(|r| r.under_way).count();
        if under_way >= AT_ONCE || self.quiet_until.is_some_and(|until| now < until) {
            return Vec::new();
        }
        let mut due: Vec<usize> = (0..self.left.len())
            .filter(|&i| !self.left[i].under_way && self.left[i].due <= now)
            .collect();
        if due.is_empty() || !room() {
            return Vec::new();
        }
        due.sort_by_key(|&i| self.left[i].due);
        due.truncate(AT_ONCE - under_way);
        self.counts.tries += due.len() as u64;
        due.into_iter()
            .map(|i| {
                let r = &mut self.left[i];
                r.under_way = true;
                r.tries += 1;
                r.what.clone()
            })
            .collect()
    }

    /// One [`Self::due`] gave could not be handed over: that was no try.
    fn not_started(&mut self, id: usize, now: Instant) {
        if let Some(r) = self.left.iter_mut().find(|r| r.id == id && r.under_way) {
            r.under_way = false;
            r.tries -= 1;
            r.due = now + Duration::from_secs(PAUSES_S[0]);
            self.counts.tries -= 1;
        }
    }

    fn over(&mut self, id: usize, outcome: Outcome, now: Instant) -> Then {
        let Some(at) = self.left.iter().position(|r| r.id == id) else {
            return Then::Unknown;
        };
        let tries = self.left[at].tries;
        match outcome {
            Outcome::Made => {
                let r = self.left.swap_remove(at);
                self.counts.back += 1;
                Then::Back { tries, missing: now.saturating_duration_since(r.since) }
            }
            Outcome::NoMemory => {
                // The memory is still short, whatever the figures say.
                self.quiet_until = Some(now + Duration::from_secs(PAUSES_S[0]));
                let Some(&pause) = PAUSES_S.get(tries as usize) else {
                    self.left.swap_remove(at);
                    self.counts.given_up += 1;
                    return Then::GivenUp { tries };
                };
                let pause = Duration::from_secs(pause);
                let r = &mut self.left[at];
                r.under_way = false;
                r.due = now + pause;
                Then::Waits { tries, pause }
            }
            Outcome::Cannot => {
                self.left.swap_remove(at);
                self.counts.given_up += 1;
                Then::GivenUp { tries }
            }
        }
    }
}

static LIST: Mutex<List<Arc<Pending>>> = Mutex::new(List::new());
/// How many are on the list, so that [`tick`] costs one load while there are
/// none.
static LEFT: AtomicUsize = AtomicUsize::new(0);
/// Those refused with nothing asking for them, left to their first draw.
static TO_FIRST_DRAW: AtomicU64 = AtomicU64::new(0);
/// The run ends: nothing is handed to the workers any more.
static ENDED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The host refused a creation for want of memory in the making of a
    /// pipeline that goes on on this thread.
    static SHORT: Cell<bool> = const { Cell::new(false) };
    /// This thread makes a refused pipeline again.
    static TRYING: Cell<bool> = const { Cell::new(false) };
}

fn list() -> MutexGuard<'static, List<Arc<Pending>>> {
    LIST.lock().unwrap_or_else(|e| e.into_inner())
}

fn id_of(p: &Pending) -> usize {
    std::ptr::from_ref(p) as usize
}

/// Whether a refusal with `code` is for want of memory: `E_OUTOFMEMORY`, or
/// Windows' "not enough memory" and "the paging file is too small" as a
/// result code.
fn is_short_of_memory(code: i32) -> bool {
    matches!(code as u32, 0x8007_000E | 0x8007_0008 | 0x8007_05AF)
}

/// The host refused a creation with `error`, after every short wait.
pub(in crate::pipeline) fn note(error: &windows::core::Error) {
    if is_short_of_memory(error.code().0) {
        SHORT.set(true);
    }
}

/// The making of a pipeline begins on this thread.
pub(super) fn forget() {
    SHORT.set(false);
}

/// Whether the pipeline this thread did not get is one to make later. True if
/// any creation of it was refused for memory: another form of it that the
/// driver called invalid (its program's own translation in place of a
/// replacement) says nothing about the one that found no memory.
pub(super) fn memory_was_short() -> bool {
    SHORT.get() && crate::perf_flags::pipeline_later()
}

/// Whether this thread makes a refused pipeline again.
pub(super) fn trying() -> bool {
    TRYING.get()
}

/// Whether there is memory for a try: `commit`, what Windows can still give
/// this process, and `card`, the card's use and budget. What is not known,
/// or a budget of 0, stands in no try's way.
fn has_room(commit: Option<u64>, card: Option<(u64, u64)>) -> bool {
    commit.is_none_or(|free| free >= ROOM)
        && card.is_none_or(|(used, budget)| budget == 0 || used <= budget)
}

fn room() -> bool {
    has_room(
        super::host_memory_status().map(|(_, _, commit)| commit),
        crate::cardmem::last_used_and_budget(),
    )
}

fn said(n: u64) -> bool {
    n <= SAID || n.is_power_of_two()
}

/// `p` has "none" as its answer because memory was short, and something asked
/// for it.
pub(super) fn remember(p: &Arc<Pending>) {
    let (new, n, left) = {
        let mut list = list();
        let new = list.add(id_of(p), Arc::clone(p), Instant::now());
        LEFT.store(list.left.len(), Relaxed);
        (new, list.counts.refused, list.left.len())
    };
    if new && said(n) {
        tracing::warn!(
            n,
            left,
            pipeline = %p.key(),
            shaders = %p.named(),
            again_in_s = PAUSES_S[0],
            "pipeline: refused for want of memory, what it draws is missing until it is made later \
             (XIAOHU_PIPELINE_LATER)"
        );
    }
}

/// `p` was refused for want of memory with nothing asking for it, and waits
/// for its first draw.
pub(super) fn note_left_to_first_draw(p: &Pending) {
    let n = TO_FIRST_DRAW.fetch_add(1, Relaxed) + 1;
    if said(n) {
        tracing::warn!(
            n,
            pipeline = %p.key(),
            shaders = %p.named(),
            "pipeline: refused for want of memory before anything was drawn with it, its first draw makes it \
             (XIAOHU_PIPELINE_LATER)"
        );
    }
}

/// Hands the workers what is due. On the pipelines' progress thread, some
/// times a second, outside the menu's hold and the world's phases.
pub(super) fn tick() {
    if LEFT.load(Relaxed) == 0 || ENDED.load(Relaxed) {
        return;
    }
    let now = Instant::now();
    let due = list().due(now, room);
    for p in &due {
        if !super::try_again(p) {
            list().not_started(id_of(p), now);
        }
    }
}

/// A new try of `p` is over. Nothing happens if `p` is not on the list.
pub(super) fn over(p: &Pending, outcome: Outcome) {
    let (then, counts, left) = {
        let mut list = list();
        let then = list.over(id_of(p), outcome, Instant::now());
        LEFT.store(list.left.len(), Relaxed);
        (then, list.counts, list.left.len())
    };
    match then {
        Then::Unknown => {}
        Then::Back { tries, missing } => {
            if said(counts.back) {
                tracing::info!(
                    n = counts.back,
                    left,
                    tries,
                    missing_s = missing.as_secs(),
                    pipeline = %p.key(),
                    shaders = %p.named(),
                    "pipeline: made after all, memory was short when it was refused"
                );
            }
        }
        Then::Waits { tries, pause } => {
            tracing::debug!(
                tries,
                again_in_s = pause.as_secs(),
                pipeline = %p.key(),
                "pipeline: refused for want of memory again"
            );
        }
        Then::GivenUp { tries } => {
            if said(counts.given_up) {
                tracing::warn!(
                    n = counts.given_up,
                    left,
                    tries,
                    still_no_memory = outcome == Outcome::NoMemory,
                    pipeline = %p.key(),
                    shaders = %p.named(),
                    "pipeline: refused for want of memory and given up, what it draws stays missing in this run"
                );
            }
        }
    }
}

/// A try on this thread. However it ends (a panic too), the list hears of it.
pub(super) struct Trying<'a> {
    p: &'a Pending,
    pub(super) outcome: Outcome,
}

impl<'a> Trying<'a> {
    pub(super) fn begin(p: &'a Pending) -> Self {
        TRYING.set(true);
        Trying { p, outcome: Outcome::Cannot }
    }
}

impl Drop for Trying<'_> {
    fn drop(&mut self) {
        TRYING.set(false);
        over(self.p, self.outcome);
    }
}

/// At the end of a run: no more tries, and the counts if there were any.
pub(super) fn end() {
    ENDED.store(true, Relaxed);
    let (counts, left) = {
        let list = list();
        (list.counts, list.left.len())
    };
    let to_first_draw = TO_FIRST_DRAW.load(Relaxed);
    if counts.refused == 0 && to_first_draw == 0 {
        return;
    }
    tracing::info!(
        refused = counts.refused,
        made_later = counts.back,
        given_up = counts.given_up,
        still_missing = left,
        tries = counts.tries,
        left_to_first_draw = to_first_draw,
        "pipelines: refused for want of memory in this run"
    );
}

/// `XIAOHU_TEST_REFUSE_PIPELINES`: how many are refused of those something
/// asked for, and of those made ahead (none if not given).
fn parse_test(value: &str) -> Option<[u64; 2]> {
    let mut parts = value.split(',').map(|n| n.trim().parse::<u64>().ok());
    let asked = parts.next()??;
    let ahead = match parts.next() {
        None => 0,
        Some(n) => n?,
    };
    (parts.next().is_none() && asked.max(ahead) > 0).then_some([asked, ahead])
}

/// Whether the test switch refuses this making, as a host out of memory does.
/// A new try is never refused by it.
pub(super) fn test_refuses(asked: bool) -> bool {
    static NUMBERS: OnceLock<Option<[AtomicU64; 2]>> = OnceLock::new();
    let numbers = NUMBERS.get_or_init(|| {
        let numbers = parse_test(&std::env::var("XIAOHU_TEST_REFUSE_PIPELINES").ok()?)?;
        tracing::warn!(
            asked_for = numbers[0],
            made_ahead = numbers[1],
            "test: this many pipelines are refused as if memory were short (XIAOHU_TEST_REFUSE_PIPELINES)"
        );
        Some(numbers.map(AtomicU64::new))
    });
    let Some(numbers) = numbers else {
        return false;
    };
    let refuses = !trying()
        && numbers[usize::from(!asked)]
            .fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1))
            .is_ok();
    if refuses {
        SHORT.set(true);
    }
    refuses
}

#[cfg(test)]
pub(super) fn is_remembered(p: &Pending) -> bool {
    list().left.iter().any(|r| r.id == id_of(p))
}

#[cfg(test)]
pub(super) fn set_short() {
    SHORT.set(true);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn only_want_of_memory_is_tried_again() {
        use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_OUTOFMEMORY};
        assert!(is_short_of_memory(E_OUTOFMEMORY.0));
        assert!(is_short_of_memory(0x8007_0008_u32 as i32) && is_short_of_memory(0x8007_05AF_u32 as i32));
        assert!(!is_short_of_memory(E_INVALIDARG.0) && !is_short_of_memory(E_FAIL.0));
        assert!(!is_short_of_memory(0x887A_0005_u32 as i32), "a lost card");
        forget();
        note(&E_INVALIDARG.into());
        assert!(!SHORT.get());
        note(&E_OUTOFMEMORY.into());
        note(&E_INVALIDARG.into());
        assert!(SHORT.get(), "one form of it found no memory");
        forget();
        assert!(!SHORT.get());
    }

    #[test]
    fn a_try_needs_room_in_the_pc_and_on_the_card() {
        assert!(has_room(None, None), "nothing known stands in no way");
        assert!(has_room(Some(ROOM), Some((5, 5))));
        assert!(!has_room(Some(ROOM - 1), Some((5, 5))));
        assert!(!has_room(Some(ROOM), Some((6, 5))));
        assert!(has_room(Some(ROOM), Some((6, 0))), "no budget reported");
    }

    #[test]
    fn the_pause_grows_and_the_tries_end() {
        let mut list = List::new();
        let mut now = Instant::now();
        assert!(list.add(1, 1, now));
        assert!(!list.add(1, 1, now), "on the list once");
        for (i, &pause) in PAUSES_S.iter().enumerate() {
            assert!(i == 0 || pause >= PAUSES_S[i - 1], "never shorter");
            assert!(list.due(now + s(pause - 1), || true).is_empty(), "try {i} waits");
            now += s(pause);
            assert_eq!(list.due(now, || true), [1], "try {i}");
            assert!(list.due(now + s(9999), || true).is_empty(), "not twice at once");
            let then = list.over(1, Outcome::NoMemory, now);
            let tries = i as u32 + 1;
            match PAUSES_S.get(i + 1) {
                Some(&next) => assert_eq!(then, Then::Waits { tries, pause: s(next) }),
                None => assert_eq!(then, Then::GivenUp { tries }),
            }
        }
        assert!(list.left.is_empty());
        assert_eq!((list.counts.refused, list.counts.back, list.counts.given_up), (1, 0, 1));
        assert_eq!(list.counts.tries, PAUSES_S.len() as u64);
    }

    #[test]
    fn a_few_at_a_time_and_none_without_room() {
        let mut list = List::new();
        let start = Instant::now();
        for id in 0..5 {
            list.add(id, id, start + s(id as u64));
        }
        let now = start + s(60);
        assert!(list.due(start, || panic!("nothing is due: the memory is not read")).is_empty());
        assert!(list.due(now, || false).is_empty());
        assert!(list.left.iter().all(|r| r.tries == 0), "waiting for room costs no try");
        assert_eq!(list.due(now, || true), [0, 1], "the longest due first");
        assert!(list.due(now, || true).is_empty(), "two are under way");
        assert_eq!(list.over(0, Outcome::Made, now), Then::Back { tries: 1, missing: s(60) });
        assert_eq!(list.due(now, || true), [2], "one place is free");
        // One is refused again: the others wait a little too.
        assert!(matches!(list.over(1, Outcome::NoMemory, now), Then::Waits { tries: 1, .. }));
        assert!(list.due(now + s(PAUSES_S[0] - 1), || true).is_empty());
        assert_eq!(list.due(now + s(PAUSES_S[0]), || true), [3]);
    }

    #[test]
    fn one_that_is_invalid_after_all_is_given_up_at_once() {
        let mut list = List::new();
        let now = Instant::now();
        list.add(7, 7, now);
        assert_eq!(list.due(now + s(5), || true), [7]);
        assert_eq!(list.over(7, Outcome::Cannot, now + s(5)), Then::GivenUp { tries: 1 });
        assert_eq!(list.over(7, Outcome::Made, now + s(5)), Then::Unknown);
        assert!(list.due(now + s(9999), || true).is_empty());
    }

    #[test]
    fn one_that_could_not_be_handed_over_keeps_its_tries() {
        let mut list = List::new();
        let now = Instant::now();
        list.add(7, 7, now);
        assert_eq!(list.due(now + s(5), || true), [7]);
        list.not_started(7, now + s(5));
        assert_eq!((list.left[0].tries, list.counts.tries), (0, 0));
        assert_eq!(list.due(now + s(10), || true), [7]);
    }

    #[test]
    fn the_test_switch_takes_one_or_two_numbers() {
        assert_eq!(parse_test("40"), Some([40, 0]));
        assert_eq!(parse_test(" 40 , 20 "), Some([40, 20]));
        assert_eq!(parse_test("0,20"), Some([0, 20]));
        for bad in ["", "0", "0,0", "x", "4,x", "4,", "1,2,3", "-1"] {
            assert_eq!(parse_test(bad), None, "{bad:?}");
        }
    }
}
