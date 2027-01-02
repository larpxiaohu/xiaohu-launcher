//! The faces' network on a queue of the title's compute (`XIAOHU_NATIVE_SECOND_QUEUE_FACES=1`; off until it is measured, from the start of a run or not at all).
//!
//! In each frame the title works out how a face near the camera is drawn up with a small neural network on the card: some 150 to 360 dispatches
//! (`CS_MatMulOperation`, `CS_SiluOperation` and others), one behind the other, in render phase 36. It has all that is needed to send them to a queue of its
//! compute, as kind [`KIND`] of what [`super::threads_async`] goes by, but never does in this build. Read in its code (build 1.0.2.1, 1 Jan 2027):
//!
//! 1. Phase 36 asks whether the kind may go, and writes the answer down in a byte ([`GOES`]). If so, the graphics queue signals, the compute queue waits for
//!    that, works, and signals in turn. All of it is recorded in one function without a way out between (`+0x4E7F410`).
//! 2. Phase 58 looks at the byte, and if it says so the graphics queue waits for the second signal (`+0x3EFCB40`). Right behind that come the faces' shapes
//!    (`+0x33AB960`), which alone read what the network wrote, and then the skin.
//! 3. Each signal is a word in memory that becomes the frame's number, and a wait is for at least that. So a wait whose signal never comes stands for ever: the
//!    next frame's signal comes behind it on the same queue.
//!
//! **No wait without its signal.** The title decides twice, from a byte, in two jobs that may be recorded at the same time or in the wrong order. So nobody
//! here relies on it. Where our lists go to the card's queues, in their order, the graphics queue is told to wait for the network only if its own signal that
//! sets the network going has gone out before, for the same frame ([`Watch::waits`]); by the title's function the network's signal is then recorded too. Else the
//! wait is left out. What the title, a switch, a fault or a turn of something else says in between does not matter to that.
//!
//! **No wait for ever.** A list may be thrown away with a signal in it, or the network's queue may stand behind something else that waits for the graphics queue
//! in turn; neither is known to happen, and neither can be shown not to. So every wait of these is looked after until the card has come past it
//! ([`Watch::overdue`]). One that stands for [`LONGEST`] is let go, and the faces stay with the draws from then on: a face may be wrong in one picture.
//!
//! It takes no turns and has no part's word ([`super::parts`]): it is chosen as the game begins. Beside a `second_queue` that takes turns it stays off.
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const SWITCH: &str = "XIAOHU_NATIVE_SECOND_QUEUE_FACES";

/// The kind's bit in the title's word of what may go to its compute queues. Its own word never has it.
pub(super) const KIND: u32 = 0x80;

/// A pointer to an object with both signals: the one that sets the network going ([`BEGINS`]), and the network's own ([`ENDS`]). In a signal the address of its
/// word is at [`WORD`].
const PAIR: usize = 0x993_04F8;
const SIGNALS: [usize; 2] = [0x10, 0x18];
const WORD: usize = 0x50;
/// The byte by which phase 58 goes.
const GOES: usize = 0x993_0500;
const BEGINS: usize = 0;
const ENDS: usize = 1;

