//! The title's graphics heap as one buffer in the card's memory, fed from
//! title memory at the moments the title states a range of it written.
//!
//! Title memory stays what the title reads and writes. The heap's title
//! buffer (the title's resource over its transient pool, frame heaps and
//! pools) gets one buffer in the card's memory, which shaders bind and
//! which is the layer's only copy of it (`crate::shadow`, the fed heap).
//! Its whole range goes up once when it is made ([`fill`]). After that the
//! title-side hooks call [`written`] with each range the title announces:
//! the bytes are taken from title memory into upload memory at once, on the
//! caller's thread, and a copy of them into the card buffer is queued.
//! Ahead of every host submission the copies queued so far go to the copy
//! queue (`crate::host`, `Host::copy_send`), and the submission's queue
//! waits for them (`Host::behind_copies`). Nothing comes back from the card
//! and nothing is compared: the card's own writes live in the card buffer
//! alone, and the ranges the card alone writes (the title's frame heaps 4
//! and 5, [`cards_own`]) are never a copy's destination.
//!
//! The feed knows nothing of the title's structures: the hooks turn the
//! title's calls into byte ranges.
//!
//! The feed's lock protects what the feed holds; upload memory is made with
//! no lock held, since every submission takes the lock, and the range it
//! was made for is worked out again under the lock before it is cut
//! (`Feed`).
//!
//! Diagnostics builds, `XIAOHU_HEAP_CHECK=1`: the feed keeps a model in
//! the PC's memory of every byte it queued, the first fill's included, and
//! at each flip ([`flipped`]) compares title memory with it over the heap's
//! range but the transient pool ([`transient_pool`]), whose pages of
//! contexts still recording differ rightly. A difference is a CPU write no
//! announcement carried; one in the card's own ranges is a CPU write where
//! the design has the CPU write nothing. And at each list's submission
//! ([`Reads`]) it compares title memory with the model over the ranges of
//! the heap the list's binds read, the transient pool's included: a
//! difference there is bytes a list is sent to read that had not gone up
//! as they are, announced after the list or written after their
//! announcement.
//!
//! Such a difference is one of three things, which the submission alone
//! cannot tell apart: bytes the title wrote for the list's frame and
//! announced only after the submission (the card is stale for the list);
//! bytes inside a wide view that no shader of the list reads; bytes the
//! title already wrote for a later frame, or a list submitted late (a part
//! a queue held behind a wait). So each differing range is said with the
//! list's host queue, whether it is a released part, how many frame-heap
//! flips lie between the recording of its binds and its submission, the
//! program whose bind asked and the runs of differing bytes in it (where in
//! a view they lie); and it is followed ([`Follow`]) to the announcements
//! that cover its runs afterwards: which announcement, before the list's
//! flight landed or by which flip, and whether it carried the bytes the
//! list was sent beside, or never within [`FOLLOW_FLIPS`] flips.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

use crate::host::{CopyClass, CopyRef};
use crate::shadow::Shadow;
use crate::staging::{IN_FLIGHT_SLOTS, InFlightTable, Made, Piece, RawPiece, Staging, Want};

/// What the title's announcement was (for the counts only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A cache write-back of cached heap memory.
    WriteBack,
    /// The frame heaps' flip: what was allocated after the write-back job.
    Flip,
    /// A transient page released.
    TransientRelease,
    /// A kept transient page at a kick, up to its cursor.
    TransientKick,
    /// A transient page its context retired and still holds, at the enqueue
    /// of lists that read it.
    TransientRetired,
    /// The material constants pool.
    Material,
    /// The record pool.
    RecordPool,
    /// The instance lists a view's finish job fills (frame heap 5).
    InstanceLists,
    /// A write of the layer's own, or a file/storage read, into title memory ([`layer_wrote`]).
    Layer,
}

#[cfg(feature = "diagnostics")]
impl Event {
    /// The announcement in words, for the check's lines.
    fn words(self) -> &'static str {
        match self {
            Event::WriteBack => "a cache write-back",
            Event::Flip => "the frame heaps' flip",
            Event::TransientRelease => "a transient release",
            Event::TransientKick => "a transient kick",
            Event::TransientRetired => "a retired transient page at an enqueue",
            Event::Material => "the material constants",
            Event::RecordPool => "the record pool",
            Event::InstanceLists => "a view's instance lists",
            Event::Layer => "a write of ours",
        }
    }
}

/// How many [`Event`]s there are.
const EVENTS: usize = 9;

/// Whether the title-side hooks are all in ([`hooked`]).
static HOOKED: AtomicBool = AtomicBool::new(false);

/// Whether the heap is not fed: said once, at the first ask for its title
/// buffer that finds it cannot be ([`feeding`], [`refused`]).
static NOT_FED: AtomicBool = AtomicBool::new(false);

/// Select the fast unbatched writeback handler when installing title hooks.
pub fn specialize_writeback_hook() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off(
        &ON,
        "XIAOHU_SPECIALIZE_WRITEBACK_HOOK",
        "specialize the writeback hook",
    )
}

/// The title-side hooks are all in: announcements will come. Without this
/// the heap is not fed.
pub fn hooked() {
    set_hooked(true);
}

/// Whether the heap is fed here (or is to be, once its title buffer is
/// asked for): otherwise a hook has nothing to tell.
pub fn on() -> bool {
    is_hooked() && !is_not_fed()
}

/// A title buffer `[start, start + len)` of the graphics heap is asked for
/// a copy (`crate::shadow`): whether the heap is fed. Says once why not.
pub(crate) fn feeding(start: u64, len: u64) -> bool {
    if is_not_fed() {
        return false;
    }
    if made() {
        return true;
    }
    if !is_hooked() {
        refused(
            start,
            len,
            "the heap events' hooks, the title's statements that a range of the heap is written, are not all in \
             for this build (`apps/xiaohu` `heap_events`)",
        );
        return false;
    }
    if !crate::titleviews::shown(start as usize, len as usize) {
        refused(start, len, "the runtime's views do not show all of its memory");
        return false;
    }
    true
}

/// The heap is not fed from now on, for `why`: each title buffer in it has
/// a host copy of its own, as other title memory (said once).
pub(crate) fn refused(start: u64, len: u64, why: &str) {
    if mark_not_fed() {
        tracing::warn!("the title's graphics heap {start:#x}+{len:#x} is not fed, its buffers have host copies of their own: {why}");
    }
}

/// Whether the card buffer is made ([`fill`]).
pub(crate) fn made() -> bool {
    watch_range().1 != 0
}

/// A title buffer `[start, start + len)` of the graphics heap that the fed
/// heap does not hold has a host copy of its own beside it (said once: the
/// heap has one title buffer over all of it, and that is what is fed).
pub(crate) fn beside(start: u64, len: u64) {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::warn!(
            "the title's graphics heap: a title buffer {start:#x}+{len:#x} outside the fed heap's range has a host copy of its own (said once)"
        )
    });
}

/// A named part of the heap's title memory, `[from, to)`, for the check's
/// report ([`regions`]).
#[derive(Clone, Copy, Debug)]
pub struct Region {
    pub name: &'static str,
    pub from: usize,
    pub to: usize,
}

#[path = "heapfeed_lanes.rs"]
mod lanes;

/// A copy queued: `len` bytes from `offset` of upload buffer (either
/// `buffer` for standalone / legacy cuts, or arena `arena` resolved once per
/// submission in [`TakenFeed`]), to offset `at` of the card buffer.
pub(crate) struct Queued {
    pub(crate) buffer: Option<ID3D12Resource>,
    pub(crate) offset: u64,
    pub(crate) arena: Option<usize>,
    pub(crate) at: u64,
    pub(crate) len: u64,
    /// Number of [`Staging`] arena cuts coalesced into this copy, so
    /// [`Staging::taken_n`] decrements `waiting` once per cut.
    pieces: u32,
    /// Global monotonic sequence number used to merge per-thread TLS lane
    /// entries with direct `FEED` entries in exact chronological order.
    seq: u64,
}

/// Drained fed-heap batch for one submission: arena `ID3D12Resource` handles
/// are cloned at most once per arena per submission instead of once per cut.
pub(crate) struct TakenFeed {
    pub(crate) queued: Vec<Queued>,
    pub(crate) arenas: Vec<Option<ID3D12Resource>>,
    pub(crate) to: ID3D12Resource,
}

#[cfg(test)]
pub(crate) fn test_upload(buffer: ID3D12Resource, to: ID3D12Resource, len: u64) -> TakenFeed {
    TakenFeed {
        queued: vec![Queued { buffer: Some(buffer), offset: 0, arena: None, at: 0, len, pieces: 1, seq: 0 }],
        arenas: Vec::new(),
        to,
    }
}

impl TakenFeed {
    #[inline]
    pub(crate) fn source<'a>(&'a self, q: &'a Queued) -> &'a ID3D12Resource {
        if let Some(ref buf) = q.buffer {
            buf
        } else {
            let idx = q.arena.expect("queued entry has buffer or arena");
            self.arenas[idx].as_ref().expect("arena buffer cloned for submission")
        }
    }

    /// Highest global `seq` among this batch's queued copies (`0` when TLS lanes
    /// are off or `queued` is empty).
    #[inline]
    pub(crate) fn max_seq(&self) -> u64 {
        self.queued.iter().map(|q| q.seq).max().unwrap_or(0)
    }

    /// Lowest global `seq` among this batch's queued copies (`u64::MAX` when
    /// `queued` is empty).
    #[inline]
    pub(crate) fn min_seq(&self) -> u64 {
        self.queued.iter().map(|q| q.seq).min().unwrap_or(u64::MAX)
    }
}

/// The card buffer and what it is of.
struct Heap {
    /// Title memory `[start, end)`: the heap's title buffer.
    start: usize,
    end: usize,
    /// Its copy, the fed heap (`Shadow::fed`), which holds the card buffer.
    shadow: Arc<Shadow>,
}

static IN_FLIGHT: InFlightTable = InFlightTable::new();

struct Feed {
    heap: Option<Heap>,
    queued: Vec<Queued>,
    /// In-flight unlocked copies (`XIAOHU_FEED_COPY_UNLOCKED=1`): `(from, to, snapshot)`.
    snapshots: Vec<(usize, usize, Arc<Snapshot>)>,
    /// Bitmask of [`IN_FLIGHT`] slots claimed under `FEED` (`XIAOHU_FEED_SLOTS`).
    active_slots: u64,
    /// True if any entry in `queued` came from per-thread TLS lanes (so
    /// `take_for_send` verifies/restores global `seq` ordering outside `FEED`).
    has_tls_entries: bool,
    /// Per-event (count, bytes) accumulated under `FEED` without atomic RMWs
    /// when `XIAOHU_HEAPFEED_FAST=1`, drained into [`COUNTS`] by [`line`].
    event_counts: [u64; 2 * EVENTS],
    /// Refused (count, bytes) accumulated under `FEED` when `XIAOHU_HEAPFEED_FAST=1`.
    refused_counts: [u64; 2],
    staging: Staging,
    /// The ranges the card alone writes, `[from, to)`, sorted and apart
    /// ([`cards_own`]).
    cards_own: Vec<(usize, usize)>,
    /// The heap's named parts ([`regions`]), for the check's report.
    #[cfg(feature = "diagnostics")]
    regions: Vec<Region>,
    /// With the check ([`check_on`]): the heap's bytes as the feed queued
    /// them, from the heap's start.
    #[cfg(feature = "diagnostics")]
    model: Option<Vec<u8>>,
    /// With the check: the differing ranges of lists' reads being followed
    /// to the announcements that cover them.
    #[cfg(feature = "diagnostics")]
    follow: Follow,
}

static FEED: Mutex<Feed> = Mutex::new(Feed {
    heap: None,
    queued: Vec::new(),
    snapshots: Vec::new(),
    active_slots: 0,
    has_tls_entries: false,
    event_counts: [0; 2 * EVENTS],
    refused_counts: [0; 2],
    staging: Staging::new("upload memory of the fed graphics heap", uploads_made),
    cards_own: Vec::new(),
    #[cfg(feature = "diagnostics")]
    regions: Vec::new(),
    #[cfg(feature = "diagnostics")]
    model: None,
    #[cfg(feature = "diagnostics")]
    follow: Follow::new(),
});

/// The transient pool's title range `[from, to)` ([`transient_pool`]).
static TRANSIENT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The title's transient pool is `[range.0, range.1)` of title memory: the
/// check leaves it out ([`flipped`]).
pub fn transient_pool(range: (usize, usize)) {
    TRANSIENT[0].store(range.0 as u64, Ordering::Relaxed);
    TRANSIENT[1].store(range.1 as u64, Ordering::Relaxed);
}

/// `XIAOHU_HEAP_CHECK=1` (diagnostics builds): the check of what went up
/// against title memory, at each flip and at each list's submission.
#[cfg(feature = "diagnostics")]
pub(crate) fn check_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::asked("XIAOHU_HEAP_CHECK").unwrap_or(false))
}

#[derive(Default)]
struct Snapshot {
    ready: Mutex<bool>,
    wake: std::sync::Condvar,
}

impl Snapshot {
    fn finish(&self) {
        *self.ready.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.wake.notify_all();
    }

    fn wait(&self) {
        let ready = self.ready.lock().unwrap_or_else(|e| e.into_inner());
        drop(self.wake.wait_while(ready, |r| !*r).unwrap_or_else(|e| e.into_inner()));
    }
}

/// RAII guard for an in-flight unlocked [`Snapshot`] copy; guarantees `finish()`
/// and removal from `FEED.snapshots` run even if the copy unwinds. Must only be
/// constructed after releasing the `FEED` mutex.
struct SnapshotGuard(Option<Arc<Snapshot>>);

impl Drop for SnapshotGuard {
    fn drop(&mut self) {
        if let Some(job) = self.0.take() {
            job.finish();
            self::feed()
                .snapshots
                .retain(|(_, _, entry)| !Arc::ptr_eq(entry, &job));
        }
    }
}

/// `XIAOHU_FEED_COPY_UNLOCKED=1` (or `VICTORY_FEED_COPY_UNLOCKED=1`, default OFF):
/// reserve >=64 KiB non-split upload cuts under `FEED`, perform the memory copy
/// unlocked, and synchronize overlapping writes / `cards_own` / drains via `Snapshot`.
fn copy_unlocked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_FEED_COPY_UNLOCKED", "VICTORY_FEED_COPY_UNLOCKED").unwrap_or(false)
    })
}

/// `XIAOHU_HEAP_EVENT_BATCH` (or `VICTORY_HEAP_EVENT_BATCH`, default ON): pure
/// waste removal — batch multi-range hook announcements into one `FEED` lock
/// with pre-lock range coalescing and pre-size `feed.queued` outside `FEED`.
pub fn heap_event_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_HEAP_EVENT_BATCH", "VICTORY_HEAP_EVENT_BATCH").unwrap_or(true)
    })
}

/// `XIAOHU_HEAPFEED_FAST` (or `VICTORY_HEAPFEED_FAST`, default ON): pure waste
/// removal inside `FEED` — skip per-cut arena `ID3D12Resource` COM `AddRef`/
/// `Release`/`QueryInterface` (cloning each referenced arena buffer once per
/// submission in `take_for_send`) and accumulate per-event counts in plain
/// `Feed` fields instead of `lock xadd` atomics under `FEED`.
fn heapfeed_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::asked_either("XIAOHU_HEAPFEED_FAST", "VICTORY_HEAPFEED_FAST").unwrap_or(true))
}

/// `XIAOHU_FEED_SLOTS` (or `VICTORY_FEED_SLOTS`): zero-allocation 64-slot
/// unlocked copy table for non-split cuts >= threshold (4 KiB when `=1`, or
/// explicit byte threshold >= 256). Automatically active at 4 KiB when
/// `XIAOHU_FEED_TLS_LANES` is on unless explicitly set to `0`.
fn feed_slots_threshold() -> Option<usize> {
    static THRESH: OnceLock<Option<usize>> = OnceLock::new();
    *THRESH.get_or_init(|| {
        let val = std::env::var("XIAOHU_FEED_SLOTS")
            .or_else(|_| std::env::var("VICTORY_FEED_SLOTS"))
            .ok();
        let said = val.as_deref().map(xiaohu_core::switch::unquoted).filter(|s| !s.is_empty());
        match said.map(|s| (xiaohu_core::switch::on_off(s), s)) {
            Some((Some(on), _)) => on.then_some(4 * 1024),
            Some((None, s)) => s.parse::<usize>().ok().filter(|&n| n >= 256),
            None => lanes::enabled().then_some(lanes::TLS_MAX_COPY),
        }
    })
}

/// `XIAOHU_TRIM_FEED_CLOCK` (or `VICTORY_TRIM_FEED_CLOCK`): skip per-announcement
/// `Instant::now()` / `elapsed()` when `XIAOHU_CARD_TIMES` is off. Pure waste
/// removal in plain release builds (default ON there, because `HELD_US` is only
/// logged at `DEBUG` level which release caps to `INFO`); default OFF in
/// diagnostics builds unless set to `1`.
fn trim_feed_clock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_TRIM_FEED_CLOCK", "VICTORY_TRIM_FEED_CLOCK")
            .unwrap_or(!cfg!(feature = "diagnostics"))
    })
}

/// The switches read here, for the test that puts every switch through every
/// word (`perf_flag_words_test.rs`).
#[cfg(test)]
pub(crate) const SWITCHES: [(&str, fn() -> bool); 7] = [
    ("XIAOHU_FEED_COPY_UNLOCKED", copy_unlocked),
    ("XIAOHU_HEAP_COPY_COMPACT", heap_copy_compact),
    ("XIAOHU_HEAP_EVENT_BATCH", heap_event_batch),
    ("XIAOHU_HEAPFEED_FAST", heapfeed_fast),
    ("XIAOHU_FEED_SLOTS", || feed_slots_threshold().is_some()),
    ("XIAOHU_TRIM_FEED_CLOCK", trim_feed_clock),
    ("XIAOHU_FEED_TLS_LANES", lanes::enabled),
];

#[derive(Clone, Copy)]
struct FeedConfig {
    time_lock: bool,
    fast: bool,
    slots_thresh: Option<usize>,
    copy_unlocked: bool,
    batch: bool,
}

#[inline]
fn feed_config() -> FeedConfig {
    static CFG: OnceLock<FeedConfig> = OnceLock::new();
    *CFG.get_or_init(|| FeedConfig {
        time_lock: !trim_feed_clock() || crate::cardzones::times(),
        fast: heapfeed_fast(),
        slots_thresh: feed_slots_threshold(),
        copy_unlocked: copy_unlocked(),
        batch: heap_event_batch(),
    })
}

fn feed() -> std::sync::MutexGuard<'static, Feed> {
    FEED.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn trim_uploads(finished: u64, now: u64) {
    let released = match FEED.try_lock() {
        Ok(mut feed) => feed.staging.trim(finished, now),
        Err(_) => return,
    };
    if !released.is_empty() {
        tracing::debug!(arenas = released.len(), "fed graphics heap: released idle upload arenas");
        if crate::perf_flags::defer_empty_drops() {
            // SAFETY: plain desc queries on live upload arena buffers outside `FEED`.
            let bytes: u64 = released.iter().map(|arena| unsafe { arena.GetDesc() }.Width).sum();
            crate::host::release_later(crate::host::DeferredDropKind::UploadArena, released, bytes);
        } else if crate::perf_flags::effective_sweep_budget_us() > 0 {
            crate::host::drop_later(released);
        }
    }
}

/// The heap's title range `[start, end)` once its card buffer is made (0, 0
/// before): asked with no lock. Set once, under the feed's lock.
static RANGE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

#[cfg(test)]
#[derive(Clone, Copy)]
struct TestWatchState {
    start: u64,
    end: u64,
    hooked: bool,
    not_fed: bool,
}

#[cfg(test)]
std::thread_local! {
    static TEST_WATCH_STATE: std::cell::Cell<Option<TestWatchState>> =
        const { std::cell::Cell::new(None) };
}

#[inline]
fn watch_range() -> (u64, u64) {
    #[cfg(test)]
    if let Some(state) = TEST_WATCH_STATE.with(|slot| slot.get()) {
        return (state.start, state.end);
    }
    // The end publishes the start. Reading them in the other order can
    // give a lane a zero base and a real end during the first fill.
    let end = RANGE[1].load(Ordering::Acquire);
    #[cfg(test)]
    moment::reached(moment::Moment::RangeEnd);
    if end == 0 { (0, 0) } else { (RANGE[0].load(Ordering::Acquire), end) }
}

#[inline]
fn is_hooked() -> bool {
    #[cfg(test)]
    if let Some(state) = TEST_WATCH_STATE.with(|slot| slot.get()) {
        return state.hooked;
    }
    HOOKED.load(Ordering::Relaxed)
}

#[inline]
fn is_not_fed() -> bool {
    #[cfg(test)]
    if let Some(state) = TEST_WATCH_STATE.with(|slot| slot.get()) {
        return state.not_fed;
    }
    NOT_FED.load(Ordering::Acquire)
}

fn set_hooked(value: bool) {
    #[cfg(test)]
    if TEST_WATCH_STATE.with(|slot| {
        if let Some(mut state) = slot.get() {
            state.hooked = value;
            slot.set(Some(state));
            true
        } else {
            false
        }
    }) {
        return;
    }
    HOOKED.store(value, Ordering::Relaxed);
}

#[inline]
fn mark_not_fed() -> bool {
    #[cfg(test)]
    if let Some(was_not_fed) = TEST_WATCH_STATE.with(|slot| {
        let Some(mut state) = slot.get() else {
            return None;
        };
        let was_not_fed = state.not_fed;
        state.not_fed = true;
        slot.set(Some(state));
        Some(was_not_fed)
    }) {
        return !was_not_fed;
    }
    !NOT_FED.swap(true, Ordering::AcqRel)
}

/// Whether copies are queued (asked at every submission).
static QUEUED: AtomicBool = AtomicBool::new(false);

/// The bytes of the copies queued since they last went to the copy queue.
static QUEUED_BYTES: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
pub(crate) fn queued_bytes() -> u64 {
    QUEUED_BYTES.load(Ordering::Relaxed)
}

