//! The threads that decode.
//!
//! The engine's mixer must never wait for a decoder, so the decoding happens on two or three threads of our own, at the priority of the mixer's
//! own thread: what they do is due within a few of its steps (5 ms each). They take orders from one list, the most urgent kind first: a block of
//! reverb is asked for in the very next step, a voice has some steps' worth of samples in hand, a stream tens of milliseconds.
//!
//! An order only says where to look. What there is to do is found there, under that place's own lock: an order too many does no harm, and no
//! voice ever waits for another one's decoding. The threads run as long as the program does.
//!
//! **With twelve usable processors or fewer** (`XIAOHU_NATIVE_SOUND_APART`, on by itself there and not on Wine; `0`: off, `1`: on anywhere): threads at that
//! priority take a processor from the game's own whenever they like, and four fifths of what they do are packets, which have the most time. So one thread stays
//! there for the blocks and the voices, and packets have the others, a step above the usual: below a long recording job the frame waits for. How long a packet was
//! on its way at the most is in the log.
//!
//! **Gentler** (`XIAOHU_NATIVE_SOUND_GENTLE=1`, off until a drive held to few processors has shown it): a thread that was called counts as awake from then on, and
//! not only once it runs, so a handful of orders in a row calls one thread and not all of them. And where packets have threads of their own, these stand at the usual
//! priority, like the threads that record, for as long as few packets wait ([`BEHIND`]), and the second of them is called only then.
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Condvar, Mutex, MutexGuard, Once, PoisonError};

use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_TIME_CRITICAL,
};
use xiaohu_native_core::few;

use crate::{Sound, lock};

/// Where a thread is to look: the reverb stream, the voice, the Opus stream of that number.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Job {
    Block(usize),
    Voice(usize),
    Packet(usize),
}

/// How soon somebody must look there.
#[derive(Clone, Copy, PartialEq)]
pub enum Haste {
    /// There is time until a thread comes by, or until there are enough orders to be worth waking one: that takes the engine's thread longer
    /// than all the rest of an order.
    Later,
    /// One thread must be awake.
    Soon,
    /// It is due in the mixer's next step: another thread, if one has nothing to do, for the one that is awake may be held up.
    Now,
}

#[derive(Default)]
struct Orders {
    blocks: VecDeque<usize>,
    voices: VecDeque<usize>,
    packets: VecDeque<usize>,
    /// How many threads are at work, and how many have nothing to do.
    awake: usize,
    resting: usize,
    /// Gentler: of those that rest so many were called and do not run yet.
    called: usize,
}

/// As many voices as may wait for each thread that is awake before another is woken.
const MANY: usize = 12;
/// Gentler, and for packets with threads of their own: as many may wait before these go before others, and before the second of them is called. (The mixer leaves some
/// 40 at a time; one is decoded in some 0.05 ms, and has 20 ms and more until it is due.)
const BEHIND: usize = 48;

impl Orders {
    fn waiting(&self) -> usize {
        self.blocks.len() + self.voices.len() + self.packets.len()
    }

    fn next(&mut self) -> Option<Job> {
        let block = self.blocks.pop_front().map(Job::Block);
        block.or_else(|| self.voices.pop_front().map(Job::Voice)).or_else(|| self.packets.pop_front().map(Job::Packet))
    }
}

pub struct Crew {
    orders: Mutex<Orders>,
    more: Condvar,
    begun: AtomicBool,
    gentle: AtomicBool,
    /// [`MANY`], or [`BEHIND`].
    many: AtomicUsize,
}

impl Crew {
    pub fn new() -> Crew {
        // Every place has one order in the list at most, so the lists never grow.
        let room = || VecDeque::with_capacity(crate::xma::VOICES);
        let orders = Orders { blocks: room(), voices: room(), packets: room(), awake: 0, resting: 0, called: 0 };
        Crew { orders: Mutex::new(orders), more: Condvar::new(), begun: AtomicBool::new(false), gentle: AtomicBool::new(false), many: AtomicUsize::new(MANY) }
    }