/// The title's code all of this was read in, in the order it is recorded: compared before anything is touched.
const READ_BY: [(usize, &[u8]); 14] = [
    // Phase 36: call 1F91A10h; mov ecx, eax; call 4E7F410h.
    (0xD3_ADC3, &[0xE8, 0x48, 0x6C, 0x25, 0x01, 0x89, 0xC1, 0xE8, 0x41, 0x46, 0x14, 0x04]),
    // mov ecx, 80h; jmp 522DDA0h (the question every kind is asked by).
    (0x1F9_1A10, &[0xB9, 0x80, 0x00, 0x00, 0x00, 0xE9, 0x86, 0xC3, 0x29, 0x03]),
    // mov byte ptr [GOES], cl.
    (0x4E7_F425, &[0x88, 0x0D, 0xD5, 0x10, 0xAB, 0x04]),
    // mov r15, qword ptr [PAIR].
    (0x4E7_F4B6, &[0x4C, 0x8B, 0x3D, 0x3B, 0x10, 0xAB, 0x04]),
    // mov rcx, qword ptr [r15+10h]: the signal that sets it going; call 5378AE0h: given.
    (0x4E7_F719, &[0x49, 0x8B, 0x4F, 0x10]),
    (0x4E7_F735, &[0xE8, 0xA6, 0x93, 0x4F, 0x00]),
    // mov rcx, qword ptr [rax+18h]: the network's own.
    (0x4E7_F7AF, &[0x48, 0x8B, 0x48, 0x18]),
    // Phase 58: call 3EFCB40h; call 33AB960h (the faces' shapes); later call 27C2270h (the skin).
    (0xC0_25DD, &[0xE8, 0x5E, 0xA5, 0x2F, 0x03, 0xE8, 0x79, 0x93, 0x7A, 0x02]),
    (0xC0_25FB, &[0xE8, 0x70, 0xFC, 0xBB, 0x01]),
    // cmp byte ptr [GOES], 1; je.
    (0x3EF_CB45, &[0x80, 0x3D, 0xB4, 0x39, 0xA3, 0x05, 0x01, 0x74, 0x06]),
    // mov rsi, qword ptr [PAIR], and mov rcx, qword ptr [rsi+18h].
    (0x3EF_CB5B, &[0x48, 0x8B, 0x35, 0x96, 0x39, 0xA3, 0x05]),
    (0x3EF_CB91, &[0x48, 0x8B, 0x4E, 0x18]),
    // Giving a signal and waiting for one: mov rdx, qword ptr [rdi+50h], and mov rdx, qword ptr [rdx+50h].
    (0x6C_665D, &[0x48, 0x8B, 0x57, 0x50]),
    (0x4E3_9E69, &[0x48, 0x8B, 0x52, 0x50]),
];

/// The most a queue waits for one of these signals: should it never come, that costs a moment and not the card. (Windows takes the card away after two seconds.)
const LONGEST: Duration = Duration::from_secs(1);
/// So often somebody has to look while such a wait is open (milliseconds).
pub(crate) const LOOK: u32 = 100;

/// What was handed to the card's queues of the two signals.
struct Watch {
    /// The addresses of their words (0: not known).
    at: [u64; 2],
    /// The highest value the graphics queue set the network going with.
    begun: u64,
    /// Waits the card has not come past, as far as anybody looked: address, value, since when.
    open: Vec<(u64, u64, Instant)>,
}

impl Watch {
    const fn new() -> Watch {
        Watch { at: [0; 2], begun: 0, open: Vec::new() }
    }

    /// The signals' words are here from now on. What was given with others says nothing of these.
    fn is_at(&mut self, at: [u64; 2]) {
        if self.at != at {
            (self.at, self.begun) = (at, 0);
        }
    }

    /// A queue was told to write `value` there, behind all it was given before.
    fn gives(&mut self, address: u64, value: u64) {
        if address != 0 && address == self.at[BEGINS] {
            self.begun = self.begun.max(value);
        }
    }

    /// Whether a queue may be told to wait until `value` is there. `graphics`: the graphics queue, which sets the network going itself. Everybody asks in the
    /// order in which their queue gets its work.
    fn waits(&mut self, graphics: bool, address: u64, value: u64, now: Instant) -> bool {
        if address == 0 || !self.at.contains(&address) {
            return true;
        }
        if graphics && (address != self.at[ENDS] || self.begun < value) {
            return false;
        }
        self.open.push((address, value, now));
        true
    }

    /// Waits that have stood for too long and are over with this: the words and the values they need. `there`: what the card has come to with a word.
    fn overdue(&mut self, now: Instant, there: impl Fn(u64) -> u64) -> Vec<(u64, u64)> {
        let mut all = Vec::new();
        self.open.retain(|&(address, value, since)| {
            if there(address) >= value {
                return false;
            }
            let late = now.saturating_duration_since(since) >= LONGEST;
            if late {
                all.push((address, value));
            }
            !late
        });
        all
    }
}

static WATCH: Mutex<Watch> = Mutex::new(Watch::new());
/// The words' addresses again, for whoever hands over work: it asks this first.
static AT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Waits may be open.
static STANDS: AtomicBool = AtomicBool::new(false);

/// It was asked for and can go; and whether something went wrong since, so that it goes no more in this run.
static CHOSEN: AtomicBool = AtomicBool::new(false);
static GIVEN_UP: AtomicBool = AtomicBool::new(false);
/// Frames in which it went there; waits left out; waits let go.
static FRAMES: AtomicU32 = AtomicU32::new(0);
static LEFT_OUT: AtomicU32 = AtomicU32::new(0);
static LET_GO: AtomicU32 = AtomicU32::new(0);

