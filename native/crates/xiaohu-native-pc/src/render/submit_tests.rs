use std::sync::OnceLock;

use super::super::hooks;
use super::super::rays::own_buffer;
use super::super::testgpu::Gpu;
use super::*;

/// One device and its queues shared by every test here, serialized by `turn`: creating 4 compute queues per test
/// (and keeping them in detached `make_ready`/`work` threads) hits the driver's compute-queue limit in a full test run.
struct Shared {
    gpu: Gpu,
    queues: [ID3D12CommandQueue; QUEUES],
    mapper: Arc<Mapper>,
    turn: Mutex<()>,
}

fn shared() -> Option<&'static Shared> {
    static SHARED: OnceLock<Option<Shared>> = OnceLock::new();
    SHARED
        .get_or_init(|| {
            let gpu = Gpu::get()?;
            let mapper = Mapper::new(&gpu.device).unwrap();
            let s = Submission::new(&gpu.device, gpu.queue.clone(), mapper.clone()).unwrap();
            let queues = std::array::from_fn(|i| s.queue(i).clone());
            Some(Shared { gpu, queues, mapper, turn: Mutex::new(()) })
        })
        .as_ref()
}

/// Numbers in a buffer that lists copy from place to place: what is in the last says in which order they ran.
struct Bench {
    gpu: &'static Gpu,
    s: Arc<Submission>,
    places: ID3D12Resource,
    _turn: MutexGuard<'static, ()>,
}

