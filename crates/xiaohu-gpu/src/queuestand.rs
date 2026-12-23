//! Which queue of ours stands, and what it stands at, when no frame comes.
//!
//! The card runs each host queue in order and a queue may be told to wait for
//! another's fence. When everything stops, the finished fence values alone do
//! not tell a queue that waits from one whose work the card does not finish:
//! one run (3.4.2) died after 30 s of that, and its log could not say which.
//! So each wait put on a queue is noted here as it is put there (a counter and
//! two stores, about eight a frame), and the stall watcher (`crate::stall`)
//! asks, 3 s into a stand, what the oldest unfinished value of each queue is
//! behind ([`Look::verdict`]).
//!
//! In the code as it is no two queues can wait for each other: every wait is
//! for a value whose signal was on its queue before (or, frame generation's
//! list, committed by a thread that waits for nothing more), so what stands at
//! the end of the chain is work the card or Windows does not finish. The
//! report says so if that ever stops being true.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

/// Places: the host queues as `crate::queues` numbers them, then these.
pub(crate) const COPY: usize = 2;
/// The queue the swap chain presents from (`crate::presentq`), if it is one
/// of its own; only ever waited for.
pub(crate) const PRESENT: usize = 3;
pub(crate) const PLACES: usize = 4;

fn name(place: usize) -> &'static str {
    match place {
        COPY => "copy",
        PRESENT => "present",
        host => crate::queues::name(host),
    }
}

/// Waits kept per queue: several frames of them.
const KEPT: usize = 64;

/// The waits last put on one queue: the first of its fence values that is
/// behind the wait, and what it waits for (the place in the top two bits).
struct Notes {
    next: AtomicUsize,
    kept: [(AtomicU64, AtomicU64); KEPT],
}

const PLACE_SHIFT: u32 = 62;

impl Notes {
    const fn new() -> Self {
        Self { next: AtomicUsize::new(0), kept: [const { (AtomicU64::new(0), AtomicU64::new(0)) }; KEPT] }
    }

    fn note(&self, first: u64, on: usize, value: u64) {
        let (at, what) = &self.kept[self.next.fetch_add(1, Relaxed) % KEPT];
        what.store((on as u64) << PLACE_SHIFT | value & ((1 << PLACE_SHIFT) - 1), Relaxed);
        at.store(first, Relaxed);
    }

    /// The wait the queue's value `next` is right behind and that is not met
    /// with `finished`, if any: (the place waited for, the value).
    fn open(&self, next: u64, finished: &[u64; PLACES]) -> Option<(usize, u64)> {
        self.kept
            .iter()
            .filter(|(at, _)| at.load(Relaxed) == next)
            .map(|(_, what)| {
                let what = what.load(Relaxed);
                ((what >> PLACE_SHIFT) as usize, what & ((1 << PLACE_SHIFT) - 1))
            })
            .find(|&(on, value)| value > finished[on])
    }
}

/// By waiting queue; the present queue's own waits are not noted.
static NOTES: [Notes; PRESENT] = [const { Notes::new() }; PRESENT];

/// `queue`, whose last value sent is `sent`, was told to wait until `on`'s
/// fence reaches `value`.
#[inline]
pub(crate) fn waits(queue: usize, sent: u64, on: usize, value: u64) {
    NOTES[queue].note(sent + 1, on, value);
}

/// The queues' fences at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Look {
    /// The last value counted for each host queue under the submission lock
    /// (`None`: a thread held the lock).
    pub(crate) promised: Option<[u64; 2]>,
    /// The last value signalled on each queue.
    pub(crate) sent: [u64; PLACES],
    /// The value each fence has.
    pub(crate) finished: [u64; PLACES],
    /// The wait each queue's oldest unfinished value is behind.
    pub(crate) open: [Option<(usize, u64)>; PLACES],
}

impl Look {
    pub(crate) fn new(promised: Option<[u64; 2]>, sent: [u64; PLACES], finished: [u64; PLACES]) -> Self {
        let mut look = Self { promised, sent, finished, open: [None; PLACES] };
        for (queue, notes) in NOTES.iter().enumerate() {
            look.open[queue] = look.unfinished(queue).then(|| notes.open(finished[queue] + 1, &finished)).flatten();
        }
        look
    }

    fn unfinished(&self, place: usize) -> bool {
        self.finished[place] < self.sent[place]
    }

    /// The host device is gone: its fences read their highest value.
    fn removed(&self) -> bool {
        self.finished.contains(&u64::MAX)
    }

    /// Whether anything sent to the card is not finished.
    pub(crate) fn card_busy(&self) -> bool {
        !self.removed() && (0..PLACES).any(|q| self.unfinished(q))
    }

    pub(crate) fn numbers(&self) -> String {
        use std::fmt::Write;
        let mut s = String::new();
        for q in 0..PLACES {
            if self.sent[q] == 0 {
                continue;
            }
            let _ = write!(s, "{}{}", if s.is_empty() { "" } else { "; " }, name(q));
            if let Some(promised) = self.promised.and_then(|p| p.get(q).copied()) {
                let _ = write!(s, " promised {promised}");
            }
            let _ = write!(s, " sent {} finished {}", self.sent[q], self.finished[q]);
            if let Some((on, value)) = self.open[q] {
                let _ = write!(s, " (stands at a wait for {} {value})", name(on));
            }
        }
        if self.promised.is_none() {
            s.push_str("; the submission lock is held");
        }
        s
    }