/// Queued bytes from which an announcement sends them to the copy queue
/// at once, ahead of the next submission (`crate::host::heap_early`). The
/// card's link to the PC moves some 6 GB/s at best (PCIe 3.0 x8 on a
/// laptop card), and a frame announces some 22-25 MB: sent only with the
/// next submission, a frame's last batch made the graphics queue wait for
/// it, about 5 ms a frame of a 6 GB card's 44. Sent as they come, the copy
/// queue moves them while the title still records and the graphics queue
/// still runs the frame before.
pub(crate) const EARLY_BYTES: u64 = 512 << 10;

/// Whether the queued copies are [`EARLY_BYTES`] or more.
fn early_due(queued: u64) -> bool {
    queued >= EARLY_BYTES
}

pub(crate) fn try_early(bytes: u64, send: impl FnOnce()) {
    if early_due(bytes) {
        send();
    }
}

#[inline]
fn try_heap_early() {
    let bytes = QUEUED_BYTES.load(Ordering::Relaxed);
    try_early(bytes, || crate::host::heap_early(bytes));
}

/// Since the last frame line: per [`Event`], copies queued and their bytes;
/// then ranges refused (in the card's own memory) and their bytes; ranges
/// dropped before the card buffer was made and their bytes; reads of title
/// memory that faulted and went through the kernel; microseconds the
/// feed's lock was held by announcements.
static COUNTS: [AtomicU64; 2 * EVENTS + 6] = [const { AtomicU64::new(0) }; 2 * EVENTS + 6];
const REFUSED: usize = 2 * EVENTS;
const DROPPED: usize = 2 * EVENTS + 2;
const FAULTED: usize = 2 * EVENTS + 4;
const HELD_US: usize = 2 * EVENTS + 5;

fn count(at: usize, n: u64) {
    COUNTS[at].fetch_add(n, Ordering::Relaxed);
}

/// Upload buffers made for the feed since the start: arenas, buffers of
/// their own; and their bytes.
static MADE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// [`Staging`]'s note of an upload buffer made.
fn uploads_made(arena: bool, bytes: u64) {
    let i = usize::from(!arena);
    MADE[i].fetch_add(1, Ordering::Relaxed);
    MADE[2 + i].fetch_add(bytes, Ordering::Relaxed);
}

/// Copies `len` bytes of title memory at `src` into `dst` (upload memory
/// of ours). The source lies in the heap's range, which the runtime's views
/// showed whole when the card buffer was made and which stays reserved for
/// the run, so it is read where it is; a fault all the same goes to the
/// kernel's read, and a range the kernel cannot read either is zeros.
fn take(src: usize, dst: *mut u8, len: usize) {
    if crate::safecopy::copy_known(src as *const u8, dst, len) {
        return;
    }
    count(FAULTED, 1);
    // SAFETY: `dst` is mapped upload memory of `len` bytes, written only
    // by this thread under the feed's lock.
    let into = unsafe { std::slice::from_raw_parts_mut(dst, len) };
    if !crate::host::read_title(src as *const u8, into) {
        into.fill(0);
    }
}

/// Whether a consecutive queued copy `(arena, offset, at, len)` from the same
/// staging arena buffer can be coalesced into the previous entry `(prev_arena,
/// prev_offset, prev_at, prev_len, prev_pieces)` without introducing any gap.
#[inline]
fn can_coalesce_span(
    prev_arena: Option<usize>,
    prev_offset: u64,
    prev_at: u64,
    prev_len: u64,
    prev_pieces: u32,
    arena: Option<usize>,
    offset: u64,
    at: u64,
    len: u64,
) -> Option<u64> {
    if arena.is_some()
        && prev_arena == arena
        && prev_offset.checked_add(prev_len) == Some(offset)
        && prev_at.checked_add(prev_len) == Some(at)
        && prev_pieces < u32::MAX
    {
        prev_len.checked_add(len)
    } else {
        None
    }
}

impl Feed {
    /// Appends a queued copy, coalescing with the previous entry when both
    /// come from the same staging arena and touch contiguously in both upload
    /// offset and card-buffer destination.
    fn push_queued(&mut self, buffer: Option<ID3D12Resource>, offset: u64, arena: Option<usize>, at: u64, len: u64) {
        self.push_queued_at(buffer, offset, arena, at, len, None);
    }

    /// [`Feed::push_queued`] with the copy's place in the order of all copies
    /// if it was taken before the copy's bytes were read
    /// (`lanes::seq_before_bytes`).
    fn push_queued_at(
        &mut self,
        buffer: Option<ID3D12Resource>,
        offset: u64,
        arena: Option<usize>,
        at: u64,
        len: u64,
        seq: Option<u64>,
    ) {
        QUEUED_BYTES.fetch_add(len, Ordering::Relaxed);
        let tls_on = lanes::enabled();
        let seq = if tls_on { seq.unwrap_or_else(lanes::next_seq) } else { 0 };
        if let Some(prev) = self.queued.last_mut()
            && (!tls_on || prev.seq.wrapping_add(1) == seq)
            && let Some(merged_len) =
                can_coalesce_span(prev.arena, prev.offset, prev.at, prev.len, prev.pieces, arena, offset, at, len)
        {
            prev.len = merged_len;
            prev.pieces += 1;
            prev.seq = seq;
            return;
        }
        let was_empty = self.queued.is_empty();
        self.queued.push(Queued { buffer, offset, arena, at, len, pieces: 1, seq });
        if was_empty {
            QUEUED.store(true, Ordering::Release);
        }
    }

    #[inline]
    fn record_event(&mut self, event: Event, bytes: u64, fast: bool) {
        if fast {
            self.event_counts[2 * event as usize] += 1;
            self.event_counts[2 * event as usize + 1] += bytes;
        } else {
            count(2 * event as usize, 1);
            count(2 * event as usize + 1, bytes);
        }
    }

    #[inline]
    fn record_refused(&mut self, first: bool, bytes: u64, fast: bool) {
        if fast {
            if first {
                self.refused_counts[0] += 1;
            }
            self.refused_counts[1] += bytes;
        } else {
            if first {
                count(REFUSED, 1);
            }
            count(REFUSED + 1, bytes);
        }
    }

    /// Title bytes `[from, to)` of the heap into upload memory, and their
    /// copy queued, in this one section of the feed's lock. `made`: upload
    /// memory made for this range's [`Want`] with the lock let go, taken
    /// first; what of it is not used stays there for the caller to drop
    /// with the lock let go. `Err`: the range needs upload memory not yet
    /// made, and nothing was taken or queued.
    fn queue(&mut self, start: usize, from: usize, to: usize, made: &mut Option<Made>) -> Result<(), Want> {
        self.queue_with_fast(start, from, to, made, heapfeed_fast())
    }

    #[inline]
    fn queue_with_fast(
        &mut self,
        start: usize,
        from: usize,
        to: usize,
        made: &mut Option<Made>,
        fast: bool,
    ) -> Result<(), Want> {
        let len = (to - from) as u64;
        let (buffer, offset, data, arena) = if fast {
            let RawPiece { own, offset, data, arena } = self.staging.cut_from_raw(len, made)?;
            (own, offset, data, arena)
        } else {
            let Piece { buffer, offset, data, arena } = self.staging.cut_from(len, made)?;
            (Some(buffer), offset, data, arena)
        };
        // With the check: taken into the model, and from there into the
        // upload memory (write-combined: not read back).
        #[cfg(feature = "diagnostics")]
        if let Some(model) = &mut self.model {
            let beside = &mut model[from - start..to - start];
            take(from, beside.as_mut_ptr(), to - from);
            // SAFETY: `data` is mapped upload memory of `to - from` bytes,
            // apart from the model.
            unsafe { std::ptr::copy_nonoverlapping(beside.as_ptr(), data, to - from) };
            self.push_queued(buffer, offset, arena, (from - start) as u64, len);
            return Ok(());
        }
        let seq = lanes::seq_before_bytes();
        take(from, data, to - from);
        self.push_queued_at(buffer, offset, arena, (from - start) as u64, len, seq);
        Ok(())
    }
}

/// No upload memory could be made for a range of the heap: it did not go
/// up (said once).
fn no_upload_memory() {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::warn!("the fed graphics heap: no upload memory; a range did not go up (said once)"));
}

/// Announced title ranges `[from, to)` that found no upload memory. The title
/// announces bytes once: an announcement given up leaves the card with what it
/// had there before (draw records of an earlier frame) until the title happens
/// to write that memory again. So they are kept and announced again by the next
/// submission ([`take_for_send`]), with the bytes as they are then, which are
/// what the console's card would read.
struct Owed {
    any: AtomicBool,
    /// How often something was added: a refusal, as [`Owed::pay`] sees it.
    adds: AtomicU64,
    ranges: Mutex<Vec<(usize, usize)>>,
}

static OWED: Owed = Owed::new();
/// What was still owed when a taker of the queued copies ([`take_for_send`])
/// began: it goes through the reserve (`crate::upload_reserve`) behind the
/// submission's copies and ahead of its lists ([`pay_from_reserve`]).
static DUE: Owed = Owed::new();

/// The most of an owed range announced at once: a piece an arena in use can
/// hold, where the whole might ask for a buffer of its own again.
const OWED_PIECE: usize = 1 << 20;

impl Owed {
    const fn new() -> Self {
        Self { any: AtomicBool::new(false), adds: AtomicU64::new(0), ranges: Mutex::new(Vec::new()) }
    }

    fn is_any(&self) -> bool {
        self.any.load(Ordering::Acquire)
    }

    /// Keeps `more`, joined with what is kept where they meet.
    fn add(&self, more: impl IntoIterator<Item = (usize, usize)>) {
        let mut ranges = self.ranges.lock().unwrap_or_else(|e| e.into_inner());
        ranges.extend(more.into_iter().filter(|r| r.0 < r.1));
        ranges.sort_unstable();
        ranges.dedup_by(|next, last| {
            let meet = next.0 <= last.1;
            if meet {
                last.1 = last.1.max(next.1);
            }
            meet
        });
        self.any.store(!ranges.is_empty(), Ordering::Release);
        self.adds.fetch_add(1, Ordering::Relaxed);
    }

    /// What is kept, no longer kept here.
    fn take_all(&self) -> Vec<(usize, usize)> {
        let mut ranges = self.ranges.lock().unwrap_or_else(|e| e.into_inner());
        self.any.store(false, Ordering::Release);
        std::mem::take(&mut *ranges)
    }

    /// Announces what is kept with `announce` (address, bytes), piece by piece
    /// and with no lock of this held. What is refused again comes back by
    /// [`Owed::add`]. After that, pieces as long or longer stay kept without
    /// asking: each ask is an allocation the host refuses, made under the
    /// submission lock, and there can be thousands of ranges. Shorter ones may
    /// still fit what is left of an arena.
    fn pay(&self, mut announce: impl FnMut(usize, usize)) {
        if !self.is_any() {
            return;
        }
        let due = self.take_all();
        let mut refused = usize::MAX;
        let mut kept: Vec<(usize, usize)> = Vec::new();
        for (from, to) in due {
            for at in (from..to).step_by(OWED_PIECE) {
                let len = OWED_PIECE.min(to - at);
                if len >= refused {
                    kept.push((at, at + len));
                    continue;
                }
                let adds = self.adds.load(Ordering::Relaxed);
                announce(at, len);
                // (Another thread's refusal meanwhile counts too: memory is short.)
                if self.adds.load(Ordering::Relaxed) != adds {
                    refused = len;
                }
            }
        }
        if !kept.is_empty() {
            self.add(kept);
        }
    }
}

/// No upload memory for these announced ranges now: they go up with a later
/// submission ([`Owed`]).
fn owe(ranges: impl IntoIterator<Item = (usize, usize)>) {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::warn!(
            "the fed graphics heap: no upload memory for an announcement; it goes up with a later submission (said once)"
        )
    });
    OWED.add(ranges);
}

/// Announces what is owed ([`Owed`]) again; whether some of it still found no
/// upload memory.
pub(crate) fn pay_owed() -> bool {
    OWED.pay(|at, len| written(at, len, Event::Layer));
    OWED.is_any()
}

/// Whether bytes are owed now, those due included.
pub(crate) fn owes() -> bool {
    OWED.is_any() || DUE.is_any()
}

/// Whether [`pay_from_reserve`] has something to send.
pub(crate) fn is_due() -> bool {
    DUE.is_any()
}

/// Sends what is due through the reserve, under the submission lock and behind
/// the copies the submission took: the bytes are read here, so they are as new
/// as any of those.
pub(crate) fn pay_from_reserve(rounds: &mut crate::upload_reserve::Rounds<'_>) {
    for (mut at, to) in DUE.take_all() {
        while at < to {
            // (Before the feed's lock: a full reserve is sent and waited for.)
            let room = rounds.room((to - at).min(OWED_PIECE));
            let end = at + room.len;
            #[cfg_attr(not(feature = "diagnostics"), allow(unused_mut))]
            let mut feed = feed();
            let Some((start, stop, card)) = feed.heap.as_ref().map(|h| (h.start, h.end, h.shadow.buffer.clone()))
            else {
                return;
            };
            // With the check: into the model as well.
            #[cfg(feature = "diagnostics")]
            {
                let pieces: Vec<(usize, usize)> =
                    outside(at.max(start), end.min(stop), &feed.cards_own).into_iter().collect();
                if let Some(model) = &mut feed.model {
                    for (a, b) in pieces {
                        take(a, model[a - start..b - start].as_mut_ptr(), b - a);
                    }
                }
            }
            into_room(rounds, &room, (start, stop), &card, at, end, &feed.cards_own);
            drop(feed);
            at = end;
        }
    }
}

/// Title bytes `[at, end)` but those of `skip` into `room`, and their copies to
/// `card`, the copy of the heap `[start, stop)`. An announcement is owed as the
/// title made it ([`owe`]) and can reach past either end of the heap: it is cut
/// to it here, as [`written`] does. A copy past the end of `card` would remove
/// the device.
fn into_room(
    rounds: &mut crate::upload_reserve::Rounds<'_>,
    room: &crate::upload_reserve::Room,
    (start, stop): (usize, usize),
    card: &ID3D12Resource,
    at: usize,
    end: usize,
    skip: &[(usize, usize)],
) {
    assert!(end - at <= room.len);
    for (a, b) in outside(at.max(start), end.min(stop), skip) {
        // SAFETY: `room.data` maps `room.len` bytes, and `[a, b)` lies in `[at, end)`.
        take(a, unsafe { room.data.add(a - at) }, b - a);
        rounds.push(crate::host::CopyUp {
            class: CopyClass::Heap,
            to: card.clone(),
            from: room.buffer.clone(),
            offset: room.offset + (a - at) as u64,
            at: (a - start) as u64,
            len: (b - a) as u64,
        });
    }
}

/// The fed heap `shadow` (`Shadow::fed`) is made: it is registered, and its
/// whole range goes up from title memory, under the feed's lock (an
/// announcement is then either before it, and inside it, or after it, and
/// queued). Its upload memory is made first with no lock held
/// ([`Feed`]); the lock is then taken again, and if another fill came first
/// Persistent write-combined BAR pointer when `XIAOHU_FED_MAPPED=1` succeeded
/// on a `GPU_UPLOAD` heap (0 when disabled or fallen back to `DEFAULT`).
static MAPPED_BASE: AtomicUsize = AtomicUsize::new(0);
/// Count of lock-free direct BAR writers currently inside `take()`; drained by
/// `cards_own()` after setting the odd seqlock on `CARDS_OWN_MIRROR`.
static MAPPED_ACTIVE: AtomicUsize = AtomicUsize::new(0);
/// Counters for `XIAOHU_FED_MAPPED=1`:
/// `[0]` lock-free direct writes, `[1]` direct bytes written,
/// `[2]` locked/clipped writes, `[3]` refused bytes inside `cards_own`.
static MAPPED_STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static MAPPED_LOGGED_ONCE: AtomicBool = AtomicBool::new(false);

struct MappedActiveGuard;
impl Drop for MappedActiveGuard {
    #[inline]
    fn drop(&mut self) {
        MAPPED_ACTIVE.fetch_sub(1, Ordering::Release);
    }
}

/// Whether the fed graphics heap is directly CPU-mapped in `GPU_UPLOAD` memory
/// (`XIAOHU_FED_MAPPED=1`).
#[inline]
pub(crate) fn is_mapped() -> bool {
    MAPPED_BASE.load(Ordering::Relaxed) != 0
}

#[inline]
fn mapped_base() -> Option<*mut u8> {
    let p = MAPPED_BASE.load(Ordering::Acquire);
    (p != 0).then_some(p as *mut u8)
}

/// Drains this CPU core's write-combining buffers to PCIe when `XIAOHU_FED_MAPPED=1`
/// is active; a single relaxed load no-op otherwise.
#[inline]
pub(crate) fn wc_sfence() {
    if is_mapped() {
        wc_sfence_raw();
    }
}

#[inline]
fn wc_sfence_raw() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: `_mm_sfence` is part of SSE, always available on x86_64.
    unsafe {
        std::arch::x86_64::_mm_sfence();
    }
    #[cfg(not(target_arch = "x86_64"))]
    std::sync::atomic::fence(Ordering::Release);
}

/// Copies `[from, to)` clipped against `skip` (sorted, disjoint `cards_own`
/// ranges) directly into `dst_base + (a - start)`. Returns `(written_bytes, refused_bytes)`.
fn write_mapped_clipped(
    dst_base: *mut u8,
    start: usize,
    from: usize,
    to: usize,
    skip: &[(usize, usize)],
) -> (usize, usize) {
    if from >= to {
        return (0, 0);
    }
    let mut written_bytes = 0usize;
    for (a, b) in outside(from, to, skip) {
        let len = b - a;
        // SAFETY: `[a, b)` lies within `[start, end)` of the mapped fed heap
        // (`end - start <= buffer size`), and `take()` uses SEH-guarded copy.
        let dst = unsafe { dst_base.add(a - start) };
        take(a, dst, len);
        written_bytes += len;
    }
    (written_bytes, (to - from) - written_bytes)
}

fn write_mapped_one(dst_base: *mut u8, address: usize, len: usize, event: Event) {
    let end = address.saturating_add(len);
    let (start, stop) = watch_range();
    let (start, stop) = (start as usize, stop as usize);
    if stop == 0 || address >= stop || end <= start {
        return;
    }
    let from = address.max(start);
    let to = end.min(stop);
    if from >= to {
        return;
    }
    {
        MAPPED_ACTIVE.fetch_add(1, Ordering::SeqCst);
        let _active = MappedActiveGuard;
        if lanes::cards_own_disjoint(from, to) == Some(true) {
            let copy_len = to - from;
            // SAFETY: `[from, to)` is within `[start, stop)` of the persistently mapped BAR buffer.
            let dst = unsafe { dst_base.add(from - start) };
            take(from, dst, copy_len);
            wc_sfence_raw();
            MAPPED_STATS[0].fetch_add(1, Ordering::Relaxed);
            MAPPED_STATS[1].fetch_add(copy_len as u64, Ordering::Relaxed);
            count(2 * event as usize, 1);
            count(2 * event as usize + 1, copy_len as u64);
            return;
        }
    }
    let (written_bytes, refused_bytes) = {
        let feed = feed();
        let res = write_mapped_clipped(dst_base, start, from, to, &feed.cards_own);
        if res.0 > 0 {
            wc_sfence_raw();
        }
        res
    };
    MAPPED_STATS[2].fetch_add(1, Ordering::Relaxed);
    if written_bytes > 0 {
        MAPPED_STATS[1].fetch_add(written_bytes as u64, Ordering::Relaxed);
        count(2 * event as usize, 1);
        count(2 * event as usize + 1, written_bytes as u64);
    }
    if refused_bytes > 0 {
        MAPPED_STATS[3].fetch_add(refused_bytes as u64, Ordering::Relaxed);
        count(REFUSED, 1);
        count(REFUSED + 1, refused_bytes as u64);
    }
}

fn write_mapped_batch(dst_base: *mut u8, ranges: &[(usize, usize)], event: Event) {
    const BATCH_CHUNK: usize = 32;
    if ranges.len() > BATCH_CHUNK {
        for chunk in ranges.chunks(BATCH_CHUNK) {
            write_mapped_batch(dst_base, chunk, event);
        }
        return;
    }
    let (start, stop) = watch_range();
    let (start, stop) = (start as usize, stop as usize);
    if stop == 0 {
        return;
    }
    let mut buf = [(0usize, 0usize); BATCH_CHUNK];
    let mut n = 0usize;
    for &(address, len) in ranges {
        if len == 0 {
            continue;
        }
        let end = address.saturating_add(len);
        if address >= stop || end <= start {
            continue;
        }
        let from = address.max(start);
        let to = end.min(stop);
        if from < to {
            buf[n] = (from, to);
            n += 1;
        }
    }
    if n == 0 {
        return;
    }
    let m = coalesce_ranges(&mut buf[..n]);
    {
        MAPPED_ACTIVE.fetch_add(1, Ordering::SeqCst);
        let _active = MappedActiveGuard;
        let all_disjoint = buf[..m]
            .iter()
            .all(|&(from, to)| lanes::cards_own_disjoint(from, to) == Some(true));
        if all_disjoint {
            let mut total_bytes = 0usize;
            for &(from, to) in &buf[..m] {
                let len = to - from;
                // SAFETY: `[from, to)` is clamped within `[start, stop)` of the mapped BAR buffer.
                let dst = unsafe { dst_base.add(from - start) };
                take(from, dst, len);
                total_bytes += len;
            }
            wc_sfence_raw();
            MAPPED_STATS[0].fetch_add(m as u64, Ordering::Relaxed);
            MAPPED_STATS[1].fetch_add(total_bytes as u64, Ordering::Relaxed);
            count(2 * event as usize, m as u64);
            count(2 * event as usize + 1, total_bytes as u64);
            return;
        }
    }
    let (written_ranges, written_bytes, refused_ranges, refused_bytes) = {
        let feed = feed();
        let mut wr = 0u64;
        let mut wb = 0usize;
        let mut rr = 0u64;
        let mut rb = 0usize;
        for &(from, to) in &buf[..m] {
            let (w, r) = write_mapped_clipped(dst_base, start, from, to, &feed.cards_own);
            if w > 0 {
                wr += 1;
                wb += w;
            }
            if r > 0 {
                rr += 1;
                rb += r;
            }
        }
        if wb > 0 {
            wc_sfence_raw();
        }
        (wr, wb, rr, rb)
    };
    MAPPED_STATS[2].fetch_add(m as u64, Ordering::Relaxed);
    if written_bytes > 0 {
        MAPPED_STATS[1].fetch_add(written_bytes as u64, Ordering::Relaxed);
        count(2 * event as usize, written_ranges);
        count(2 * event as usize + 1, written_bytes as u64);
    }
    if refused_bytes > 0 {
        MAPPED_STATS[3].fetch_add(refused_bytes as u64, Ordering::Relaxed);
        count(REFUSED, refused_ranges);
        count(REFUSED + 1, refused_bytes as u64);
    }
}