impl Bench {
    fn new() -> Option<Bench> {
        let shared = shared()?;
        let turn = lock(&shared.turn);
        let gpu = &shared.gpu;
        let card = |which: usize| {
            // SAFETY: a plain creation on the shared live device.
            let done: ID3D12Fence = unsafe { gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
            Card { queue: shared.queues[which].clone(), kind: usize::from(which != 0), done, going: Mutex::default(), landing: Mutex::default() }
        };
        let s = Arc::new(Submission {
            cards: std::array::from_fn(card),
            device: gpu.device.cast::<ID3D12Device1>().unwrap(),
            mapper: shared.mapper.clone(),
            pairs: Mutex::default(),
            free: Default::default(),
            ready: Default::default(),
            more: Default::default(),
            signals: Signals::new(&gpu.device).unwrap(),
            counts: Counts::default(),
            wasted_over: Mutex::default(),
            any_wasted: AtomicBool::new(false),
            any_held: AtomicBool::new(false),
            any_buffered: AtomicBool::new(false),
            sixth: None,
            any_sixth_unjoined: AtomicBool::new(false),
            any_sixth_inflight: AtomicBool::new(false),
            refuses: AtomicU32::new(0),
        });
        let places = own_buffer(&gpu.device, 1024).unwrap();
        Some(Bench { gpu, s, places, _turn: turn })
    }

    fn put(&self, numbers: &[u32]) {
        self.gpu.write_buffer(&self.places, 0, &numbers.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<_>>());
    }

    fn has(&self, n: usize) -> Vec<u32> {
        self.gpu.read_buffer(&self.places, 0, 4 * n as u64).chunks(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect()
    }

    /// A closed list that copies the number at `from` to `to`.
    fn copy(&self, compute: bool, from: u64, to: u64) -> Order {
        let o = self.s.open(compute).unwrap();
        let all = [D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_ALL,
            SyncAfter: D3D12_BARRIER_SYNC_ALL,
            AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
            AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
        }];
        let group = [D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: all.as_ptr() },
        }];
        // SAFETY: a fresh list of ours; a buffer that lives as long as the test. (By way of a third place: a buffer is not copied onto itself.)
        unsafe {
            let between = own_buffer(&self.gpu.device, 256).unwrap();
            o.list.Barrier(&group);
            o.list.CopyBufferRegion(&between, 0, &self.places, 4 * from, 4);
            o.list.Barrier(&group);
            o.list.CopyBufferRegion(&self.places, 4 * to, &between, 0, 4);
            o.list.Barrier(&group);
            o.list.Close().unwrap();
            // (It goes when the process does.)
            std::mem::forget(between);
        }
        Order::Run(o)
    }

    /// Until `f` says so, with what the thread that follows the queues does.
    fn until(&self, what: &str, f: impl Fn() -> bool) {
        let began = Instant::now();
        while !f() {
            assert!(began.elapsed() < Duration::from_secs(5), "{what}");
            self.s.land();
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    fn quiet(&self) {
        let said = self.gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
}

#[test]
fn lists_the_card_is_through_with_are_begun_anew_ahead() {
    let Some(b) = Bench::new() else { return };
    b.put(&[5, 0, 0]);
    let done = Arc::new(Word::default());
    let pairs = |what: &[Mutex<Vec<usize>>; 2]| what.each_ref().map(|p| lock(p).len());
    // Two for graphics and one for dispatches, one after the other.
    let round = |value: u64| {
        b.s.go(0, vec![b.copy(false, 0, 1), b.copy(false, 1, 2)]);
        b.s.signal(0, &done, value);
        b.until("the batch", || done.now() == value);
        b.s.go(1, vec![b.copy(true, 2, 0)]);
        b.s.signal(1, &done, value + 1);
        b.until("the dispatches' batch", || done.now() == value + 1);
    };
    round(1);
    assert_eq!((pairs(&b.s.free), pairs(&b.s.ready)), ([2, 1], [0, 0]));
    // Nobody made them ready: whoever wants one begins it.
    round(3);
    assert_eq!((lock(&b.s.pairs).len(), b.s.counts.unready.load(Relaxed)), (3, 3));
    // The thread that does it, from now on (it ends with the process).
    let s = b.s.clone();
    std::thread::spawn(move || s.make_ready());
    b.until("they are ready", || pairs(&b.s.ready) == [2, 1]);
    round(5);
    b.until("they are ready again", || pairs(&b.s.ready) == [2, 1] && pairs(&b.s.free) == [0, 0]);
    round(7);
    assert_eq!((lock(&b.s.pairs).len(), b.s.counts.unready.load(Relaxed)), (3, 3), "none was made, none begun by who wanted it");
    assert_eq!(b.has(3), [5; 3]);
    b.quiet();
}

/// For a game that stands still: also while somebody has a queue, and nobody is waited for.
#[test]
fn how_far_the_card_has_come_can_be_said() {
    let Some(b) = Bench::new() else { return };
    let done = Arc::new(Word::default());
    b.s.go(0, vec![b.copy(false, 0, 1)]);
    b.s.signal(0, &done, 1);
    b.until("the batch", || done.now() == 1);
    assert_eq!(b.s.how_far(), "the card is there, and its queues have come to signal 1 of 1; 0 of 0; 0 of 0; 0 of 0; 0 of 0");
    // The second of them waits for a word that nobody writes.
    let never = AtomicU64::new(0);
    b.s.go(1, vec![Order::Wait { address: never.as_ptr() as u64, value: 1 }, b.copy(true, 0, 1)]);
    b.s.signal(1, &done, 2);
    let held = lock(&b.s.cards[2].going);
    assert_eq!(b.s.how_far(), "the card is there, and its queues have come to signal 1 of 1; 0 of 1; 0, and somebody is just handing it work; 0 of 0; 0 of 0");
    drop(held);
    b.s.told(never.as_ptr() as u64, 1);
    b.until("the dispatches' batch", || done.now() == 2);
    b.quiet();
}

#[test]
fn queues_wait_for_each_others_words_whichever_comes_first() {
    let Some(b) = Bench::new() else { return };
    let words = [AtomicU64::new(0), AtomicU64::new(0)];
    let at = [words[0].as_ptr() as u64, words[1].as_ptr() as u64];
    b.put(&[7, 0, 0, 0]);
    // The one that waits is given to its queue first; and the third for a word of the second's.
    b.s.go(2, vec![Order::Wait { address: at[1], value: 3 }, b.copy(true, 2, 3)]);
    b.s.sent(2);
    b.s.go(1, vec![Order::Wait { address: at[0], value: 3 }, b.copy(true, 1, 2), Order::Write { address: at[1], value: 3 }]);
    b.s.sent(1);
    // (Their batches end before what they wait for is given to anybody.)
    let done: [Arc<Word>; 3] = Default::default();
    b.s.signal(1, &done[1], 12);
    b.s.signal(2, &done[2], 13);
    std::thread::sleep(Duration::from_millis(20));
    b.s.land();
    assert_eq!(words[1].load(Relaxed), 0, "it ran before what it waits for");
    assert!(done.iter().all(|d| d.now() == 0), "a batch is through that has not begun");
    b.s.go(0, vec![b.copy(false, 0, 1), Order::Write { address: at[0], value: 3 }, Order::Note { address: at[0] + 4, value: 9 }]);
    b.s.signal(0, &done[0], 11);
    b.until("the queues are not through", || done.iter().map(|d| d.now()).eq([11, 12, 13]));
    assert_eq!(b.has(4), [7; 4]);
    assert_eq!(words.each_ref().map(|w| w.load(Relaxed)), [3 | 9 << 32, 3], "what the processor finds in memory");
    // (Two were waited for before anybody was seen to write them; nothing is left of that.)
    let s = &b.s.signals;
    assert_eq!([&s.waits, &s.writes, &s.strange, &s.fell, &s.gone].map(|c| c.load(Relaxed)), [2, 2, 2, 0, 0]);
    b.until("words are late for ever", || !s.any_late());
    // Everything of a batch goes out in as few calls as its waits and writes allow.
    let before = b.s.counts.calls[0].load(Relaxed);
    b.s.go(0, vec![b.copy(false, 0, 1), b.copy(false, 1, 2)]);
    b.s.go(0, vec![b.copy(false, 2, 3), Order::Write { address: at[0], value: 4 }, b.copy(false, 0, 1)]);
    b.s.sent(0);
    assert_eq!(b.s.counts.calls[0].load(Relaxed), before + 2);
    b.s.signal(0, &done[0], 12);
    b.until("the second batch", || done[0].now() == 12);
    assert_eq!(words[0].load(Relaxed), 4 , "the whole word is written");
    b.quiet();
}

/// A list of ours that went on over the end of one of the engine's: a word between that place and where it runs is seen, one behind it is no matter.
#[test]
fn a_word_where_a_list_went_on_is_seen() {
    let Some(b) = Bench::new() else { return };
    let word = AtomicU64::new(0);
    let address = word.as_ptr() as u64;
    let done: Arc<Word> = Arc::default();
    let said = || [&b.s.counts.over, &b.s.counts.between, &b.s.counts.ended, &b.s.counts.others].map(|c| c.load(Relaxed));
    // (Numbers no other test's lists have, and kinds no list of the engine's has.)
    let [word_stood, batch_ended] = [[0x7e57_0001, 0x7e57_0002], [0x7e57_0002, 0x7e57_0001]];
    let [first, second, third] = [1, 2, 3].map(|n| u64::MAX - n);
    let named = |name: u64| match b.copy(false, 0, 1) {
        Order::Run(mut open) => {
            open.name = name;
            Order::Run(open)
        }
        other => other,
    };
    b.put(&[3, 0]);
    assert!(!b.s.line().contains("went on over"));
    b.s.go(0, vec![Order::Over(first, Some(word_stood))]);
    b.s.go(0, vec![Order::Over(first, Some(word_stood)), named(first), Order::Write { address, value: 1 }]);
    assert_eq!(said(), [2, 0, 0, 0]);
    assert!(!hooks::ends_at(word_stood), "it ran before the word");
    // A word between them: from here on ours ends at that change of kind, and at no other.
    b.s.go(0, vec![Order::Over(second, Some(word_stood)), Order::Write { address, value: 2 }, named(second)]);
    assert_eq!(said(), [3, 1, 0, 0]);
    assert!(hooks::ends_at(word_stood) && !hooks::ends_at(batch_ended));
    // The end of a batch is one, too.
    b.s.go(0, vec![Order::Over(first, Some(batch_ended))]);
    b.s.signal(0, &done, 1);
    assert_eq!(said(), [4, 1, 1, 0]);
    assert!(hooks::ends_at(batch_ended));
    // Somebody else's list between them, and another's place in front of where the first one runs.
    b.s.go(0, vec![named(first), Order::Over(second, None), named(third), named(second), Order::Over(second, None), Order::Over(third, None), named(third), named(second)]);
    assert_eq!(said(), [7, 1, 1, 2]);
    assert!(b.s.line().contains("over 7 places where the engine closed its own, and there stood 1 words, 1 ends of a batch and 2 lists of others"), "{}", b.s.line());
    b.s.signal(0, &done, 2);
    b.until("the batches", || done.now() == 2);
    assert_eq!((b.has(2), said()), (vec![3, 3], [7, 1, 1, 2]));
    b.quiet();
}

/// With `XIAOHU_NATIVE_SECOND_QUEUE_LISTS_GO_ON=3` a batch end or a word for another queue that stands behind a place a list went on over is held back until that list
/// has run, so neither the first frame nor another queue reads early; a wasted list or a wait behind a held write releases it instead of hanging.
#[test]
fn signals_behind_a_list_that_went_on_wait_for_it() {
    let Some(b) = Bench::new() else { return };
    TEST_HOLDS.set(true);
    let words = [AtomicU64::new(0), AtomicU64::new(0)];
    let at = words.each_ref().map(|w| w.as_ptr() as u64);
    let done: [Arc<Word>; 2] = Default::default();
    let said = || [&b.s.counts.over, &b.s.counts.between, &b.s.counts.ended, &b.s.counts.others, &b.s.counts.held].map(|c| c.load(Relaxed));
    // (Numbers and kinds no other test uses.)
    let [batch_held, write_held] = [[0x7e57_0003, 0x7e57_0004], [0x7e57_0004, 0x7e57_0003]];
    let [first, second, third, fourth, fifth] = [4, 5, 6, 7, 8].map(|n| u64::MAX - n);
    let named = |name: u64, compute: bool, from: u64, to: u64| match b.copy(compute, from, to) {
        Order::Run(mut open) => {
            open.name = name;
            Order::Run(open)
        }
        other => other,
    };

    // End of a batch behind `Order::Over`: held until `first` runs, so `done[0]` reaches 1 only after `first`'s copy is visible.
    b.put(&[9, 0, 0]);
    b.s.go(0, vec![Order::Over(first, Some(batch_held))]);
    b.s.signal(0, &done[0], 1);
    std::thread::sleep(Duration::from_millis(20));
    b.s.land();
    assert_eq!((done[0].now(), b.has(2)), (0, vec![9, 0]), "the batch ended before the list that went on ran");
    assert!(hooks::ends_at(batch_held));
    b.s.go(0, vec![named(first, false, 0, 1)]);
    b.s.sent(0);
    b.until("the held batch", || done[0].now() == 1);
    assert_eq!((b.has(2), said()), (vec![9, 9], [1, 0, 1, 0, 1]));

    // A word for another queue behind `Order::Over`: held until `second` runs, so queue 1 reads what `second` wrote, not what was there before.
    b.put(&[7, 0, 0]);
    b.s.go(1, vec![Order::Wait { address: at[0], value: 1 }, b.copy(true, 1, 2)]);
    b.s.signal(1, &done[1], 1);
    b.s.go(0, vec![Order::Over(second, Some(write_held)), Order::Write { address: at[0], value: 1 }]);
    b.s.sent(0);
    std::thread::sleep(Duration::from_millis(20));
    b.s.land();
    assert_eq!((done[1].now(), words[0].load(Relaxed)), (0, 0), "the other queue ran before the list that went on");
    assert!(hooks::ends_at(write_held));
    b.s.go(0, vec![named(second, false, 0, 1)]);
    b.s.signal(0, &done[0], 2);
    b.until("both queues behind the held word", || done[0].now() == 2 && done[1].now() == 1);
    assert_eq!((b.has(3), words[0].load(Relaxed), said()), (vec![7, 7, 7], 1, [2, 1, 1, 0, 2]));

    // A list that is wasted releases what was held for it, and does not count as held until the list ran.
    b.s.go(0, vec![Order::Over(third, None)]);
    b.s.signal(0, &done[0], 3);
    assert_eq!(done[0].now(), 2);
    let wasted = match named(third, false, 0, 1) {
        Order::Run(open) => open,
        _ => unreachable!(),
    };
    b.s.waste(wasted);
    b.until("a wasted list frees its held batch", || done[0].now() == 3);
    assert_eq!(said(), [3, 1, 2, 0, 2]);

    // And one already wasted before its `Order::Over` arrives does not hold a batch behind it either.
    let already = match named(fifth, false, 0, 1) {
        Order::Run(open) => open,
        _ => unreachable!(),
    };
    b.s.waste(already);
    b.s.go(0, vec![Order::Over(fifth, None)]);
    b.s.signal(0, &done[0], 4);
    b.until("an already-wasted list holds nothing", || done[0].now() == 4);
    assert_eq!(said(), [4, 1, 2, 0, 2]);

    // A wait behind a held write releases the write first instead of deadlocking.
    b.s.go(0, vec![Order::Over(fourth, None), Order::Write { address: at[1], value: 1 }, Order::Wait { address: at[1], value: 1 }, named(fourth, false, 0, 1)]);
    b.s.signal(0, &done[0], 5);
    b.until("a wait behind a held write does not hang", || done[0].now() == 5);
    assert_eq!((words[1].load(Relaxed), said()), (1, [5, 3, 2, 0, 2]));
    assert!(b.s.line().contains("2 held until the list ran"), "{}", b.s.line());
    TEST_HOLDS.set(false);
    b.quiet();
}

/// A list that went on and never comes holds nobody up for long; one that was thrown away nobody at all, however often it went on before.
#[test]
fn what_is_held_is_let_go_in_the_end() {
    let Some(b) = Bench::new() else { return };
    TEST_HOLDS.set(true);
    let done: Arc<Word> = Arc::default();
    let said = || [&b.s.counts.held, &b.s.counts.early].map(|c| c.load(Relaxed));
    // (Numbers no other test's lists have.)
    let [never, thrown_away] = [9, 10].map(|n| u64::MAX - n);
    assert!(!b.s.lets_go(), "nothing is held");
    b.s.go(0, vec![Order::Over(never, None)]);
    b.s.signal(0, &done, 1);
    assert!(b.s.lets_go() && said() == [0, 0]);
    std::thread::sleep(HELD);
    assert!(!b.s.lets_go());
    b.until("the list that never came", || done.now() == 1);
    // It is thrown away between two of its places.
    b.s.go(0, vec![Order::Over(thrown_away, None)]);
    b.s.signal(0, &done, 2);
    lock(&b.s.wasted_over).push_back(thrown_away);
    b.s.any_wasted.store(true, Release);
    b.s.go(0, vec![Order::Over(thrown_away, None)]);
    b.until("the list that was thrown away", || done.now() == 2);
    assert_eq!(said(), [0, 2]);
    TEST_HOLDS.set(false);
    b.quiet();
}

/// A held signal that times out behind a known change of kind teaches that change alone instead of disabling `lists_go_on` globally.
#[test]
fn held_timeout_with_known_change_learns_that_change() {
    let Some(b) = Bench::new() else { return };
    TEST_HOLDS.set(true);
    let done: Arc<Word> = Arc::default();
    let timed_out = [0x7e57_0005, 0x7e57_0006];
    let name = u64::MAX - 11;
    assert!(!hooks::ends_at(timed_out));
    b.s.go(0, vec![Order::Over(name, Some(timed_out))]);
    {
        let mut g = lock(&b.s.cards[0].going);
        b.s.hold(&mut g, Held::Signal { word: done.clone(), value: 1 });
    }
    std::thread::sleep(HELD);
    assert!(!b.s.lets_go());
    b.until("the timed-out held batch", || done.now() == 1);
    assert!(hooks::ends_at(timed_out));
    assert_eq!(b.s.counts.early.load(Relaxed), 1);
    TEST_HOLDS.set(false);
    b.quiet();
}

#[test]
fn a_queue_does_not_wait_for_what_it_is_behind_already() {
    let Some(b) = Bench::new() else { return };
    TEST_SPARES.set(true);
    let words = [AtomicU64::new(0), AtomicU64::new(0)];
    let at = words.each_ref().map(|w| w.as_ptr() as u64);
    let done: [Arc<Word>; 3] = Default::default();
    let calls = |which: usize| b.s.counts.calls[which].load(Relaxed);
    let waits = || [&b.s.signals.waits, &b.s.signals.spared].map(|c| c.load(Relaxed));
    b.put(&[7, 0, 0, 0, 0, 0]);
    // Its own word: what comes behind the wait goes out with what is in front of it.
    b.s.go(0, vec![b.copy(false, 0, 1), Order::Write { address: at[0], value: 3 }, b.copy(false, 1, 2), Order::Wait { address: at[0], value: 3 }, b.copy(false, 2, 3)]);
    b.s.signal(0, &done[0], 1);
    b.until("the first batch", || done[0].now() == 1);
    assert_eq!((calls(0), waits()), (2, [0, 1]));
    // Another's: waited for once, and it does wait.
    b.s.go(1, vec![Order::Wait { address: at[1], value: 5 }, b.copy(true, 3, 4), Order::Wait { address: at[1], value: 5 }, b.copy(true, 4, 5)]);
    b.s.signal(1, &done[1], 1);
    std::thread::sleep(Duration::from_millis(20));
    b.s.land();
    assert_eq!((done[1].now(), calls(1), waits()), (0, 1, [1, 2]));
    // A later value is another wait.
    b.s.go(1, vec![Order::Wait { address: at[1], value: 6 }, b.copy(true, 5, 0)]);
    b.s.signal(1, &done[1], 2);
    b.s.told(at[1], 5);
    b.until("the second batch", || done[1].now() == 1);
    b.s.told(at[1], 6);
    b.until("the third batch", || done[1].now() == 2);
    assert_eq!((b.has(6), waits()), (vec![7; 6], [2, 2]));
    // What a word says by now nobody has to wait for.
    b.s.go(2, vec![Order::Wait { address: at[1], value: 6 }, b.copy(true, 0, 1)]);
    b.s.signal(2, &done[2], 1);
    b.until("the other queue", || done[2].now() == 1);
    assert_eq!(waits(), [2, 3]);
    // A word that fell is waited for as ever.
    b.s.go(0, vec![Order::Write { address: at[0], value: 1 }, Order::Wait { address: at[0], value: 1 }, b.copy(false, 0, 1)]);
    b.s.signal(0, &done[0], 2);
    b.until("behind the word that fell", || done[0].now() == 2);
    assert_eq!(waits(), [3, 3]);
    TEST_SPARES.set(false);
    assert!(b.s.line().contains("3 waits spared"), "{}", b.s.line());
    b.quiet();
}

#[test]
fn a_queue_waits_for_what_the_processor_writes() {
    for which in [0, 3] {
        for_the_processor(which);
    }
}

fn for_the_processor(which: usize) {
    let Some(b) = Bench::new() else { return };
    let words = [AtomicU64::new(0), AtomicU64::new(0)];
    let at = words.each_ref().map(|w| w.as_ptr() as u64);
    b.put(&[5, 0]);
    let done: Arc<Word> = Arc::default();
    let waits = |address: u64, value| {
        b.s.go(which, vec![Order::Wait { address, value }, b.copy(which != 0, 0, 1)]);
        b.s.signal(which, &done, value);
        std::thread::sleep(Duration::from_millis(20));
        b.s.land();
        assert_ne!(done.now(), value, "it did not wait");
    };
    // We are told of the first word.
    waits(at[0], 1);
    words[0].store(1, Release);
    b.s.told(at[0], 1);
    b.until("the word was told", || done.now() == 1);
    waits(at[0], 2);
    b.s.told(at[0], 2);
    b.until("the word was told again", || done.now() == 2);
    // Of the second nobody says anything: it is looked at.
    waits(at[1], 3);
    assert!(b.s.signals.any_late());
    words[1].store(4, Release);
    b.until("the word was looked at", || done.now() == 3);
    assert_eq!(b.has(2), [5, 5]);
    // One that was reached long ago holds nobody up.
    b.s.go(which, vec![Order::Wait { address: at[1], value: 4 }, b.copy(which != 0, 0, 1)]);
    b.s.signal(which, &done, 4);
    b.until("a word that was there", || done.now() == 4);
    b.quiet();
}

/// The engine's words lie in a heap of more than a gigabyte. (Asked what is at such an address, Windows walks to the heap's end: a frame took
/// 110 ms instead of 20, two for every word.)
#[test]
fn a_word_in_a_large_heap_is_looked_at_in_no_time() {
    use windows::Win32::System::Memory::*;
    const BYTES: usize = 256 << 20;
    let Some(b) = Bench::new() else { return };
    // SAFETY: memory of our own, given back below; a word in it.
    let word = unsafe {
        let heap = VirtualAlloc(None, BYTES, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
        assert!(!heap.is_null());
        for page in (0..BYTES).step_by(4096) {
            heap.cast::<u8>().add(page).write(1);
        }
        heap.cast::<u64>().write(0);
        AtomicU64::from_ptr(heap.cast())
    };
    let done: Arc<Word> = Arc::default();
    b.put(&[4, 0]);
    // For one that waits, and for one that the card wrote.
    b.s.go(0, vec![Order::Wait { address: word.as_ptr() as u64, value: 1 }, b.copy(false, 0, 1)]);
    b.s.signal(0, &done, 1);
    let best = |f: &dyn Fn()| {
        let took = |_| {
            let began = Instant::now();
            f();
            began.elapsed()
        };
        (0..20).map(took).min().unwrap()
    };
    let looks = best(&|| _ = b.s.land());
    assert!(looks < Duration::from_micros(150), "{looks:?} for a look at a word");
    word.store(1, Release);
    b.until("the word was looked at", || done.now() == 1);
    b.s.go(0, vec![Order::Write { address: word.as_ptr() as u64, value: 2 }]);
    b.s.signal(0, &done, 2);
    b.until("a batch that writes", || done.now() == 2);
    assert_eq!(word.load(Relaxed), 2);
    b.quiet();
    // SAFETY: nobody looks there any more.
    unsafe { VirtualFree(word.as_ptr().cast(), 0, MEM_RELEASE).unwrap() };
}

#[test]
fn lists_are_used_again_when_their_batch_is_through() {
    let Some(b) = Bench::new() else { return };
    let done: Arc<Word> = Arc::default();
    b.put(&[1, 2, 3]);
    for round in 1..=4 {
        b.s.go(0, (0..3).map(|_| b.copy(false, 0, 1)).collect());
        b.s.signal(0, &done, round);
        b.until("a round", || done.now() == round);
    }
    assert_eq!(lock(&b.s.pairs).len(), 3, "the lists of the first round do for all");
    // A list for dispatches does not go to the queue for graphics; one that is not to run is free again at once.
    b.s.go(0, vec![b.copy(true, 0, 1)]);
    b.s.forgotten(vec![b.copy(false, 0, 1), Order::Write { address: 0, value: 1 }]);
    b.s.waste(match b.copy(false, 0, 1) {
        Order::Run(o) => o,
        _ => unreachable!(),
    });
    // And one for a list of the engine's that is none of ours.
    let nobody = 5usize;
    match b.copy(false, 0, 1) {
        Order::Run(o) => b.s.send(o, std::ptr::from_ref(&nobody) as usize),
        _ => unreachable!(),
    }
    let c = &b.s.counts;
    assert_eq!([&c.wrong, &c.stale, &c.nowhere].map(|c| c.load(Relaxed)), [1, 1, 1]);
    assert_eq!(b.s.free.each_ref().map(|f| lock(f).len()), [3, 1]);
    assert!(b.s.line().contains("12+0+0+0+0 run in 4+0+0+0+0 calls"), "{}", b.s.line());
    b.quiet();
}

#[test]
fn who_sleeps_on_a_word_is_woken() {
    let waits = || super::WAITS.iter().map(|n| n.load(Relaxed)).collect::<Vec<_>>();
    let word: Arc<Word> = Arc::default();
    // (It counts in 56 bits: this is one before the count begins anew.)
    word.reached((1 << 56) - 1);
    let before = waits();
    word.wait((1 << 56) - 3);
    let sleeper = {
        let word = word.clone();
        std::thread::spawn(move || {
            let began = Instant::now();
            word.wait(1);
            began.elapsed()
        })
    };
    // (Not so long that it looks by itself.)
    std::thread::sleep(Duration::from_millis(10));
    word.reached(1 << 56);
    std::thread::sleep(Duration::from_millis(5));
    word.reached(1 << 56 | 1);
    let slept = sleeper.join().unwrap();
    assert!((Duration::from_millis(10)..Duration::from_millis(1000)).contains(&slept), "{slept:?}");
    let new: Vec<_> = waits().iter().zip(before).map(|(a, b)| a - b).collect();
    assert_eq!((new[0], new[1], new[2] + new[3]), (1, 0, 1), "{new:?}");
}

/// What lists use may go when none is begun that the card is not through with, and none is begun meanwhile.
#[test]
fn nothing_is_recorded_or_runs_while_something_goes() {
    let Some(b) = Bench::new() else { return };
    let still = |f: &mut dyn FnMut()| {
        let (began, mut ran) = (Instant::now(), 0);
        let how = b.s.still(&mut || {
            ran += 1;
            f();
        });
        assert_eq!(ran, usize::from(how.is_ok()));
        (how, began.elapsed())
    };
    b.put(&[7, 0]);
    assert_eq!(still(&mut || {}).0, Ok(()));
    // Not sent yet: another thread may be about to, but nobody waits for that for long.
    let list = b.copy(false, 0, 1);
    let (how, took) = still(&mut || {});
    assert!(how == Err([1, 0]) && (UNSENT..THROUGH / 2).contains(&took), "{how:?} {took:?}");
    // Sent, and behind a word that somebody writes in a while.
    let word = Box::leak(Box::new(AtomicU64::new(0)));
    let done: Arc<Word> = Arc::default();
    b.s.go(0, vec![Order::Wait { address: word.as_ptr() as u64, value: 1 }, list]);
    b.s.signal(0, &done, 1);
    let s = b.s.clone();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        word.store(1, Relaxed);
        s.told(word.as_ptr() as u64, 1);
        // (What the thread that follows the queues does.)
        while done.now() == 0 {
            s.land();
        }
    });
    // Who wants to begin one meanwhile has to wait.
    let (s, asks, has) = (b.s.clone(), Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let theirs = (asks.clone(), has.clone());
    let mut other = None;
    let (how, took) = still(&mut || {
        let (s, (asks, has)) = (s.clone(), theirs.clone());
        other = Some(std::thread::spawn(move || {
            asks.store(1, Release);
            let open = s.open(false).unwrap();
            has.store(1, Release);
            open
        }));
        while theirs.0.load(Acquire) == 0 {
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(theirs.1.load(Acquire), 0, "a list was begun");
    });
    assert!(how == Ok(()) && took >= Duration::from_millis(40), "it was not through: {how:?} {took:?}");
    writer.join().unwrap();
    assert_eq!(b.has(2), [7, 7]);
    let open = other.expect("it ran").join().unwrap();
    assert_eq!((asks.load(Acquire), has.load(Acquire)), (1, 1));
    // That one counts from now on, until it is clear that it will not run.
    assert_eq!(still(&mut || {}).0, Err([1, 0]));
    b.s.waste(open);
    assert_eq!(still(&mut || {}).0, Ok(()));
    b.quiet();
}

/// Something a list may have in it goes when the card is through with all that were begun before that was taken away.
#[test]
fn it_is_known_when_all_lists_of_a_time_are_through() {
    let Some(b) = Bench::new() else { return };
    b.put(&[7, 0]);
    let early = Instant::now();
    let list = b.copy(false, 0, 1);
    let then = Instant::now();
    assert!(b.s.through(early) && !b.s.through(then));
    let done: Arc<Word> = Arc::default();
    b.s.go(0, vec![list]);
    b.s.signal(0, &done, 1);
    while done.now() == 0 {
        b.s.land();
    }
    assert!(b.s.through(then) && b.has(2) == [7, 7]);
    // Another in the same memory is another.
    let open = b.s.open(false).unwrap();
    assert!(open.number == 0 && b.s.through(then) && !b.s.through(Instant::now()));
    b.s.waste(open);
    assert!(b.s.through(Instant::now()));
    b.quiet();
}

/// A list whose end failed stays open, and its memory cannot be used again. (The thread that readies lists took that for the end of the device and
/// stopped for good: every list was made anew from then on, and none was ever ready.)
#[test]
fn a_list_that_did_not_close_is_replaced() {
    let Some(b) = Bench::new() else { return };
    for compute in [false, true] {
        let open = b.s.open(compute).unwrap();
        let (number, list) = (open.number, open.list.clone());
        b.s.waste(open);
        assert!(b.s.all_ready());
        let open = b.s.open(compute).unwrap();
        assert!(open.number == number && open.list != list);
        // SAFETY: a list of ours with nothing in it.
        unsafe { open.list.Close() }.expect("it is a new one, and open");
        b.s.waste(open);
        // (And that one is begun again as ever.)
        assert!(b.s.all_ready());
    }
}

/// Memory that is refused for a moment is no end of the device: the thread that readies lists goes on, and no list is lost.
#[test]
fn a_refusal_does_not_end_the_thread_that_readies_lists() {
    let Some(b) = Bench::new() else { return };
    let open = b.s.open(false).unwrap();
    let number = open.number;
    // SAFETY: a list of ours with nothing in it.
    unsafe { open.list.Close() }.unwrap();
    b.s.waste(open);
    // Whoever records is refused: the list is there for the next one.
    b.s.refuses.store(1, Relaxed);
    assert!(b.s.open(false).is_err());
    assert_eq!(*lock(&b.s.free[0]), [number]);
    // The thread is, twice. (It ends with the process.)
    b.s.refuses.store(2, Relaxed);
    let s = b.s.clone();
    std::thread::spawn(move || s.make_ready());
    b.until("it is ready all the same", || *lock(&b.s.ready[0]) == [number]);
    assert_eq!(b.s.refuses.load(Relaxed), 0);
    b.quiet();
}

/// With the thread that follows them.
#[test]
fn a_thread_follows_the_queues() {
    let Some(b) = Bench::new() else { return };
    let s = b.s.clone();
    // (It goes on until the test's process ends.)
    std::thread::spawn(move || s.work());
    let word = Box::leak(Box::new(AtomicU64::new(0)));
    let done: Arc<Word> = Arc::default();
    b.put(&[8, 0]);
    let began = Instant::now();
    for n in 1..=200u64 {
        b.s.go(1, vec![b.copy(true, 0, 1), Order::Write { address: word.as_ptr() as u64, value: n }]);
        b.s.signal(1, &done, n);
        while done.now() < n {
            assert!(began.elapsed() < Duration::from_secs(10), "batch {n}");
            std::hint::spin_loop();
        }
        assert_eq!(word.load(Relaxed), n, "a batch is through before a word it wrote is in memory");
    }
    println!("{:.0} us for a batch there and back", began.elapsed().as_micros() as f64 / 200.0);
    b.quiet();
}

#[test]
fn submit_batch_coalesces_back_to_back_runs_with_identical_results() {
    let Some(b) = Bench::new() else { return };
    let done: Arc<Word> = Arc::default();

    // Baseline (OFF): three separate sent() calls -> three ExecuteCommandLists calls.
    crate::engine::parts::TEST_SUBMIT_BATCH.set(Some(false));
    b.put(&[42, 0, 0, 0]);
    let calls_before = b.s.counts.calls[0].load(Relaxed);
    b.s.go(0, vec![b.copy(false, 0, 1)]);
    b.s.sent(0);
    b.s.go(0, vec![b.copy(false, 1, 2)]);
    b.s.sent(0);
    b.s.go(0, vec![b.copy(false, 2, 3)]);
    b.s.sent(0);
    b.s.signal(0, &done, 1);
    b.until("baseline batch", || done.now() == 1);
    assert_eq!(b.s.counts.calls[0].load(Relaxed) - calls_before, 3);
    let baseline = b.has(4);
    assert_eq!(baseline, [42, 42, 42, 42]);

    // With SUBMIT_BATCH ON: three separate sent() calls coalesce into one ExecuteCommandLists at signal().
    crate::engine::parts::TEST_SUBMIT_BATCH.set(Some(true));
    b.put(&[42, 0, 0, 0]);
    let calls_before = b.s.counts.calls[0].load(Relaxed);
    b.s.go(0, vec![b.copy(false, 0, 1)]);
    b.s.sent(0);
    b.s.go(0, vec![b.copy(false, 1, 2)]);
    b.s.sent(0);
    b.s.go(0, vec![b.copy(false, 2, 3)]);
    b.s.sent(0);
    assert_eq!(b.s.counts.calls[0].load(Relaxed), calls_before, "buffered until sync boundary");
    b.s.signal(0, &done, 2);
    assert_eq!(b.s.counts.calls[0].load(Relaxed) - calls_before, 1, "all three flushed in one ExecuteCommandLists");
    b.until("batched result", || done.now() == 2);
    assert_eq!(b.has(4), baseline, "bit-for-bit identical GPU result");

    // flush_all() (Present / still()) flushes buffered lists even without a signal.
    b.put(&[99, 0, 0, 0]);
    let calls_before = b.s.counts.calls[0].load(Relaxed);
    b.s.go(0, vec![b.copy(false, 0, 1)]);
    b.s.sent(0);
    assert_eq!(b.s.counts.calls[0].load(Relaxed), calls_before);
    b.s.flush_all();
    assert_eq!(b.s.counts.calls[0].load(Relaxed) - calls_before, 1);
    b.s.signal(0, &done, 3);
    b.until("flushed batch", || done.now() == 3);
    assert_eq!(b.has(2), [99, 99]);

    // Exceeding BATCH_MAX flushes automatically inside sent().
    let calls_before = b.s.counts.calls[0].load(Relaxed);
    for _ in 0..BATCH_MAX {
        b.s.go(0, vec![b.copy(false, 0, 1)]);
        b.s.sent(0);
    }
    assert_eq!(b.s.counts.calls[0].load(Relaxed) - calls_before, 1, "flushed at BATCH_MAX");
    b.s.signal(0, &done, 4);
    b.until("cap batch", || done.now() == 4);

    crate::engine::parts::TEST_SUBMIT_BATCH.set(None);
    b.quiet();
}

#[test]
fn sixth_watchdog_waits_for_ready_fence_before_starting_timeout() {
    let t0 = Instant::now();
    // Graphics queue backed up for 2 s before reaching `sixth.ready`: watchdog must NOT arm or fire.
    let (started, expired) = sixth_watchdog_step(0, 1, None, t0 + Duration::from_secs(2), SIXTH_LIMIT);
    assert_eq!((started, expired), (None, false));

    // Once `sixth.ready` lands at t0 + 2 s, the 500 ms clock starts there.
    let t_ready = t0 + Duration::from_secs(2);
    let (started, expired) = sixth_watchdog_step(1, 1, None, t_ready, SIXTH_LIMIT);
    assert_eq!((started, expired), (Some(t_ready), false));

    // 499 ms after ready: still waiting.
    let (started2, expired) = sixth_watchdog_step(1, 1, started, t_ready + Duration::from_millis(499), SIXTH_LIMIT);
    assert_eq!((started2, expired), (Some(t_ready), false));

    // 500 ms after ready: watchdog expires.
    let (started3, expired) = sixth_watchdog_step(1, 1, started, t_ready + SIXTH_LIMIT, SIXTH_LIMIT);
    assert_eq!((started3, expired), (Some(t_ready), true));
}