    /// What everything stands at, following the waits from the first host
    /// queue with unfinished work.
    pub(crate) fn verdict(&self) -> String {
        if self.removed() {
            return "the host device is gone".into();
        }
        if let Some(promised) = self.promised
            && let Some(q) = (0..2).find(|&q| promised[q] > self.sent[q])
        {
            return format!(
                "the {} queue's value {} was promised and never signalled: a fault of ours",
                name(q),
                promised[q]
            );
        }
        let Some(mut at) = (0..PLACES).find(|&q| self.unfinished(q)) else {
            return "the card has finished all it was sent: the title, or a thread of ours, stands".into();
        };
        let mut path = String::new();
        let mut seen = [false; PLACES];
        loop {
            if seen[at] {
                return format!("{path}{}: the queues wait for each other, a fault of ours", name(at));
            }
            seen[at] = true;
            let Some((on, value)) = self.open[at] else {
                return format!(
                    "{path}{} queue: no wait is open, so the card (or Windows) does not finish what is behind value {}",
                    name(at),
                    self.finished[at]
                );
            };
            if value > self.sent[on] {
                return format!(
                    "{path}{} waits for {} {value}, which was never signalled: a fault of ours",
                    name(at),
                    name(on)
                );
            }
            path.push_str(&format!("{} waits for {} {value}; ", name(at), name(on)));
            at = on;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queues::{COMPUTE, GRAPHICS};

    fn look(sent: [u64; PLACES], finished: [u64; PLACES], open: &[(usize, usize, u64)]) -> Look {
        let mut look = Look { promised: Some([sent[0], sent[1]]), sent, finished, open: [None; PLACES] };
        for &(queue, on, value) in open {
            look.open[queue] = Some((on, value));
        }
        look
    }

    /// A wait counts for the queue's next value only while it is not met, and
    /// a later value's wait does not explain an earlier one.
    #[test]
    fn a_wait_is_open_for_the_next_value_until_it_is_met() {
        let notes = Notes::new();
        notes.note(10, COPY, 70);
        notes.note(11, COPY, 71);
        assert_eq!(notes.open(10, &[9, 0, 69, 0]), Some((COPY, 70)));
        assert_eq!(notes.open(10, &[9, 0, 70, 0]), None);
        assert_eq!(notes.open(11, &[10, 0, 70, 0]), Some((COPY, 71)));
        assert_eq!(notes.open(12, &[11, 0, 70, 0]), None);
    }

    /// Two waits ahead of one value: the one that is not met is the answer.
    #[test]
    fn of_two_waits_ahead_of_a_value_the_open_one_is_named() {
        let notes = Notes::new();
        notes.note(10, COPY, 70);
        notes.note(10, COMPUTE, 5);
        assert_eq!(notes.open(10, &[9, 4, 70, 0]), Some((COMPUTE, 5)));
        assert_eq!(notes.open(10, &[9, 5, 69, 0]), Some((COPY, 70)));
    }

    #[test]
    fn old_notes_make_room_for_new_ones() {
        let notes = Notes::new();
        for i in 1..=(KEPT as u64 + 1) {
            notes.note(i, COPY, i);
        }
        let none = [0; PLACES];
        assert_eq!(notes.open(1, &none), None);
        assert_eq!(notes.open(2, &none), Some((COPY, 2)));
        assert_eq!(notes.open(KEPT as u64 + 1, &none), Some((COPY, KEPT as u64 + 1)));
    }

    /// The run of 20 Dec as its log had it, with the copy queue done.
    #[test]
    fn a_queue_at_no_wait_is_the_cards() {
        let v = look([190_825, 0, 900, 0], [190_817, 0, 900, 0], &[]).verdict();
        assert!(v.starts_with("graphics queue: no wait is open"), "{v}");
        assert!(v.ends_with("190817"), "{v}");
    }

    #[test]
    fn the_chain_of_waits_ends_at_the_queue_that_stands() {
        let v = look([20, 0, 90, 0], [10, 0, 80, 0], &[(GRAPHICS, COPY, 81)]).verdict();
        assert!(v.starts_with("graphics waits for copy 81; copy queue: no wait is open"), "{v}");
    }

    #[test]
    fn queues_that_wait_for_each_other_are_named() {
        let v = look([20, 0, 90, 0], [10, 0, 80, 0], &[(GRAPHICS, COPY, 81), (COPY, GRAPHICS, 11)]).verdict();
        assert!(v.contains("the queues wait for each other"), "{v}");
    }

    #[test]
    fn values_never_signalled_are_named() {
        let v = look([20, 0, 80, 0], [10, 0, 80, 0], &[(GRAPHICS, COPY, 81)]).verdict();
        assert!(v.contains("copy 81, which was never signalled"), "{v}");
        let mut l = look([20, 0, 80, 0], [20, 0, 80, 0], &[]);
        l.promised = Some([21, 0]);
        assert!(l.verdict().contains("value 21 was promised and never signalled"));
    }

    #[test]
    fn a_finished_card_and_a_lost_device_are_told_apart() {
        let done = look([20, 3, 80, 0], [20, 3, 80, 0], &[]);
        assert!(!done.card_busy());
        assert!(done.verdict().starts_with("the card has finished"));
        let gone = look([20, 3, 80, 0], [u64::MAX, u64::MAX, u64::MAX, 0], &[]);
        assert!(!gone.card_busy());
        assert_eq!(gone.verdict(), "the host device is gone");
    }

    #[test]
    fn numbers_leave_out_queues_never_used() {
        let s = look([20, 0, 90, 0], [10, 0, 80, 0], &[(GRAPHICS, COPY, 81)]).numbers();
        assert_eq!(
            s,
            "graphics promised 20 sent 20 finished 10 (stands at a wait for copy 81); copy sent 90 finished 80"
        );
    }
}