    /// Leaves an order.
    pub fn send(&self, job: Job, haste: Haste) {
        let mut orders = lock(&self.orders);
        match job {
            Job::Block(at) => orders.blocks.push_back(at),
            Job::Voice(at) => orders.voices.push_back(at),
            Job::Packet(at) => orders.packets.push_back(at),
        }
        self.wake(orders, haste);
    }

    /// An order that was left before can wait no longer.
    pub fn hurry(&self) {
        self.wake(lock(&self.orders), Haste::Soon);
    }

    fn wake(&self, mut orders: MutexGuard<Orders>, haste: Haste) {
        let waiting = orders.waiting();
        // (Nobody is ever counted as called but where it is to be gentler.)
        let awake = orders.awake + orders.called;
        let due = haste == Haste::Now || haste == Haste::Soon && awake == 0;
        let wake = orders.resting > orders.called && (due || waiting > self.many.load(Relaxed) * awake.max(1));
        orders.called += usize::from(wake && self.gentle.load(Relaxed));
        drop(orders);
        if wake {
            self.more.notify_one();
        }
    }

    /// Takes the next queued order without sleeping, if one is ready.
    fn try_take(&self) -> Option<(Job, usize)> {
        let mut orders = lock(&self.orders);
        orders.next().map(|job| (job, orders.waiting()))
    }

    /// The next order, and how many more wait behind it.
    fn wait(&self) -> (Job, usize) {
        let mut orders = lock(&self.orders);
        loop {
            if let Some(job) = orders.next() {
                return (job, orders.waiting());
            }
            (orders.awake, orders.resting) = (orders.awake - 1, orders.resting + 1);
            orders = self.more.wait(orders).unwrap_or_else(PoisonError::into_inner);
            (orders.awake, orders.resting) = (orders.awake + 1, orders.resting - 1);
            // (Windows may wake one that nobody called. Then a call is forgotten too early, and the next order calls once too often, as ever.)
            orders.called = orders.called.saturating_sub(1);
        }
    }

    /// The next order, if there is one: for the tests, which do the threads' work themselves.
    #[cfg(test)]
    pub fn take(&self) -> Option<Job> {
        lock(&self.orders).next()
    }
}

const APART: &str = "XIAOHU_NATIVE_SOUND_APART";
const GENTLE: &str = "XIAOHU_NATIVE_SOUND_GENTLE";

/// Set by the engine while frame recording is active with `stream_yield`: Opus packets (which have
/// 20+ ms of buffer slack) decode below normal unless backed up, while reverb blocks and XMA voices
/// keep `TIME_CRITICAL`.
static PACKETS_YIELD: AtomicBool = AtomicBool::new(false);
static PACKETS_YIELDED: AtomicU64 = AtomicU64::new(0);

/// Tells the sound decoder threads whether Opus packets should yield to active frame recording.
pub fn set_packets_yield(yield_now: bool) {
    PACKETS_YIELD.store(yield_now, Relaxed);
}

/// Opus packets decoded at yielded priority since the last call, for the periodic log.
pub fn packets_yielded() -> u64 {
    PACKETS_YIELDED.swap(0, Relaxed)
}

/// Whether Opus packets are decoded on threads of their own at a lower priority: on by itself with twelve counted processors or fewer (`few::counted`,
/// not on Wine), or on hybrid CPUs when hybrid placement is active (explicit `XIAOHU_NATIVE_SOUND_APART=0` still disables it).
fn apart_with(explicit: Option<bool>, twelve_or_fewer: bool, hybrid: bool) -> bool {
    explicit.unwrap_or(twelve_or_fewer || hybrid)
}

fn apart_here() -> bool {
    let explicit = std::env::var_os(APART).is_some().then(|| xiaohu_native_core::switch::on(APART));
    apart_with(explicit, few::twelve_or_fewer(), xiaohu_native_core::processors::hybrid_cores_on())
}

