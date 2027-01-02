//! Our lists on the card's queues, in the engine's order (`docs/PC_RENDER.md`, "Submission").
//!
//! The engine takes lists, closes them, publishes them in batches, and a thread of its own gives those to its queues. It still does, but the
//! lists and queues it has are ours ([`super::objects`]). A list of the engine's is no more than an order: which lists of ours run, which
//! word it waits for, which it writes behind that ([`Order`]). Its five queues are five of the card's, and each gets that order as it is.
//! (With one of the card's for the four that only have dispatches a frame took as long; and what waits there for a word that is written later
//! has to be held back here, for a queue that waits does nothing else.)
//!
//! **Words.** The engine's queues wait for each other with words in memory whose values only rise. On the card each is a fence
//! ([`Signals`]): the write is a signal, the wait a wait, and either may come first. The memory follows when the card has come that far,
//! which a thread sees to ([`Submission::work`]): the engine's processor looks at some, and at the words of the batches.
//!
//! A list and its memory are used again when the card is through with their batch. What was used last is used next, so that few are in use. To begin
//! them anew takes the driver up to half a millisecond after a long list, so a thread of its own does it ahead ([`Submission::make_ready`]).
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::AcqRel, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, INFINITE, SetEvent, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST, WaitForSingleObject, WaitOnAddress,
    WakeByAddressAll,
};
use windows::core::Interface;

use super::clock;
use super::files::word;
use super::hooks::Kinds;
use super::labels;
use super::mapper::Mapper;
use super::objects;
use super::porter;
use super::recorder::{Lists, Open};
use super::slow::{self, On};
use crate::d3d::err;
use crate::engine::faces;

/// The engine's queues: the one for graphics, four for dispatches alone.
pub(crate) const QUEUES: usize = 5;
const _: () = assert!(QUEUES + 1 < super::mapper::QUEUE_SLOTS);
/// How often words are looked at that no signal of a batch tells of (milliseconds).
const LOOK: u32 = 1;

/// Maximum lists buffered on one queue under [`crate::engine::parts::SUBMIT_BATCH`] before flushing even without a sync boundary.
const BATCH_MAX: usize = 16;

/// How long [`Submission::still`] waits for the card, and for lists that are not sent yet: another thread may be about to.
const THROUGH: Duration = Duration::from_millis(500);
const UNSENT: Duration = Duration::from_millis(20);
/// How long [`Submission::make_ready`] leaves the driver alone that refused it a list.
const REFUSED: Duration = Duration::from_millis(100);
/// The most something is held back for a list that went on ([`Held`]): should that never come, it costs a moment and not the game.
const HELD: Duration = Duration::from_millis(500);
/// Bounded GPU wait limit for the dedicated sixth compute queue (`sun_tiled_queue`): if it does not finish in time, CPU-signal its fence and fall back.
const SIXTH_LIMIT: Duration = Duration::from_millis(500);

#[cfg(test)]
thread_local! {
    /// [`spares_waits`] on this thread.
    static TEST_SPARES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// [`holds_signals`] on this thread.
    static TEST_HOLDS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `XIAOHU_NATIVE_PC_WAITS_SPARED=1` (the part `waits_spared`; off until it is measured): a queue is not told to wait for a word whose value it is behind already, because the word says it by
/// now, or because the same queue wrote it or waited for it before. Each such wait costs a call and cuts the lists around it apart.
/// (Whose idea it is: CREDITS.md. Of its four cases these are the three that need no reckoning of what other queues are behind.)
fn spares_waits() -> bool {
    #[cfg(test)]
    if TEST_SPARES.get() {
        return true;
    }
    crate::engine::parts::WAITS_SPARED.on()
}

/// Whether `Signal::behind` is kept up to date (including during held-off turns of `waits_spared`, so the first frame of an on-turn is accurate).
fn tracks_behind() -> bool {
    #[cfg(test)]
    if TEST_SPARES.get() {
        return true;
    }
    crate::engine::parts::WAITS_SPARED.is_asked_for()
}

/// Whether a word written for another queue or the end of a batch is held back until a list that went on over an earlier place has run (`XIAOHU_NATIVE_SECOND_QUEUE_LISTS_GO_ON=3`).
fn holds_signals() -> bool {
    #[cfg(test)]
    if TEST_HOLDS.get() {
        return true;
    }
    super::hooks::holds_signals()
}

pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One thing the engine's list has its queue do.
pub(crate) enum Order {
    /// Run a list of ours.
    Run(Open),
    /// Go on when the word there is at least so much.
    Wait { address: u64, value: u64 },
    /// Write it when all before is done. Others may wait for it.
    Write { address: u64, value: u64 },
    /// The same for a word nobody waits for: it may be late.
    Note { address: u64, value: u32 },
    /// The list of ours with this number went on over this place, where the engine closed its own for one of another kind. It runs later.
    Over(u64, Option<Kinds>),
    /// Run a compute list on the dedicated sixth queue after the graphics work before it (`sun_tiled_queue`).
    Beside { open: Open, slot: u64 },
    /// Make the graphics queue wait for any pending sixth-queue work before the commands that follow (`sun_tiled_queue`).
    JoinBeside(Option<u64>),
}

/// The most a thread sleeps on a word before it looks again by itself (milliseconds): should nobody wake it, that costs a moment and not the game.
const ASLEEP: u32 = 25;

/// How the engine's threads waited for words of ours: over at once, soon, by our call, by the time ([`ASLEEP`]); how long they slept in all.
static WAITS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static SLEPT: AtomicU64 = AtomicU64::new(0);
/// Longest GPU list latency (begin -> fence completion, microseconds) since the last frame was shown.
static FRAME_LONGEST: AtomicU64 = AtomicU64::new(0);

/// Returns and resets the longest GPU list completion latency landed since the last frame (microseconds).
pub(super) fn take_frame_card_max_us() -> u64 {
    FRAME_LONGEST.swap(0, Relaxed)
}

/// Formats `us` for `long frame` when `slow::more()` is on.
pub(super) fn format_card_max(us: u64) -> Option<String> {
    (super::slow::more() && us > 0).then(|| format!("card list max {:.1} ms", us as f64 / 1000.0))
}

/// A word of ours that the engine's processor looks at: how far a queue is.
#[repr(C, align(64))]
#[derive(Default)]
pub(crate) struct Word {
    value: AtomicU64,
    /// Events that somebody wants to be set, and from what value on.
    events: Mutex<Vec<(u64, usize)>>,
}

impl Word {
    pub(crate) fn address(&self) -> u64 {
        self.value.as_ptr() as u64
    }

    pub(crate) fn now(&self) -> u64 {
        self.value.load(Acquire)
    }

    pub(crate) fn reached(&self, value: u64) {
        self.value.store(value, Release);
        // Threads sleep on the word until it changes ([`Word::wait`]): Windows tells them, not the store.
        // SAFETY: an address is all this is: nothing is read there.
        unsafe { WakeByAddressAll(self.value.as_ptr().cast()) };
        lock(&self.events).retain(|&(from, event)| from > value || !set(event));
    }

    /// The calling thread sleeps until the word is at least `value`, compared as the engine does it: 56 bits, which may begin anew.
    pub(crate) fn wait(&self, value: u64) {
        let there = |now: u64| now.wrapping_sub(value) & 1 << 55 == 0;
        let over = |how: usize| {
            WAITS[how].fetch_add(1, Relaxed);
        };
        if there(self.now()) {
            return over(0);
        }
        // (Going to sleep and being woken takes longer than what is left of many of these waits.)
        for _ in 0..64 {
            std::hint::spin_loop();
            if there(self.now()) {
                return over(1);
            }
        }
        let since = Instant::now();
        let mut late = false;
        loop {
            let now = self.now();
            if there(now) {
                break;
            }
            // SAFETY: the word, and what it was, for as long as the call takes. (It comes back at once if that is not what is there any more.)
            late = unsafe { WaitOnAddress(self.value.as_ptr().cast(), (&raw const now).cast(), 8, Some(ASLEEP)) }.is_err();
        }
        SLEPT.fetch_add(since.elapsed().as_micros() as u64, Relaxed);
        slow::spent(On::Card, since.elapsed());
        over(if late { 3 } else { 2 });
    }

    /// `event` is set as soon as the word is at least `value`.
    pub(crate) fn tell(&self, value: u64, event: usize) {
        let mut events = lock(&self.events);
        // (Under the lock: what is reached meanwhile finds it there.)
        if self.now() >= value {
            set(event);
        } else {
            events.push((value, event));
        }
    }
}

/// Sets an event of the engine's. `true`: it is done with.
fn set(event: usize) -> bool {
    // SAFETY: an event the engine gave us for this.
    let _ = unsafe { SetEvent(HANDLE(event as *mut _)) };
    true
}

/// A list and the memory its commands are in.
struct Pair {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList7,
    kind: usize,
    /// It is begun, and the card is not through with it; and whether it was sent to a queue.
    begun: bool,
    sent: bool,
    since: Instant,
}

/// A write behind the work or the end of a batch held back until the list that went on over an earlier place has run (`XIAOHU_NATIVE_SECOND_QUEUE_LISTS_GO_ON=3`).
enum Held {
    Write { address: u64, value: u64 },
    Signal { word: Arc<Word>, value: u64 },
}

/// What goes out with the next call, and what is told of with the next signal.
#[derive(Default)]
struct Going {
    group: Vec<Option<ID3D12CommandList>>,
    ran: Vec<(usize, Vec<u64>, Vec<u32>)>,
    notes: Vec<(u64, u32)>,
    /// `sun_tiled_queue` block ids joined on the graphics queue in this batch.
    joined_slots: Vec<u64>,
    signalled: u64,
    /// The list that went on over a place of the engine's and has not run yet ([`Order::Over`]).
    over: Option<(u64, Option<Kinds>)>,
    /// Writes and batch signals waiting for [`Self::over`] to run, in the order they arrived.
    held: Vec<Held>,
    /// Since when the first of them waits.
    held_since: Option<Instant>,
}

/// What happens when a queue has come to signal `n`.
struct Landing {
    n: u64,
    /// The pairs that are free again, and what was in them ([`Open::marks`], [`Open::calls`]).
    ran: Vec<(usize, Vec<u64>, Vec<u32>)>,
    notes: Vec<(u64, u32)>,
    joined_slots: Vec<u64>,
    word: Arc<Word>,
    value: u64,
}

/// One of the card's queues.
struct Card {
    queue: ID3D12CommandQueue,
    kind: usize,
    done: ID3D12Fence,
    going: Mutex<Going>,
    landing: Mutex<VecDeque<Landing>>,
}

/// One submission on the dedicated sixth compute queue awaiting completion (`sun_tiled_queue`).
struct SixthLanding {
    n: u64,
    pair: usize,
    slot: u64,
}

#[derive(Default)]
struct SixthState {
    ready_val: u64,
    signalled: u64,
    /// Most recent sixth-queue submission `(done_val, slot)` not yet joined by queue 0.
    unjoined: Option<(u64, u64)>,
    /// Highest sixth-queue submission `(ready_val, done_val, started_at)` still in flight on GPU.
    /// `started_at` begins only after `sixth.ready` completes on GPU so pre-tiled graphics stalls never trigger a false timeout.
    in_flight: Option<(u64, u64, Option<Instant>)>,
    /// Set if the bounded watchdog had to CPU-signal `done` (prevents recycling a potentially in-flight allocator or its ring memory).
    timed_out: bool,
}

/// Advances the bounded sixth-queue watchdog: only arms the timeout clock once `sixth.ready` has completed on GPU.
fn sixth_watchdog_step(ready_done: u64, ready_val: u64, started: Option<Instant>, now: Instant, limit: Duration) -> (Option<Instant>, bool) {
    if ready_done < ready_val {
        return (None, false);
    }
    let since = started.unwrap_or(now);
    (Some(since), now.saturating_duration_since(since) >= limit)
}

/// Dedicated sixth compute queue for `CS_ShadowRenderTiled*` (`sun_tiled_queue`).
struct Sixth {
    queue: ID3D12CommandQueue,
    /// Graphics -> sixth handoff fence.
    ready: ID3D12Fence,
    /// Sixth -> graphics completion fence (also monitored by `Submission::work`).
    done: ID3D12Fence,
    state: Mutex<SixthState>,
    landing: Mutex<VecDeque<SixthLanding>>,
}

impl Sixth {
    fn new(device: &ID3D12Device, retry: bool) -> Result<Self, String> {
        let desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
            Priority: D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0,
            ..Default::default()
        };
        let make_fence = |what: &'static str| -> Result<ID3D12Fence, String> {
            // SAFETY: plain D3D12 fence creation.
            let f = if retry {
                super::promise::again(|| unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) })
            } else {
                unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
            };
            f.map_err(err(what))
        };
        // SAFETY: plain D3D12 compute queue creation at normal priority.
        let queue: ID3D12CommandQueue = if retry {
            super::promise::again(|| unsafe { device.CreateCommandQueue(&desc) })
        } else {
            unsafe { device.CreateCommandQueue(&desc) }
        }
        .map_err(err("a sixth compute queue for tiled shadows"))?;
        Ok(Self {
            queue,
            ready: make_fence("a handoff fence for the sixth queue")?,
            done: make_fence("a completion fence for the sixth queue")?,
            state: Mutex::default(),
            landing: Mutex::default(),
        })
    }
}