fn watch() -> MutexGuard<'static, Watch> {
    WATCH.lock().unwrap_or_else(PoisonError::into_inner)
}

/// (Nothing is, where nobody chose it: the addresses stay 0.)
#[inline]
fn is_ours(address: u64) -> bool {
    address != 0 && AT.iter().any(|at| at.load(Acquire) == address)
}

/// A queue of the card's is given the order to write `value` to the word at `address`.
#[inline]
pub(crate) fn gives(address: u64, value: u64) {
    if is_ours(address) {
        watch().gives(address, value);
    }
}

/// Whether a queue (`graphics`: the graphics queue) may be given the order to wait for it. Only the faces' network's are ever refused.
#[inline]
pub(crate) fn waits(graphics: bool, address: u64, value: u64) -> bool {
    if !is_ours(address) {
        return true;
    }
    let may = watch().waits(graphics, address, value, Instant::now());
    if may {
        STANDS.store(true, Release);
    } else {
        LEFT_OUT.fetch_add(1, Relaxed);
    }
    may
}

/// Whether the order to wait at `address` was one of these: then somebody has to look after it.
#[inline]
pub(crate) fn stands(address: u64) -> bool {
    is_ours(address)
}

/// The words and values the card waits for since too long, and whether more are open (`there`: what it has come to with a word). Whoever asks writes them in
/// its stead, and the faces stay with the draws from now on.
pub(crate) fn overdue(there: impl Fn(u64) -> u64) -> (Vec<(u64, u64)>, bool) {
    if !STANDS.load(Acquire) {
        return (Vec::new(), false);
    }
    let (all, more) = {
        let mut watch = watch();
        let all = watch.overdue(Instant::now(), there);
        let more = !watch.open.is_empty();
        // (Under the lock: who opens one meanwhile says so behind this.)
        STANDS.store(more, Release);
        (all, more)
    };
    if !all.is_empty() {
        LET_GO.fetch_add(all.len() as u32, Relaxed);
        if !GIVEN_UP.swap(true, Relaxed) {
            tracing::warn!("async compute: a queue waited {LONGEST:?} for the faces' network and was let go; the faces stay with the draws for the rest of the run ({SWITCH}=0: from the start)");
        }
    }
    (all, more)
}

/// Somebody asks for it.
pub(super) fn asked() -> bool {
    xiaohu_native_core::switch::on(SWITCH)
}