/// How many threads decode where the game may use so many processors.
fn threads_with(processors: usize) -> usize {
    if processors >= 8 { 3 } else { 2 }
}

/// Begins `count` threads with `begin(number, for packets alone)`, which says whether one began: how many there are for everything, and for packets alone. The
/// first is for everything, and there are some for packets alone only beside it: what is no packet must have somebody, whatever fails.
fn begun(count: usize, apart: bool, mut begin: impl FnMut(usize, bool) -> bool) -> (usize, usize) {
    let first = begin(1, false);
    let apart = apart && first;
    let more = (2..=count).filter(|&n| begin(n, apart)).count();
    if apart { (1, more) } else { (usize::from(first) + more, 0) }
}

impl Sound {
    /// Begins the threads, the first time it is called.
    pub fn begin(&'static self) {
        if self.crew.begun.swap(true, Relaxed) {
            return;
        }
        const FAST: &str = "XIAOHU_NATIVE_OPUS_FAST";
        static FAST_ONCE: Once = Once::new();
        if xiaohu_native_core::switch::on(FAST) {
            FAST_ONCE.call_once(|| {
                // SAFETY: `choose.c` publishes `USED` with release/acquire atomics and `by_eights_table()` initializes `FACTORS` once via `OnceLock`.
                let there = unsafe { xiaohu_native_opus::transform_by_eights(true) };
                tracing::info!(
                    "sound: the streams' transform is done {} ({FAST}=1)",
                    if there { "by eights" } else { "as before: the processor lacks AVX2+FMA or the library's tables are others" }
                );
            });
        }
        self.begin_with(threads_with(xiaohu_native_core::processors::usable()), apart_here(), xiaohu_native_core::switch::on(GENTLE));
    }

    /// `apart`: all but one of the threads are for packets alone. `gentle`: see the head of this file.
    fn begin_with(&'static self, count: usize, apart: bool, gentle: bool) {
        for crew in [&self.crew, &self.packets] {
            crew.gentle.store(gentle, Relaxed);
        }
        if gentle {
            self.packets.many.store(BEHIND, Relaxed);
            tracing::info!("sound: threads that were called are not called twice, and those for packets alone go before others only when they are behind ({GENTLE}=1)");
        }
        let begin = |n: usize, packets: bool| {
            let begun = std::thread::Builder::new().name(format!("xiaohu-native sound {n}")).spawn(move || self.run(packets));
            if let Err(e) = &begun {
                tracing::error!("sound: thread {n} of {count} did not begin: {e}");
            }
            begun.is_ok()
        };
        let (of_all, of_packets) = begun(count, apart, begin);
        self.apart.store(of_packets > 0, Release);
        if of_packets > 0 {
            tracing::info!("sound: a thread decodes at the mixer's priority, {of_packets} for packets a step above the usual ({APART}=0: not)");
        } else {
            tracing::info!("sound: {of_all} threads decode, at the mixer's priority");
        }
    }

    /// Leaves an order for a stream's packet with those who decode them.
    pub fn send_packet(&self, at: usize) {
        let crew = if self.apart.load(Acquire) { &self.packets } else { &self.crew };
        crew.send(Job::Packet(at), Haste::Soon);
    }