/// Since the start.
#[derive(Default)]
pub(crate) struct Counts {
    ran: [AtomicU64; QUEUES],
    calls: [AtomicU64; QUEUES],
    signals: AtomicU64,
    /// Lists that never ran: the engine's began anew or was none of ours, or they are of the wrong kind for the queue.
    stale: AtomicU64,
    nowhere: AtomicU64,
    wrong: AtomicU64,
    /// Time in the queues' `ExecuteCommandLists`.
    microseconds: AtomicU64,
    /// The longest time from a list's beginning until the card was through with it, in microseconds, since the last line. (What lists use is given
    /// back some frames after its last use: they have to be through by then.)
    longest: AtomicU64,
    /// Lists that were begun anew when somebody wanted one, not ahead of that, and the microseconds that took.
    unready: AtomicU64,
    waited: AtomicU64,
    /// Places a list of ours went on over; words between the queues, ends of a batch, and lists of others, that stood between such a place and the one where it ran;
    /// writes and batch ends held back until the list had run (`=3`), and those let go before it.
    over: AtomicU64,
    between: AtomicU64,
    ended: AtomicU64,
    others: AtomicU64,
    held: AtomicU64,
    early: AtomicU64,
}

/// See the module.
pub(crate) struct Submission {
    device: ID3D12Device1,
    /// Who puts memory behind addresses our lists use: the queues wait for it.
    mapper: Arc<Mapper>,
    pairs: Mutex<Vec<Pair>>,
    /// Pairs nobody uses, by kind: as the card left them, and begun anew.
    free: [Mutex<Vec<usize>>; 2],
    ready: [Mutex<Vec<usize>>; 2],
    /// Whether there are more of the first kind since [`Self::make_ready`] looked.
    more: (Mutex<bool>, Condvar),
    cards: [Card; QUEUES],
    signals: Signals,
    pub(crate) counts: Counts,
    /// Names of lists that were wasted while `holds_signals()` was on, so a matching [`Order::Over`] never holds a signal for a list that will not come.
    wasted_over: Mutex<VecDeque<u64>>,
    any_wasted: AtomicBool,
    /// Whether something may be held back ([`Going::held`]).
    any_held: AtomicBool,
    /// Whether any queue may have lists buffered by [`crate::engine::parts::SUBMIT_BATCH`].
    any_buffered: AtomicBool,
    /// Dedicated sixth compute queue for `CS_ShadowRenderTiled*` (`sun_tiled_queue`), created only when wanted and eligible.
    sixth: Option<Sixth>,
    /// Whether the sixth queue has a submission not yet joined on queue 0.
    any_sixth_unjoined: AtomicBool,
    /// Whether the sixth queue has a submission still executing on GPU (watched by [`Self::check_sixth_timeout`]).
    any_sixth_inflight: AtomicBool,
    /// So many times [`Self::anew`] is refused.
    #[cfg(test)]
    refuses: AtomicU32,
}