/// what was made is dropped with the lock let go. False if no upload memory
/// could be had for it (the heap is then not fed), or if another fill came
/// first.
pub(crate) fn fill(shadow: &Arc<Shadow>) -> bool {
    let (start, len) = shadow.span();
    let (start, end) = (start as usize, (start + len) as usize);
    #[cfg(feature = "diagnostics")]
    let mapped_ptr = (!check_on()).then(|| shadow.fed_mapped_ptr()).flatten();
    #[cfg(not(feature = "diagnostics"))]
    let mapped_ptr = shadow.fed_mapped_ptr();
    if let Some(dst_ptr) = mapped_ptr {
        let mut feed = feed();
        if feed.heap.is_some() {
            return false;
        }
        let (written_bytes, _) = write_mapped_clipped(dst_ptr, start, start, end, &feed.cards_own);
        if written_bytes > 0 {
            wc_sfence_raw();
        }
        feed.heap = Some(Heap { start, end, shadow: shadow.clone() });
        // Publish FED and RANGE before releasing MAPPED_BASE so any lock-free
        // writer seeing `mapped_base().is_some()` via Acquire always observes
        // valid `(start, end)` in `watch_range()`.
        let _ = FED.set(shadow.clone());
        RANGE[0].store(start as u64, Ordering::Release);
        RANGE[1].store(end as u64, Ordering::Release);
        MAPPED_BASE.store(dst_ptr as usize, Ordering::Release);
        drop(feed);
        tracing::info!(
            "the title's graphics heap {start:#x}+{len:#x}: direct GPU_UPLOAD mapped buffer \
             (XIAOHU_FED_MAPPED=1, initial_fill_mb={:.2}), bypassing the copy queue; nothing compared, \
             nothing fetched back, no guards",
            written_bytes as f64 / 1e6
        );
        return true;
    }
    let mut made: Option<Made> = None;
    loop {
        let mut feed = feed();
        if feed.heap.is_some() {
            drop(feed);
            drop(made);
            return false;
        }
        #[cfg(feature = "diagnostics")]
        if check_on() {
            feed.model = Some(vec![0; end - start]);
        }
        if let Err(want) = feed.queue(start, start, end, &mut made) {
            #[cfg(feature = "diagnostics")]
            {
                feed.model = None;
            }
            drop(feed);
            drop(made.take());
            match want.make() {
                Some(m) => {
                    made = Some(m);
                    continue;
                }
                None => {
                    no_upload_memory();
                    return false;
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        if check_on() {
            tracing::debug!(
                "the fed graphics heap's check (XIAOHU_HEAP_CHECK=1): title memory against what went up, at each flip and at \
                 each list's submission over the ranges its binds read"
            );
        }
        feed.heap = Some(Heap { start, end, shadow: shadow.clone() });
        // (Before the range: a caller that finds the range finds the copy.)
        let _ = FED.set(shadow.clone());
        RANGE[0].store(start as u64, Ordering::Release);
        RANGE[1].store(end as u64, Ordering::Release);
        drop(feed);
        drop(made);
        tracing::info!(
            "the title's graphics heap {start:#x}+{len:#x}: one buffer in the card's memory, fed from title memory at the \
             title's announcements through the copy queue; nothing compared, nothing fetched back, no guards"
        );
        return true;
    }
}

/// The fed heap, if it holds title memory `[start, start + len)`: another
/// title buffer inside the heap's shares its copy. Lock-free via [`FED`] and
/// [`RANGE`] (set once in [`fill`] before [`RANGE`] is published).
pub(crate) fn holding(start: u64, len: u64) -> Option<Arc<Shadow>> {
    holds(start, len).then(|| FED.get().cloned()).flatten()
}

/// Whether title memory `[at, at + len)` lies in the fed heap (two loads).
pub(crate) fn holds(at: u64, len: u64) -> bool {
    let (start, end) = watch_range();
    end != 0 && at >= start && at.saturating_add(len) <= end
}

/// The fed heap's copy once its card buffer is made, with no lock: it is
/// made once and never let go (the feed holds it for the run), so what
/// is made on its buffer or answers with it needs no count of its own.
static FED: OnceLock<Arc<Shadow>> = OnceLock::new();

/// [`FED`], if title memory `[at, at + len)` lies in the fed heap.
pub(crate) fn copy_holding(at: u64, len: u64) -> Option<&'static Arc<Shadow>> {
    if !holds(at, len) {
        return None;
    }
    FED.get()
}

/// Single-load check equivalent to `copy_holding(base, width).is_some() && holds(read, bytes)`.
/// Lock-free: `fill` publishes `FED` and `RANGE[0]` before releasing `RANGE[1]`.
#[inline]
pub(crate) fn holds_pair(base: u64, width: u64, read: u64, bytes: u64) -> bool {
    let end = RANGE[1].load(Ordering::Acquire);
    if end == 0 {
        return false;
    }
    let start = RANGE[0].load(Ordering::Acquire);
    base >= start
        && base.saturating_add(width) <= end
        && read >= start
        && read.saturating_add(bytes) <= end
        && FED.get().is_some()
}

/// The card buffer, with the title range it is of (start, bytes), once it
/// is made. Lock-free: `fill` initializes [`FED`] and `RANGE[0]` before
/// releasing `RANGE[1]`.
pub(crate) fn card_buffer() -> Option<(ID3D12Resource, u64, u64)> {
    let (start, end) = watch_range();
    if end == 0 {
        return None;
    }
    let fed = FED.get()?;
    Some((fed.buffer.clone(), start, end - start))
}

const OUTSIDE_INLINE: usize = 4;

/// Stack-first storage for the disjoint pieces returned by [`outside`].
/// `cards_own` holds only frame heaps 4 and 5 (typically 2–4 ranges), so
/// announcements never heap-allocate under `FEED`.
struct OutsidePieces {
    inline: [(usize, usize); OUTSIDE_INLINE],
    inline_len: usize,
    spilled: Vec<(usize, usize)>,
}

impl OutsidePieces {
    #[inline]
    fn new() -> Self {
        Self { inline: [(0, 0); OUTSIDE_INLINE], inline_len: 0, spilled: Vec::new() }
    }

    #[inline]
    fn push(&mut self, piece: (usize, usize)) {
        if self.inline_len < OUTSIDE_INLINE {
            self.inline[self.inline_len] = piece;
            self.inline_len += 1;
        } else {
            self.spilled.push(piece);
        }
    }

    #[cfg(any(feature = "diagnostics", test))]
    fn iter(&self) -> impl Iterator<Item = &(usize, usize)> {
        self.inline[..self.inline_len].iter().chain(self.spilled.iter())
    }
}

struct OutsideIntoIter {
    inline: [(usize, usize); OUTSIDE_INLINE],
    inline_idx: usize,
    inline_len: usize,
    spilled: std::vec::IntoIter<(usize, usize)>,
}

impl Iterator for OutsideIntoIter {
    type Item = (usize, usize);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.inline_idx < self.inline_len {
            let item = self.inline[self.inline_idx];
            self.inline_idx += 1;
            Some(item)
        } else {
            self.spilled.next()
        }
    }
}

impl IntoIterator for OutsidePieces {
    type Item = (usize, usize);
    type IntoIter = OutsideIntoIter;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        OutsideIntoIter {
            inline: self.inline,
            inline_idx: 0,
            inline_len: self.inline_len,
            spilled: self.spilled.into_iter(),
        }
    }
}

/// `[from, to)` without the ranges in `skip` (sorted and apart), in order.
fn outside(from: usize, to: usize, skip: &[(usize, usize)]) -> OutsidePieces {
    let mut out = OutsidePieces::new();
    if from >= to {
        return out;
    }
    if skip.is_empty() || to <= skip[0].0 || from >= skip[skip.len() - 1].1 {
        out.push((from, to));
        return out;
    }
    let mut at = from;
    for &(a, b) in skip {
        if b <= at {
            continue;
        }
        if a >= to {
            break;
        }
        if a > at {
            out.push((at, a));
        }
        at = at.max(b);
        if at >= to {
            break;
        }
    }
    if at < to {
        out.push((at, to));
    }
    out
}

/// These bytes of title memory, `[address, address + len)`, are final now
/// (`event`: what the title's announcement was). Cut to the heap's range:
/// their copy into the card buffer is queued, with the bytes as they are
/// now, ahead of the next host submission; what lies in the card's own
/// ranges ([`cards_own`]) is refused (counted). Before the card buffer is
/// made they are dropped (counted): its first fill carries them. Called
/// from any title thread.
///
/// Where a range needs upload memory not yet made, the feed's lock is let
/// go while it is made ([`Feed`]) and the announcement goes on from that
/// range with the lock taken again, the ranges worked out again with the
/// card's own ranges as they are then. Each range's bytes are taken and
/// its copy queued in one section of the lock, so a later copy of the same
/// bytes holds later bytes.
pub fn written(address: usize, len: usize, event: Event) {
    if len == 0 || !on() {
        return;
    }
    if let Some(dst_base) = mapped_base() {
        write_mapped_one(dst_base, address, len, event);
        return;
    }
    let trim_fast = crate::perf_flags::heapfeed_trim_fast();
    let (time_lock, fast, slots_thresh, use_snapshots) = if trim_fast {
        let cfg = feed_config();
        (cfg.time_lock, cfg.fast, cfg.slots_thresh, cfg.copy_unlocked)
    } else {
        (!trim_feed_clock() || crate::cardzones::times(), heapfeed_fast(), feed_slots_threshold(), copy_unlocked())
    };
    // Small announcements go to this thread's lane (XIAOHU_FEED_TLS_LANES).
    if len <= lanes::TLS_MAX_COPY && lanes::try_write_one(address, len, event) {
        try_heap_early();
        return;
    }
    let end = address.saturating_add(len);
    // Outside the heap, once its range is known: no lock.
    let (start, stop) = watch_range();
    let (start, stop) = (start as usize, stop as usize);
    if stop != 0 && (address >= stop || end <= start) {
        return;
    }
    // Where the bytes not yet queued begin, and upload memory made for the
    // range there.
    let mut at = address;
    let mut made: Option<Made> = None;
    // Whether this announcement is counted among those refused in part.
    let mut refused = false;
    loop {
        let mut feed = feed();
        let Some(heap) = &feed.heap else {
            drop(feed);
            drop(made);
            count(DROPPED, 1);
            count(DROPPED + 1, len as u64);
            return;
        };
        let (start, from, to) = (heap.start, at.max(heap.start), end.min(heap.end));
        if from < to && feed.active_slots != 0 {
            if let Some((slot_idx, slot_gen)) = IN_FLIGHT.reap_and_find_overlap(&mut feed.active_slots, from, to) {
                drop(feed);
                IN_FLIGHT.wait_slot(slot_idx, slot_gen);
                continue;
            }
        }
        if let Some(min_bytes) = slots_thresh
            && from < to
        {
            #[cfg(feature = "diagnostics")]
            let check = feed.model.is_some();
            #[cfg(not(feature = "diagnostics"))]
            let check = false;
            if !check
                && to.saturating_sub(from) >= min_bytes
                && !feed.cards_own.iter().any(|&(a, b)| a < to && from < b)
            {
                let cut = if fast {
                    feed.staging
                        .cut_from_raw((to - from) as u64, &mut made)
                        .map(|p| (p.own, p.offset, p.data, p.arena))
                } else {
                    feed.staging
                        .cut_from((to - from) as u64, &mut made)
                        .map(|p| (Some(p.buffer), p.offset, p.data, p.arena))
                };
                if let Ok((buffer, offset, data, arena)) = cut {
                    let held = time_lock.then(std::time::Instant::now);
                    if let Some(slot_guard) = IN_FLIGHT.claim_guard(&mut feed.active_slots, from, to) {
                        feed.push_queued(buffer, offset, arena, (from - start) as u64, (to - from) as u64);
                        feed.record_event(event, (to - from) as u64, fast);
                        drop(feed);
                        if let Some(held) = held {
                            count(HELD_US, held.elapsed().as_micros() as u64);
                        }
                        drop(made.take());
                        take(from, data, to - from);
                        drop(slot_guard);
                        try_heap_early();
                        return;
                    }
                    // All 64 in-flight slots busy: complete the already-cut piece under FEED.
                    let seq = lanes::seq_before_bytes();
                    take(from, data, to - from);
                    feed.push_queued_at(buffer, offset, arena, (from - start) as u64, (to - from) as u64, seq);
                    feed.record_event(event, (to - from) as u64, fast);
                    drop(feed);
                    if let Some(held) = held {
                        count(HELD_US, held.elapsed().as_micros() as u64);
                    }
                    drop(made.take());
                    try_heap_early();
                    return;
                }
            }
        }
        if use_snapshots && from < to {
            if !feed.snapshots.is_empty() {
                let overlap: Vec<Arc<Snapshot>> = feed
                    .snapshots
                    .iter()
                    .filter(|(a, b, _)| *a < to && from < *b)
                    .map(|(_, _, job)| job.clone())
                    .collect();
                if !overlap.is_empty() {
                    drop(feed);
                    for job in overlap {
                        job.wait();
                    }
                    continue;
                }
            }
            #[cfg(feature = "diagnostics")]
            let check = feed.model.is_some();
            #[cfg(not(feature = "diagnostics"))]
            let check = false;
            // Small or split announcements retain the direct path. Publish the reserved
            // cut before unlocking, so a racing drain includes it and waits for its bytes.
            if !check
                && to.saturating_sub(from) >= 64 * 1024
                && !feed.cards_own.iter().any(|&(a, b)| a < to && from < b)
                && let Ok(piece) = feed.staging.cut_from((to - from) as u64, &mut made)
            {
                let held = time_lock.then(std::time::Instant::now);
                let job = Arc::new(Snapshot::default());
                feed.push_queued(Some(piece.buffer), piece.offset, piece.arena, (from - start) as u64, (to - from) as u64);
                feed.record_event(event, (to - from) as u64, fast);
                feed.snapshots.push((from, to, job.clone()));
                drop(feed);
                let snapshot_guard = SnapshotGuard(Some(job));
                if let Some(held) = held {
                    count(HELD_US, held.elapsed().as_micros() as u64);
                }
                drop(made.take());
                take(from, piece.data, to - from);
                drop(snapshot_guard);
                try_heap_early();
                return;
            }
        }
        let held = time_lock.then(std::time::Instant::now);
        // The range that wants upload memory, and where it begins.
        let mut wanted: Option<(Want, usize)> = None;
        if from < to {
            if trim_fast
                && (feed.cards_own.is_empty()
                    || to <= feed.cards_own[0].0
                    || from >= feed.cards_own[feed.cards_own.len() - 1].1)
            {
                match feed.queue_with_fast(start, from, to, &mut made, fast) {
                    Ok(()) => {
                        feed.record_event(event, (to - from) as u64, fast);
                        #[cfg(feature = "diagnostics")]
                        if let Feed { follow, model: Some(model), .. } = &mut *feed {
                            follow.stated(from, to, event, model, start);
                        }
                    }
                    Err(want) => {
                        wanted = Some((want, from));
                    }
                }
            } else {
                let pieces = outside(from, to, &feed.cards_own);
                let mut kept = 0;
                for (a, b) in pieces {
                    match feed.queue_with_fast(start, a, b, &mut made, fast) {
                        Ok(()) => {
                            kept += b - a;
                            feed.record_event(event, (b - a) as u64, fast);
                            // With the check: the differing runs this covers are stated.
                            #[cfg(feature = "diagnostics")]
                            if let Feed { follow, model: Some(model), .. } = &mut *feed {
                                follow.stated(a, b, event, model, start);
                            }
                        }
                        Err(want) => {
                            wanted = Some((want, a));
                            break;
                        }
                    }
                }
                // The card's own bytes passed over in this section.
                let passed = wanted.as_ref().map_or(to, |w| w.1) - from;
                if kept < passed {
                    let first = !refused;
                    refused = true;
                    feed.record_refused(first, (passed - kept) as u64, fast);
                }
            }
        }
        drop(feed);
        if let Some(held) = held {
            count(HELD_US, held.elapsed().as_micros() as u64);
        }
        // Made for a range that came out otherwise: dropped unlocked.
        drop(made.take());
        let Some((want, a)) = wanted else {
            try_heap_early();
            return;
        };
        match want.make_or_owe() {
            Some(m) => made = Some(m),
            None => {
                owe([(a, end)]);
                return;
            }
        }
        at = a;
    }
}

/// Test only (`XIAOHU_TEST_STALE_PAGES`): `word` over the card's copy of
/// `[address, address + len)`, in this announcement's place among the
/// others. Title memory is neither read nor written.
pub fn test_stale_bytes(address: usize, len: usize, word: u32) {
    if !on() || mapped_base().is_some() {
        return;
    }
    let mut made: Option<Made> = None;
    loop {
        let mut feed = feed();
        let Some(heap) = &feed.heap else {
            return;
        };
        let start = heap.start;
        let (from, to) = (address.max(start), address.saturating_add(len).min(heap.end));
        if from >= to {
            return;
        }
        let want = match feed.staging.cut_from((to - from) as u64, &mut made) {
            Ok(Piece { buffer, offset, data, arena }) => {
                for i in 0..(to - from) / size_of::<u32>() {
                    // SAFETY: `data` is mapped upload memory of `to - from`
                    // bytes, this piece's own.
                    unsafe { data.cast::<u32>().add(i).write_unaligned(word) };
                }
                // The check holds what went up against title memory.
                #[cfg(feature = "diagnostics")]
                if let Some(model) = &mut feed.model {
                    for four in model[from - start..to - start].chunks_exact_mut(size_of::<u32>()) {
                        four.copy_from_slice(&word.to_le_bytes());
                    }
                }
                feed.push_queued(Some(buffer), offset, arena, (from - start) as u64, (to - from) as u64);
                drop(feed);
                return;
            }
            Err(want) => want,
        };
        drop(feed);
        made = want.make();
        if made.is_none() {
            no_upload_memory();
            return;
        }
    }
}

/// Sorts and merges contiguous or overlapping half-open ranges `[from, to)`
/// in-place, returning the number of coalesced ranges.
pub(crate) fn coalesce_ranges(ranges: &mut [(usize, usize)]) -> usize {
    let n = ranges.len();
    if n <= 1 {
        return n;
    }
    // Insertion sort: `n <= 32`, zero allocations, fast when already nearly sorted.
    for i in 1..n {
        let key = ranges[i];
        let mut j = i;
        while j > 0 && ranges[j - 1].0 > key.0 {
            ranges[j] = ranges[j - 1];
            j -= 1;
        }
        ranges[j] = key;
    }
    let mut out = 0usize;
    for i in 1..n {
        let (a, b) = ranges[i];
        if a <= ranges[out].1 {
            if b > ranges[out].1 {
                ranges[out].1 = b;
            }
        } else {
            out += 1;
            ranges[out] = (a, b);
        }
    }
    out + 1
}