/// Why it stays with the draws. `queues`: why the title's other kinds may not go to queues of its compute; `turns`: these take turns; `code`: it is the expected one.
fn may_not(queues: Option<&'static str>, turns: bool, code: bool) -> Option<&'static str> {
    match (queues, turns, code) {
        (Some(why), ..) => Some(why),
        (_, true, _) => Some("second_queue takes turns in this run (XIAOHU_NATIVE_PC_PARTS), and this is for whole runs alone"),
        (.., false) => Some("the title's code is not the one expected"),
        _ => None,
    }
}

/// Once, as the recording threads are set up, before any frame is prepared. `base`: where the title is mapped, if its arrays moved.
pub(super) fn begins(base: Option<usize>, queues: Option<&'static str>, turns: bool) {
    if !asked() {
        return;
    }
    // SAFETY: code of the program mapped at `base`, read only.
    let code = base.is_some_and(|base| READ_BY.iter().all(|(at, code)| unsafe { std::slice::from_raw_parts((base + at) as *const u8, code.len()) } == *code));
    match may_not(queues, turns, code) {
        Some(why) => tracing::warn!("async compute: the faces' network stays with the draws: {why} ({SWITCH})"),
        None => {
            CHOSEN.store(true, Release);
            tracing::info!("async compute: the faces' network goes to the queues of the title's compute from here on, for the whole run ({SWITCH})");
        }
    }
}

/// The addresses of both signals' words; none while the title has not made them.
///
/// # Safety
/// `base`: where the title is mapped, with [`READ_BY`] compared; called where the title makes and destroys nothing of this.
unsafe fn words(base: usize) -> Option<[u64; 2]> {
    // SAFETY: by contract: pointers of the title's that its own code follows in the same way, each looked at before it is followed.
    unsafe {
        let pair = ((base + PAIR) as *const usize).read_volatile();
        if pair == 0 {
            return None;
        }
        let mut at = [0; 2];
        for (at, signal) in at.iter_mut().zip(SIGNALS) {
            let signal = ((pair + signal) as *const usize).read();
            if signal == 0 {
                return None;
            }
            *at = ((signal + WORD) as *const u64).read();
        }
        at.iter().all(|at| *at != 0).then_some(at)
    }
}

/// Whether the faces may go in the frame that is taken over now. Whoever hands over work knows the signals from here on.
///
/// # Safety
/// On the title's thread that takes the kinds of passes over for the next frame, while none is recorded; `base`: where the title is mapped.
pub(super) unsafe fn ready(base: usize) -> bool {
    if !CHOSEN.load(Acquire) || GIVEN_UP.load(Relaxed) {
        return false;
    }
    // SAFETY: the caller's.
    let Some(at) = (unsafe { words(base) }) else { return false };
    watch().is_at(at);
    AT.iter().zip(at).for_each(|(ours, at)| ours.store(at, Release));
    true
}

/// The word of the kinds of passes with the faces in it, or without: they go only where the title's other compute goes as well.
pub(super) fn with(kinds: u32, ready: bool) -> u32 {
    let others = kinds & !KIND;
    if ready && others != 0 { others | KIND } else { others }
}

/// The frame recorded next has them there, or has not: the title's byte says so before any of its jobs begins, in whatever order those come.
///
/// # Safety
/// As [`ready`].
pub(super) unsafe fn goes(base: usize, there: bool) {
    if !CHOSEN.load(Acquire) {
        return;
    }
    // SAFETY: a byte of the title's own data, which it writes with the same value in phase 36.
    unsafe { &*((base + GOES) as *const AtomicU8) }.store(there.into(), Release);
    FRAMES.fetch_add(there.into(), Relaxed);
}

/// What the watch's line says of it.
pub(super) fn said() -> String {
    if !CHOSEN.load(Relaxed) {
        return String::new();
    }
    format!(
        "; the faces' network went there in {} frames, {} waits for it without its signal left out, {} let go",
        FRAMES.load(Relaxed),
        LEFT_OUT.load(Relaxed),
        LET_GO.load(Relaxed)
    )
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    const AT: [u64; 2] = [0x1000, 0x1008];
    /// A signal of something else, which nobody here knows, behind these two.
    const OTHERS: usize = 2;
    const ALL: [u64; 3] = [AT[0], AT[1], 0x2000];

    /// What a piece of [`READ_BY`] reaches with the displacement at `at`; the instruction has `after` bytes more behind it.
    fn reached(piece: usize, at: usize, after: usize) -> usize {
        let (rva, code) = READ_BY[piece];
        (rva + at + 4 + after).wrapping_add_signed(i32::from_le_bytes(code[at..at + 4].try_into().unwrap()) as isize)
    }

    /// The order as it was read: phase 36 asks for this kind and hands the answer to the function that writes the byte and gives the first signal; phase 58
    /// waits for the second in front of the faces' shapes, and those stand in front of the skin.
    #[test]
    fn the_order_is_the_one_the_titles_code_has() {
        // Phase 36 calls the question, and the network's function with the answer.
        assert_eq!((reached(0, 1, 0), reached(0, 8, 0)), (READ_BY[1].0, 0x4E7_F410));
        assert_eq!(u32::from_le_bytes(READ_BY[1].1[1..5].try_into().unwrap()), KIND);
        assert_eq!(reached(1, 6, 0), 0x522_DDA0);
        // That function: the byte, the pair, the signal that sets it going, the network's own, in this order of use.
        assert_eq!((reached(2, 2, 0), reached(3, 3, 0)), (GOES, PAIR));
        assert_eq!([READ_BY[4].1[3], READ_BY[6].1[3]].map(usize::from), SIGNALS);
        assert_eq!(reached(5, 1, 0), 0x537_8AE0);
        assert!((2..7).all(|n| (0x4E7_F410..0x4E7_F7E0).contains(&READ_BY[n].0)));
        // Phase 58: the wait, right behind it the shapes, later the skin.
        assert_eq!((reached(7, 1, 0), reached(7, 6, 0), reached(8, 1, 0)), (0x3EF_CB40, 0x33A_B960, 0x27C_2270));
        assert!(READ_BY[7].0 < READ_BY[8].0);
        // The wait goes by the same byte, and is for the second signal of the same pair.
        assert_eq!((reached(9, 2, 1), reached(10, 3, 0)), (GOES, PAIR));
        assert_eq!((READ_BY[9].1[6], usize::from(READ_BY[11].1[3])), (1, SIGNALS[ENDS]));
        assert_eq!([12, 13].map(|n: usize| usize::from(READ_BY[n].1[3])), [WORD; 2]);
    }

    /// One thing a queue is given: to write a word, or to wait for it.
    #[derive(Clone, Copy, Debug)]
    enum Do {
        Gives(usize, u64),
        Waits(usize, u64),
    }
    use Do::{Gives, Waits};

    /// How a frame came to be recorded.
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Frame {
        /// Phase 36 sent the network to the compute queue.
        sent: bool,
        /// Phase 58 found the byte set.
        awaited: bool,
        /// The compute queue's list was thrown away.
        lost: bool,
        /// The compute queue's work is handed over behind the graphics queue's of the frame.
        late: bool,
        /// In front of the network its queue waits for something the graphics queue gives only behind phase 58.
        crossed: bool,
    }

    /// Both queues with the frames' orders, each queue doing one thing behind the other, as the card does. What is left undone, and what had to be let go.
    fn plays(frames: &[Frame]) -> (usize, usize) {
        let (mut watch, mut words, mut queues) = (Watch::new(), [0u64; 3], [VecDeque::new(), VecDeque::new()]);
        watch.is_at(AT);
        let mut now = Instant::now();
        let hand = |watch: &mut Watch, queues: &mut [VecDeque<Do>; 2], queue: usize, order: Do, now: Instant| {
            let may = match order {
                Gives(word, value) => {
                    watch.gives(ALL[word], value);
                    true
                }
                Waits(word, value) => watch.waits(queue == 0, ALL[word], value, now),
            };
            if may {
                queues[queue].push_back(order);
            }
        };
        let mut let_go = 0;
        for (n, frame) in frames.iter().enumerate() {
            let n = n as u64 + 1;
            let compute = || {
                let others = frame.crossed.then_some(Waits(OTHERS, n));
                let network = [Waits(BEGINS, n), Gives(ENDS, n)].into_iter().filter(|_| frame.sent && !frame.lost);
                others.into_iter().chain(network).collect::<Vec<_>>()
            };
            if !frame.late {
                compute().into_iter().for_each(|order| hand(&mut watch, &mut queues, 1, order, now));
            }
            if frame.sent {
                hand(&mut watch, &mut queues, 0, Gives(BEGINS, n), now);
            }
            if frame.awaited {
                hand(&mut watch, &mut queues, 0, Waits(ENDS, n), now);
            }
            hand(&mut watch, &mut queues, 0, Gives(OTHERS, n), now);
            if frame.late {
                compute().into_iter().for_each(|order| hand(&mut watch, &mut queues, 1, order, now));
            }
        }
        // The card does what it can; what stands for too long is let go; until nothing moves any more.
        for _ in 0..4 * frames.len() + 4 {
            let mut moved = true;
            while std::mem::take(&mut moved) {
                for queue in &mut queues {
                    while let Some(&order) = queue.front() {
                        match order {
                            Gives(word, value) => words[word] = words[word].max(value),
                            Waits(word, value) if words[word] >= value => {}
                            Waits(..) => break,
                        }
                        queue.pop_front();
                        moved = true;
                    }
                }
            }
            now += LONGEST;
            let there = words;
            for (at, value) in watch.overdue(now, |at| there[AT.iter().position(|&ours| ours == at).unwrap()]) {
                let word = AT.iter().position(|&ours| ours == at).unwrap();
                words[word] = words[word].max(value);
                let_go += 1;
            }
        }
        (queues.iter().map(VecDeque::len).sum(), let_go)
    }

    fn every_frame() -> Vec<Frame> {
        (0..32u8).map(|n| Frame { sent: n & 1 != 0, awaited: n & 2 != 0, lost: n & 4 != 0, late: n & 8 != 0, crossed: n & 16 != 0 }).collect()
    }

    /// Whatever the byte said in phase 58, whichever queue's work came first, whatever was lost or stood crosswise, and however one frame followed another: both
    /// queues come to their end. Nobody has to be let go as long as nothing was lost and nothing stood crosswise.
    #[test]
    fn no_queue_ever_waits_for_a_signal_that_does_not_come() {
        let all = every_frame();
        for &a in &all {
            for &b in &all {
                for &c in &all {
                    let frames = [a, b, c];
                    let (undone, let_go) = plays(&frames);
                    assert_eq!(undone, 0, "{frames:?}");
                    if frames.iter().all(|frame| !frame.lost && !frame.crossed) {
                        assert_eq!(let_go, 0, "{frames:?}");
                    }
                }
            }
        }
    }

    /// The case the title's own code would hang in: phase 58 waits, and phase 36 sent nothing. The wait is left out; with its signal in front it is not.
    #[test]
    fn a_wait_goes_out_only_behind_the_signal_that_sets_it_going() {
        let (mut watch, now) = (Watch::new(), Instant::now());
        // Nothing is known of any word: everybody waits as ever.
        assert!(watch.waits(true, AT[ENDS], 1, now) && watch.waits(true, 0, 1, now));
        watch.is_at(AT);
        assert!(!watch.waits(true, AT[ENDS], 7, now));
        watch.gives(AT[BEGINS], 7);
        assert!(watch.waits(true, AT[ENDS], 7, now), "sent in this frame");
        assert!(!watch.waits(true, AT[ENDS], 8, now), "the frame before is not this one");
        // Another's word is nobody's business here.
        assert!(watch.waits(true, 0x2000, 99, now));
        // The signals were made anew somewhere else: what was given with the old ones does not count.
        watch.is_at([0x3000, 0x3008]);
        assert!(!watch.waits(true, 0x3008, 7, now) && watch.waits(true, AT[ENDS], 7, now));
    }

    #[test]
    fn who_waits_for_what_never_comes_is_let_go_once() {
        let (mut watch, now) = (Watch::new(), Instant::now());
        watch.is_at(AT);
        watch.gives(AT[BEGINS], 5);
        assert!(watch.waits(true, AT[ENDS], 5, now));
        assert!(watch.overdue(now + LONGEST / 2, |_| 4).is_empty());
        assert_eq!(watch.overdue(now + LONGEST, |_| 4), [(AT[ENDS], 5)]);
        assert!(watch.overdue(now + 2 * LONGEST, |_| 4).is_empty());
        // One the card has come past is not, however late somebody looks.
        watch.gives(AT[BEGINS], 6);
        assert!(watch.waits(true, AT[ENDS], 6, now));
        assert!(watch.overdue(now + 2 * LONGEST, |_| 6).is_empty() && watch.open.is_empty());
        // (All ones: a card that is gone.)
        assert!(watch.waits(true, AT[ENDS], 6, now) && watch.overdue(now + LONGEST, |_| u64::MAX).is_empty());
    }

    #[test]
    fn they_go_only_where_the_titles_other_compute_goes() {
        assert_eq!([0, 0x5843, 0x5843 | KIND, KIND].map(|kinds| with(kinds, true)), [0, 0x5843 | KIND, 0x5843 | KIND, 0]);
        assert_eq!([0, 0x5843, 0x5843 | KIND, KIND].map(|kinds| with(kinds, false)), [0, 0x5843, 0x5843, 0]);
    }

    /// It is for whole runs: no word of a part, nothing beside a `second_queue` that takes turns, and off unless somebody asks.
    #[test]
    fn it_takes_no_turns() {
        assert!(super::super::parts::hold("faces", false).is_err() && super::super::parts::hold("second_queue_faces", false).is_err());
        assert_eq!(may_not(None, false, true), None);
        assert!(may_not(None, true, true).unwrap().contains("turns"));
        assert!(may_not(None, false, false).unwrap().contains("code"));
        assert_eq!(may_not(Some("no queues"), true, false), Some("no queues"));
        // (No test of this program sets the switch.)
        begins(None, None, false);
        assert!(!CHOSEN.load(Relaxed) && said().is_empty() && !stands(AT[ENDS]) && waits(true, AT[ENDS], 1) && overdue(|_| 0) == (Vec::new(), false));
    }
}