impl Submission {
    /// The start's queues and fences are asked for again where memory is refused for a moment, and a queue in front of the others is one beside them where it is
    /// refused for want of memory. `XIAOHU_NATIVE_QUEUE_RETRY=0`: each is asked for once.
    fn retries_queue() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| crate::system::ram::on("XIAOHU_NATIVE_QUEUE_RETRY"))
    }

    /// `graphics`: the card's queue that runs the engine's graphics queue. Those for its compute queues are made here.
    pub(crate) fn new(device: &ID3D12Device, graphics: ID3D12CommandQueue, mapper: Arc<Mapper>) -> Result<Submission, String> {
        let retry = Self::retries_queue();
        let high = std::cell::Cell::new(crate::engine::threads_async::kept() && crate::engine::threads_async::goes_first());
        let card = |queue: ID3D12CommandQueue, kind| -> Result<Card, String> {
            // SAFETY: a plain creation.
            let done: ID3D12Fence = if retry {
                super::promise::again(|| unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) })
            } else {
                unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
            }
            .map_err(err("a fence for our lists"))?;
            Ok(Card { queue, kind, done, going: Mutex::default(), landing: Mutex::default() })
        };
        let compute = || {
            // (In front of the draws where both have work: so it was measured, `threads_async.rs`.)
            let priority = if high.get() { D3D12_COMMAND_QUEUE_PRIORITY_HIGH } else { D3D12_COMMAND_QUEUE_PRIORITY_NORMAL };
            let mut desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COMPUTE, Priority: priority.0, ..Default::default() };
            // SAFETY: a plain creation.
            let queue: windows::core::Result<ID3D12CommandQueue> = if retry {
                if priority == D3D12_COMMAND_QUEUE_PRIORITY_HIGH {
                    match unsafe { device.CreateCommandQueue(&desc) } {
                        Err(e) if e.code() == windows::Win32::Foundation::E_OUTOFMEMORY => {
                            tracing::warn!("PC renderer: high-priority compute queue refused for want of memory; trying normal priority");
                            high.set(false);
                            desc.Priority = D3D12_COMMAND_QUEUE_PRIORITY_NORMAL.0;
                            super::promise::again(|| unsafe { device.CreateCommandQueue(&desc) })
                        }
                        other => other,
                    }
                } else {
                    super::promise::again(|| unsafe { device.CreateCommandQueue(&desc) })
                }
            } else {
                unsafe { device.CreateCommandQueue(&desc) }
            };
            card(queue.map_err(err("a queue for dispatches"))?, 1)
        };
        let cards = [card(graphics, 0)?, compute()?, compute()?, compute()?, compute()?];
        let sixth = if super::sun_tiled_queue::wanted_and_eligible() {
            match Sixth::new(device, retry) {
                Ok(s) => {
                    super::sun_tiled_queue::init(device, &cards[0].queue, &s.queue);
                    Some(s)
                }
                Err(why) => {
                    tracing::warn!("sun's tiled shadows on 6th queue: could not create queue: {why}");
                    crate::engine::parts::SUN_TILED_QUEUE.is_not("the sixth compute queue could not be made");
                    None
                }
            }
        } else {
            None
        };
        Ok(Submission {
            cards,
            device: device.cast().map_err(err("a device that waits for several fences"))?,
            mapper,
            pairs: Mutex::default(),
            free: Default::default(),
            ready: Default::default(),
            more: Default::default(),
            signals: Signals::new(device)?,
            counts: Counts::default(),
            wasted_over: Mutex::default(),
            any_wasted: AtomicBool::new(false),
            any_held: AtomicBool::new(false),
            any_buffered: AtomicBool::new(false),
            sixth,
            any_sixth_unjoined: AtomicBool::new(false),
            any_sixth_inflight: AtomicBool::new(false),
            #[cfg(test)]
            refuses: AtomicU32::new(0),
        })
    }

    /// The card's queue for one of the engine's.
    pub(crate) fn queue(&self, which: usize) -> &ID3D12CommandQueue {
        &self.cards[which].queue
    }

    /// The engine's queue `which` is given a list with this in it. (It may stay here until [`Self::sent`].)
    pub(crate) fn go(&self, which: usize, orders: Vec<Order>) {
        let card = &self.cards[which];
        let mut g = lock(&card.going);
        for order in orders {
            match order {
                Order::Run(open) => {
                    let kind = {
                        let pair = &mut lock(&self.pairs)[open.number];
                        pair.sent = true;
                        pair.kind
                    };
                    match open.list.cast::<ID3D12CommandList>() {
                        Ok(list) if kind == card.kind => {
                            let mut went_on = false;
                            let over = g.over.map(|(name, _)| name);
                            if over == Some(open.name) {
                                g.over = None;
                                went_on = true;
                            } else if over.is_some() {
                                self.counts.others.fetch_add(1, Relaxed);
                                super::hooks::lists_part_again("a list of somebody else's", None);
                                if !g.held.is_empty() {
                                    g.over = None;
                                    self.release_held(which, &mut g, false);
                                }
                            }
                            super::listing::ran(open.name, which);
                            super::rays::ran(open.name);
                            super::handed::over(open.name);
                            super::neural::ran(open.name);
                            super::generate::ran(open.name);
                            labels::went("run", which, open.name, 0);
                            g.group.push(Some(list));
                            g.ran.push((open.number, open.marks, open.calls));
                            self.counts.ran[which].fetch_add(1, Relaxed);
                            if went_on && !g.held.is_empty() {
                                self.release_held(which, &mut g, true);
                            }
                        }
                        _ => {
                            crate::engine::threads_async::stops("a list was of the wrong kind for its queue and did not run");
                            if holds_signals() && g.over.is_some_and(|(name, _)| name == open.name) {
                                g.over = None;
                                self.release_held(which, &mut g, false);
                            }
                            self.counts.wrong.fetch_add(1, Relaxed);
                            self.discard(open);
                        }
                    }
                }
                Order::Wait { address, value } => {
                    // (Only what sets the faces' network going lets a queue wait for it: a wait without its signal would stand for ever.)
                    if !faces::waits(which == 0, address, value) {
                        labels::went("waits for nobody", which, address, value);
                        continue;
                    }
                    // (Asked in front of the flush: without a wait the lists on both sides of it go out in one call.)
                    if spares_waits() && self.signals.is_behind(which, address, value) {
                        labels::went("is behind", which, address, value);
                        continue;
                    }
                    if !g.held.is_empty() {
                        // A held write or batch signal cannot wait behind this wait without risking a cycle between queues.
                        g.over = None;
                        self.counts.between.fetch_add(1, Relaxed);
                        super::hooks::lists_part_again("a wait for another queue", None);
                        self.release_held(which, &mut g, false);
                    } else if holds_signals()
                        && let Some((_, change)) = g.over
                    {
                        // No write or batch signal stood in front of this wait: the wait runs before the list, and `g.over` stays in case a signal follows.
                        self.counts.between.fetch_add(1, Relaxed);
                        super::hooks::lists_part_again("a wait for another queue", change);
                    } else {
                        self.stands_between(&mut g, "a wait for another queue", &self.counts.between);
                    }
                    self.flush(which, &mut g);
                    if which == 0 {
                        super::gaps::waits_for_a_queue();
                    }
                    labels::went("waits", which, address, value);
                    self.signals.wait(&card.queue, address, value);
                    self.signals.comes_behind(which, address, value);
                    if faces::stands(address) {
                        // SAFETY: ours. (The thread that follows the queues looks after it from now on.)
                        let _ = unsafe { SetEvent(self.signals.wake.0) };
                    }
                }
                Order::Write { address, value } => {
                    faces::gives(address, value);
                    if holds_signals()
                        && let Some((_, change)) = g.over
                    {
                        self.counts.between.fetch_add(1, Relaxed);
                        super::hooks::lists_part_again("a word for another queue", change);
                        self.hold(&mut g, Held::Write { address, value });
                        continue;
                    }
                    self.stands_between(&mut g, "a word for another queue", &self.counts.between);
                    self.flush(which, &mut g);
                    labels::went("writes", which, address, value);
                    self.signals.write(&card.queue, address, value);
                    self.signals.comes_behind(which, address, value);
                }
                Order::Note { address, value } => g.notes.push((address, value)),
                Order::Over(name, change) => {
                    self.counts.over.fetch_add(1, Relaxed);
                    let wasted = holds_signals() && self.was_wasted(name);
                    let prev = if wasted { g.over.take() } else { g.over.replace((name, change)) };
                    // (Another's place before the first one ran: that is somebody else's list between, too.)
                    if prev.is_some_and(|(before, _)| before != name) {
                        self.counts.others.fetch_add(1, Relaxed);
                        super::hooks::lists_part_again("a list of somebody else's", None);
                        self.release_held(which, &mut g, false);
                    } else if wasted {
                        // (It went on over an earlier place, too, and was thrown away since.)
                        self.release_held(which, &mut g, false);
                    }
                }
                Order::Beside { open, slot } => {
                    let kind = {
                        let pair = &mut lock(&self.pairs)[open.number];
                        pair.sent = true;
                        pair.kind
                    };
                    let (Some(sixth), Ok(list)) = (&self.sixth, open.list.cast::<ID3D12CommandList>()) else {
                        super::sun_tiled_queue::clear_active_slot(slot);
                        super::sun_tiled_queue::stops("sixth compute queue was unavailable for a tiled-shadow list");
                        self.counts.wrong.fetch_add(1, Relaxed);
                        self.discard(open);
                        continue;
                    };
                    if which != 0 || kind != 1 {
                        super::sun_tiled_queue::clear_active_slot(slot);
                        super::sun_tiled_queue::stops("tiled-shadow list had the wrong queue or list kind");
                        self.counts.wrong.fetch_add(1, Relaxed);
                        self.discard(open);
                        continue;
                    }
                    if self.any_sixth_unjoined.load(Acquire) {
                        self.join_sixth(which, &mut g, None, true);
                    }
                    if !g.held.is_empty() {
                        g.over = None;
                        self.release_held(which, &mut g, false);
                    } else if g.over.is_some() {
                        self.stands_between(&mut g, "the sixth compute queue", &self.counts.between);
                    }
                    self.flush(which, &mut g);
                    let mut s = lock(&sixth.state);
                    if s.timed_out {
                        drop(s);
                        super::sun_tiled_queue::clear_active_slot(slot);
                        self.discard(open);
                        continue;
                    }
                    s.ready_val += 1;
                    let ready_val = s.ready_val;
                    // SAFETY: graphics queue signals the handoff fence after the pre-tiled list.
                    if let Err(why) = unsafe { card.queue.Signal(&sixth.ready, ready_val) } {
                        drop(s);
                        super::sun_tiled_queue::clear_active_slot(slot);
                        super::sun_tiled_queue::stops(&format!("graphics handoff signal failed: {why}"));
                        self.discard(open);
                        continue;
                    }
                    porter::everything();
                    let _ = self.mapper.before_queue(&sixth.queue, QUEUES);
                    // SAFETY: sixth compute queue waits on graphics handoff fence, then executes the tiled-shadow compute list.
                    if let Err(why) = unsafe { sixth.queue.Wait(&sixth.ready, ready_val) } {
                        drop(s);
                        super::sun_tiled_queue::clear_active_slot(slot);
                        super::sun_tiled_queue::stops(&format!("sixth-queue handoff wait failed: {why}"));
                        self.discard(open);
                        continue;
                    }
                    super::listing::ran(open.name, QUEUES);
                    super::rays::ran(open.name);
                    super::handed::over(open.name);
                    super::neural::ran(open.name);
                    super::generate::ran(open.name);
                    // SAFETY: closed compute command list not reused until `sixth.done` reaches `done_val`.
                    unsafe { sixth.queue.ExecuteCommandLists(&[Some(list)]) };
                    s.signalled += 1;
                    let done_val = s.signalled;
                    // SAFETY: sixth queue signals its own completion fence.
                    if let Err(why) = unsafe { sixth.queue.Signal(&sixth.done, done_val) } {
                        s.timed_out = true;
                        drop(s);
                        super::sun_tiled_queue::clear_active_slot(slot);
                        super::sun_tiled_queue::stops(&format!("sixth-queue completion signal failed: {why}"));
                        // Leave allocator unrecycled because `ExecuteCommandLists` may still hold it, while letting `still()` complete.
                        let pair = &mut lock(&self.pairs)[open.number];
                        (pair.begun, pair.sent) = (false, false);
                        continue;
                    }
                    lock(&sixth.landing).push_back(SixthLanding { n: done_val, pair: open.number, slot });
                    s.unjoined = Some((done_val, slot));
                    s.in_flight = Some((ready_val, done_val, None));
                    self.any_sixth_unjoined.store(true, Release);
                    self.any_sixth_inflight.store(true, Release);
                    drop(s);
                    // SAFETY: ours; wake the worker thread to monitor `sixth.done` and the bounded timeout.
                    let _ = unsafe { SetEvent(self.signals.wake.0) };
                }
                Order::JoinBeside(slot) => {
                    if which == 0 {
                        self.join_sixth(which, &mut g, slot, slot.is_none());
                    }
                }
            }
        }
    }

    /// A word between the queues is next, or the end of a batch, which the processor goes by (`what`, counted in `count`). If a list of ours went on over a place in
    /// front of it and has not run yet, what it had in it by then comes too late for whoever waits for that: the next ones end there (`hooks.rs`, `lists_part_again`).
    fn stands_between(&self, g: &mut Going, what: &str, count: &AtomicU64) {
        if let Some((_, change)) = g.over.take() {
            count.fetch_add(1, Relaxed);
            super::hooks::lists_part_again(what, change);
        }
    }

    /// Keeps `held` back until the list that went on has run, and [`HELD`] at the most ([`Self::lets_go`]).
    fn hold(&self, g: &mut Going, held: Held) {
        g.held.push(held);
        if g.held.len() == 1 {
            g.held_since = Some(Instant::now());
            self.any_held.store(true, Release);
            // SAFETY: ours. (The thread that follows the queues may sleep until one of them comes further.)
            let _ = unsafe { SetEvent(self.signals.wake.0) };
        }
    }

    /// Lets a queue go on that waited too long for the faces' network ([`faces::overdue`]). `true`: somebody has to look again.
    fn lets_faces_go(&self) -> bool {
        let (late, more) = faces::overdue(|address| self.signals.there(address));
        for (address, value) in late {
            labels::went("lets go", 0, address, value);
            self.signals.told(address, value, &self.mapper);
        }
        more
    }

    /// Lets go what was held back for as long as [`HELD`]: somebody may be waiting for just that before the list can be handed over. `true`: something is held still.
    fn lets_go(&self) -> bool {
        if !self.any_held.swap(false, Acquire) {
            return false;
        }
        let mut more = false;
        for which in 0..QUEUES {
            let mut g = match self.cards[which].going.try_lock() {
                Ok(g) => g,
                Err(TryLockError::Poisoned(e)) => e.into_inner(),
                // (Whoever has it may just be handing the list over.)
                Err(TryLockError::WouldBlock) => {
                    more = true;
                    continue;
                }
            };
            if g.held.is_empty() {
                continue;
            }
            if g.held_since.is_some_and(|since| since.elapsed() < HELD) {
                more = true;
                continue;
            }
            let change = g.over.take().and_then(|(_, change)| change);
            if let Some([from, to]) = change {
                tracing::warn!("PC renderer: what was held back for half a second behind kind {from:#x} to {to:#x} was let go");
            }
            super::hooks::lists_part_again("what was held back for half a second", change);
            self.release_held(which, &mut g, false);
        }
        if more {
            self.any_held.store(true, Release);
        }
        more
    }

    /// Emits writes and batch signals that were held back while a list that went on had not run yet.
    /// `after_list`: the list ran and is in `g.group` (flushed first); `false`: released early because the list will not come or a wait followed.
    fn release_held(&self, which: usize, g: &mut Going, after_list: bool) {
        if g.held.is_empty() {
            return;
        }
        self.flush(which, g);
        let queue = &self.cards[which].queue;
        for held in std::mem::take(&mut g.held) {
            match held {
                Held::Write { address, value } => {
                    labels::went("writes", which, address, value);
                    self.signals.write(queue, address, value);
                    self.signals.comes_behind(which, address, value);
                }
                Held::Signal { word, value } => self.emit_signal(which, g, &word, value),
            }
            let count = if after_list { &self.counts.held } else { &self.counts.early };
            count.fetch_add(1, Relaxed);
        }
    }

    /// Gives a wasted list's resources back without touching any queue's `going` lock.
    fn discard(&self, open: Open) {
        super::handed::lost(open.name);
        super::rings::wasted(open.number);
        self.give_back(open.number);
    }

    /// A list with `name` will never run: release any signal held for it, and remember it in case its [`Order::Over`] arrives later.
    fn note_wasted(&self, name: u64) {
        const KEPT: usize = 64;
        if name == 0 || !holds_signals() {
            return;
        }
        // (Remembered first: a place of it that a queue comes to from here on holds nothing, and what is held by then is found below.)
        {
            let mut wasted = lock(&self.wasted_over);
            if wasted.len() == KEPT {
                wasted.pop_front();
            }
            wasted.push_back(name);
            self.any_wasted.store(true, Release);
        }
        for which in 0..QUEUES {
            let mut g = lock(&self.cards[which].going);
            if g.over.is_some_and(|(over, _)| over == name) {
                g.over = None;
                self.release_held(which, &mut g, false);
            }
        }
    }

    fn was_wasted(&self, name: u64) -> bool {
        self.any_wasted.load(Acquire) && lock(&self.wasted_over).contains(&name)
    }

    /// That was all of a call of the engine's: it goes out, unless `SUBMIT_BATCH` holds small groups until the next sync boundary.
    pub(crate) fn sent(&self, which: usize) {
        let mut g = lock(&self.cards[which].going);
        if crate::engine::parts::submit_batch_on() && g.group.len() < BATCH_MAX {
            if !g.group.is_empty() {
                self.any_buffered.store(true, Release);
            }
            return;
        }
        self.flush(which, &mut g);
    }

    /// Flushes any lists buffered on any queue by `SUBMIT_BATCH` (called before Present and idle drains).
    pub(crate) fn flush_all(&self) {
        if self.any_sixth_unjoined.load(Acquire) {
            let mut g = lock(&self.cards[0].going);
            self.join_sixth(0, &mut g, None, true);
        }
        if !self.any_buffered.swap(false, AcqRel) {
            return;
        }
        for which in 0..QUEUES {
            let mut g = lock(&self.cards[which].going);
            self.flush(which, &mut g);
        }
    }

    /// Joins any unjoined sixth-queue submission onto graphics queue `which` (bounded by [`Self::check_sixth_timeout`]).
    fn join_sixth(&self, which: usize, g: &mut Going, expected_slot: Option<u64>, fallback: bool) {
        let Some(sixth) = &self.sixth else { return };
        let pending = {
            let mut s = lock(&sixth.state);
            let taken = s.unjoined.take();
            if taken.is_some() {
                self.any_sixth_unjoined.store(false, Release);
            }
            taken
        };
        let Some((done_val, slot)) = pending else { return };
        if !g.held.is_empty() {
            // Do not strand held signals behind a sixth-queue wait (matches `Order::Wait` cycle prevention).
            g.over = None;
            self.release_held(which, g, false);
        } else if g.over.is_some() {
            self.stands_between(g, "the sixth compute queue", &self.counts.between);
        }
        self.flush(which, g);
        // SAFETY: graphics queue waits for the sixth queue's fence (unblocked by CPU signal if `SIXTH_LIMIT` elapses).
        if let Err(why) = unsafe { self.cards[which].queue.Wait(&sixth.done, done_val) } {
            super::sun_tiled_queue::stops(&format!("graphics wait on sixth queue failed: {why}"));
        }
        super::sun_tiled_queue::note_joined(fallback);
        if !fallback && expected_slot == Some(slot) {
            g.joined_slots.push(slot);
        }
    }

    /// Enforces [`SIXTH_LIMIT`] on any in-flight sixth-queue submission so a stalled sixth queue can never hang graphics.
    /// The 500 ms clock starts only once `sixth.ready` has completed on GPU so long graphics stalls/loads/alt-tab never
    /// CPU-signal `sixth.done` before the sixth queue has executed.
    /// Returns `true` while a sixth-queue submission is still in flight on GPU.
    fn check_sixth_timeout(&self) -> bool {
        let Some(sixth) = &self.sixth else { return false };
        if !self.any_sixth_inflight.load(Acquire) {
            return false;
        }
        let mut s = match sixth.state.try_lock() {
            Ok(s) => s,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return true,
        };
        let Some((ready_val, n, started)) = s.in_flight else {
            self.any_sixth_inflight.store(false, Release);
            return false;
        };
        // SAFETY: plain fence queries.
        let done = unsafe { sixth.done.GetCompletedValue() };
        if done == u64::MAX || done >= n {
            s.in_flight = None;
            self.any_sixth_inflight.store(false, Release);
            return false;
        }
        // SAFETY: plain fence query.
        let ready_done = unsafe { sixth.ready.GetCompletedValue() };
        if ready_done == u64::MAX {
            s.in_flight = None;
            self.any_sixth_inflight.store(false, Release);
            return false;
        }
        let (next_started, expired) = sixth_watchdog_step(ready_done, ready_val, started, Instant::now(), SIXTH_LIMIT);
        if !expired {
            if next_started != started {
                s.in_flight = Some((ready_val, n, next_started));
            }
            return true;
        }
        s.in_flight = None;
        s.unjoined = None;
        s.timed_out = true;
        self.any_sixth_inflight.store(false, Release);
        self.any_sixth_unjoined.store(false, Release);
        drop(s);
        super::sun_tiled_queue::note_timeout();
        super::sun_tiled_queue::stops("sixth compute queue did not finish within 500 ms");
        // SAFETY: CPU-signalling our own fence unblocks any waiting graphics queue immediately.
        let _ = unsafe { sixth.done.Signal(n) };
        false
    }

    fn flush(&self, which: usize, g: &mut Going) {
        if g.group.is_empty() {
            return;
        }
        let queue = &self.cards[which].queue;
        let began = Instant::now();
        // (What these lists read is there.)
        porter::everything();
        // (If that fails the device is gone, and the next call says it.)
        if self.mapper.before_queue(queue, which).unwrap_or(false) && which == 0 {
            super::gaps::waits_for_memory();
        }
        if which == 0 {
            // (Its lists are the last of those that ran since the last signal.)
            if let Some((first, _, _)) = g.ran.len().checked_sub(g.group.len()).and_then(|n| g.ran.get(n)) {
                super::gaps::called(queue, *first);
            }
            super::lead::sent(g.signalled + 1);
            super::stages::sent(g.signalled + 1);
            super::hold::lists_sent(g.signalled + 1, g.group.len());
        }
        // SAFETY: closed lists of the queue's kind, which nobody records into before the card is through with them.
        unsafe { queue.ExecuteCommandLists(&g.group) };
        labels::went("called", which, began.elapsed().as_micros() as u64, g.group.len() as u64);
        g.group.clear();
        self.counts.calls[which].fetch_add(1, Relaxed);
        self.counts.microseconds.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        slow::spent(On::Lists, began.elapsed());
    }

    fn emit_signal(&self, which: usize, g: &mut Going, word: &Arc<Word>, value: u64) {
        self.flush(which, g);
        g.signalled += 1;
        let n = g.signalled;
        labels::went("ends", which, word.address(), value);
        let (ran, notes, joined_slots) = (std::mem::take(&mut g.ran), std::mem::take(&mut g.notes), std::mem::take(&mut g.joined_slots));
        lock(&self.cards[which].landing).push_back(Landing { n, ran, notes, joined_slots, word: word.clone(), value });
        self.counts.signals.fetch_add(1, Relaxed);
        // SAFETY: the queue's own fence. (If it fails the device is gone, and the next call says it.)
        let _ = unsafe { self.cards[which].queue.Signal(&self.cards[which].done, n) };
    }

    /// The engine wants `word` to say `value` when its queue has come so far: the end of a batch.
    pub(crate) fn signal(&self, which: usize, word: &Arc<Word>, value: u64) {
        let card = &self.cards[which];
        let mut g = lock(&card.going);
        if holds_signals()
            && let Some((_, change)) = g.over
        {
            self.counts.ended.fetch_add(1, Relaxed);
            super::hooks::lists_part_again("the end of a batch", change);
            self.hold(&mut g, Held::Signal { word: word.clone(), value });
            return;
        }
        self.stands_between(&mut g, "the end of a batch", &self.counts.ended);
        self.emit_signal(which, &mut g, word, value);
    }

    /// The engine's processor wrote a word that a queue may wait for.
    pub(crate) fn told(&self, address: u64, value: u64) {
        labels::went("told", 0, address, value);
        // (Lists that wait for it may read what was written before it.)
        porter::everything();
        self.signals.told(address, value, &self.mapper);
    }

    /// For a game that stands still: to how many of its signals each queue has come, and whether the card is there. (Nobody is waited for: whoever
    /// stands still may have a lock of ours.)
    pub(crate) fn how_far(&self) -> String {
        let queue = |card: &Card| {
            // SAFETY: a plain query.
            let done = unsafe { card.done.GetCompletedValue() };
            match card.going.try_lock() {
                Ok(g) => format!("{done} of {}", g.signalled),
                Err(_) => format!("{done}, and somebody is just handing it work"),
            }
        };
        let mut far: Vec<String> = self.cards.iter().map(queue).collect();
        if let Some(sixth) = &self.sixth {
            // SAFETY: a plain query.
            let done = unsafe { sixth.done.GetCompletedValue() };
            far.push(match sixth.state.try_lock() {
                Ok(s) => format!("6th: {done} of {}", s.signalled),
                Err(_) => format!("6th: {done}, busy"),
            });
        }
        // SAFETY: a plain query.
        let there = unsafe { self.device.GetDeviceRemovedReason() }.map_or_else(|why| format!("is gone: {why}"), |()| "is there".into());
        format!("the card {there}, and its queues have come to signal {}", far.join("; "))
    }

    /// Non-blocking snapshot of GPU queues and in-flight command lists, for frames over 100 ms.
    pub(crate) fn hang_snapshot(&self) -> String {
        let inflight = match self.pairs.try_lock() {
            Ok(pairs) => {
                let mut begun = 0usize;
                let mut sent = 0usize;
                let mut oldest_ms = 0.0f64;
                for p in pairs.iter().filter(|p| p.begun) {
                    begun += 1;
                    sent += usize::from(p.sent);
                    oldest_ms = oldest_ms.max(p.since.elapsed().as_secs_f64() * 1000.0);
                }
                format!("{begun} lists open ({sent} sent, oldest {oldest_ms:.1} ms)")
            }
            Err(_) => "pairs lock held".into(),
        };
        format!("{}; {inflight}", self.how_far())
    }
    fn land_sixth(&self) -> u64 {
        let Some(sixth) = &self.sixth else { return 0 };
        // SAFETY: plain fence query.
        let done = unsafe { sixth.done.GetCompletedValue() };
        if done == u64::MAX {
            return u64::MAX;
        }
        let timed_out = {
            let mut s = lock(&sixth.state);
            if s.in_flight.is_some_and(|(_, n, _)| done >= n) {
                s.in_flight = None;
                self.any_sixth_inflight.store(false, Release);
            }
            s.timed_out
        };
        loop {
            let l = {
                let mut landing = lock(&sixth.landing);
                if landing.front().is_none_or(|l| l.n > done) {
                    break;
                }
                landing.pop_front().expect("just seen")
            };
            super::sun_tiled_queue::compute_landed(l.slot);
            if timed_out {
                // Watchdog CPU-signalled `done` while GPU may still hold this allocator and its dynamic ring memory: mark done for `still()` without recycling either.
                let pair = &mut lock(&self.pairs)[l.pair];
                (pair.begun, pair.sent) = (false, false);
            } else {
                super::rings::landed(l.pair);
                self.give_back(l.pair);
            }
        }
        done
    }

    pub(crate) fn land(&self) -> [u64; QUEUES] {
        self.land_with_sixth().0
    }

    fn land_with_sixth(&self) -> ([u64; QUEUES], u64) {
        // SAFETY: plain queries. (A device that is gone says all ones: nothing of it matters any more.)
        let done: [u64; QUEUES] = std::array::from_fn(|which| unsafe { self.cards[which].done.GetCompletedValue() });
        let sixth_done = self.land_sixth();
        if done.contains(&u64::MAX) || sixth_done == u64::MAX {
            super::crash::stops();
            // Before any list goes back and is begun anew: what the runtime kept is read as it stood when the card stopped.
            super::crash::told(&self.device);
        }
        // (Behind that: a batch that is through finds the words it wrote in memory before its own is.)
        self.signals.look();
        for (card, &done) in self.cards.iter().zip(&done) {
            loop {
                let l = {
                    let mut landing = lock(&card.landing);
                    if landing.front().is_none_or(|l| l.n > done) {
                        break;
                    }
                    landing.pop_front().expect("just seen")
                };
                for (pair, marks, calls) in &l.ran {
                    clock::landed(card.kind, *pair, marks, calls);
                    super::work::landed(card.kind, *pair);
                    super::rings::landed(*pair);
                    self.give_back(*pair);
                }
                for &(address, value) in &l.notes {
                    if word(address & !7).is_some() {
                        // SAFETY: memory of the title's, which its card's queue was told to write.
                        unsafe { AtomicU32::from_ptr(address as *mut u32) }.store(value, Release);
                    }
                }
                if card.kind == 0 {
                    for &slot in &l.joined_slots {
                        super::sun_tiled_queue::graphics_joined_landed(slot);
                    }
                    super::lead::done(l.n);
                    super::stages::done(l.n);
                    super::hold::lists_done(l.n);
                }
                labels::went("through", card.kind, l.word.address(), l.value);
                l.word.reached(l.value);
            }
        }
        (done, sixth_done)
    }

    /// Follows the queues until the process ends.
    pub(crate) fn work(&self) {
        crate::system::cores::prefer_fast();
        // SAFETY: this thread's own. (The engine's threads wait for what it writes.)
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
        let mut fences: [Option<ID3D12Fence>; QUEUES + 1] = [const { None }; QUEUES + 1];
        for which in 0..QUEUES {
            fences[which] = Some(self.cards[which].done.clone());
        }
        let fence_count = if let Some(sixth) = &self.sixth {
            fences[QUEUES] = Some(sixth.done.clone());
            QUEUES + 1
        } else {
            QUEUES
        };
        /// How long the next present has to say so itself: it knows more of what was going on.
        const PRESENTS: Duration = Duration::from_secs(3);
        let mut gone: Option<Instant> = None;
        loop {
            let (done, sixth_done) = self.land_with_sixth();
            if done.contains(&u64::MAX) || sixth_done == u64::MAX {
                let since = *gone.get_or_insert_with(|| {
                    tracing::error!("PC renderer: nothing that was sent to the card comes back{}", super::crash::told(&self.device));
                    Instant::now()
                });
                // (None may ever come: the engine's threads wait for words that nobody says any more.)
                // SAFETY: a plain query.
                if since.elapsed() >= PRESENTS && unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    super::neural::lost();
                    crate::system::lost(&format!("no present after it{}", super::crash::told(&self.device)));
                }
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            let held = self.lets_go();
            let network = self.lets_faces_go();
            let sixth_waiting = self.check_sixth_timeout();
            let mut next = [0u64; QUEUES + 1];
            for which in 0..QUEUES {
                next[which] = done[which] + 1;
            }
            if self.sixth.is_some() {
                next[QUEUES] = sixth_done + 1;
            }
            // SAFETY: fences and an event that live as long as `self`; as many values as fences. (It is set at once if one is there by now.)
            let asked = unsafe {
                self.device.SetEventOnMultipleFenceCompletion(
                    fences.as_ptr(),
                    next.as_ptr(),
                    fence_count as u32,
                    D3D12_MULTIPLE_FENCE_WAIT_FLAG_ANY,
                    self.signals.wake.0,
                )
            };
            let limit = if asked.is_err() || held || sixth_waiting || self.signals.any_late() {
                LOOK
            } else if network {
                faces::LOOK
            } else {
                INFINITE
            };
            // SAFETY: as above.
            unsafe { WaitForSingleObject(self.signals.wake.0, limit) };
        }
    }

    /// Whether the card is through with every list that was begun before `when`, and none of those is still being written.
    pub(crate) fn through(&self, when: Instant) -> bool {
        lock(&self.pairs).iter().all(|p| !p.begun || p.since > when)
    }

    fn give_back(&self, pair: usize) {
        let kind = {
            let pair = &mut lock(&self.pairs)[pair];
            (pair.begun, pair.sent) = (false, false);
            let age = pair.since.elapsed().as_micros() as u64;
            self.counts.longest.fetch_max(age, Relaxed);
            FRAME_LONGEST.fetch_max(age, Relaxed);
            pair.kind
        };
        lock(&self.free[kind]).push(pair);
        *lock(&self.more.0) = true;
        self.more.1.notify_one();
    }

    /// Begins a pair anew that nobody uses.
    fn anew(&self, number: usize) -> Result<(), String> {
        #[cfg(test)]
        {
            if self.refuses.fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1)).is_ok() {
                return Err("refused, for a test".into());
            }
        }
        let (allocator, list, kind) = {
            let p = &lock(&self.pairs)[number];
            (p.allocator.clone(), p.list.clone(), p.kind)
        };
        // SAFETY: the card is through with them, and nobody else has them.
        let reset_began = Instant::now();
        let again = unsafe { allocator.Reset().and_then(|()| list.Reset(&allocator, None)) };
        slow::hang_reset(reset_began.elapsed());
        let Err(why) = again else { return Ok(()) };
        // (The memory of a list that did not close cannot be used again: another pair has its number from here on.)
        let (allocator, list) = self.make(kind).map_err(|new| format!("a list again: {why}; {new}"))?;
        tracing::warn!("PC renderer: a list that cannot be begun again: {why}; another one takes its place");
        let p = &mut lock(&self.pairs)[number];
        (p.allocator, p.list) = (allocator, list);
        Ok(())
    }

    /// Memory for a list and a list of this kind, begun.
    fn make(&self, kind: usize) -> Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList7), String> {
        let kind = [D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_LIST_TYPE_COMPUTE][kind];
        // SAFETY: plain creations.
        unsafe {
            let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(kind).map_err(err("memory for a list"))?;
            let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(0, kind, &allocator, None).map_err(err("a list"))?;
            Ok((allocator, list.cast::<ID3D12GraphicsCommandList7>().map_err(err("a list that knows barriers"))?))
        }
    }

    /// Begins those anew that are not, so far. `false`: one was refused (for want of memory, or the device is gone).
    pub(crate) fn all_ready(&self) -> bool {
        for (free, ready) in self.free.iter().zip(&self.ready) {
            loop {
                let Some(number) = lock(free).pop() else { break };
                if self.anew(number).is_err() {
                    // (Whoever wants one says what is wrong.)
                    lock(free).push(number);
                    return false;
                }
                lock(ready).push(number);
            }
        }
        true
    }

    /// Begins lists anew as soon as the card is through with them, until the process ends or the device is gone. (Memory that is refused for a moment is no
    /// end: without this thread whoever records begins every list anew itself, for the rest of the game.)
    pub(crate) fn make_ready(&self) {
        // SAFETY: this thread's own.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
        let mut told = false;
        loop {
            if !self.all_ready() {
                // SAFETY: a plain query.
                if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    return;
                }
                if !std::mem::replace(&mut told, true) {
                    tracing::warn!("PC renderer: a list could not be begun ahead, and the card is there: it is tried again");
                }
                std::thread::sleep(REFUSED);
                continue;
            }
            let mut more = lock(&self.more.0);
            while !std::mem::take(&mut *more) {
                more = self.more.1.wait(more).unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    /// A list of ours that will not run.
    fn lost(&self, open: Open, how: &AtomicU64) {
        how.fetch_add(1, Relaxed);
        self.waste(open);
    }

    /// What the engine's list had in it when it began anew.
    pub(crate) fn forgotten(&self, orders: Vec<Order>) {
        for order in orders {
            match order {
                Order::Run(open) => self.lost(open, &self.counts.stale),
                Order::Beside { open, slot } => {
                    super::sun_tiled_queue::clear_active_slot(slot);
                    self.lost(open, &self.counts.stale);
                }
                _ => {}
            }
        }
    }

    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let all = |v: &[AtomicU64]| v.iter().map(|v| n(v).to_string()).collect::<Vec<_>>().join("+");
        let (open, oldest) = lock(&self.pairs).iter().filter(|p| p.begun).fold((0, Duration::ZERO), |(n, o), p| (n + 1, o.max(p.since.elapsed())));
        let said = format!(
            "lists: {} run in {} calls, on the graphics queue and the four compute queues; {:.1} ms in those calls; {} signals; {} lists made, {} begun anew only \
             when wanted, {:.1} ms; the card was \
             through with one {} ms after its beginning at the latest since the last line, {open} are begun now, the oldest {} ms ago; {} \
             never ran because the engine's list began anew, {} had none to run in, {} of the wrong kind; {}; the engine's threads waited for a queue {} times \
             (over at once + soon + woken + not woken), {:.0} ms asleep in all",
            all(&c.ran),
            all(&c.calls),
            n(&c.microseconds) as f64 / 1000.0,
            n(&c.signals),
            lock(&self.pairs).len(),
            n(&c.unready),
            n(&c.waited) as f64 / 1000.0,
            c.longest.swap(0, Relaxed) / 1000,
            oldest.as_millis(),
            n(&c.stale),
            n(&c.nowhere),
            n(&c.wrong),
            self.signals.line(),
            all(&WAITS),
            n(&SLEPT) as f64 / 1000.0,
        );
        if n(&c.over) == 0 {
            return said;
        }
        let held = if holds_signals() || n(&c.held) != 0 {
            format!(", {} held until the list ran and {} let go before it", n(&c.held), n(&c.early))
        } else {
            String::new()
        };
        format!(
            "{said}; ours went on over {} places where the engine closed its own, and there stood {} words, {} ends of a batch and {} lists of others{held} (a few at first are \
             learnt from, the last has to be 0)",
            n(&c.over),
            n(&c.between),
            n(&c.ended),
            n(&c.others),
        )
    }
}