/// Batched form of [`written`]: filters ranges lock-free against the fed heap,
/// coalesces contiguous/overlapping ranges, and acquires `FEED` once for the
/// whole chunk (reserving any eligible `XIAOHU_FEED_SLOTS` unlocked copies in
/// that same lock section). Falls back to per-range [`written`] when
/// `XIAOHU_HEAP_EVENT_BATCH=0`.
pub fn written_batch(ranges: &[(usize, usize)], event: Event) {
    if ranges.is_empty() || !on() {
        return;
    }
    if let Some(dst_base) = mapped_base() {
        write_mapped_batch(dst_base, ranges, event);
        return;
    }
    let trim_fast = crate::perf_flags::heapfeed_trim_fast();
    let (cfg_batch, time_lock, fast, slots_thresh, use_snapshots) = if trim_fast {
        let cfg = feed_config();
        (cfg.batch, cfg.time_lock, cfg.fast, cfg.slots_thresh, cfg.copy_unlocked)
    } else {
        (
            heap_event_batch(),
            !trim_feed_clock() || crate::cardzones::times(),
            heapfeed_fast(),
            feed_slots_threshold(),
            copy_unlocked(),
        )
    };
    if ranges.len() == 1 || !cfg_batch {
        for &(address, len) in ranges {
            if len > 0 {
                written(address, len, event);
            }
        }
        return;
    }
    const BATCH_CHUNK: usize = 32;
    if ranges.len() > BATCH_CHUNK {
        for chunk in ranges.chunks(BATCH_CHUNK) {
            written_batch(chunk, event);
        }
        return;
    }
    let (r_start, r_stop) = watch_range();
    let (r_start, r_stop) = (r_start as usize, r_stop as usize);
    let mut buf = [(0usize, 0usize); BATCH_CHUNK];
    let mut n = 0usize;
    for &(address, len) in ranges {
        if len == 0 {
            continue;
        }
        let end = address.saturating_add(len);
        if r_stop != 0 && (address >= r_stop || end <= r_start) {
            continue;
        }
        buf[n] = (address, end);
        n += 1;
    }
    if n == 0 {
        return;
    }
    if n == 1 {
        written(buf[0].0, buf[0].1 - buf[0].0, event);
        return;
    }
    let m = coalesce_ranges(&mut buf[..n]);
    if m == 1 {
        written(buf[0].0, buf[0].1 - buf[0].0, event);
        return;
    }
    if lanes::try_write_batch(&buf[..m], event) {
        try_heap_early();
        return;
    }

    let mut idx = 0usize;
    let mut at_override: Option<usize> = None;
    let mut made: Option<Made> = None;
    let mut refused_cur = false;

    while idx < m {
        let mut unlocked_jobs: [std::mem::MaybeUninit<(usize, *mut u8, usize, usize, u64)>; BATCH_CHUNK] =
            [const { std::mem::MaybeUninit::uninit() }; BATCH_CHUNK];
        let mut unlocked_n = 0usize;
        let mut wanted: Option<(Want, usize, usize)> = None;

        let mut feed = feed();
        let Some(heap) = &feed.heap else {
            drop(feed);
            drop(made);
            let mut dropped_bytes = 0u64;
            for &(a, b) in &buf[idx..m] {
                dropped_bytes += (b - a) as u64;
            }
            count(DROPPED, (m - idx) as u64);
            count(DROPPED + 1, dropped_bytes);
            return;
        };
        let (heap_start, heap_end) = (heap.start, heap.end);

        // Wait unlocked if any remaining range overlaps an in-flight slot.
        if feed.active_slots != 0 {
            let mut wait_slot = None;
            for (k, &(a, b)) in buf[idx..m].iter().enumerate() {
                let from = if k == 0 { at_override.unwrap_or(a) } else { a }.max(heap_start);
                let to = b.min(heap_end);
                if from < to
                    && let Some(hit) = IN_FLIGHT.reap_and_find_overlap(&mut feed.active_slots, from, to)
                {
                    wait_slot = Some(hit);
                    break;
                }
            }
            if let Some((slot_idx, slot_gen)) = wait_slot {
                drop(feed);
                IN_FLIGHT.wait_slot(slot_idx, slot_gen);
                continue;
            }
        }

        // Wait unlocked if any remaining range overlaps a legacy unlocked snapshot.
        if use_snapshots && !feed.snapshots.is_empty() {
            let mut overlap: Vec<Arc<Snapshot>> = Vec::new();
            for &(sa, sb, ref job) in &feed.snapshots {
                let hits = buf[idx..m].iter().enumerate().any(|(k, &(a, b))| {
                    let from = if k == 0 { at_override.unwrap_or(a) } else { a }.max(heap_start);
                    let to = b.min(heap_end);
                    from < to && sa < to && from < sb
                });
                if hits {
                    overlap.push(job.clone());
                }
            }
            if !overlap.is_empty() {
                drop(feed);
                for job in overlap {
                    job.wait();
                }
                continue;
            }
        }

        #[cfg(feature = "diagnostics")]
        let check = feed.model.is_some();
        #[cfg(not(feature = "diagnostics"))]
        let check = false;

        let held = time_lock.then(std::time::Instant::now);
        while idx < m {
            let (raw_a, raw_b) = buf[idx];
            let from = at_override.take().unwrap_or(raw_a).max(heap_start);
            let to = raw_b.min(heap_end);
            if from >= to {
                idx += 1;
                refused_cur = false;
                continue;
            }
            if let Some(min_bytes) = slots_thresh
                && !check
                && to - from >= min_bytes
                && unlocked_n < BATCH_CHUNK
                && !feed.cards_own.iter().any(|&(a, b)| a < to && from < b)
            {
                let cut = if fast {
                    feed.staging
                        .cut_from_raw((to - from) as u64, &mut made)
                        .map(|p| (p.own, p.offset, p.data, p.arena))
                } else {
                    feed.staging
                        .cut_from((to - from) as u64, &mut made)
                        .map(|p| (Some(p.buffer), p.offset, p.data, p.arena))
                };
                match cut {
                    Ok((buffer, offset, data, arena)) => {
                        if let Some((slot_idx, slot_gen)) = IN_FLIGHT.claim(&mut feed.active_slots, from, to) {
                            feed.push_queued(buffer, offset, arena, (from - heap_start) as u64, (to - from) as u64);
                            feed.record_event(event, (to - from) as u64, fast);
                            unlocked_jobs[unlocked_n].write((from, data, to - from, slot_idx, slot_gen));
                            unlocked_n += 1;
                            idx += 1;
                            refused_cur = false;
                            continue;
                        }
                        // All 64 slots busy: finish inline under FEED.
                        let seq = lanes::seq_before_bytes();
                        take(from, data, to - from);
                        feed.push_queued_at(buffer, offset, arena, (from - heap_start) as u64, (to - from) as u64, seq);
                        feed.record_event(event, (to - from) as u64, fast);
                        idx += 1;
                        refused_cur = false;
                        continue;
                    }
                    Err(want) => {
                        wanted = Some((want, idx, from));
                        break;
                    }
                }
            }
            if trim_fast
                && (feed.cards_own.is_empty()
                    || to <= feed.cards_own[0].0
                    || from >= feed.cards_own[feed.cards_own.len() - 1].1)
            {
                match feed.queue_with_fast(heap_start, from, to, &mut made, fast) {
                    Ok(()) => {
                        feed.record_event(event, (to - from) as u64, fast);
                        #[cfg(feature = "diagnostics")]
                        if let Feed { follow, model: Some(model), .. } = &mut *feed {
                            follow.stated(from, to, event, model, heap_start);
                        }
                        idx += 1;
                        refused_cur = false;
                        continue;
                    }
                    Err(want) => {
                        wanted = Some((want, idx, from));
                        break;
                    }
                }
            }
            let pieces = outside(from, to, &feed.cards_own);
            let mut kept = 0usize;
            let mut cut_want: Option<(Want, usize)> = None;
            for (a, b) in pieces {
                match feed.queue_with_fast(heap_start, a, b, &mut made, fast) {
                    Ok(()) => {
                        kept += b - a;
                        feed.record_event(event, (b - a) as u64, fast);
                        #[cfg(feature = "diagnostics")]
                        if let Feed { follow, model: Some(model), .. } = &mut *feed {
                            follow.stated(a, b, event, model, heap_start);
                        }
                    }
                    Err(want) => {
                        cut_want = Some((want, a));
                        break;
                    }
                }
            }
            let passed = cut_want.as_ref().map_or(to, |w| w.1) - from;
            if kept < passed {
                let first = !refused_cur;
                refused_cur = true;
                feed.record_refused(first, (passed - kept) as u64, fast);
            }
            if let Some((want, a)) = cut_want {
                wanted = Some((want, idx, a));
                break;
            }
            idx += 1;
            refused_cur = false;
        }
        drop(feed);
        if let Some(held) = held {
            count(HELD_US, held.elapsed().as_micros() as u64);
        }
        drop(made.take());
        for job in &unlocked_jobs[..unlocked_n] {
            // SAFETY: slots `0..unlocked_n` were initialized with `.write(...)` above.
            let (src, dst, len, slot_idx, slot_gen) = unsafe { job.assume_init() };
            take(src, dst, len);
            IN_FLIGHT.finish(slot_idx, slot_gen);
        }
        if let Some((want, next_idx, next_at)) = wanted {
            match want.make_or_owe() {
                Some(m) => made = Some(m),
                None => {
                    // This range from where it stood, and those behind it.
                    owe(std::iter::once((next_at, buf[next_idx].1)).chain(buf[next_idx + 1..m].iter().copied()));
                    return;
                }
            }
            idx = next_idx;
            at_override = Some(next_at);
        } else {
            try_heap_early();
        }
    }
}

/// The layer itself wrote title memory `[at, at + len)` on the CPU (a value
/// a title list writes when it has run, what a card wrote put back, a title
/// copy carried out in memory, a file or storage read into it:
/// `crate::watch::our_write`, `crate::watch::writing`,
/// `crate::watch::kernel_wrote`, `crate::queue::Written`): what of it lies
/// in the fed heap goes up to the card buffer as an announcement does, since
/// title memory is the truth of every byte the CPU writes there.
///
/// Before the card buffer is made there is no range to look in, and the first
/// fill carries the bytes. A fill under way may have read them already, before
/// they were stored: the feed's lock is taken once, so that the fill either
/// comes after this and reads them, or is over and its range is known. Only
/// for a write in the title's graphics heap, which what is fed lies in and
/// whose place is known since the title reserved it: the many writes elsewhere
/// until then take no lock.
///
/// The caller may hold locks of its own, but none that is taken under the
/// feed's.
pub(crate) fn layer_wrote(at: usize, len: usize) {
    if len == 0 || !on() {
        return;
    }
    let (mut start, mut end) = watch_range();
    if end == 0 {
        if !crate::regions::meets_graphics_heap(at, at.saturating_add(len)) {
            return;
        }
        #[cfg(test)]
        moment::reached(moment::Moment::LayerBeforeLock);
        drop(feed());
        (start, end) = watch_range();
    }
    let (start, end) = (start as usize, end as usize);
    if end != 0 && at < end && at.saturating_add(len) > start {
        written(at, len, Event::Layer);
    }
}

/// The set of title address ranges `[from, to)` the card alone writes (the
/// title's frame heaps 4 and 5) is now `ranges`: what an announcement holds
/// there is refused ([`written`]). The hooks tell it at each frame flip.
pub fn cards_own(ranges: &[(usize, usize)]) {
    let mut own: Vec<(usize, usize)> = ranges.iter().copied().filter(|&(a, b)| a < b).collect();
    own.sort_unstable();
    let mut joined: Vec<(usize, usize)> = Vec::with_capacity(own.len());
    for (a, b) in own {
        match joined.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => joined.push((a, b)),
        }
    }
    lanes::begin_cards_own_update();
    std::sync::atomic::fence(Ordering::SeqCst);
    while MAPPED_ACTIVE.load(Ordering::SeqCst) != 0 {
        std::hint::spin_loop();
    }
    lanes::drain_all_into_feed(true);
    let mut slot_wait = [(0usize, 0u64); IN_FLIGHT_SLOTS];
    loop {
        let mut feed = feed();
        let active_n = if feed.active_slots != 0 {
            IN_FLIGHT.collect_active(&mut feed.active_slots, &mut slot_wait)
        } else {
            0
        };
        if feed.snapshots.is_empty() && active_n == 0 {
            lanes::finish_cards_own_update(&joined);
            feed.cards_own = joined;
            return;
        }
        let waiting: Vec<Arc<Snapshot>> = feed.snapshots.iter().map(|(_, _, job)| job.clone()).collect();
        drop(feed);
        for &(idx, epoch) in &slot_wait[..active_n] {
            IN_FLIGHT.wait_slot(idx, epoch);
        }
        for job in waiting {
            job.wait();
        }
    }
}