    fn run(&self, packets: bool) {
        let (crew, priority) = if packets { (&self.packets, THREAD_PRIORITY_ABOVE_NORMAL) } else { (&self.crew, THREAD_PRIORITY_TIME_CRITICAL) };
        let hybrid_packets = packets && xiaohu_native_core::processors::hybrid_cores_on();
        let mut on_slow = hybrid_packets;
        if on_slow {
            xiaohu_native_core::processors::prefer_current_thread(xiaohu_native_core::processors::hybrid_slow_ones());
        }
        // SAFETY: the thread's own handle and a priority there is.
        if let Err(e) = unsafe { SetThreadPriority(GetCurrentThread(), priority) } {
            tracing::warn!("sound: a decoding thread keeps the usual priority: {e}");
        }
        lock(&crew.orders).awake += 1;
        let gentle = packets && crew.gentle.load(Relaxed);
        let idle_rank = if gentle { THREAD_PRIORITY_NORMAL } else { priority };
        let mut stands = priority;
        loop {
            let (job, behind) = match crew.try_take() {
                Some(next) => next,
                None => {
                    // Restore before sleeping so a newly arriving reverb block or voice wakes at full priority.
                    // SAFETY: the thread's own handle and a priority there is.
                    if stands.0 < idle_rank.0 && unsafe { SetThreadPriority(GetCurrentThread(), idle_rank) }.is_ok() {
                        stands = idle_rank;
                    }
                    crew.wait()
                }
            };
            if hybrid_packets {
                let want_slow = packets_want_slow(true, behind, on_slow);
                if want_slow != on_slow {
                    on_slow = want_slow;
                    if on_slow {
                        xiaohu_native_core::processors::prefer_current_thread(xiaohu_native_core::processors::hybrid_slow_ones());
                    } else {
                        xiaohu_native_core::processors::clear_current_thread_preference();
                    }
                }
            }
            let yield_now = PACKETS_YIELD.load(Relaxed);
            if let Some(wish) = priority_for(priority, gentle, stands, job, behind, yield_now) {
                // SAFETY: as above. (Refused: it stays where it is, and is asked again.)
                if unsafe { SetThreadPriority(GetCurrentThread(), wish) }.is_ok() {
                    stands = wish;
                }
            }
            if yield_now && matches!(job, Job::Packet(_)) && stands.0 < priority.0 {
                PACKETS_YIELDED.fetch_add(1, Relaxed);
            }
            self.work(job);
        }
    }

    /// Does what there is to do where `job` says.
    pub fn work(&self, job: Job) {
        let done = catch_unwind(AssertUnwindSafe(|| match job {
            Job::Block(at) => self.compute_block(at),
            Job::Voice(at) => self.decode_voice(at),
            Job::Packet(at) => self.decode_packet(at),
        }));
        if done.is_err() {
            once!(error, "sound: {job:?} was given up after an error of ours");
            // The engine waits for an answer to these two; a voice is looked at again with its next update.
            match job {
                Job::Block(at) => self.give_up_block(at),
                Job::Packet(at) => self.give_up_packet(at),
                Job::Voice(_) => {}
            }
        }
    }
}

/// Where a thread for packets alone that `stands` somewhere is to stand with so many `behind` the one it has; none: where it is. It goes up with more than [`BEHIND`],
/// and down again once nothing waits.
fn stand(stands: THREAD_PRIORITY, behind: usize) -> Option<THREAD_PRIORITY> {
    let wish = match behind {
        0 => THREAD_PRIORITY_NORMAL,
        n if n > BEHIND => THREAD_PRIORITY_ABOVE_NORMAL,
        _ => return None,
    };
    (wish != stands).then_some(wish)
}

/// Desired slow-core wish for a sound decoder thread under hybrid placement: dedicated Opus packet threads
/// stay on slow cores when caught up (`behind == 0`), and clear the wish to run on any core once packets back up
/// (`behind > BEHIND`) so saturated slow cores cannot starve audio.
fn packets_want_slow(packets: bool, behind: usize, on_slow: bool) -> bool {
    if !packets {
        return false;
    }
    if behind > BEHIND {
        false
    } else if behind == 0 {
        true
    } else {
        on_slow
    }
}