impl Lists for Submission {
    fn through(&self, when: Instant) -> bool {
        Submission::through(self, when)
    }

    fn since(&self, open: &Open) -> Instant {
        lock(&self.pairs)[open.number].since
    }

    fn open(&self, compute: bool) -> Result<Open, String> {
        let kind = usize::from(compute);
        let ready = lock(&self.ready[kind]).pop();
        let number = match ready {
            Some(number) => Some(number),
            None => {
                let number = lock(&self.free[kind]).pop();
                if let Some(number) = number {
                    let began = Instant::now();
                    if let Err(why) = self.anew(number) {
                        // (It is there for the next one.)
                        lock(&self.free[kind]).push(number);
                        return Err(why);
                    }
                    self.counts.unready.fetch_add(1, Relaxed);
                    self.counts.waited.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
                }
                number
            }
        };
        if let Some(number) = number {
            let p = &mut lock(&self.pairs)[number];
            (p.begun, p.since) = (true, Instant::now());
            return Ok(Open { list: p.list.clone(), number, name: 0, marks: Vec::new(), calls: Vec::new(), crumbs: Vec::new() });
        }
        let (allocator, list) = self.make(kind)?;
        let mut pairs = lock(&self.pairs);
        pairs.push(Pair { allocator, list: list.clone(), kind, begun: true, sent: false, since: Instant::now() });
        Ok(Open { list, number: pairs.len() - 1, name: 0, marks: Vec::new(), calls: Vec::new(), crumbs: Vec::new() })
    }