/// The heap's named parts are now `named` (the title's frame heaps' buffers
/// and pools, as the hooks know them): the check reports the bytes that
/// differ by them. The hooks tell it at each frame flip.
pub fn regions(named: &[Region]) {
    #[cfg(feature = "diagnostics")]
    if check_on() {
        let mut feed = feed();
        if feed.regions.len() != named.len() || feed.regions.iter().zip(named).any(|(a, b)| (a.from, a.to) != (b.from, b.to)) {
            feed.regions = named.to_vec();
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = named;
}

/// The title's frame heaps flipped (after the flip's own [`written`]
/// calls): with the check, title memory is compared with what went up, the
/// flip is counted ([`FLIPS`]), and the differing ranges of lists' reads
/// that are followed far enough are settled ([`Follow::flipped`]).
pub fn flipped() {
    #[cfg(feature = "diagnostics")]
    crate::passrec::flip();
    #[cfg(feature = "diagnostics")]
    if check_on() && on() {
        check();
        let flips = FLIPS.fetch_add(1, Ordering::Relaxed) + 1;
        let lines = feed().follow.flipped(flips);
        for line in lines {
            tracing::debug!("{line}");
        }
    }
}

/// The check's counts since the last report: flips checked, bytes that
/// differed, the 4 KiB pages they lay in, and of the bytes those in the
/// card's own ranges.
#[cfg(feature = "diagnostics")]
static CHECKED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// At a flip, with the check: title memory over the heap's range but the
/// transient pool against the model, under the feed's lock (no announcement
/// changes either meanwhile). One line when something differs: the bytes,
/// the 4 KiB pages they lie in, those in the card's own ranges, and the
/// first sixteen differing bytes with what went up and what is there now.
#[cfg(feature = "diagnostics")]
fn check() {
    const CHUNK: usize = 1 << 20;
    let feed = feed();
    let (Some(heap), Some(model)) = (&feed.heap, &feed.model) else { return };
    let transient = (TRANSIENT[0].load(Ordering::Relaxed) as usize, TRANSIENT[1].load(Ordering::Relaxed) as usize);
    // Not before the transient pool is known: its pages would be compared.
    if transient.0 >= transient.1 {
        return;
    }
    let skip = [transient];
    // The bytes that differ, by named part; the last count is of those in
    // none.
    let mut by_part = vec![0u64; feed.regions.len() + 1];
    let own = |at: usize| {
        let i = feed.cards_own.partition_point(|&(_, b)| b <= at);
        feed.cards_own.get(i).is_some_and(|&(a, _)| a <= at)
    };
    let mut now = vec![0u8; CHUNK];
    let (mut bytes, mut pages, mut in_own, mut unread) = (0u64, 0u64, 0u64, 0u64);
    let mut last_page = usize::MAX;
    // The first differing bytes: the address, what went up, what title
    // memory holds.
    let mut first: Vec<(usize, u8, u8)> = Vec::new();
    for (a, b) in outside(heap.start, heap.end, &skip) {
        let mut at = a;
        while at < b {
            let n = (b - at).min(CHUNK);
            let now = &mut now[..n];
            if !crate::safecopy::copy_known(at as *const u8, now.as_mut_ptr(), n) && !crate::host::read_title(at as *const u8, now) {
                unread += n as u64;
                at += n;
                continue;
            }
            let was = &model[at - heap.start..at - heap.start + n];
            if now != was {
                for (i, (&is, &went)) in now.iter().zip(was).enumerate().filter(|(_, (x, y))| x != y) {
                    let address = at + i;
                    bytes += 1;
                    if address >> 12 != last_page {
                        last_page = address >> 12;
                        pages += 1;
                    }
                    in_own += u64::from(own(address));
                    let part = feed.regions.iter().position(|r| (r.from..r.to).contains(&address));
                    by_part[part.unwrap_or(feed.regions.len())] += 1;
                    if first.len() < 16 {
                        first.push((address, went, is));
                    }
                }
            }
            at += n;
        }
    }
    let parts: Vec<String> = by_part
        .iter()
        .enumerate()
        .filter(|(_, n)| **n > 0)
        .map(|(i, n)| format!("{} {n}", feed.regions.get(i).map_or("elsewhere in the heap", |r| r.name)))
        .collect();
    drop(feed);
    for (c, v) in CHECKED.iter().zip([1, bytes, pages, in_own]) {
        c.fetch_add(v, Ordering::Relaxed);
    }
    if bytes > 0 || unread > 0 {
        let first: Vec<String> = first.iter().map(|(a, went, is)| format!("{a:#x} {went:02x}>{is:02x}")).collect();
        tracing::debug!(
            "the fed graphics heap at the flip: {bytes} bytes of title memory differ from what went up, in {pages} pages \
             of 4 KiB, {in_own} of them in the card's own ranges; by part: {}; the first (address, the byte that went \
             up > the byte there now) {}; {unread} bytes could not be read",
            parts.join(", "),
            first.join(", ")
        );
    }
}

/// The frame heaps' flips since the check began ([`flipped`]): the clock
/// the check measures lists and announcements by. The title records the
/// lists of frame k between the flip that begins k and the next one, and
/// states frame k's frame-heap bytes final at its write-back job (after
/// the first flip) and at the next flip's ranges.
#[cfg(feature = "diagnostics")]
static FLIPS: AtomicU64 = AtomicU64::new(0);

/// A program whose bind asked for a range: its stage and the first 8 bytes
/// of its hash, as other lines print programs.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Program {
    stage: &'static str,
    hash: u64,
}

#[cfg(feature = "diagnostics")]
fn program_words(program: Option<Program>) -> String {
    match program {
        Some(p) => format!("{} {:016x}", p.stage, p.hash),
        None => "no program (a bind outside a stage's roots and tables)".to_owned(),
    }
}

#[cfg(feature = "diagnostics")]
thread_local! {
    /// With the check: the program whose stage this thread binds
    /// ([`Binding`]).
    static PROGRAM: std::cell::Cell<Option<Program>> = const { std::cell::Cell::new(None) };
    /// With the check: the submission this thread prepares: its host
    /// queue ([`Submitting`], `usize::MAX` none), and whether its lists are
    /// a part a queue held behind a wait and released ([`Released`]).
    static SUBMITTING: std::cell::Cell<(usize, bool)> = const { std::cell::Cell::new((usize::MAX, false)) };
}

/// With the check, while a stage of a draw or dispatch is bound
/// (`crate::draw`, `State::bind`): the asks of the fed heap this thread
/// makes meanwhile are that stage's program's. Nothing without the check.
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Binding(Option<Option<Program>>);

#[cfg(feature = "diagnostics")]
impl Binding {
    /// The stage `stage` of the program whose hash is `hash` (as logged).
    pub(crate) fn stage(stage: &'static str, hash: &str) -> Binding {
        if !check_on() {
            return Binding(None);
        }
        let hash = hash.get(..16).and_then(|h| u64::from_str_radix(h, 16).ok()).unwrap_or(0);
        Binding(Some(PROGRAM.replace(Some(Program { stage, hash }))))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Binding {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            PROGRAM.set(before);
        }
    }
}

/// With the check, while `Host::submit` prepares a submission on this
/// thread: the host queue its lists go to (`crate::queues`).
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Submitting(Option<usize>);

#[cfg(feature = "diagnostics")]
impl Submitting {
    pub(crate) fn to(queue: usize) -> Submitting {
        if !check_on() {
            return Submitting(None);
        }
        let (before, held) = SUBMITTING.get();
        SUBMITTING.set((queue, held));
        Submitting(Some(before))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Submitting {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            SUBMITTING.set((before, SUBMITTING.get().1));
        }
    }
}

/// With the check, while a part a queue held behind a wait is submitted
/// (`crate::queue::release_held`): its lists are such a part.
#[cfg(feature = "diagnostics")]
#[must_use]
pub(crate) struct Released(Option<bool>);

#[cfg(feature = "diagnostics")]
impl Released {
    pub(crate) fn part() -> Released {
        if !check_on() {
            return Released(None);
        }
        let (queue, before) = SUBMITTING.get();
        SUBMITTING.set((queue, true));
        Released(Some(before))
    }
}

#[cfg(feature = "diagnostics")]
impl Drop for Released {
    fn drop(&mut self) {
        if let Some(before) = self.0.take() {
            SUBMITTING.set((SUBMITTING.get().0, before));
        }
    }
}

/// Who asked for a range: the bind's kind (`crate::askwhy`), and the
/// program whose bind it was.
#[cfg(feature = "diagnostics")]
type Asker = (&'static str, Option<Program>);

/// With the check: the ranges of the fed heap a list's binds read (each
/// ask of the fed heap's copy, `Shadow::refresh`), each once, compared with
/// the model at the list's submission ([`Reads::check`]). Left out: asks
/// that declare no size, asks of what the card writes (unordered views, a
/// copy's destination), asks spanning a whole copy, and asks of more than
/// [`reads::WIDEST`] bytes (a view of a pool, a frame heap or the heap
/// itself that its stage reads a part of by an index: most of it is other
/// lists' memory, some still being written), each counted. A range asked
/// for twice in a list is its first asker's.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
pub(crate) struct Reads {
    /// The first address, the bytes, and who asked.
    ranges: Vec<(u64, u64, Asker)>,
    seen: std::collections::HashSet<(u64, u64)>,
    /// [`FLIPS`] when the first range was noted: the frame the list's
    /// binds were recorded in.
    recorded: u64,
}

/// The reads' counts since the last report: ranges compared and their
/// bytes; ranges that differed, their differing bytes, and of the ranges
/// those in the transient pool; asks left out for no size, for their kind;
/// ranges cut for the card's own memory; ranges that could not be read;
/// asks left out for their width.
#[cfg(feature = "diagnostics")]
static READS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
#[cfg(feature = "diagnostics")]
mod reads {
    pub(super) const RANGES: usize = 0;
    pub(super) const BYTES: usize = 1;
    pub(super) const DIFFER: usize = 2;
    pub(super) const DIFFER_BYTES: usize = 3;
    pub(super) const DIFFER_TRANSIENT: usize = 4;
    pub(super) const NO_SIZE: usize = 5;
    pub(super) const KIND: usize = 6;
    pub(super) const OWN: usize = 7;
    pub(super) const UNREAD: usize = 8;
    pub(super) const WIDE: usize = 9;
    /// The bytes of the widest ask compared.
    pub(super) const WIDEST: u64 = 1 << 20;
    /// The differing ranges said in full between two reports, at most:
    /// this many for each part of the heap, none of them said before (the
    /// ranges of a run's start do not use up the world's).
    pub(super) const SAID_MOST: u32 = 8;
    /// And in a whole run, at most: each differing range is looked for
    /// among those said.
    pub(super) const SAID_IN_ALL: usize = 1024;
    /// The readers the report names, the most differing ranges first.
    pub(super) const READERS_SAID: usize = 16;
}

/// The list being submitted, for the check ([`Reads::check`]): its host
/// queue (`usize::MAX`: not known), whether it is a part a queue held and
/// released, its submission's number (`crate::host::started`), and
/// [`FLIPS`] when its binds were recorded.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Sent {
    queue: usize,
    held: bool,
    number: u64,
    recorded: u64,
}

/// A reader of a differing range in the tally: who asked, the heap's part,
/// the host queue, whether the list was a released part, and whether it was
/// submitted after a flip that followed the recording of its binds.
#[cfg(feature = "diagnostics")]
type ReaderKey = (Asker, &'static str, usize, bool, bool);

/// The differing ranges and their differing bytes since the last report, by
/// reader.
#[cfg(feature = "diagnostics")]
static READS_BY: Mutex<Vec<(ReaderKey, (u64, u64))>> = Mutex::new(Vec::new());

/// The differing ranges said in full so far (their first address and
/// bytes), and how many of each part of the heap since the last report
/// ([`reads::SAID_MOST`]).
#[cfg(feature = "diagnostics")]
type Said = (Vec<(usize, usize)>, Vec<(&'static str, u32)>);
#[cfg(feature = "diagnostics")]
static READS_SAID: Mutex<Said> = Mutex::new((Vec::new(), Vec::new()));

/// Whether the differing range `[a, b)` in `part` is to be said in full:
/// not said before, and its part's count not full.
#[cfg(feature = "diagnostics")]
fn say(a: usize, b: usize, part: &'static str) -> bool {
    let mut said = READS_SAID.lock().unwrap_or_else(|e| e.into_inner());
    let (ranges, parts) = &mut *said;
    if ranges.len() >= reads::SAID_IN_ALL || ranges.contains(&(a, b - a)) {
        return false;
    }
    let at = match parts.iter().position(|(p, _)| *p == part) {
        Some(at) => at,
        None => {
            parts.push((part, 0));
            parts.len() - 1
        }
    };
    if parts[at].1 >= reads::SAID_MOST {
        return false;
    }
    parts[at].1 += 1;
    ranges.push((a, b - a));
    true
}

#[cfg(feature = "diagnostics")]
impl Reads {
    /// A bind asks for `len` bytes at title address `address` of the fed
    /// heap (cut to the heap's end), by `ask`, for the program this thread
    /// binds ([`Binding`]).
    pub(crate) fn note(&mut self, address: u64, len: u64, ask: crate::askwhy::Ask) {
        use crate::askwhy::Who;
        if matches!(ask.who(), Who::RootUav | Who::TableUav | Who::CopyDest | Who::HeapViews | Who::RtWhole) {
            READS[reads::KIND].fetch_add(1, Ordering::Relaxed);
            return;
        }
        let Some(declared) = ask.declared() else {
            READS[reads::NO_SIZE].fetch_add(1, Ordering::Relaxed);
            return;
        };
        let len = len.min(declared);
        if len > reads::WIDEST {
            READS[reads::WIDE].fetch_add(1, Ordering::Relaxed);
            return;
        }
        if len != 0 && self.seen.insert((address, len)) {
            if self.ranges.is_empty() {
                self.recorded = FLIPS.load(Ordering::Relaxed);
            }
            self.ranges.push((address, len, (ask.who_words(), PROGRAM.get())));
        }
    }

    /// At the list's submission, before the copies queued are sent: each
    /// range's bytes in title memory against the model, the submission
    /// as this thread prepares it ([`Submitting`], [`Released`]).
    pub(crate) fn check(&mut self) {
        if !self.ranges.is_empty() {
            let (queue, held) = SUBMITTING.get();
            compare(&self.ranges, Sent { queue, held, number: crate::host::started(), recorded: self.recorded });
        }
        self.ranges.clear();
        self.seen.clear();
    }

    /// At the list's reset.
    pub(crate) fn reuse(&mut self) {
        use crate::host::Reuse;
        self.ranges.reuse();
        self.seen.reuse();
    }
}

/// Differing bytes less than this far apart are one run.
#[cfg(feature = "diagnostics")]
const RUN_GAP: usize = 16;
/// The runs of a differing range said and followed, at most: its first.
#[cfg(feature = "diagnostics")]
const RUNS: usize = 8;
/// The bytes of title memory kept from a run's start at the submission,
/// against which an announcement's are held ([`Stated::same`]).
#[cfg(feature = "diagnostics")]
const SAMPLE: usize = 16;
/// The flips after a submission over which its differing ranges are
/// followed: as many as a frame heap has buffers at most, so a range of a
/// frame heap is not followed into its buffer's next frame.
#[cfg(feature = "diagnostics")]
const FOLLOW_FLIPS: u64 = 3;
/// The differing ranges followed at once, at most; more are counted.
#[cfg(feature = "diagnostics")]
const FOLLOW_MOST: usize = 4096;

/// An announcement ([`written`]) that covered the first byte of a run of
/// differing bytes after the list's submission.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
struct Stated {
    event: Event,
    /// Whether the list's flight had landed (`crate::host::finished`).
    landed: bool,
    /// Flips between the submission and the announcement.
    flips: u64,
    /// Whether the announcement carried, from the run's start, the bytes
    /// title memory held at the submission: the bytes the list was sent
    /// beside are the ones the title stated final then.
    same: bool,
}

/// A run of differing bytes of a followed range: title memory `[from, to)`,
/// the first [`SAMPLE`] bytes from `from` at the submission (`n` of them),
/// and the first announcement that covered `from`.
#[cfg(feature = "diagnostics")]
struct Run {
    from: usize,
    to: usize,
    now: [u8; SAMPLE],
    n: u8,
    stated: Option<Stated>,
}

/// A differing range of a list's reads, followed from the list's
/// submission until each of its runs is stated or [`FOLLOW_FLIPS`] flips
/// have passed.
#[cfg(feature = "diagnostics")]
struct Followed {
    /// Its number in the lines.
    id: u64,
    /// Whether the range was said in full: its outcome is said too.
    said: bool,
    /// Title memory `[at, at + len)`, in the heap's part `part`.
    at: usize,
    len: usize,
    part: &'static str,
    asker: Asker,
    sent: Sent,
    /// [`FLIPS`] at the submission.
    flip: u64,
    runs: Vec<Run>,
    /// The range's runs beyond those followed.
    more: u32,
}

#[cfg(feature = "diagnostics")]
impl Followed {
    /// The line said when a range said in full is settled.
    fn line(&self) -> String {
        let stated = self.runs.iter().filter(|r| r.stated.is_some()).count();
        let runs: Vec<String> = self
            .runs
            .iter()
            .map(|r| {
                let place = format!("+{:#x} ({} bytes)", r.from - self.at, r.to - r.from);
                match r.stated {
                    None => format!("{place}: not stated"),
                    Some(s) => format!(
                        "{place}: {} {} {} flips after the submission, {} bytes",
                        s.event.words(),
                        if s.landed { "after its flight landed," } else { "before its flight landed," },
                        s.flips,
                        if s.same { "the same" } else { "other" },
                    ),
                }
            })
            .collect();
        format!(
            "the fed graphics heap's range {} ({:#x} bytes at {:#x} in {}, read by a {} of {}, submission {}) followed to the \
             title's statements: {stated} of its first {} runs of differing bytes (of {}) stated by the flip {FOLLOW_FLIPS} \
             after the submission: {}",
            self.id,
            self.len,
            self.at,
            self.part,
            self.asker.0,
            program_words(self.asker.1),
            self.sent.number,
            self.runs.len(),
            self.runs.len() + self.more as usize,
            runs.join(", "),
        )
    }
}

/// The outcome of a settled range, by its first run: stated before the
/// list's flight landed (the same bytes, other bytes), after it landed and
/// before the next flip (same, other), by flip [`FOLLOW_FLIPS`] (same,
/// other), or not by then.
#[cfg(feature = "diagnostics")]
const OUTCOMES: usize = 7;

#[cfg(feature = "diagnostics")]
fn outcome(stated: Option<Stated>) -> usize {
    match stated {
        Some(s) if !s.landed => usize::from(!s.same),
        Some(s) if s.flips == 0 => 2 + usize::from(!s.same),
        Some(s) => 4 + usize::from(!s.same),
        None => 6,
    }
}

/// The ranges settled since the last report, by the heap's part, whether
/// the list was submitted after a flip that followed its recording, and
/// whether it was a released part ([`outcome`]); and the differing ranges
/// not followed ([`FOLLOW_MOST`]).
#[cfg(feature = "diagnostics")]
type OutcomeKey = (&'static str, bool, bool);
#[cfg(feature = "diagnostics")]
static SETTLED: Mutex<Vec<(OutcomeKey, [u64; OUTCOMES])>> = Mutex::new(Vec::new());
#[cfg(feature = "diagnostics")]
static UNFOLLOWED: AtomicU64 = AtomicU64::new(0);

/// The differing ranges being followed, under the feed's lock: a range is
/// added at its list's submission ([`compare`]), every announcement queued
/// marks the runs whose first byte it covers ([`Follow::stated`]), and at
/// each flip the ranges whose runs are all stated, or whose
/// [`FOLLOW_FLIPS`] flips have passed, are settled ([`Follow::flipped`]).
#[cfg(feature = "diagnostics")]
struct Follow {
    ranges: Vec<Followed>,
    /// Each followed run's first byte, its range's place in `ranges` and
    /// its place in that range's runs; sorted by the first byte when
    /// `sorted`.
    index: Vec<(usize, u32, u8)>,
    sorted: bool,
    next: u64,
}

#[cfg(feature = "diagnostics")]
impl Follow {
    const fn new() -> Follow {
        Follow { ranges: Vec::new(), index: Vec::new(), sorted: true, next: 0 }
    }

    /// A differing range `[at, at + now.len())` of a list's reads at its
    /// submission: `runs` its first runs of differing bytes (offsets from
    /// `at`), `more` the others, `now` title memory over it. Its number,
    /// unless [`FOLLOW_MOST`] are followed already.
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        at: usize,
        now: &[u8],
        part: &'static str,
        asker: Asker,
        sent: Sent,
        runs: &[(usize, usize)],
        more: u32,
        said: bool,
    ) -> Option<u64> {
        if self.ranges.len() >= FOLLOW_MOST {
            UNFOLLOWED.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let id = self.next;
        self.next += 1;
        let place = self.ranges.len() as u32;
        let index = &mut self.index;
        let runs = runs
            .iter()
            .enumerate()
            .map(|(k, &(from, to))| {
                let n = SAMPLE.min(now.len() - from);
                let mut sample = [0; SAMPLE];
                sample[..n].copy_from_slice(&now[from..from + n]);
                index.push((at + from, place, k as u8));
                Run { from: at + from, to: at + to, now: sample, n: n as u8, stated: None }
            })
            .collect();
        self.sorted = false;
        self.ranges.push(Followed {
            id,
            said,
            at,
            len: now.len(),
            part,
            asker,
            sent,
            flip: FLIPS.load(Ordering::Relaxed),
            runs,
            more,
        });
        Some(id)
    }

    /// An announcement `event` of `[from, to)` was queued, its bytes now in
    /// `model` (the heap's from `start`): each followed run whose first
    /// byte it covers and that nothing stated yet is stated by it.
    fn stated(&mut self, from: usize, to: usize, event: Event, model: &[u8], start: usize) {
        if self.index.is_empty() {
            return;
        }
        if !self.sorted {
            self.index.sort_unstable_by_key(|r| r.0);
            self.sorted = true;
        }
        let Follow { ranges, index, .. } = self;
        let (flips, finished) = (FLIPS.load(Ordering::Relaxed), crate::host::finished());
        let first = index.partition_point(|r| r.0 < from);
        for &(at, place, k) in index[first..].iter().take_while(|r| r.0 < to) {
            let range = &mut ranges[place as usize];
            let run = &mut range.runs[usize::from(k)];
            if run.stated.is_some() {
                continue;
            }
            let n = usize::from(run.n).min(to - at);
            run.stated = Some(Stated {
                event,
                landed: finished >= range.sent.number,
                flips: flips.saturating_sub(range.flip),
                same: model[at - start..at - start + n] == run.now[..n],
            });
        }
    }

    /// Flip `now` ([`FLIPS`]): the ranges whose runs are all stated, or
    /// whose [`FOLLOW_FLIPS`] flips have passed, are settled and counted;
    /// the lines of those said in full come back.
    fn flipped(&mut self, now: u64) -> Vec<String> {
        let mut lines = Vec::new();
        let before = self.ranges.len();
        let mut settled = SETTLED.lock().unwrap_or_else(|e| e.into_inner());
        self.ranges.retain(|r| {
            if now < r.flip + FOLLOW_FLIPS && r.runs.iter().any(|run| run.stated.is_none()) {
                return true;
            }
            let key = (r.part, r.flip > r.sent.recorded, r.sent.held);
            let at = match settled.iter().position(|(k, _)| *k == key) {
                Some(at) => at,
                None => {
                    settled.push((key, [0; OUTCOMES]));
                    settled.len() - 1
                }
            };
            settled[at].1[outcome(r.runs.first().and_then(|run| run.stated))] += 1;
            if r.said {
                lines.push(r.line());
            }
            false
        });
        if self.ranges.len() != before {
            self.index.clear();
            for (place, r) in self.ranges.iter().enumerate() {
                for (k, run) in r.runs.iter().enumerate() {
                    self.index.push((run.from, place as u32, k as u8));
                }
            }
            self.sorted = false;
        }
        lines
    }
}

/// The ranges a list being submitted reads in the fed heap (the first
/// address, the bytes, who asked), outside the card's own: title memory now
/// against the model, under the feed's lock (every announcement so far is
/// in the model, and its copy goes ahead of the submission). A range that
/// differs is counted by its reader ([`ReaderKey`]), followed ([`Follow`]),
/// and the first [`reads::SAID_MOST`] apart ones of each part since the
/// last report are said with
/// the list's submission, the runs of differing bytes, and sixteen bytes of
/// both from the first that differs.
#[cfg(feature = "diagnostics")]
fn compare(ranges: &[(u64, u64, Asker)], sent: Sent) {
    let add = |at: usize, n: u64| {
        READS[at].fetch_add(n, Ordering::Relaxed);
    };
    let mut feed = feed();
    let Feed { heap, model, follow, cards_own, regions, .. } = &mut *feed;
    let (Some(heap), Some(model)) = (heap.as_ref(), model.as_ref()) else { return };
    let transient = (TRANSIENT[0].load(Ordering::Relaxed) as usize, TRANSIENT[1].load(Ordering::Relaxed) as usize);
    let late = FLIPS.load(Ordering::Relaxed).saturating_sub(sent.recorded);
    let mut now: Vec<u8> = Vec::new();
    for &(address, len, asker) in ranges {
        let (from, to) = ((address as usize).max(heap.start), (address.saturating_add(len) as usize).min(heap.end));
        if from >= to {
            continue;
        }
        let pieces = outside(from, to, cards_own.as_slice());
        if pieces.iter().map(|&(a, b)| b - a).sum::<usize>() < to - from {
            add(reads::OWN, 1);
        }
        for (a, b) in pieces {
            now.resize(b - a, 0);
            if !crate::safecopy::copy_known(a as *const u8, now.as_mut_ptr(), b - a) && !crate::host::read_title(a as *const u8, &mut now) {
                add(reads::UNREAD, 1);
                continue;
            }
            add(reads::RANGES, 1);
            add(reads::BYTES, (b - a) as u64);
            let went = &model[a - heap.start..b - heap.start];
            if now.as_slice() == went {
                continue;
            }
            // The differing bytes, and their runs (offsets from `a`): the
            // first [`RUNS`] kept, the others counted.
            let mut runs: Vec<(usize, usize)> = Vec::new();
            let (mut differing, mut more, mut end, mut kept) = (0u64, 0u32, None::<usize>, false);
            for (i, _) in now.iter().zip(went).enumerate().filter(|(_, (x, y))| x != y) {
                differing += 1;
                if end.is_some_and(|e| i < e + RUN_GAP) {
                    if kept && let Some(run) = runs.last_mut() {
                        run.1 = i + 1;
                    }
                } else {
                    kept = runs.len() < RUNS;
                    if kept {
                        runs.push((i, i + 1));
                    } else {
                        more += 1;
                    }
                }
                end = Some(i + 1);
            }
            let first = runs.first().map_or(0, |r| r.0);
            let in_transient = (transient.0..transient.1).contains(&a);
            let part = if in_transient {
                "the transient pool"
            } else {
                regions.iter().find(|r| (r.from..r.to).contains(&a)).map_or("elsewhere in the heap", |r| r.name)
            };
            add(reads::DIFFER, 1);
            add(reads::DIFFER_BYTES, differing);
            add(reads::DIFFER_TRANSIENT, u64::from(in_transient));
            {
                let key = (asker, part, sent.queue, sent.held, late > 0);
                let mut by = READS_BY.lock().unwrap_or_else(|e| e.into_inner());
                match by.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, n)) => {
                        n.0 += 1;
                        n.1 += differing;
                    }
                    None => by.push((key, (1, differing))),
                }
            }
            let said = say(a, b, part);
            let id = follow.add(a, &now, part, asker, sent, &runs, more, said);
            if said {
                let hex = |bytes: &[u8]| bytes[first..bytes.len().min(first + 16)].iter().map(|b| format!("{b:02x}")).collect::<String>();
                let places: Vec<String> = runs.iter().map(|&(x, y)| format!("+{x:#x} ({} bytes)", y - x)).collect();
                tracing::warn!(
                    "the fed graphics heap at a list's submission (frame {}, submission {} to the {} queue{}, {late} flips after \
                     its binds were recorded): the {:#x} bytes at {a:#x} in {part} that a {} of {} reads differ from what \
                     went up in {differing} bytes, in {} runs (bytes under {RUN_GAP} apart are one run), the first {}; at \
                     +{first:#x}: went up {}, there now {}; the ask was {len:#x} bytes at {address:#x}; {}",
                    crate::frame::current(),
                    sent.number,
                    queue_words(sent.queue),
                    if sent.held { ", a part held behind a wait and released" } else { "" },
                    b - a,
                    asker.0,
                    program_words(asker.1),
                    runs.len() + more as usize,
                    places.join(", "),
                    hex(went),
                    hex(&now),
                    match id {
                        Some(id) => format!("followed as range {id}"),
                        None => format!("not followed ({FOLLOW_MOST} are)"),
                    },
                );
            }
        }
    }
}

/// A host queue's name for the check's lines.
#[cfg(feature = "diagnostics")]
fn queue_words(queue: usize) -> &'static str {
    if queue == usize::MAX { "unknown" } else { crate::queues::name(queue) }
}

/// The diagnostics report's lines of the check ([`CHECKED`], [`READS`],
/// [`SETTLED`]), per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if !check_on() {
        return;
    }
    let [flips, bytes, pages, own] = CHECKED.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    tracing::debug!(
        "the fed graphics heap's check per frame: {flips:.2} flips checked, {bytes:.0} bytes of title memory differing \
         from what went up, in {pages:.1} pages of 4 KiB, {own:.0} of the bytes in the card's own ranges"
    );
    let r = READS.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    let mut by = std::mem::take(&mut *READS_BY.lock().unwrap_or_else(|e| e.into_inner()));
    by.sort_unstable_by_key(|&(_, (ranges, _))| std::cmp::Reverse(ranges));
    let (named, rest) = by.split_at(by.len().min(reads::READERS_SAID));
    let mut readers: Vec<String> = named
        .iter()
        .map(|&(((who, program), part, queue, held, late), (ranges, bytes))| {
            format!(
                "a {who} of {} in {part}, {} queue{}{}: {ranges} ({bytes} bytes)",
                program_words(program),
                queue_words(queue),
                if held { ", released parts" } else { "" },
                if late { ", submitted after a flip since their recording" } else { "" },
            )
        })
        .collect();
    if !rest.is_empty() {
        readers.push(format!(
            "{} other readers: {} ({} bytes)",
            rest.len(),
            rest.iter().map(|(_, (n, _))| n).sum::<u64>(),
            rest.iter().map(|(_, (_, b))| b).sum::<u64>()
        ));
    }
    tracing::debug!(
        "the fed graphics heap's reads at lists' submissions per frame: {:.1} ranges ({:.2} MB) of binds compared with \
         what went up, {:.2} differing ({:.1} bytes), {:.2} of them in the transient pool; not compared: {:.1} asks with \
         no size, {:.1} of what the card writes or of a whole copy, {:.1} wider than {} bytes, {:.2} ranges cut for the \
         card's own memory, {:.2} not readable; differing since the last line, by reader (ranges, not per frame): [{}]; \
         said in full since the start {} (at most {} apart ones of each part between two lines)",
        r[reads::RANGES],
        r[reads::BYTES] / 1e6,
        r[reads::DIFFER],
        r[reads::DIFFER_BYTES],
        r[reads::DIFFER_TRANSIENT],
        r[reads::NO_SIZE],
        r[reads::KIND],
        r[reads::WIDE],
        reads::WIDEST,
        r[reads::OWN],
        r[reads::UNREAD],
        readers.join(", "),
        READS_SAID.lock().unwrap_or_else(|e| e.into_inner()).0.len(),
        reads::SAID_MOST,
    );
    READS_SAID.lock().unwrap_or_else(|e| e.into_inner()).1.clear();
    let settled = std::mem::take(&mut *SETTLED.lock().unwrap_or_else(|e| e.into_inner()));
    let settled: Vec<String> = settled
        .iter()
        .map(|&((part, late, held), n)| {
            format!(
                "{part}, lists submitted {}{}: before their flights landed {}/{}, after and before the next flip {}/{}, by \
                 flip {FOLLOW_FLIPS} {}/{}, not stated {}",
                if late { "after a flip since their recording" } else { "in the frame they were recorded in" },
                if held { ", released parts" } else { "" },
                n[0],
                n[1],
                n[2],
                n[3],
                n[4],
                n[5],
                n[6],
            )
        })
        .collect();
    tracing::debug!(
        "the fed graphics heap's differing ranges settled since the last line (ranges, not per frame), by the first \
         announcement after the submission that covered the first byte of their first run of differing bytes, the \
         same/other bytes as title memory held there at the submission: [{}]; {} differing ranges not followed",
        settled.join("; "),
        UNFOLLOWED.swap(0, Ordering::Relaxed),
    );
}