/// Desired thread priority for `job` given `base`, `gentle`, current `stands`, `behind`, and `packets_yield`.
/// Shared `TIME_CRITICAL` workers (reverb/voice/packet pool when `!apart`) never drop below `TIME_CRITICAL` so
/// arriving 5 ms reverb blocks are never trapped behind a preempted packet decode; dedicated packet workers drop
/// to `NORMAL` (never `BELOW_NORMAL`) while `packets_yield` is true and the queue is within [`BEHIND`].
fn priority_for(base: THREAD_PRIORITY, gentle: bool, stands: THREAD_PRIORITY, job: Job, behind: usize, packets_yield: bool) -> Option<THREAD_PRIORITY> {
    if base != THREAD_PRIORITY_TIME_CRITICAL && matches!(job, Job::Packet(_)) && packets_yield && behind <= BEHIND {
        return (stands != THREAD_PRIORITY_NORMAL).then_some(THREAD_PRIORITY_NORMAL);
    }
    if gentle {
        stand(stands, behind).or_else(|| (stands == THREAD_PRIORITY_BELOW_NORMAL).then_some(THREAD_PRIORITY_NORMAL))
    } else {
        (stands != base).then_some(base)
    }
}

/// For the tests with real threads: whether `done` comes true within some seconds.
#[cfg(test)]
pub fn soon(mut done: impl FnMut() -> bool) -> bool {
    let begun = std::time::Instant::now();
    while !done() {
        if begun.elapsed().as_secs() >= 10 {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_game_held_to_few_processors_has_fewer_threads() {
        assert_eq!([1, 4, 7, 8, 32].map(threads_with), [2, 2, 2, 3, 3]);
        if std::env::var_os(APART).is_none() {
            assert_eq!(apart_here(), few::twelve_or_fewer() || xiaohu_native_core::processors::hybrid_cores_on());
        }
        // Hybrid mode separates Opus packet decoding unless explicitly turned off.
        assert!(apart_with(None, false, true));
        assert!(!apart_with(Some(false), false, true));
        assert!(!apart_with(None, false, false));
        assert!(apart_with(Some(true), false, false));
        // Dedicated packet threads release slow cores when backed up and return once caught up.
        assert!(packets_want_slow(true, 0, false));
        assert!(!packets_want_slow(true, BEHIND + 1, true));
        assert!(!packets_want_slow(true, BEHIND, false));
        assert!(packets_want_slow(true, BEHIND, true));
        assert!(!packets_want_slow(false, 0, true));
        // Made-up processors: 6P+8E no-HT (14), 8P+16E (24), 8P+12E (20), 6P-HT+4E (16), Ryzen 16 alike, 8 alike.
        let pcs = [(14, 6), (24, 8), (20, 8), (16, 12), (16, 16), (8, 8)];
        let apart = |by_fast: bool| pcs.map(|(u, f)| few::on_twelve_with(None, few::counted_with(u, f, by_fast), false));
        assert_eq!(apart(false), [false, false, false, false, false, true]);
        assert_eq!(apart(true), [true, true, true, true, false, true]);
        assert!(pcs.iter().all(|&(u, f)| !few::on_twelve_with(Some(false), few::counted_with(u, f, true), false)));
        for n in [4, 6, 8, 12, 16, 24, 32] {
            assert_eq!(few::on_twelve_with(None, few::counted_with(n, n, true), false), few::on_twelve_with(None, few::counted_with(n, n, false), false));
        }
    }

    #[test]
    fn packets_go_to_those_who_are_for_them() {
        let sound = Sound::new(None);
        sound.send_packet(4);
        assert_eq!((sound.crew.take(), sound.packets.take()), (Some(Job::Packet(4)), None));
        sound.apart.store(true, Release);
        sound.send_packet(5);
        sound.crew.send(Job::Block(1), Haste::Now);
        assert_eq!((sound.crew.take(), sound.crew.take(), sound.packets.take()), (Some(Job::Block(1)), None, Some(Job::Packet(5))));
    }

    #[test]
    fn what_is_no_packet_always_has_a_thread() {
        // (Which of three fail, and whether they are to be apart: how many there are of both kinds, and for what each was begun.)
        let run = |fails: &[usize], apart: bool| {
            let mut asked = Vec::new();
            let there = begun(3, apart, |n, packets| {
                asked.push(packets);
                !fails.contains(&n)
            });
            (there, asked)
        };
        assert_eq!(run(&[], false), ((3, 0), vec![false; 3]));
        assert_eq!(run(&[], true), ((1, 2), vec![false, true, true]));
        assert_eq!(run(&[1], true), ((2, 0), vec![false; 3]));
        assert_eq!(run(&[3], true), ((1, 1), vec![false, true, true]));
        assert_eq!(run(&[2, 3], true), ((1, 0), vec![false, true, true]));
    }

    /// With threads of either kind every order is taken: none is left with those who are for something else.
    #[test]
    fn threads_apart_leave_no_order() {
        for gentle in [false, true] {
            no_order_is_left(gentle);
        }
    }

    fn no_order_is_left(gentle: bool) {
        let sound: &'static Sound = Box::leak(Box::new(Sound::new(None)));
        sound.begin_with(3, true, gentle);
        assert!(sound.apart.load(Acquire));
        // (There is nothing to do at these places: a thread looks, and is through.)
        for at in 0..100 {
            sound.send_packet(at);
            sound.crew.send(Job::Block(at % 4), Haste::Now);
        }
        let through = |crew: &Crew, threads: usize| {
            let orders = lock(&crew.orders);
            orders.blocks.is_empty() && orders.packets.is_empty() && (orders.awake, orders.resting) == (0, threads)
        };
        assert!(soon(|| through(&sound.crew, 1) && through(&sound.packets, 2)));
    }

    /// Gentler: one thread is called for a handful of packets, a second only when many wait, and for what is due at once another one that rests, if there is any.
    #[test]
    fn one_that_was_called_is_not_called_again() {
        let crew = Crew::new();
        let called = |n: usize, haste: Haste| {
            (0..n).for_each(|at| crew.send(Job::Packet(at), haste));
            lock(&crew.orders).called
        };
        lock(&crew.orders).resting = 2;
        // As ever: nobody is counted.
        assert_eq!(called(3, Haste::Soon), 0);
        crew.gentle.store(true, Relaxed);
        crew.many.store(BEHIND, Relaxed);
        assert_eq!((called(1, Haste::Later), called(40, Haste::Soon)), (0, 1));
        assert_eq!(called(BEHIND, Haste::Soon), 2);
        // None is left to be called.
        assert_eq!(called(5, Haste::Now), 2);
        let other = Crew::new();
        other.gentle.store(true, Relaxed);
        *lock(&other.orders) = Orders { awake: 1, resting: 1, ..Orders::default() };
        other.send(Job::Packet(1), Haste::Soon);
        assert_eq!(lock(&other.orders).called, 0, "one is at work and will come by");
        other.send(Job::Block(1), Haste::Now);
        assert_eq!(lock(&other.orders).called, 1);
    }

    #[test]
    fn a_thread_for_packets_goes_before_others_only_when_it_is_behind() {
        let (usual, above) = (THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_ABOVE_NORMAL);
        assert_eq!([0, 1, BEHIND, BEHIND + 1].map(|n| stand(usual, n)), [None, None, None, Some(above)]);
        assert_eq!([0, 1, BEHIND, BEHIND + 1].map(|n| stand(above, n)), [Some(usual), None, None, None]);
    }

    #[test]
    fn the_most_urgent_kind_comes_first_and_each_kind_in_its_order() {
        let crew = Crew::new();
        for job in [Job::Packet(1), Job::Voice(7), Job::Block(3), Job::Voice(2), Job::Block(1), Job::Packet(0)] {
            crew.send(job, Haste::Soon);
        }
        let order: Vec<Job> = std::iter::from_fn(|| crew.take()).collect();
        assert_eq!(order, [Job::Block(3), Job::Block(1), Job::Voice(7), Job::Voice(2), Job::Packet(1), Job::Packet(0)]);
    }

    #[test]
    fn gentle_switch_is_off_by_default_and_begin_with_wires_packets_threshold() {
        if std::env::var_os(GENTLE).is_none() {
            assert!(!xiaohu_native_core::switch::on(GENTLE));
        }
        let fresh = Crew::new();
        assert!(!fresh.gentle.load(Relaxed) && fresh.many.load(Relaxed) == MANY && lock(&fresh.orders).called == 0);
        let plain: &'static Sound = Box::leak(Box::new(Sound::new(None)));
        plain.begin_with(3, true, false);
        assert!(!plain.crew.gentle.load(Relaxed) && !plain.packets.gentle.load(Relaxed));
        assert_eq!((plain.crew.many.load(Relaxed), plain.packets.many.load(Relaxed)), (MANY, MANY));
        let gentle: &'static Sound = Box::leak(Box::new(Sound::new(None)));
        gentle.begin_with(3, true, true);
        assert!(gentle.crew.gentle.load(Relaxed) && gentle.packets.gentle.load(Relaxed));
        assert_eq!((gentle.crew.many.load(Relaxed), gentle.packets.many.load(Relaxed)), (MANY, BEHIND));
    }

    #[test]
    fn gentle_hurry_coalesces_and_later_wakes_second_thread_only_past_behind() {
        let plain = Crew::new();
        lock(&plain.orders).resting = 2;
        plain.hurry();
        assert_eq!(lock(&plain.orders).called, 0);

        let crew = Crew::new();
        crew.gentle.store(true, Relaxed);
        crew.many.store(BEHIND, Relaxed);
        lock(&crew.orders).resting = 2;
        crew.hurry();
        crew.hurry();
        assert_eq!(lock(&crew.orders).called, 1, "a second hurry does not call another thread while one is called");
        for at in 0..BEHIND {
            crew.send(Job::Packet(at), Haste::Later);
        }
        assert_eq!(lock(&crew.orders).called, 1, "at BEHIND waiting packets, one called thread still suffices");
        crew.send(Job::Packet(BEHIND), Haste::Later);
        assert_eq!(lock(&crew.orders).called, 2, "past BEHIND waiting packets, the second thread is called");
    }

    #[test]
    fn packets_yield_lowers_only_unbacked_opus_packets_and_keeps_blocks_and_voices_critical() {
        let (tc, above, normal, below) = (THREAD_PRIORITY_TIME_CRITICAL, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_NORMAL, THREAD_PRIORITY_BELOW_NORMAL);
        // Shared TIME_CRITICAL worker (`!apart`): never drops below TIME_CRITICAL so 5 ms reverb blocks cannot stall behind a yielded packet.
        assert_eq!(priority_for(tc, false, tc, Job::Packet(0), 0, true), None);
        assert_eq!(priority_for(tc, false, below, Job::Packet(0), BEHIND, true), Some(tc));
        assert_eq!(priority_for(tc, false, tc, Job::Packet(0), 0, false), None);
        // Reverb blocks and XMA voices ALWAYS keep TIME_CRITICAL.
        assert_eq!(priority_for(tc, false, below, Job::Block(0), 0, true), Some(tc));
        assert_eq!(priority_for(tc, false, below, Job::Voice(0), 0, true), Some(tc));
        assert_eq!(priority_for(tc, false, tc, Job::Block(0), 0, true), None);
        assert_eq!(priority_for(tc, false, tc, Job::Voice(0), 0, true), None);
        // Dedicated packet worker (`apart`): yields to NORMAL while <= BEHIND, restores ABOVE_NORMAL past BEHIND or when yield clears.
        assert_eq!(priority_for(above, false, above, Job::Packet(0), 10, true), Some(normal));
        assert_eq!(priority_for(above, false, normal, Job::Packet(0), BEHIND, true), None);
        assert_eq!(priority_for(above, false, normal, Job::Packet(0), BEHIND + 1, true), Some(above));
        assert_eq!(priority_for(above, true, above, Job::Packet(0), 10, true), Some(normal));
        assert_eq!(priority_for(above, true, below, Job::Packet(0), BEHIND + 1, true), Some(above));
    }
}