    fn send(&self, open: Open, token: usize) {
        // SAFETY: the list a context of the engine's has open.
        match unsafe { objects::List::at(token) } {
            Some(list) => list.put(Order::Run(open)),
            None => self.lost(open, &self.counts.nowhere),
        }
    }

    fn send_beside(&self, open: Open, token: usize, slot: u64) {
        // SAFETY: the list a context of the engine's has open.
        match unsafe { objects::List::at(token) } {
            Some(list) => list.put(Order::Beside { open, slot }),
            None => {
                super::sun_tiled_queue::clear_active_slot(slot);
                self.lost(open, &self.counts.nowhere);
            }
        }
    }

    fn join_beside(&self, token: usize, slot: Option<u64>) {
        // SAFETY: the list a context of the engine's has open.
        if let Some(list) = unsafe { objects::List::at(token) } {
            list.put(Order::JoinBeside(slot));
        }
    }

    fn over(&self, token: usize, name: u64, change: Option<Kinds>) {
        // SAFETY: the list a context of the engine's has open.
        if let Some(list) = unsafe { objects::List::at(token) } {
            list.put(Order::Over(name, change));
        }
    }

    fn waste(&self, open: Open) {
        let name = open.name;
        self.discard(open);
        self.note_wasted(name);
    }

    fn unused(&self, open: Open) {
        self.discard(open);
    }