/// For the frame line, when the heap is fed: per frame, the copies queued
/// and their megabytes by [`Event`], the ranges refused and dropped, and
/// the microseconds announcements held the feed's lock. (What the copy
/// queue was sent, and the submissions put behind it: `crate::host`
/// `copy_line`.)
pub(crate) fn line(frames: f64) {
    lanes::drain_all_into_feed(false);
    let mut c: [u64; 2 * EVENTS + 6] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    if heapfeed_fast() {
        let mut f = feed();
        for i in 0..(2 * EVENTS) {
            c[i] += std::mem::take(&mut f.event_counts[i]);
        }
        c[REFUSED] += std::mem::take(&mut f.refused_counts[0]);
        c[REFUSED + 1] += std::mem::take(&mut f.refused_counts[1]);
    }
    if !made() {
        return;
    }
    let n = |v: u64| v as f64 / frames;
    let mb = |v: u64| v as f64 / 1e6 / frames;
    let e = |event: Event| (n(c[2 * event as usize]), mb(c[2 * event as usize + 1]));
    let [w, f, r, k, t, m, p, i, l] = [
        Event::WriteBack,
        Event::Flip,
        Event::TransientRelease,
        Event::TransientKick,
        Event::TransientRetired,
        Event::Material,
        Event::RecordPool,
        Event::InstanceLists,
        Event::Layer,
    ]
    .map(e);
    tracing::debug!(
        "the fed graphics heap per frame: copies queued (MB) at cache write-backs {:.1} ({:.2}), the frame heaps' flip \
         {:.1} ({:.2}), transient releases {:.1} ({:.2}), transient kicks {:.1} ({:.2}), retired transient pages still held at an \
         enqueue {:.1} ({:.2}), the material constants {:.1} \
         ({:.2}), the record pool {:.1} ({:.2}), views' instance lists {:.1} ({:.2}), writes of ours {:.1} ({:.2}); ranges refused in the card's own \
         memory {:.2} ({:.3} MB), dropped before \
         the card buffer was made {:.2} ({:.3} MB); the feed's lock held by announcements {}; reads of \
         title memory that faulted {:.2}",
        w.0,
        w.1,
        f.0,
        f.1,
        r.0,
        r.1,
        k.0,
        k.1,
        t.0,
        t.1,
        m.0,
        m.1,
        p.0,
        p.1,
        i.0,
        i.1,
        l.0,
        l.1,
        n(c[REFUSED]),
        mb(c[REFUSED + 1]),
        n(c[DROPPED]),
        mb(c[DROPPED + 1]),
        if trim_feed_clock() && !crate::cardzones::times() {
            "unmeasured".to_owned()
        } else {
            format!("{:.0} microseconds", n(c[HELD_US]))
        },
        n(c[FAULTED]),
    );
    lie_line(frames);
    if is_mapped() {
        let m: [u64; 4] = std::array::from_fn(|i| MAPPED_STATS[i].swap(0, Ordering::Relaxed));
        let prove_once = (m[0] > 0 || m[2] > 0) && !MAPPED_LOGGED_ONCE.swap(true, Ordering::Relaxed);
        if prove_once || (crate::cardzones::times() && (m[0] > 0 || m[2] > 0)) {
            tracing::info!(
                "fed heap mapped (XIAOHU_FED_MAPPED): per frame direct_writes={:.1} locked_writes={:.1} \
                 direct_mb={:.2} refused_kb={:.1} (window direct={} locked={} bytes={})",
                n(m[0]),
                n(m[2]),
                mb(m[1]),
                m[3] as f64 / 1024.0 / frames,
                m[0],
                m[2],
                m[1],
            );
        }
    }
}

/// How the copies of the sends since the last line lie in the card buffer
/// ([`lie`]): sends, their copies; of the copies, sorted by where they go
/// in their send and each held against the furthest byte those before it
/// reach, those that begin before it, at it (and of these, those whose
/// upload piece also begins where that copy's ends), within [`LIE_NEAR`]
/// bytes behind it and those bytes, within [`LIE_CLOSE`] and those bytes,
/// and further.
static LIE: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
const LIE_NEAR: u64 = 64;
const LIE_CLOSE: u64 = 4096;

/// Counts how the copies of one send lie in the card buffer ([`LIE`]), for
/// what fewer and larger copies could be: copies that touch are one copy
/// if their upload pieces touch as well; copies with a gap between are one
/// only by a copy that writes the gap too.
fn lie(taken: &TakenFeed) {
    let mut order: Vec<&Queued> = taken.queued.iter().collect();
    order.sort_unstable_by_key(|q| q.at);
    let mut counts = [0u64; 10];
    (counts[0], counts[1]) = (1, order.len() as u64);
    // The copy before that reaches furthest.
    let mut reach: Option<&Queued> = None;
    for q in order {
        if let Some(r) = reach {
            let end = r.at + r.len;
            match q.at.checked_sub(end) {
                None => counts[2] += 1,
                Some(0) => {
                    counts[3] += 1;
                    let same_buf = taken.source(q).as_raw() == taken.source(r).as_raw();
                    counts[4] += u64::from(same_buf && q.offset == r.offset + r.len);
                }
                Some(gap) if gap <= LIE_NEAR => (counts[5], counts[6]) = (counts[5] + 1, counts[6] + gap),
                Some(gap) if gap <= LIE_CLOSE => (counts[7], counts[8]) = (counts[7] + 1, counts[8] + gap),
                Some(_) => counts[9] += 1,
            }
            if q.at + q.len <= end {
                continue;
            }
        }
        reach = Some(q);
    }
    for (sum, n) in LIE.iter().zip(counts) {
        sum.fetch_add(n, Ordering::Relaxed);
    }
}

/// Behind [`line`], where sends were counted ([`lie`]).
fn lie_line(frames: f64) {
    let c = LIE.each_ref().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames);
    if c[0] == 0.0 {
        return;
    }
    tracing::info!(
        "the fed graphics heap's copies by where they lie (XIAOHU_CARD_TIMES), per frame: {:.1} sends of {:.1} copies; sorted by where they go in their send, each against the furthest byte those before it reach: {:.1} begin          before it, {:.1} at it ({:.1} of them with their upload pieces touching too), {:.1} within {LIE_NEAR} bytes          behind it ({:.0} bytes between), {:.1} within {LIE_CLOSE} ({:.1} KB between), {:.1} further; the first of          each send and those further make {:.1} blocks",
        c[0],
        c[1],
        c[2],
        c[3],
        c[4],
        c[5],
        c[6],
        c[7],
        c[8] / 1e3,
        c[9],
        c[0] + c[9],
    );
}

/// Whether copies wait for a submission ([`send`]).
pub(crate) fn queued() -> bool {
    // The lanes first: a hand-over marks the feed before it clears its lane, so
    // one that lands between the two reads is seen in the feed.
    let some = lanes::any_dirty() || QUEUED.load(Ordering::Acquire) || OWED.is_any();
    if !some {
        lanes::note_missed();
    }
    some
}

/// Invokes `on_taken(arena)` once per original staging cut represented by
/// `queued` (accounting for coalesced [`Queued::pieces`]).
#[cfg(test)]
fn take_queued_pieces<T>(
    queued: &[T],
    mut arena_and_pieces: impl FnMut(&T) -> (Option<usize>, u32),
    mut on_taken: impl FnMut(Option<usize>),
) {
    for q in queued {
        let (arena, pieces) = arena_and_pieces(q);
        for _ in 0..pieces {
            on_taken(arena);
        }
    }
}

/// Previous drained `feed.queued` length so the next submission pre-sizes the
/// replacement `Vec` outside `FEED` (eliminates 7–8 `RtlReAllocateHeap` calls
/// while holding `FEED`).
static LAST_QUEUED_CAP: AtomicUsize = AtomicUsize::new(256);

/// Drains queued fed-heap copies for submission `number` so `Host::submit`
/// can batch them with disjoint `small_send` copies in one `copy_send` call.
///
/// What is announced while this runs is left for the next taker
/// (`lanes::cut`), so that older bytes never go up after newer ones.
pub(crate) fn take_for_send(number: u64) -> Option<TakenFeed> {
    // Before the cut: what is owed was announced long ago, but takes its place
    // in the order only here. Behind the cut it would be held back again.
    // Refused again: it goes through the reserve, behind these copies. Taken
    // ahead of the cut too: what is owed after it may be newer than a copy of
    // the same bytes that is held back.
    if pay_owed() && crate::upload_reserve::is_ready() {
        DUE.add(OWED.take_all());
    }
    let cut = lanes::cut();
    lanes::drain_all_into_feed(false);
    let mut slot_wait = [(0usize, 0u64); IN_FLIGHT_SLOTS];
    let fresh = if heap_event_batch() {
        Vec::with_capacity(LAST_QUEUED_CAP.load(Ordering::Relaxed).clamp(64, 8192))
    } else {
        Vec::new()
    };
    let (mut queued, has_tls, arenas, to, snapshots, active_n) = {
        let mut feed = feed();
        lanes::note_missed();
        let has_tls = std::mem::take(&mut feed.has_tls_entries);
        if feed.queued.is_empty() {
            QUEUED_BYTES.store(0, Ordering::Relaxed);
            QUEUED.store(false, Ordering::Release);
            return None;
        }
        let mut queued = std::mem::replace(&mut feed.queued, fresh);
        let later = cut.map_or_else(Vec::new, |cut| lanes::hold_back(&mut queued, cut));
        QUEUED_BYTES.store(later.iter().map(|q| q.len).sum(), Ordering::Relaxed);
        QUEUED.store(!later.is_empty(), Ordering::Release);
        if !later.is_empty() {
            lanes::note_held_back(later.len());
            feed.has_tls_entries = has_tls;
            feed.queued.extend(later);
        }
        if queued.is_empty() {
            return None;
        }
        if heap_event_batch() {
            LAST_QUEUED_CAP.store(queued.len().next_power_of_two().clamp(64, 8192), Ordering::Relaxed);
        }
        let mut arenas: Vec<Option<ID3D12Resource>> = vec![None; feed.staging.arena_slots()];
        for q in &queued {
            if let Some(i) = q.arena {
                if q.buffer.is_none() && arenas[i].is_none() {
                    arenas[i] = Some(feed.staging.arena_buffer(i).clone());
                }
                feed.staging.taken_n(Some(i), q.pieces, number);
            }
        }
        let to = feed.heap.as_ref()?.shadow.buffer.clone();
        let snapshots: Vec<Arc<Snapshot>> = feed.snapshots.iter().map(|(_, _, job)| job.clone()).collect();
        let active_n = if feed.active_slots != 0 {
            IN_FLIGHT.collect_active(&mut feed.active_slots, &mut slot_wait)
        } else {
            0
        };
        (queued, has_tls, arenas, to, snapshots, active_n)
    };
    if has_tls && queued.len() > 1 && queued.windows(2).any(|w| w[0].seq > w[1].seq) {
        queued.sort_unstable_by_key(|q| q.seq);
    }
    for &(idx, epoch) in &slot_wait[..active_n] {
        IN_FLIGHT.wait_slot(idx, epoch);
    }
    for job in snapshots {
        job.wait();
    }
    let taken = TakenFeed { queued, arenas, to };
    if crate::cardzones::times() {
        lie(&taken);
    }
    Some(taken)
}

/// Between successive endpoints the last still-active writer owns every byte.
pub(super) fn last_writers(spans: impl Iterator<Item = (u64, u64)>) -> Vec<(usize, u64, u64)> {
    let mut endpoints = Vec::new();
    for (i, (start, len)) in spans.enumerate() {
        if len != 0 {
            endpoints.extend([(start, i, true), (start + len, i, false)]);
        }
    }
    endpoints.sort_unstable();
    let mut live = std::collections::BTreeSet::new();
    let mut result: Vec<(usize, u64, u64)> = Vec::new();
    let mut prev = 0;
    for (at, i, begin) in endpoints {
        if prev < at
            && let Some(&owner) = live.last()
        {
            if let Some((index, _, end)) = result.last_mut()
                && *index == owner
                && *end == prev
            {
                *end = at;
            } else {
                result.push((owner, prev, at));
            }
        }
        if begin {
            live.insert(i);
        } else {
            live.remove(&i);
        }
        prev = at;
    }
    result
}

fn heap_copy_compact() -> bool {
    static COMPACT: OnceLock<bool> = OnceLock::new();
    *COMPACT.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_HEAP_COPY_COMPACT", "VICTORY_HEAP_COPY_COMPACT").unwrap_or(false)
    })
}

/// Appends fed-heap copy references into `out`; when `XIAOHU_HEAP_COPY_COMPACT=1`
/// (or `VICTORY_HEAP_COPY_COMPACT=1`, default OFF) and copies overlap, collapses
/// overwritten bytes to the last writer per span.
pub(crate) fn append_copies<'a>(out: &mut Vec<CopyRef<'a>>, taken: &'a TakenFeed) {
    let compact = heap_copy_compact();
    let queued = &taken.queued;
    let to = &taken.to;
    let mut append = |q: &'a Queued, at, len| {
        out.push(CopyRef {
            class: CopyClass::Heap,
            to,
            from: taken.source(q),
            offset: q.offset + (at - q.at),
            at,
            len,
        });
    };
    if compact && queued.windows(2).any(|w| w[1].at < w[0].at + w[0].len) {
        for (i, at, end) in last_writers(queued.iter().map(|q| (q.at, q.len))) {
            append(&queued[i], at, end - at);
        }
    } else {
        for q in queued {
            append(q, q.at, q.len);
        }
    }
}

/// Appends fed-heap copy references from two [`TakenFeed`] batches merged in
/// global `seq` order (`a` before `b` on ties). Used when
/// `XIAOHU_FEED_RECORD_AHEAD` observes a TLS-lane entry in the second take
/// whose `seq` precedes an entry already taken by the helper.
pub(crate) fn append_merged_copies<'a>(
    out: &mut Vec<CopyRef<'a>>,
    a: &'a TakenFeed,
    b: &'a TakenFeed,
) {
    let mut merged: Vec<(bool, usize, u64)> =
        Vec::with_capacity(a.queued.len() + b.queued.len());
    for (i, q) in a.queued.iter().enumerate() {
        merged.push((false, i, q.seq));
    }
    for (i, q) in b.queued.iter().enumerate() {
        merged.push((true, i, q.seq));
    }
    merged.sort_by_key(|&(from_b, _, seq)| (seq, from_b));
    let entry = |&(from_b, idx, _): &(bool, usize, u64)| -> (&'a TakenFeed, &'a Queued) {
        if from_b {
            (b, &b.queued[idx])
        } else {
            (a, &a.queued[idx])
        }
    };
    let mut append = |taken: &'a TakenFeed, q: &'a Queued, at: u64, len: u64| {
        out.push(CopyRef {
            class: CopyClass::Heap,
            to: &taken.to,
            from: taken.source(q),
            offset: q.offset + (at - q.at),
            at,
            len,
        });
    };
    let needs_compact = heap_copy_compact()
        && merged.windows(2).any(|w| {
            let (_, q0) = entry(&w[0]);
            let (_, q1) = entry(&w[1]);
            q1.at < q0.at + q0.len
        });
    if needs_compact {
        for (i, at, end) in last_writers(merged.iter().map(|m| {
            let (_, q) = entry(m);
            (q.at, q.len)
        })) {
            let (taken, q) = entry(&merged[i]);
            append(taken, q, at, end - at);
        }
    } else {
        for m in &merged {
            let (taken, q) = entry(m);
            append(taken, q, q.at, q.len);
        }
    }
}

/// Ahead of host submission `number`'s lists: every copy queued so far goes
/// to the copy queue (`Host::copy_send`), in the order queued, the staging
/// pieces taken by `number`. The submission's queue goes behind them where
/// its lists are sent (`Host::behind_copies`).
pub(crate) fn send(host: &crate::host::Host, number: u64) {
    let Some(taken) = take_for_send(number) else {
        return;
    };
    // Borrow both destination (`&taken.to`) and source (`taken.source(q)`) via `CopyRef`
    // so `copy_send_refs` performs zero per-copy COM AddRef/Release traffic.
    let mut copies = Vec::with_capacity(taken.queued.len());
    append_copies(&mut copies, &taken);
    host.copy_send_refs(number, &copies);
    drop(copies);
    // A buffer of its own is kept until this submission has finished (its
    // queue ran behind the copy); an arena's piece by its arena.
    for q in taken.queued {
        if q.arena.is_none()
            && let Some(buf) = q.buffer
        {
            crate::host::retire(buf);
        }
    }
}

#[cfg(test)]
mod moment {
    use std::cell::RefCell;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Moment {
        /// A write of the layer's own found no range, and takes the feed's
        /// lock next (`super::layer_wrote`).
        LayerBeforeLock,
        RangeEnd,
    }

    type Then = Box<dyn FnOnce()>;

    std::thread_local! {
        static THEN: RefCell<Option<(Moment, Then)>> = const { RefCell::new(None) };
    }

    /// Runs `then` once, when this thread next comes by `at`.
    pub(super) fn at(at: Moment, then: impl FnOnce() + 'static) {
        THEN.set(Some((at, Box::new(then))));
    }

    pub(super) fn reached(here: Moment) {
        let then = THEN.with_borrow_mut(|then| then.take_if(|(at, _)| *at == here));
        if let Some((_, then)) = then {
            then();
        }
    }
}

#[cfg(test)]
pub(crate) struct TestRangeGuard {
    prev: Option<TestWatchState>,
    _not_send: std::marker::PhantomData<std::rc::Rc<()>>,
}

#[cfg(test)]
impl Drop for TestRangeGuard {
    fn drop(&mut self) {
        TEST_WATCH_STATE.with(|slot| slot.set(self.prev));
    }
}

/// Temporarily exposes `[start, end)` as the fed-heap address range so GPU-free
/// unit tests can observe [`layer_wrote`] notifications via [`test_dropped_counts`].
/// Restores the prior thread-local test state on drop.
#[cfg(test)]
pub(crate) fn test_watch_range(start: usize, end: usize) -> TestRangeGuard {
    let prev = TEST_WATCH_STATE.with(|slot| {
        slot.replace(Some(TestWatchState {
            start: start as u64,
            end: end as u64,
            hooked: true,
            not_fed: false,
        }))
    });
    TestRangeGuard {
        prev,
        _not_send: std::marker::PhantomData,
    }
}