    fn still(&self, f: &mut dyn FnMut()) -> Result<(), [usize; 2]> {
        self.flush_all();
        let began = Instant::now();
        loop {
            {
                // (Whoever begins a list needs these.)
                let pairs = lock(&self.pairs);
                let sent = pairs.iter().filter(|p| p.begun && p.sent).count();
                let unsent = pairs.iter().filter(|p| p.begun).count() - sent;
                if unsent + sent == 0 {
                    f();
                    return Ok(());
                }
                if began.elapsed() >= if unsent != 0 { UNSENT } else { THROUGH } {
                    return Err([unsent, sent]);
                }
            }
            // (The thread that follows the queues gives them back.)
            std::thread::sleep(Duration::from_micros(200));
        }
    }
}

/// An event, given back in the end.
struct Event(HANDLE);

// SAFETY: a handle of the process, for any of its threads.
unsafe impl Send for Event {}
// SAFETY: as above.
unsafe impl Sync for Event {}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: ours.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// A word of the engine's, as the card has it.
struct Signal {
    fence: ID3D12Fence,
    /// Whether somebody signals the fence as the word is written: a queue, or [`Signals::told`].
    followed: bool,
    last: u64,
    /// The highest value each queue is surely behind: it wrote it or waited for it.
    behind: [u64; QUEUES],
    /// Less was written than was there. Its values say nothing about what came first any more.
    fell: bool,
}