/// Cumulative `(events, bytes)` recorded by [`written`] when no card buffer is
/// installed yet (`DROPPED`), for delta assertions in GPU-free unit tests.
#[cfg(test)]
pub(crate) fn test_dropped_counts() -> (u64, u64) {
    (COUNTS[DROPPED].load(Ordering::Relaxed), COUNTS[DROPPED + 1].load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "diagnostics")]
    #[test]
    fn quoted_heap_check_enables_the_model_and_disables_lanes() {
        const NAME: &str = "quoted_heap_check_enables_the_model_and_disables_lanes";
        crate::host::alone_in_process::alone(module_path!(), NAME, &[("XIAOHU_HEAP_CHECK", " \"1\" ")], || {
            assert!(check_on());
            assert!(!lanes::enabled());
        });
    }

    #[test]
    fn snapshot_completion_publishes_to_every_waiter() {
        let job = Snapshot::default();
        let bytes = AtomicU64::new(0);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    job.wait();
                    assert_eq!(bytes.load(Ordering::Relaxed), 1234);
                });
            }
            bytes.store(1234, Ordering::Relaxed);
            job.finish();
        });
        job.wait();
    }

    #[test]
    fn compact_replays_last_byte_from_the_correct_source_offset() {
        let mut seed = 17u32;
        for n in 0..128 {
            let mut spans = Vec::new();
            let mut expected = [None; 96];
            for i in 0..n {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let at = (seed >> 8) as usize % 64;
                let len = (seed >> 16) as usize % 33;
                spans.push((at as u64, len as u64));
                for off in 0..len {
                    expected[at + off] = Some((i, off));
                }
            }
            let mut got = [None; 96];
            for (i, start, end) in last_writers(spans.iter().copied()) {
                for at in start..end {
                    assert!(got[at as usize].is_none());
                    got[at as usize] = Some((i, (at - spans[i].0) as usize));
                }
            }
            assert_eq!(got, expected);
        }
    }

    #[test]
    #[ignore]
    fn bench_heapfeed_hot_items_ms_per_frame() {
        // 1) XIAOHU_TRIM_FEED_CLOCK: ~7,500 announcements/frame * 2 Instant::now() calls.
        const CALLS_PER_FRAME: usize = 7_500;
        const FRAMES: usize = 400;
        let t0 = std::time::Instant::now();
        let mut acc = 0u64;
        for _ in 0..(FRAMES * CALLS_PER_FRAME) {
            let held = std::time::Instant::now();
            std::hint::black_box(&held);
            acc = acc.wrapping_add(held.elapsed().as_micros() as u64);
        }
        std::hint::black_box(acc);
        let clock_ms = t0.elapsed().as_secs_f64() * 1000.0 / FRAMES as f64;
        println!(
            "BENCH trim_feed_clock ({CALLS_PER_FRAME} calls/frame): qpc_overhead={clock_ms:.4} ms/frame -> 0.0000 ms/frame (saved={clock_ms:.4} ms/frame)"
        );

        // 2) XIAOHU_FEED_COPY_UNLOCKED: 4 threads doing ~6,400 x 2.5 KiB small copies + 100 x 130 KiB big copies/frame.
        let src = vec![0x5Au8; 16 << 20];
        let mut dst_locked = vec![0u8; 32 << 20];
        let mut dst_unlocked = vec![0u8; 32 << 20];
        const CONT_FRAMES: usize = 40;
        const SMALL_PER_THREAD: usize = 1600;
        const BIG_PER_THREAD: usize = 25;
        const SMALL_LEN: usize = 2560;
        const BIG_LEN: usize = 131_072;

        let lock = Mutex::new(0usize);
        let dst_ptr = dst_locked.as_mut_ptr() as usize;
        let t_lock = std::time::Instant::now();
        std::thread::scope(|s| {
            for tid in 0..4usize {
                let src = &src;
                let lock = &lock;
                s.spawn(move || {
                    for _ in 0..CONT_FRAMES {
                        for k in 0..SMALL_PER_THREAD {
                            let mut pos = lock.lock().unwrap();
                            let off = (*pos) % (16 << 20);
                            *pos = pos.wrapping_add(SMALL_LEN);
                            // SAFETY: disjoint slices inside 32 MiB buffer.
                            unsafe {
                                std::ptr::copy_nonoverlapping(
                                    src.as_ptr().add((tid * 4096 + k * 64) % (8 << 20)),
                                    (dst_ptr as *mut u8).add(off),
                                    SMALL_LEN,
                                );
                            }
                            drop(pos);
                            if k % (SMALL_PER_THREAD / BIG_PER_THREAD) == 0 {
                                let mut pos = lock.lock().unwrap();
                                let off = (*pos) % (16 << 20);
                                *pos = pos.wrapping_add(BIG_LEN);
                                unsafe {
                                    std::ptr::copy_nonoverlapping(
                                        src.as_ptr().add((tid * BIG_LEN) % (8 << 20)),
                                        (dst_ptr as *mut u8).add(off),
                                        BIG_LEN,
                                    );
                                }
                                drop(pos);
                            }
                        }
                    }
                });
            }
        });
        let locked_ms = t_lock.elapsed().as_secs_f64() * 1000.0 / CONT_FRAMES as f64;

        let lock2 = Mutex::new(0usize);
        let snaps: Mutex<Vec<(usize, usize, Arc<Snapshot>)>> = Mutex::new(Vec::new());
        let dst_ptr2 = dst_unlocked.as_mut_ptr() as usize;
        let t_un = std::time::Instant::now();
        std::thread::scope(|s| {
            for tid in 0..4usize {
                let src = &src;
                let lock2 = &lock2;
                let snaps = &snaps;
                s.spawn(move || {
                    for _ in 0..CONT_FRAMES {
                        for k in 0..SMALL_PER_THREAD {
                            let mut pos = lock2.lock().unwrap();
                            let off = (*pos) % (16 << 20);
                            *pos = pos.wrapping_add(SMALL_LEN);
                            unsafe {
                                std::ptr::copy_nonoverlapping(
                                    src.as_ptr().add((tid * 4096 + k * 64) % (8 << 20)),
                                    (dst_ptr2 as *mut u8).add(off),
                                    SMALL_LEN,
                                );
                            }
                            drop(pos);
                            if k % (SMALL_PER_THREAD / BIG_PER_THREAD) == 0 {
                                let off = {
                                    let mut pos = lock2.lock().unwrap();
                                    let off = (*pos) % (16 << 20);
                                    *pos = pos.wrapping_add(BIG_LEN);
                                    off
                                };
                                let job = Arc::new(Snapshot::default());
                                snaps.lock().unwrap().push((tid * BIG_LEN, tid * BIG_LEN + BIG_LEN, job.clone()));
                                unsafe {
                                    std::ptr::copy_nonoverlapping(
                                        src.as_ptr().add((tid * BIG_LEN) % (8 << 20)),
                                        (dst_ptr2 as *mut u8).add(off),
                                        BIG_LEN,
                                    );
                                }
                                job.finish();
                                snaps.lock().unwrap().retain(|(_, _, e)| !Arc::ptr_eq(e, &job));
                            }
                        }
                    }
                });
            }
        });
        let unlocked_ms = t_un.elapsed().as_secs_f64() * 1000.0 / CONT_FRAMES as f64;
        println!(
            "BENCH feed_copy_unlocked (4 threads, 6400x2.5KiB + 100x128KiB/frame): locked={locked_ms:.4} ms/frame unlocked={unlocked_ms:.4} ms/frame saved={:.4} ms/frame",
            locked_ms - unlocked_ms
        );

        // 3) XIAOHU_HEAP_COPY_COMPACT: ~9 sends/frame with overlapping spans.
        let mut spans: Vec<(u64, u64)> = (0..256).map(|i| (i * 4096, 4096)).collect();
        spans.extend((0..256).map(|i| (i * 4096 + 1024, 2048)));
        let t_cmp = std::time::Instant::now();
        let mut out_len = 0usize;
        for _ in 0..(FRAMES * 9) {
            let res = last_writers(std::hint::black_box(&spans).iter().copied());
            out_len += res.len();
        }
        std::hint::black_box(out_len);
        let compact_cpu_ms = t_cmp.elapsed().as_secs_f64() * 1000.0 / FRAMES as f64;
        let old_bytes: u64 = spans.iter().map(|s| s.1).sum();
        let new_bytes: u64 = last_writers(spans.iter().copied()).iter().map(|&(_, a, b)| b - a).sum();
        println!(
            "BENCH heap_copy_compact (9 sends/frame x 512 overlapping spans): cpu_cost={compact_cpu_ms:.4} ms/frame bytes={old_bytes}->{new_bytes}"
        );
    }

    fn old_outside(from: usize, to: usize, skip: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut at = from;
        for &(a, b) in skip.iter().filter(|&&(a, b)| a < to && b > from) {
            if a > at {
                out.push((at, a));
            }
            at = at.max(b);
        }
        if at < to {
            out.push((at, to));
        }
        out
    }

    #[test]
    fn owed_announcements_are_made_again_until_there_is_memory() {
        let owed = Owed::new();
        assert!(!owed.is_any());
        owed.add([(0x5000, 0x6000), (0x1000, 0x2000), (0x3000, 0x3000)]);
        owed.add([(0x1800, 0x2800)]);
        assert!(owed.is_any());
        let mut told = Vec::new();
        owed.pay(|at, len| told.push((at, len)));
        assert_eq!(told, [(0x1000, 0x1800), (0x5000, 0x1000)]);
        assert!(!owed.is_any(), "each once");
        owed.pay(|_, _| panic!("nothing is owed"));

        // Refused again: owed again.
        owed.add([(0x1000, 0x2000)]);
        owed.pay(|at, len| owed.add([(at, at + len)]));
        assert!(owed.is_any());

        // After a refusal only shorter pieces are asked for; the rest stays owed.
        let owed = Owed::new();
        owed.add([(0x10000, 0x20000), (0x30000, 0x40000), (0x50000, 0x50100), (0x60000, 0x60100)]);
        let mut asked = Vec::new();
        owed.pay(|at, len| {
            asked.push(at);
            if len > 0x100 {
                owed.add([(at, at + len)]);
            }
        });
        assert_eq!(asked, [0x10000, 0x50000, 0x60000]);
        let mut told = Vec::new();
        owed.pay(|at, len| told.push((at, len)));
        assert_eq!(told, [(0x10000, 0x10000), (0x30000, 0x10000)]);

        // Handed over whole, in order.
        let owed = Owed::new();
        owed.add([(0x3000, 0x4000), (0x1000, 0x2000)]);
        assert_eq!(owed.take_all(), [(0x1000, 0x2000), (0x3000, 0x4000)]);
        assert!(!owed.is_any() && owed.take_all().is_empty());

        // A long range in pieces that an arena in use can hold.
        let owed = Owed::new();
        owed.add([(0, 2 * OWED_PIECE + 5)]);
        let mut told = Vec::new();
        owed.pay(|at, len| told.push((at, len)));
        assert_eq!(told, [(0, OWED_PIECE), (OWED_PIECE, OWED_PIECE), (2 * OWED_PIECE, 5)]);
    }

    #[test]
    fn the_reserve_leaves_the_cards_own_bytes_alone() {
        use crate::host::pix_test_support::mock_resource;
        let title: Vec<u8> = (0..200u8).collect();
        let heap = title.as_ptr() as usize;
        let mut memory = vec![0xEEu8; 128];
        let data = memory.as_mut_ptr();
        let card = mock_resource();
        let mut sent: Vec<(u64, u64, u64)> = Vec::new();
        let mut send = |copies: Vec<crate::host::CopyUp>| {
            sent.extend(copies.iter().map(|c| (c.offset, c.at, c.len)));
        };
        let mut rounds = crate::upload_reserve::Rounds::new(mock_resource(), data, 128, &mut send);
        // `[100, 200)` of the heap is due; the card alone writes `[120, 140)`.
        let room = rounds.room(100);
        assert_eq!(room.len, 100);
        into_room(&mut rounds, &room, (heap, heap + 200), &card, heap + 100, heap + 200, &[(heap + 120, heap + 140)]);
        rounds.flush();
        drop(rounds);
        assert_eq!(sent, [(0, 100, 20), (40, 140, 60)]);
        assert_eq!(memory[..20], title[100..120]);
        assert_eq!(memory[40..100], title[140..200]);
    }

    #[test]
    fn the_reserve_writes_nothing_past_the_ends_of_the_heap() {
        use crate::host::pix_test_support::mock_resource;
        let title: Vec<u8> = (0..200u8).collect();
        let base = title.as_ptr() as usize;
        let mut memory = vec![0xEEu8; 256];
        let data = memory.as_mut_ptr();
        let card = mock_resource();
        let mut sent: Vec<(u64, u64, u64)> = Vec::new();
        let mut send = |copies: Vec<crate::host::CopyUp>| {
            sent.extend(copies.iter().map(|c| (c.offset, c.at, c.len)));
        };
        let mut rounds = crate::upload_reserve::Rounds::new(mock_resource(), data, 256, &mut send);
        // The heap is `[50, 150)`; what is owed reaches past both its ends.
        let heap = (base + 50, base + 150);
        let room = rounds.room(200);
        assert_eq!(room.len, 200);
        into_room(&mut rounds, &room, heap, &card, base, base + 200, &[]);
        // All of it behind the heap, and all of it ahead.
        let room = rounds.room(40);
        into_room(&mut rounds, &room, heap, &card, base + 150, base + 190, &[]);
        into_room(&mut rounds, &room, heap, &card, base + 10, base + 50, &[]);
        rounds.flush();
        drop(rounds);
        assert_eq!(sent, [(50, 0, 100)]);
        assert_eq!(memory[50..150], title[50..150]);
    }

    #[test]
    fn queued_copies_go_early_from_the_threshold_on_and_not_before() {
        // Small batches wait for the next submission; a frame's 22-25 MB
        // goes in many early sends.
        assert!(!early_due(0));
        assert!(!early_due(EARLY_BYTES - 1));
        assert!(early_due(EARLY_BYTES));
        assert!(EARLY_BYTES >= 64 << 10 && EARLY_BYTES <= 4 << 20);
        assert!(25_000_000 / EARLY_BYTES >= 8);
    }

    #[test]
    fn outside_stack_first_matches_reference_and_avoids_heap_alloc() {
        // Common no-overlap fast path: 0 heap allocation.
        let skip = [(0x1000, 0x2000), (0x5000, 0x6000)];
        let pieces = outside(0x2000, 0x5000, &skip);
        assert_eq!(pieces.spilled.capacity(), 0);
        assert_eq!(pieces.into_iter().collect::<Vec<_>>(), vec![(0x2000, 0x5000)]);

        // Empty range or fully skipped range.
        assert!(outside(0x1200, 0x1800, &skip).into_iter().collect::<Vec<_>>().is_empty());
        assert!(outside(0x3000, 0x3000, &skip).into_iter().collect::<Vec<_>>().is_empty());

        // Spill past OUTSIDE_INLINE (7 disjoint pieces).
        let many_skip: Vec<(usize, usize)> = (0..6).map(|i| (100 + i * 20, 110 + i * 20)).collect();
        let got: Vec<_> = outside(90, 230, &many_skip).into_iter().collect();
        let expected = old_outside(90, 230, &many_skip);
        assert_eq!(got, expected);
        assert_eq!(got.len(), 7);

        // Randomized equivalence over 500 cases.
        let mut seed = 0xCAFE_BABE_1357_2468u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..500 {
            let mut skip = Vec::new();
            let mut cur = (next() % 40) as usize;
            let n = (next() % 10) as usize;
            for _ in 0..n {
                let len = 1 + (next() % 20) as usize;
                skip.push((cur, cur + len));
                cur += len + 1 + (next() % 20) as usize;
            }
            let from = (next() % 250) as usize;
            let to = from + (next() % 200) as usize;
            let pieces = outside(from, to, &skip);
            let got: Vec<_> = pieces.iter().copied().collect();
            let got_into: Vec<_> = pieces.into_iter().collect();
            let expected = old_outside(from, to, &skip);
            assert_eq!(got, expected, "from={from} to={to} skip={skip:?}");
            assert_eq!(got_into, expected);
        }
    }

    #[test]
    fn coalesce_span_merges_only_contiguous_arena_copies_and_tracks_pieces() {
        // Touching arena cuts merge cleanly.
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 256, 1, Some(0), 256, 1280, 512), Some(768));
        // Non-16-aligned previous length -> next staging cut padded, offset does not touch -> no merge.
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 20, 1, Some(0), 32, 1044, 16), None);
        // Destination gap -> no merge (never overwrites gap bytes).
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 256, 1, Some(0), 256, 1280 + 64, 256), None);
        // Overlapping / out-of-order destination -> no merge.
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 256, 1, Some(0), 256, 1024, 256), None);
        // Different staging arena -> no merge.
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 256, 1, Some(1), 256, 1280, 256), None);
        // Standalone upload buffer (`arena: None`) -> never merged (each must retire separately).
        assert_eq!(can_coalesce_span(None, 0, 1024, 256, 1, None, 256, 1280, 256), None);
        // Piece count saturation guard.
        assert_eq!(can_coalesce_span(Some(0), 0, 1024, 256, u32::MAX, Some(0), 256, 1280, 256), None);

        // Simulate a stream of cuts and verify total `pieces` equals total cuts (preserving Staging::waiting).
        struct FakeQueued {
            arena: Option<usize>,
            offset: u64,
            at: u64,
            len: u64,
            pieces: u32,
        }
        let mut q: Vec<FakeQueued> = Vec::new();
        let mut staging_offset = 0u64;
        let mut total_cuts = 0u32;
        for i in 0..200u64 {
            let len: u64 = if i % 11 == 0 { 20 } else { 256 };
            let at = if i % 25 == 0 { i * 1024 } else { q.last().map_or(0, |p| p.at + p.len) };
            let offset = staging_offset;
            staging_offset += len.next_multiple_of(16);
            total_cuts += 1;
            if let Some(prev) = q.last_mut()
                && let Some(merged_len) =
                    can_coalesce_span(prev.arena, prev.offset, prev.at, prev.len, prev.pieces, Some(0), offset, at, len)
            {
                prev.len = merged_len;
                prev.pieces += 1;
            } else {
                q.push(FakeQueued { arena: Some(0), offset, at, len, pieces: 1 });
            }
        }
        assert!(q.len() < 40, "expected substantial coalescing, got {} entries from 200 cuts", q.len());
        assert_eq!(q.iter().map(|e| e.pieces).sum::<u32>(), total_cuts);
    }

    #[test]
    fn staging_taken_decremented_once_per_coalesced_cut() {
        // Mirrors `Staging::cut_current` (+1 waiting per cut) and `Staging::taken`
        // (-1 waiting per call) across 2 arenas plus standalone (`arena: None`) cuts,
        // exercising the exact `take_queued_pieces` drain helper used by `take_for_send` and `send`.
        struct Entry {
            arena: Option<usize>,
            offset: u64,
            at: u64,
            len: u64,
            pieces: u32,
        }

        let mut waiting = [0u32; 2];
        let mut cuts_per_arena = [0u32; 2];
        let mut standalone_cuts = 0u32;
        let mut arena_off = [0u64; 2];
        let mut queued: Vec<Entry> = Vec::new();

        let mut push_cut = |arena: Option<usize>, at: u64, len: u64| {
            let offset = match arena {
                Some(i) => {
                    waiting[i] += 1;
                    cuts_per_arena[i] += 1;
                    let off = arena_off[i];
                    arena_off[i] += len.max(1).next_multiple_of(16);
                    off
                }
                None => {
                    standalone_cuts += 1;
                    0
                }
            };
            if let Some(prev) = queued.last_mut()
                && let Some(merged_len) =
                    can_coalesce_span(prev.arena, prev.offset, prev.at, prev.len, prev.pieces, arena, offset, at, len)
            {
                prev.len = merged_len;
                prev.pieces += 1;
            } else {
                queued.push(Entry { arena, offset, at, len, pieces: 1 });
            }
        };

        // 5 contiguous cuts in arena 0 -> coalesced into 1 entry with pieces == 5.
        for i in 0..5u64 {
            push_cut(Some(0), 0x1000 + i * 256, 256);
        }
        // Standalone cut (`arena: None`) -> never merges.
        push_cut(None, 0x1500, 256);
        // 4 contiguous cuts in arena 1 -> coalesced into 1 entry with pieces == 4.
        for i in 0..4u64 {
            push_cut(Some(1), 0x4000 + i * 512, 512);
        }
        // Non-16-aligned tail merges into the preceding aligned run, while the cut
        // AFTER it (offset padded to 16 bytes) does NOT merge across the 12-byte pad.
        push_cut(Some(1), 0x4800, 20);
        push_cut(Some(1), 0x4814, 64);

        assert_eq!(queued.len(), 4);
        assert_eq!(queued[0].pieces, 5);
        assert_eq!(queued[1].pieces, 1);
        assert_eq!(queued[2].pieces, 5);
        assert_eq!(queued[3].pieces, 1);
        assert_eq!(waiting, [5, 6]);

        let mut taken_per_arena = [0u32; 2];
        let mut taken_none = 0u32;
        take_queued_pieces(
            &queued,
            |e| (e.arena, e.pieces),
            |arena| match arena {
                Some(i) => {
                    assert!(waiting[i] > 0, "Staging::taken underflow on arena {i}");
                    waiting[i] -= 1;
                    taken_per_arena[i] += 1;
                }
                None => taken_none += 1,
            },
        );
        assert_eq!(waiting, [0, 0]);
        assert_eq!(taken_per_arena, cuts_per_arena);
        assert_eq!(taken_none, standalone_cuts);
    }

    #[test]
    fn queued_mirror_concurrent_append_and_drain_never_hides_nonempty_queue() {
        use std::sync::atomic::AtomicUsize;

        // Mirrors the exact `FEED` + `QUEUED` protocol:
        // - Producers hold mutex, either coalesce into `last_mut()` or push and
        //   set `flag.store(true, Release)` only when transitioning empty -> non-empty.
        // - Drainers gate on `flag.load(Acquire)`, take mutex, store `flag.store(false, Release)`,
        //   and drain via `mem::take`.
        struct MockFeed {
            flag: AtomicBool,
            queue: Mutex<Vec<(u64, u64, u32)>>, // (at, len, pieces)
        }

        let feed = Arc::new(MockFeed { flag: AtomicBool::new(false), queue: Mutex::new(Vec::new()) });
        let stop = Arc::new(AtomicBool::new(false));
        let drained_pieces = Arc::new(AtomicUsize::new(0));

        const PRODUCERS: usize = 4;
        const ITEMS_PER_PRODUCER: usize = 4_000;

        let mut consumers = Vec::new();
        for _ in 0..2 {
            let f = Arc::clone(&feed);
            let stop = Arc::clone(&stop);
            let drained = Arc::clone(&drained_pieces);
            consumers.push(std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    if f.flag.load(Ordering::Acquire) {
                        let batch = {
                            let mut q = f.queue.lock().unwrap();
                            f.flag.store(false, Ordering::Release);
                            if q.is_empty() {
                                continue;
                            }
                            std::mem::take(&mut *q)
                        };
                        let pieces: usize = batch.iter().map(|&(_, _, p)| p as usize).sum();
                        drained.fetch_add(pieces, Ordering::Relaxed);
                    } else {
                        std::thread::yield_now();
                    }
                }
            }));
        }

        let mut producers = Vec::new();
        for tid in 0..PRODUCERS {
            let f = Arc::clone(&feed);
            producers.push(std::thread::spawn(move || {
                for i in 0..ITEMS_PER_PRODUCER {
                    let mut q = f.queue.lock().unwrap();
                    let at = ((tid * ITEMS_PER_PRODUCER + i) as u64) * 256;
                    // Exercise both the coalescing branch (no flag write) and the empty -> non-empty branch.
                    if let Some(prev) = q.last_mut()
                        && prev.0 + prev.1 == at
                    {
                        prev.1 += 256;
                        prev.2 += 1;
                    } else {
                        let was_empty = q.is_empty();
                        q.push((at, 256, 1));
                        if was_empty {
                            f.flag.store(true, Ordering::Release);
                        }
                    }
                }
            }));
        }

        for p in producers {
            p.join().unwrap();
        }
        stop.store(true, Ordering::Release);
        for c in consumers {
            c.join().unwrap();
        }

        // One final check using ONLY the `QUEUED` mirror: if anything remained in the queue,
        // `flag` MUST be true (never hidden behind `false`).
        if feed.flag.load(Ordering::Acquire) {
            let batch = {
                let mut q = feed.queue.lock().unwrap();
                feed.flag.store(false, Ordering::Release);
                std::mem::take(&mut *q)
            };
            let pieces: usize = batch.iter().map(|&(_, _, p)| p as usize).sum();
            drained_pieces.fetch_add(pieces, Ordering::Relaxed);
        }

        assert!(
            feed.queue.lock().unwrap().is_empty(),
            "non-empty queue was hidden behind QUEUED == false"
        );
        assert!(!feed.flag.load(Ordering::Acquire));
        assert_eq!(drained_pieces.load(Ordering::Relaxed), PRODUCERS * ITEMS_PER_PRODUCER);
    }

    #[test]
    #[ignore = "manual release benchmark"]
    fn benchmark_heapfeed_outside_and_coalesce() {
        use std::hint::black_box;
        use std::time::Instant;

        // 1. outside() on 4 cards_own ranges x 2,000,000 announcements.
        const ANNOUNCE: usize = 2_000_000;
        let skip = [(0x10_0000, 0x20_0000), (0x40_0000, 0x50_0000), (0x80_0000, 0x90_0000), (0xC0_0000, 0xD0_0000)];
        let ranges = [(0x25_0000, 0x25_1000), (0x35_0000, 0x45_0000), (0x01_0000, 0x02_0000), (0xE0_0000, 0xE1_0000)];

        let t0 = Instant::now();
        let mut old_bytes = 0usize;
        for i in 0..ANNOUNCE {
            let (from, to) = ranges[i & 3];
            for (a, b) in old_outside(black_box(from), black_box(to), black_box(&skip)) {
                old_bytes += b - a;
            }
        }
        let old_outside_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let mut new_bytes = 0usize;
        for i in 0..ANNOUNCE {
            let (from, to) = ranges[i & 3];
            for (a, b) in outside(black_box(from), black_box(to), black_box(&skip)) {
                new_bytes += b - a;
            }
        }
        let new_outside_ms = t1.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(old_bytes, new_bytes);

        println!(
            "heapfeed outside() ({ANNOUNCE} announcements, 4 cards_own ranges): old={old_outside_ms:.2} ms -> new={new_outside_ms:.2} ms ({:.2}x)",
            old_outside_ms / new_outside_ms
        );
    }

    #[test]
    fn in_flight_slots_overlap_and_drain_stress() {
        // Multi-threaded stress test verifying that `InFlightTable` never drops a wakeup,
        // never suffers ABA on rapid slot reuse, and always orders overlapping writes and drains.
        struct State {
            active: u64,
            queued: Vec<(usize, usize, u8)>,
        }
        let table = Arc::new(InFlightTable::new());
        let mu = Arc::new(Mutex::new(State { active: 0, queued: Vec::new() }));
        let stop = Arc::new(AtomicBool::new(false));

        let mut threads = Vec::new();
        for tid in 0..4usize {
            let t = Arc::clone(&table);
            let m = Arc::clone(&mu);
            threads.push(std::thread::spawn(move || {
                for iter in 0..2000usize {
                    // Intentionally reuse a small set of overlapping ranges.
                    let base = (iter % 8) * 1024;
                    let len = 1024 + ((tid + iter) % 3) * 512;
                    let (from, to) = (base, base + len);
                    let (slot_idx, slot_epoch) = loop {
                        let mut g = m.lock().unwrap();
                        if g.active != 0
                            && let Some((idx, epoch)) = t.reap_and_find_overlap(&mut g.active, from, to)
                        {
                            drop(g);
                            t.wait_slot(idx, epoch);
                            continue;
                        }
                        if let Some((idx, epoch)) = t.claim(&mut g.active, from, to) {
                            g.queued.push((from, to, tid as u8));
                            break (idx, epoch);
                        }
                        drop(g);
                        std::thread::yield_now();
                    };
                    // Simulate brief unlocked copy work.
                    if iter & 15 == 0 {
                        std::thread::yield_now();
                    }
                    t.finish(slot_idx, slot_epoch);
                }
            }));
        }

        // Concurrent drainer mirroring `take_for_send` / `cards_own`.
        let drainer = {
            let t = Arc::clone(&table);
            let m = Arc::clone(&mu);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut total_drained = 0usize;
                let mut buf = [(0usize, 0u64); IN_FLIGHT_SLOTS];
                while !stop.load(Ordering::Acquire) {
                    let (n, qlen) = {
                        let mut g = m.lock().unwrap();
                        let qlen = g.queued.len();
                        g.queued.clear();
                        let n = if g.active != 0 { t.collect_active(&mut g.active, &mut buf) } else { 0 };
                        (n, qlen)
                    };
                    for &(idx, epoch) in &buf[..n] {
                        t.wait_slot(idx, epoch);
                    }
                    total_drained += qlen;
                    if qlen == 0 {
                        std::thread::yield_now();
                    }
                }
                let mut g = m.lock().unwrap();
                total_drained += g.queued.len();
                g.queued.clear();
                let n = t.collect_active(&mut g.active, &mut buf);
                drop(g);
                for &(idx, epoch) in &buf[..n] {
                    t.wait_slot(idx, epoch);
                }
                total_drained
            })
        };

        for th in threads {
            th.join().unwrap();
        }
        stop.store(true, Ordering::Release);
        let drained = drainer.join().unwrap();
        assert_eq!(drained, 4 * 2000);
        // Reap any remaining completed bits and verify zero active slots remain.
        let mut buf = [(0usize, 0u64); IN_FLIGHT_SLOTS];
        let mut g = mu.lock().unwrap();
        assert_eq!(table.collect_active(&mut g.active, &mut buf), 0);
        assert_eq!(g.active, 0);
    }

    #[test]
    fn bench_heapfeed_slots_vs_locked_and_snapshot_wc() {
        use std::time::Instant;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, PAGE_WRITECOMBINE, VirtualAlloc, VirtualFree,
        };

        // Mirrors real-game contention: 4 threads doing 6,400 x 92 B drawpacket writes
        // + 100 x 128 KiB transient releases per frame into hardware Write-Combining memory.
        const FRAMES: usize = 8;
        const SMALL_PER_THREAD: usize = 1600;
        const LARGE_PER_THREAD: usize = 25;
        const SMALL_LEN: usize = 92;
        const LARGE_LEN: usize = 128 * 1024;
        const ARENA_BYTES: usize = 16 * 1024 * 1024;

        let src = Arc::new(vec![0x3Cu8; LARGE_LEN + 4096]);
        // SAFETY: OS virtual allocation for WC upload arena simulation.
        let wc = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                ARENA_BYTES,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE | PAGE_WRITECOMBINE,
            )
        } as usize;
        assert_ne!(wc, 0);

        #[derive(Clone, Copy)]
        enum Mode {
            LockedLegacy,
            LockedPlainCount,
            Snapshot64k,
            Slots(usize),
        }

        let run = |mode: Mode| -> f64 {
            struct Mock {
                used: usize,
                active: u64,
                snapshots: Vec<(usize, usize, Arc<Snapshot>)>,
                counts: [u64; 2],
                queued: Vec<(usize, usize)>,
            }
            let atomic_counts: Arc<[AtomicU64; 2]> = Arc::new([AtomicU64::new(0), AtomicU64::new(0)]);
            let mu = Arc::new(Mutex::new(Mock {
                used: 0,
                active: 0,
                snapshots: Vec::new(),
                counts: [0; 2],
                queued: Vec::with_capacity(8192),
            }));
            let table = Arc::new(InFlightTable::new());
            let t0 = Instant::now();
            for _ in 0..FRAMES {
                {
                    let mut g = mu.lock().unwrap();
                    g.used = 0;
                    g.queued.clear();
                }
                std::thread::scope(|s| {
                    for tid in 0..4usize {
                        let mu = Arc::clone(&mu);
                        let table = Arc::clone(&table);
                        let src = Arc::clone(&src);
                        let atomic_counts = Arc::clone(&atomic_counts);
                        s.spawn(move || {
                            let mut large_done = 0usize;
                            for i in 0..(SMALL_PER_THREAD + LARGE_PER_THREAD) {
                                let is_large = i % 65 == 0 && large_done < LARGE_PER_THREAD;
                                let len = if is_large {
                                    large_done += 1;
                                    LARGE_LEN
                                } else {
                                    SMALL_LEN
                                };
                                let from = tid * 0x10_0000 + i * 256;
                                let to = from + len;
                                match mode {
                                    Mode::LockedLegacy => {
                                        let mut g = mu.lock().unwrap();
                                        let off = g.used;
                                        g.used += len.next_multiple_of(16);
                                        let dst = (wc + off) as *mut u8;
                                        crate::safecopy::copy_known(src.as_ptr(), dst, len);
                                        g.queued.push((off, len));
                                        atomic_counts[0].fetch_add(1, Ordering::Relaxed);
                                        atomic_counts[1].fetch_add(len as u64, Ordering::Relaxed);
                                    }
                                    Mode::LockedPlainCount => {
                                        let mut g = mu.lock().unwrap();
                                        let off = g.used;
                                        g.used += len.next_multiple_of(16);
                                        let dst = (wc + off) as *mut u8;
                                        crate::safecopy::copy_known(src.as_ptr(), dst, len);
                                        g.queued.push((off, len));
                                        g.counts[0] += 1;
                                        g.counts[1] += len as u64;
                                    }
                                    Mode::Snapshot64k => {
                                        loop {
                                            let mut g = mu.lock().unwrap();
                                            if !g.snapshots.is_empty() {
                                                let ov: Vec<_> = g
                                                    .snapshots
                                                    .iter()
                                                    .filter(|(a, b, _)| *a < to && from < *b)
                                                    .map(|(_, _, j)| j.clone())
                                                    .collect();
                                                if !ov.is_empty() {
                                                    drop(g);
                                                    for j in ov {
                                                        j.wait();
                                                    }
                                                    continue;
                                                }
                                            }
                                            let off = g.used;
                                            g.used += len.next_multiple_of(16);
                                            let dst = (wc + off) as *mut u8;
                                            if len >= 64 * 1024 {
                                                let job = Arc::new(Snapshot::default());
                                                g.snapshots.push((from, to, job.clone()));
                                                g.queued.push((off, len));
                                                g.counts[0] += 1;
                                                g.counts[1] += len as u64;
                                                drop(g);
                                                crate::safecopy::copy_known(src.as_ptr(), dst, len);
                                                job.finish();
                                                mu.lock().unwrap().snapshots.retain(|(_, _, e)| !Arc::ptr_eq(e, &job));
                                            } else {
                                                crate::safecopy::copy_known(src.as_ptr(), dst, len);
                                                g.queued.push((off, len));
                                                g.counts[0] += 1;
                                                g.counts[1] += len as u64;
                                            }
                                            break;
                                        }
                                    }
                                    Mode::Slots(thresh) => {
                                        loop {
                                            let mut g = mu.lock().unwrap();
                                            if g.active != 0
                                                && let Some((idx, epoch)) =
                                                    table.reap_and_find_overlap(&mut g.active, from, to)
                                            {
                                                drop(g);
                                                table.wait_slot(idx, epoch);
                                                continue;
                                            }
                                            let off = g.used;
                                            g.used += len.next_multiple_of(16);
                                            let dst = (wc + off) as *mut u8;
                                            if len >= thresh
                                                && let Some((idx, epoch)) = table.claim(&mut g.active, from, to)
                                            {
                                                g.queued.push((off, len));
                                                g.counts[0] += 1;
                                                g.counts[1] += len as u64;
                                                drop(g);
                                                crate::safecopy::copy_known(src.as_ptr(), dst, len);
                                                table.finish(idx, epoch);
                                            } else {
                                                crate::safecopy::copy_known(src.as_ptr(), dst, len);
                                                g.queued.push((off, len));
                                                g.counts[0] += 1;
                                                g.counts[1] += len as u64;
                                            }
                                            break;
                                        }
                                    }
                                }
                            }
                        });
                    }
                });
            }
            t0.elapsed().as_secs_f64() * 1000.0 / FRAMES as f64
        };

        let ms_legacy = run(Mode::LockedLegacy);
        let ms_plain = run(Mode::LockedPlainCount);
        let ms_snap = run(Mode::Snapshot64k);
        let ms_slots_64k = run(Mode::Slots(64 * 1024));
        let ms_slots_4k = run(Mode::Slots(4 * 1024));
        eprintln!(
            "bench_heapfeed [WC 4-thr]: locked_legacy={ms_legacy:.4} ms/f, locked_plain={ms_plain:.4} ms/f, snapshot_64k={ms_snap:.4} ms/f, slots_64k={ms_slots_64k:.4} ms/f, slots_4k={ms_slots_4k:.4} ms/f"
        );
        // SAFETY: freeing our test allocation.
        unsafe { VirtualFree(wc as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn coalesce_ranges_merges_adjacent_overlapping_and_preserves_disjoint() {
        let mut r = [(300, 400), (100, 192), (192, 256), (150, 220), (500, 600), (400, 464)];
        let m = coalesce_ranges(&mut r);
        assert_eq!(&r[..m], &[(100, 256), (300, 464), (500, 600)]);

        let mut single = [(64, 156)];
        assert_eq!(coalesce_ranges(&mut single), 1);
        assert_eq!(single[0], (64, 156));

        let mut dup = [(10, 50), (10, 50), (20, 40)];
        let m = coalesce_ranges(&mut dup);
        assert_eq!(&dup[..m], &[(10, 50)]);
    }

    #[test]
    fn hot3b_written_batch_noop_when_unhooked_or_empty() {
        written_batch(&[], Event::WriteBack);
        written_batch(&[(0x1000, 0), (0x2000, 0)], Event::WriteBack);
    }

    #[test]
    fn cpuf_heapfeed_config_and_outside_bypass_bench() {
        // Verify non-overlapping fast check agrees with `outside()` on all boundary cases.
        let cases: &[&[(usize, usize)]] = &[&[], &[(0x2000, 0x3000)], &[(0x2000, 0x3000), (0x5000, 0x6000)]];
        let queries = [
            (0x1000, 0x1500),
            (0x1000, 0x2000),
            (0x1000, 0x2500),
            (0x3000, 0x4000),
            (0x6000, 0x7000),
            (0x7000, 0x8000),
        ];
        for &skip in cases {
            for &(from, to) in &queries {
                let fast_disjoint = skip.is_empty() || to <= skip[0].0 || from >= skip[skip.len() - 1].1;
                let pieces: Vec<(usize, usize)> = outside(from, to, skip).into_iter().collect();
                if fast_disjoint {
                    assert_eq!(pieces, vec![(from, to)], "skip={skip:?} q=({from:#x},{to:#x})");
                }
            }
        }

        // Microbenchmark: 6 separate OnceLock config loads + outside() vs packed FeedConfig + bypass.
        let skip: Vec<(usize, usize)> = vec![(0x8000_0000, 0x8001_0000), (0x8004_0000, 0x8005_0000)];
        let iters = 500_000usize;
        let t0 = std::time::Instant::now();
        let mut old_acc = 0usize;
        for i in 0..iters {
            let _cfg = (
                on(),
                !trim_feed_clock() || crate::cardzones::times(),
                heapfeed_fast(),
                feed_slots_threshold(),
                copy_unlocked(),
            );
            let from = 0x1000_0000 + (i & 0xFFF) * 96;
            let to = from + 92;
            for (a, b) in outside(std::hint::black_box(from), std::hint::black_box(to), std::hint::black_box(&skip)) {
                old_acc = old_acc.wrapping_add(b - a);
            }
        }
        let dt_old = t0.elapsed();

        let t1 = std::time::Instant::now();
        let mut new_acc = 0usize;
        for i in 0..iters {
            let cfg = feed_config();
            let _ = std::hint::black_box(cfg.fast);
            let from = 0x1000_0000 + (i & 0xFFF) * 96;
            let to = from + 92;
            let s = std::hint::black_box(skip.as_slice());
            if s.is_empty() || to <= s[0].0 || from >= s[s.len() - 1].1 {
                new_acc = new_acc.wrapping_add(to - from);
            } else {
                for (a, b) in outside(from, to, s) {
                    new_acc = new_acc.wrapping_add(b - a);
                }
            }
        }
        let dt_new = t1.elapsed();
        assert_eq!(old_acc, new_acc);
        eprintln!(
            "BENCH_CPUF heapfeed::written preamble+outside ({iters} calls): old={:.2} ns/call new={:.2} ns/call speedup={:.2}x",
            dt_old.as_nanos() as f64 / iters as f64,
            dt_new.as_nanos() as f64 / iters as f64,
            dt_old.as_secs_f64() / dt_new.as_secs_f64().max(1e-9),
        );
    }

    #[test]
    fn fed_mapped_clipped_respects_cards_own_and_preserves_bytes() {
        let mut src = vec![0u8; 256];
        for (i, b) in src.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(3).wrapping_add(1);
        }
        let mut dst = vec![0xAAu8; 256];
        let start = src.as_ptr() as usize;

        // Protect [64, 128) and [192, 224) as GPU-owned ranges (`cards_own`).
        let skip = [(start + 64, start + 128), (start + 192, start + 224)];

        // Full-buffer write clipped against `skip`: outer ranges copied, GPU-owned untouched.
        let (written_bytes, refused_bytes) =
            write_mapped_clipped(dst.as_mut_ptr(), start, start, start + 256, &skip);
        assert_eq!(written_bytes, 64 + 64 + 32);
        assert_eq!(refused_bytes, 64 + 32);
        assert_eq!(&dst[0..64], &src[0..64]);
        assert!(dst[64..128].iter().all(|&b| b == 0xAA), "cards_own [64,128) must stay untouched");
        assert_eq!(&dst[128..192], &src[128..192]);
        assert!(dst[192..224].iter().all(|&b| b == 0xAA), "cards_own [192,224) must stay untouched");
        assert_eq!(&dst[224..256], &src[224..256]);

        // Wholly covered range writes zero bytes and refuses the whole span.
        let (w2, r2) = write_mapped_clipped(dst.as_mut_ptr(), start, start + 80, start + 112, &skip);
        assert_eq!((w2, r2), (0, 32));
        assert!(dst[64..128].iter().all(|&b| b == 0xAA));

        // Disjoint range writes cleanly without refusals.
        let mut dst2 = vec![0u8; 256];
        let (w3, r3) = write_mapped_clipped(dst2.as_mut_ptr(), start, start + 16, start + 48, &skip);
        assert_eq!((w3, r3), (32, 0));
        assert_eq!(&dst2[16..48], &src[16..48]);
        assert!(dst2[0..16].iter().all(|&b| b == 0));
        assert!(dst2[48..256].iter().all(|&b| b == 0));
    }

    #[test]
    fn fed_mapped_cards_own_dekker_drain_and_disjoint_mirror() {
        // Hold `MAPPED_ACTIVE = 1` as an active lock-free BAR writer, then run
        // the real `cards_own()` updater on another thread. `cards_own()` must
        // publish the odd seqlock (forcing new writers onto the locked path)
        // and block until `MAPPED_ACTIVE` drops back to 0.
        let _warp_guard = crate::warp_test_lock();
        MAPPED_ACTIVE.fetch_add(1, Ordering::SeqCst);
        let active_guard = MappedActiveGuard;
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let done_bg = done.clone();
        let handle = std::thread::spawn(move || {
            cards_own(&[(0x2000, 0x3000)]);
            done_bg.store(true, Ordering::Release);
        });
        let start = std::time::Instant::now();
        while lanes::cards_own_disjoint(0x1000, 0x2000).is_some() {
            assert!(start.elapsed().as_secs() < 5, "cards_own did not publish odd seqlock");
            std::thread::yield_now();
        }
        assert!(!done.load(Ordering::Acquire), "cards_own returned while MAPPED_ACTIVE > 0");
        drop(active_guard);
        handle.join().unwrap();
        assert!(done.load(Ordering::Acquire));
        assert_eq!(lanes::cards_own_disjoint(0x1000, 0x2000), Some(true));
        assert_eq!(lanes::cards_own_disjoint(0x2500, 0x2800), Some(false));
        assert_eq!(lanes::cards_own_disjoint(0x3000, 0x4000), Some(true));
        // Restore empty mirror for sibling tests in the same binary.
        cards_own(&[]);
        assert_eq!(lanes::cards_own_disjoint(0x2500, 0x2800), Some(true));
    }

    #[test]
    fn snapshot_guard_finishes_and_cleans_up_on_unwind() {
        let _warp_guard = crate::warp_test_lock();
        let job = Arc::new(Snapshot::default());
        {
            feed().snapshots.push((0x4000, 0x5000, job.clone()));
        }
        let job_bg = Arc::clone(&job);
        let panicker = std::thread::spawn(move || {
            let _guard = SnapshotGuard(Some(job_bg));
            std::thread::sleep(std::time::Duration::from_millis(5));
            panic!("simulated snapshot copy unwind");
        });
        job.wait();
        assert!(panicker.join().is_err());
        assert!(
            !feed()
                .snapshots
                .iter()
                .any(|(_, _, entry)| Arc::ptr_eq(entry, &job)),
            "SnapshotGuard must remove snapshot entry on unwind"
        );
    }

    /// Until the heap's range is known, a write of the layer's takes the feed's
    /// lock where it meets the title's graphics heap, and nowhere else.
    #[test]
    fn a_write_outside_the_graphics_heap_takes_no_lock_before_the_fill() {
        const NAME: &str = "a_write_outside_the_graphics_heap_takes_no_lock_before_the_fill";
        crate::host::alone_in_process::alone(module_path!(), NAME, &[], || {
            use std::{cell::Cell, rc::Rc};
            const HEAP: usize = 0x10_0000_0000;
            const LEN: usize = 1 << 20;
            let locks = |at: usize, len: usize| {
                let seen = Rc::new(Cell::new(false));
                let set = seen.clone();
                moment::at(moment::Moment::LayerBeforeLock, move || set.set(true));
                layer_wrote(at, len);
                seen.get()
            };
            assert!(!locks(HEAP, 512), "the feed is not on");
            hooked();
            crate::regions::reserved(HEAP, LEN, 0x2000, 0x27, 0x2004, false);
            for (at, len) in [(HEAP - 512, 512), (HEAP + LEN, 512), (HEAP + 512, 0)] {
                assert!(!locks(at, len), "{at:#x}+{len:#x}");
            }
            for (at, len) in [(HEAP - 511, 512), (HEAP, 512), (HEAP + LEN - 1, 512)] {
                assert!(locks(at, len), "{at:#x}+{len:#x}");
            }
        });
    }

    #[test]
    fn a_first_fill_between_range_loads_never_gives_a_lane_a_zero_base() {
        const NAME: &str = "a_first_fill_between_range_loads_never_gives_a_lane_a_zero_base";
        crate::host::alone_in_process::alone(module_path!(), NAME, &[], || {
            const START: u64 = 0x1000_0000;
            moment::at(moment::Moment::RangeEnd, || {
                RANGE[0].store(START, Ordering::Release);
                RANGE[1].store(START + 4096, Ordering::Release);
            });
            assert_eq!(watch_range(), (0, 0), "fall back on a missed publication");
            assert_eq!(watch_range(), (START, START + 4096));
        });
    }

    /// A layer write into the graphics heap during the first fill waits for
    /// the feed lock and announces once the fill publishes the range.
    #[test]
    fn a_layers_write_during_first_fill_waits_for_the_feed_lock_and_announces() {
        const NAME: &str = "a_layers_write_during_first_fill_waits_for_the_feed_lock_and_announces";
        crate::host::alone_in_process::alone(module_path!(), NAME, &[], || {
            use std::sync::mpsc::channel;
            let write_len = lanes::TLS_MAX_COPY + 64;
            let buf = vec![0u8; write_len.max(1 << 16)];
            let heap = buf.as_ptr() as usize;
            let len = buf.len();
            hooked();
            crate::regions::reserved(heap, len, 0x2000, 0x27, 0x2004, false);
            let before = test_dropped_counts();
            let guard = feed();
            let (reached_tx, reached_rx) = channel();
            let (done_tx, done_rx) = channel();
            let writer = std::thread::spawn(move || {
                moment::at(moment::Moment::LayerBeforeLock, move || reached_tx.send(()).unwrap());
                layer_wrote(heap, write_len);
                done_tx.send(()).unwrap();
            });
            reached_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            assert!(
                done_rx.recv_timeout(std::time::Duration::from_millis(50)).is_err(),
                "layer_wrote must wait for the in-progress first fill lock"
            );
            RANGE[0].store(heap as u64, Ordering::Release);
            RANGE[1].store((heap + len) as u64, Ordering::Release);
            drop(guard);
            done_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            writer.join().unwrap();
            let after = test_dropped_counts();
            assert_eq!(after.0 - before.0, 1, "write after fill published range must be announced");
            assert_eq!(after.1 - before.1, write_len as u64);
        });
    }
}