impl Signal {
    fn new(fence: ID3D12Fence) -> Signal {
        Signal { fence, followed: false, last: 0, behind: [0; QUEUES], fell: false }
    }
}

/// A word and its fence that do not say the same yet.
struct Late {
    address: u64,
    value: u64,
    fence: ID3D12Fence,
    /// The card writes it: the memory follows the fence. Else a queue waits for one that nobody was seen to write: the fence follows the memory.
    by_card: bool,
}

/// The words the engine's queues wait for each other with, by address.
struct Signals {
    device: ID3D12Device,
    all: Mutex<HashMap<u64, Signal>>,
    late: Mutex<Vec<Late>>,
    any: AtomicBool,
    wake: Event,
    waits: AtomicU64,
    writes: AtomicU64,
    told: AtomicU64,
    /// Waits that were left out ([`spares_waits`]).
    spared: AtomicU64,
    /// Waits for words nobody was seen to write; writes of less than was there; words whose memory was gone.
    strange: AtomicU64,
    fell: AtomicU64,
    gone: AtomicU64,
}

impl Signals {
    fn new(device: &ID3D12Device) -> Result<Signals, String> {
        // SAFETY: a plain creation.
        let wake = Event(unsafe { CreateEventW(None, false, false, None) }.map_err(err("an event for our lists"))?);
        Ok(Signals {
            device: device.clone(),
            all: Mutex::default(),
            late: Mutex::default(),
            any: AtomicBool::new(false),
            wake,
            waits: AtomicU64::new(0),
            writes: AtomicU64::new(0),
            told: AtomicU64::new(0),
            spared: AtomicU64::new(0),
            strange: AtomicU64::new(0),
            fell: AtomicU64::new(0),
            gone: AtomicU64::new(0),
        })
    }

    /// `XIAOHU_NATIVE_FENCE_RETRY=1`: retry lazy runtime fence creation on transient out-of-memory instead of silently dropping the signal.
    fn retries_fence() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_FENCE_RETRY"))
    }

    /// The word's fence, for one who writes `value` or waits (`None`); and whether anybody was seen to write it (now, or before).
    fn fence(&self, address: u64, value: Option<u64>) -> Option<(ID3D12Fence, bool)> {
        let update = |s: &mut Signal, retried: bool| -> Option<(ID3D12Fence, bool)> {
            if let Some(value) = value {
                if retried && s.followed && value <= s.last {
                    // Another writer already signalled at or past `value` while we retried; do not step `last` or the fence backwards.
                    return None;
                }
                if value < s.last {
                    self.fell.fetch_add(1, Relaxed);
                    s.fell = true;
                }
                s.last = value;
                if !std::mem::replace(&mut s.followed, true) {
                    // From now on it is signalled as it is written: nothing may set it to what the memory said some time ago.
                    lock(&self.late).retain(|l| l.by_card || l.address != address);
                }
            }
            Some((s.fence.clone(), s.followed))
        };
        let mut all = lock(&self.all);
        match all.entry(address) {
            std::collections::hash_map::Entry::Occupied(e) => return update(e.into_mut(), false),
            std::collections::hash_map::Entry::Vacant(e) => {
                // SAFETY: a plain creation. (If it fails the device is gone, and the next call says it.)
                match unsafe { self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) } {
                    Ok(fence) => return update(e.insert(Signal::new(fence)), false),
                    Err(_) if !Self::retries_fence() => return None,
                    Err(why) if why.code() != windows::Win32::Foundation::E_OUTOFMEMORY => {
                        tracing::error!("PC renderer: no fence for word {address:#x}: {why}");
                        return None;
                    }
                    Err(_) => {}
                }
            }
        }
        drop(all);
        // SAFETY: a plain creation, outside `self.all` so retries do not hold the map lock.
        let made: ID3D12Fence = match super::promise::again(|| unsafe { self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }) {
            Ok(fence) => fence,
            Err(why) => {
                tracing::error!("PC renderer: no fence for word {address:#x}: {why}");
                return None;
            }
        };
        let mut all = lock(&self.all);
        let s = all.entry(address).or_insert_with(|| Signal::new(made));
        update(s, true)
    }

    fn write(&self, queue: &ID3D12CommandQueue, address: u64, value: u64) {
        self.writes.fetch_add(1, Relaxed);
        let Some((fence, _)) = self.fence(address, Some(value)) else { return };
        // SAFETY: a fence that lives as long as `self`.
        let _ = unsafe { queue.Signal(&fence, value) };
        self.is_late(Late { address, value, fence, by_card: true });
    }

    fn wait(&self, queue: &ID3D12CommandQueue, address: u64, value: u64) {
        self.waits.fetch_add(1, Relaxed);
        let Some((fence, followed)) = self.fence(address, None) else { return };
        // SAFETY: as above, and a plain query.
        let there = unsafe {
            let _ = queue.Wait(&fence, value);
            fence.GetCompletedValue() >= value
        };
        // (One that was set once and for all is waited for again and again.)
        if !followed && !there {
            self.strange.fetch_add(1, Relaxed);
            self.is_late(Late { address, value, fence, by_card: false });
        }
    }

    /// What the card has come to with a word (0: nobody gave it or waited for it yet).
    fn there(&self, address: u64) -> u64 {
        // SAFETY: a plain query. (Of a device that is gone it says all ones.)
        lock(&self.all).get(&address).map_or(0, |s| unsafe { s.fence.GetCompletedValue() })
    }

    /// Whether what queue `which` is given from here on runs behind `value` of the word without a wait, too.
    fn is_behind(&self, which: usize, address: u64, value: u64) -> bool {
        let all = lock(&self.all);
        let Some(s) = all.get(&address).filter(|s| !s.fell) else { return false };
        // SAFETY: a plain query. (Of a device that is gone it says all ones.)
        let there = || matches!(unsafe { s.fence.GetCompletedValue() }, now if now >= value && now != u64::MAX);
        let is = s.behind[which] >= value || there();
        self.spared.fetch_add(is.into(), Relaxed);
        is
    }

    /// Queue `which` wrote the word or was told to wait for it.
    fn comes_behind(&self, which: usize, address: u64, value: u64) {
        if tracks_behind()
            && let Some(s) = lock(&self.all).get_mut(&address)
        {
            s.behind[which] = s.behind[which].max(value);
        }
    }

    /// (What the processor wrote before it says the word may still be on its way to the card: `mapper` has the word follow it.)
    fn told(&self, address: u64, value: u64, mapper: &Mapper) {
        self.told.fetch_add(1, Relaxed);
        let Some((fence, _)) = self.fence(address, Some(value)) else { return };
        if mapper.says(&fence, value) {
            return;
        }
        // SAFETY: as above.
        let _ = unsafe { fence.Signal(value) };
    }

    fn is_late(&self, l: Late) {
        lock(&self.late).push(l);
        if !self.any.swap(true, Release) {
            // SAFETY: ours.
            let _ = unsafe { SetEvent(self.wake.0) };
        }
    }

    fn any_late(&self) -> bool {
        self.any.load(Acquire)
    }

    /// Lets memory and fences say the same.
    fn look(&self) {
        if !self.any_late() {
            return;
        }
        let mut late = lock(&self.late);
        late.retain(|l| {
            // SAFETY: a plain query.
            if l.by_card && unsafe { l.fence.GetCompletedValue() } < l.value {
                return true;
            }
            let Some(now) = word(l.address) else {
                self.gone.fetch_add(1, Relaxed);
                return false;
            };
            if l.by_card {
                // SAFETY: memory of the title's with a word its queues use, which is there.
                unsafe { AtomicU64::from_ptr(l.address as *mut u64) }.store(l.value, Release);
                labels::went("in memory", 0, l.address, l.value);
                return false;
            }
            if now >= l.value {
                // SAFETY: nobody else signals it (see [`Self::fence`], which takes this lock).
                let _ = unsafe { l.fence.Signal(now) };
            }
            now < l.value
        });
        self.any.store(!late.is_empty(), Release);
    }

    fn line(&self) -> String {
        let n = |v: &AtomicU64| v.load(Relaxed);
        format!(
            "{} words between the queues: {} waits, {} writes of the card's, {} of the processor's; {} waits for one nobody was seen to write, {} \
             writes of less than was there, {} words whose memory was gone{}",
            lock(&self.all).len(),
            n(&self.waits),
            n(&self.writes),
            n(&self.told),
            n(&self.strange),
            n(&self.fell),
            n(&self.gone),
            if tracks_behind() || n(&self.spared) != 0 { format!("; {} waits spared", n(&self.spared)) } else { String::new() },
        )
    }
}

#[cfg(test)]
#[path = "submit_tests.rs"]
mod tests;
