//! Reads from the game's files, done by threads of ours (docs/PC_SYSTEM.md, "Files").
//!
//! The console had a piece of hardware that read, unpacked and put in place what the engine asked for. Here a few threads do: each takes the next
//! read, has it from Windows, unpacks it into its place and says that it has landed. What is urgent goes first, but not at the cost of everything
//! else ([`Lanes`]).

use std::collections::{BTreeMap, VecDeque};
use std::io::ErrorKind;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use xiaohu_native_formats::bcpack::{self, Tables};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, GetThreadPriority, INFINITE, SetThreadPriority, THREAD_PRIORITY, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL,
    WaitOnAddress, WakeByAddressAll,
};

use super::files::{File, Sectors};
use super::prepared::{Fill, Form, Kept, Prepared};
use super::reads_waits::{self, At};
use super::store::{Key, Store};
use crate::render::{Landing, landed, landing};

/// What was done to a file's bytes, and has to be undone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Packing {
    None,
    /// zlib.
    Stream,
    /// A texture of the format BC1…BC7, by that number, packed the console's own way.
    Blocks(u8),
}

/// Where a read has its bytes from.
#[derive(Clone, Copy)]
pub(super) enum Source {
    /// This file, from this byte on.
    File(&'static File, u64),
    /// Memory of the engine's.
    Memory(usize),
}

/// One read: so many bytes, unpacked to so many, to an address.
#[derive(Clone, Copy)]
pub(super) struct Read {
    pub(super) from: Source,
    pub(super) stored: u32,
    pub(super) packing: Packing,
    pub(super) to: usize,
    pub(super) bytes: u32,
    /// The same as it is once unpacked, if it was prepared in advance ([`super::prepared`]).
    pub(super) kept: Option<Kept>,
}

impl Read {
    /// Which bytes of which file it is, if one read of the drive may have them and others beside them. (Not a texture the console's way: that may be
    /// kept unpacked, and is large by itself.)
    fn piece(&self) -> Option<(&'static File, u64, u64)> {
        if let Some(kept) = &self.kept {
            return Some((kept.file, kept.at, kept.at + u64::from(kept.stored)));
        }
        let Source::File(file, at) = self.from else { return None };
        let fits = !matches!(self.packing, Packing::Blocks(_)) && self.stored > 0 && self.bytes > 0 && self.to != 0 && !file.each_by_itself();
        (fits && !self.through_others()).then(|| (file, at, at + u64::from(self.stored)))
    }

    /// Whether a mod is asked for these bytes ([`super::storage`]): it knows what it has added by the read as the engine asks for it, and adds nothing packed.
    fn through_others(&self) -> bool {
        self.packing == Packing::None && matches!(self.from, Source::File(file, _) if file.others)
    }
}

/// How many reads somebody waits for are still on their way.
#[derive(Default)]
pub(super) struct Left {
    reads: AtomicU32,
    /// How many of them did not work.
    failed: AtomicU32,
}

impl Left {
    pub(super) fn none(&self) -> bool {
        self.reads.load(SeqCst) == 0
    }

    pub(super) fn add(&self, reads: usize) {
        self.reads.fetch_add(reads as u32, SeqCst);
    }

    fn one_less(&self, ok: bool) {
        self.less(1, u32::from(!ok));
    }

    /// So many are done, of which so many did not work.
    fn less(&self, reads: u32, failed: u32) {
        if failed != 0 {
            self.failed.fetch_add(failed, SeqCst);
        }
        if self.reads.fetch_sub(reads, SeqCst) == reads {
            // SAFETY: an address nobody writes through here.
            unsafe { WakeByAddressAll(self.reads.as_ptr().cast()) };
        }
    }

    /// Until there are none.
    pub(super) fn wait(&self) {
        if self.reads.load(SeqCst) == 0 {
            return;
        }
        let _urgent = crate::engine::order::urgent_stream_wait();
        loop {
            let left = self.reads.load(SeqCst);
            if left == 0 {
                return;
            }
            // SAFETY: both hold four bytes; it returns when they differ, or somebody says that they do.
            unsafe { WaitOnAddress(self.reads.as_ptr().cast(), (&raw const left).cast(), 4, INFINITE) };
        }
    }
}

/// A read on its way.
pub(super) struct Underway {
    read: Read,
    landing: Landing,
    left: Arc<Left>,
    since: Instant,
    number: u64,
}

impl Underway {
    /// (The renderer is asked at once where it goes: what a texture is read into is known by its address only until all of it is there. And whether it was
    /// prepared is known before anybody looks which reads lie one behind the other.)
    pub(super) fn new(read: Read, left: Arc<Left>) -> Underway {
        let kept = read.kept.or_else(|| READS.get()?.prepared.get()?.look(&read));
        let read = Read { kept, ..read };
        Underway { landing: landing(read.to, read.bytes as usize), read, left, since: Instant::now(), number: 0 }
    }

    /// What it takes of the threads' time, more or less.
    fn cost(&self) -> u64 {
        (16 << 10) + u64::from(self.read.stored.max(self.read.bytes))
    }
}

/// How urgent a read is: what plays next, what the player is about to see, the rest.
pub(super) const URGENT: usize = 0;
pub(super) const SOON: usize = 1;
pub(super) const SOMETIME: usize = 2;

/// The reads nobody has begun yet, by how urgent they are. Each kind pays for what it takes, the more urgent ones less, and the one that has paid
/// least is next.
#[derive(Default)]
struct Lanes {
    waiting: [VecDeque<Underway>; 3],
    paid: [u64; 3],
}

impl Lanes {
    const PRICE: [u64; 3] = [1, 4, 16];
    /// Unpacking is done by one thread for all of them, so they are not too many.
    const TOGETHER: u64 = 256 << 10;
    /// Smaller packed batch when `XIAOHU_NATIVE_READS_BURST=1`, so woken helpers unpack bursts in parallel.
    const TOGETHER_BURST: u64 = 128 << 10;

    fn add(&mut self, lane: usize, reads: impl Iterator<Item = Underway>) {
        // (One that had nothing to do cannot save up for later.)
        if self.waiting[lane].is_empty()
            && let Some(least) = (0..3).filter(|&other| !self.waiting[other].is_empty()).map(|other| self.paid[other]).min()
        {
            self.paid[lane] = self.paid[lane].max(least);
        }
        self.waiting[lane].extend(reads);
    }

    #[cfg(test)]
    fn next(&mut self) -> Option<Underway> {
        self.take().map(|(_, next)| next)
    }

    /// The next one for a helper and how urgent it is, if so many wait that it is wanted. (Urgent ones too: the engine marks nearly all of its reads
    /// so. While they were left out, no helper did a read in any of 38 play logs, with up to 1979 waiting and the longest wait 5.8 s.)
    fn next_for_help(&mut self, from: usize) -> Option<(usize, Underway)> {
        (self.waiting() >= from).then(|| self.take()).flatten()
    }

    fn waiting(&self) -> usize {
        self.waiting.iter().map(VecDeque::len).sum()
    }

    /// How long the one has waited that waits the longest. (The first of each line has waited longer than those behind it.)
    fn longest(&self) -> Duration {
        self.waiting.iter().filter_map(VecDeque::front).map(|one| one.since.elapsed()).max().unwrap_or_default()
    }

    /// Those that go with `first`, whose turn it is: the next ones in its line for as long as they lie right behind each other in its file.
    ///
    /// The engine asks for most things in pieces of 64 KB unpacked, one behind the other. A drive that is behind gives so many answers a second,
    /// and hardly fewer if each has more: a player's gave 4,000 reads of 35 KB and no more, however many stood in line. On a fast one 8 threads got
    /// 412 MB/s piece by piece, and 580 with three in each read.
    #[cfg(test)]
    fn behind(&mut self, lane: usize, first: &Read) -> Vec<Underway> {
        self.behind_up_to(lane, first, Self::TOGETHER)
    }

    fn behind_up_to(&mut self, lane: usize, first: &Read, packed_most: u64) -> Vec<Underway> {
        /// (What was prepared needs no unpacking.)
        const PREPARED: u64 = 1 << 20;
        /// What lies between two of them is read, too.
        const GAP: u64 = 4 << 10;
        let mut all = Vec::new();
        let Some((file, from, mut end)) = first.piece() else { return all };
        let most = if first.kept.is_some_and(|kept| kept.form == Form::Raw) { PREPARED } else { packed_most };
        while let Some((_, _, its_end)) = self.waiting[lane].front().and_then(|next| next.read.piece()).filter(|&(other, at, its_end)| {
            std::ptr::eq(file, other) && (end..=end + GAP).contains(&at) && its_end - from <= most
        }) {
            let Some(next) = self.waiting[lane].pop_front() else { break };
            self.paid[lane] += next.cost() * Self::PRICE[lane];
            end = its_end;
            all.push(next);
        }
        all
    }

    fn take(&mut self) -> Option<(usize, Underway)> {
        let lane = (0..3).filter(|&lane| !self.waiting[lane].is_empty()).min_by_key(|&lane| self.paid[lane])?;
        let next = self.waiting[lane].pop_front()?;
        self.paid[lane] += next.cost() * Self::PRICE[lane];
        Some((lane, next))
    }
}

/// The bytes something is being read into, for whoever wants to give that memory to somebody else.
#[derive(Default)]
struct Places {
    /// By where they begin (and by the read's number: there may be two), up to [`Places::SHORT`] bytes of them.
    short: BTreeMap<(usize, u64), usize>,
    long: Vec<(usize, u64, usize)>,
}

impl Places {
    const SHORT: usize = 1 << 20;

    fn add(&mut self, at: usize, number: u64, bytes: usize) {
        if bytes <= Self::SHORT {
            self.short.insert((at, number), bytes);
        } else {
            self.long.push((at, number, bytes));
        }
    }

    fn remove(&mut self, at: usize, number: u64) {
        if self.short.remove(&(at, number)).is_none() {
            self.long.retain(|&(_, other, _)| other != number);
        }
    }

    fn any_in(&self, at: usize, bytes: usize) -> bool {
        let end = at.saturating_add(bytes);
        let meets = |from: usize, bytes: usize| from < end && from.saturating_add(bytes) > at;
        let first = at.saturating_sub(Self::SHORT);
        self.short.range((first, 0)..(end, 0)).any(|(&(from, _), &bytes)| meets(from, bytes)) || self.long.iter().any(|&(from, _, bytes)| meets(from, bytes))
    }
}

/// What has been done since the last time somebody asked.
#[derive(Default)]
struct Counts {
    reads: AtomicU64,
    stored: AtomicU64,
    bytes: AtomicU64,
    kept: AtomicU64,
    /// By the helpers.
    helped: AtomicU64,
    /// With the same read of the drive as the one before.
    together: AtomicU64,
    reading: AtomicU64,
    unpacking: AtomicU64,
    /// The longest a read has waited for its turn, in microseconds.
    waited: AtomicU64,
    /// That waited for [`LATE`] or longer.
    late: AtomicU64,
    failed: AtomicU64,
    /// End-to-end asked-to-there latency (microseconds), recorded only when [`ahead_measure`] is on.
    asked_reads: AtomicU64,
    asked_us: AtomicU64,
    asked_most_us: AtomicU64,
    asked_kept_reads: AtomicU64,
    asked_kept_us: AtomicU64,
    asked_unpacked_reads: AtomicU64,
    asked_unpacked_us: AtomicU64,
}

/// `XIAOHU_NATIVE_PC_AHEAD_MEASURE=1` (off by default): log asked-to-there read and texture latency, prepared pool bytes, and textures not at full size.
pub(super) fn ahead_measure() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_AHEAD_MEASURE");
        if on {
            tracing::info!("files: asked-to-there times, prepared pool bytes, and texture fullness are logged (XIAOHU_NATIVE_PC_AHEAD_MEASURE=1)");
        }
        on
    })
}

/// A read that waited for so long is not one of many that can wait.
const LATE: Duration = Duration::from_millis(500);
/// Earlier helper promotion on `<= 4` usable threads when `XIAOHU_NATIVE_READS_NO_STARVE=1` (off by default).
const LATE_FEW: Duration = Duration::from_millis(50);

fn no_starve_for(asked: bool, usable: usize) -> bool {
    asked && usable <= 4
}

fn no_starve() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = xiaohu_native_core::switch::on("XIAOHU_NATIVE_READS_NO_STARVE") || xiaohu_native_core::few::eight_as_four();
        if !asked {
            return false;
        }
        let usable = xiaohu_native_core::processors::usable();
        let on = no_starve_for(asked, usable) || xiaohu_native_core::few::six_as_four();
        if on {
            tracing::info!("files: anti-starvation helper priority active on {usable} threads (XIAOHU_NATIVE_READS_NO_STARVE=1)");
        }
        on
    })
}

/// `XIAOHU_NATIVE_READS_BATCH=1` (off until it is measured): what one read of the drive had for several is copied once less where it was read past Windows' memory for files,
/// and all of them are told of at once: one lock the engine's threads may wait for, not one for each.
fn batches() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_READS_BATCH");
        if on {
            tracing::info!("files: reads that lie one behind the other are told of together (XIAOHU_NATIVE_READS_BATCH=1)");
        }
        on
    })
}

/// How a read is unpacked: the helpers' stand behind the game's threads. (What plays next does not, whoever does it. Neither does what is late: on
/// a processor that is busy with the game on all its threads the helpers came to nothing, and what they had begun came last of all. A player's log,
/// 6 threads: 39 MiB a second for each of ours, for 200 to 800 elsewhere, up to 2,700 reads waiting and the longest 1 to 3 s all the time; the
/// road and what stands beside it were missing.)
fn unpacked_at_with(helps: bool, lane: usize, waited: Duration, no_starve: bool) -> THREAD_PRIORITY {
    let limit = if no_starve { LATE_FEW } else { LATE };
    if helps && lane != URGENT && waited < limit { THREAD_PRIORITY_BELOW_NORMAL } else { THREAD_PRIORITY_NORMAL }
}

/// With [`crate::engine::parts::STREAM_YIELD`] active during recording, reads yield to the inter-frame gap
/// while the queue is below [`YIELD_MAX_WAITING`] and the oldest read is younger than [`YIELD_MAX_AGE`].
const YIELD_MAX_WAITING: usize = 96;
const YIELD_MAX_AGE: Duration = Duration::from_millis(20);

fn should_yield_read(yielding: bool, waiting: usize, longest: Duration) -> bool {
    yielding && waiting < YIELD_MAX_WAITING && longest < YIELD_MAX_AGE
}

/// Whether a reading worker keeps its slow-core wish under hybrid placement: clears to all cores
/// during initial loading (`!world`), for urgent synchronous reads (`URGENT`), or once reads back up (`waited >= LATE`).
fn reads_use_slow(world: bool, lane: usize, waited: Duration) -> bool {
    world && lane != URGENT && waited < LATE
}

/// When a read runs during active recording with [`crate::engine::parts::STREAM_YIELD`] (e.g. backlog or age escape),
/// its CPU-bound decompression runs below normal unless the read is already late; locks are always taken at [`READS_AT`].
fn unpacked_at_yielding(base: THREAD_PRIORITY, yielding: bool, waited: Duration, limit: Duration) -> THREAD_PRIORITY {
    if yielding && waited < limit { THREAD_PRIORITY_BELOW_NORMAL } else { base }
}

#[cfg(test)]
fn unpacked_at(helps: bool, lane: usize, waited: Duration) -> THREAD_PRIORITY {
    unpacked_at_with(helps, lane, waited, false)
}

/// `XIAOHU_NATIVE_READS_BURST=1` (off until measured): wake helpers once more reads wait than primary threads can hold,
/// cap 1-thread packed coalescing to 128 KiB stored (~3-4 pieces), and wake only as many threads as needed.
fn burst_reads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_READS_BURST");
        if on {
            tracing::info!("files: burst helper wakes and 128 KiB packed batches active (XIAOHU_NATIVE_READS_BURST=1)");
        }
        on
    })
}

/// The threads and what they have to do.
struct Reads {
    lanes: Mutex<Lanes>,
    more: Condvar,
    /// Tells the helpers that at least `help_from` reads wait.
    help: Condvar,
    help_from: usize,
    /// When more wait than this, all the threads have something to do.
    enough: usize,
    /// Stored-byte cap for coalesced packed batches ([`Lanes::TOGETHER`] or [`Lanes::TOGETHER_BURST`]).
    packed_together: u64,
    /// Whether `XIAOHU_NATIVE_READS_BURST=1` is active for this pool.
    burst: bool,
    places: Mutex<Places>,
    numbers: AtomicU64,
    store: Option<Store>,
    /// Nothing without its switch ([`uses_prepared`]).
    prepared: OnceLock<Prepared>,
    tables: Option<Tables>,
    /// [`batches`].
    batches: bool,
    counts: Counts,
}

static READS: OnceLock<Reads> = OnceLock::new();

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a thread keeps for its reads.
#[derive(Default)]
struct Room {
    packed: Vec<u8>,
    other: Vec<u8>,
    /// What one read of the drive had for several.
    together: Vec<u8>,
    /// The same where [`batches`] is on.
    sectors: Sectors,
    unpacker: Option<xiaohu_native_deflate::Decompressor>,
    /// How high its thread stands while it unpacks; `None`: it is not one of ours, and stays as it is.
    unpacks_at: Option<THREAD_PRIORITY>,
    /// Where this worker thread stands right now (`None` when it is not one of ours).
    now_at: Option<THREAD_PRIORITY>,
    #[cfg(test)]
    transitions: usize,
    /// What the next one had of the time one read of the drive took for several.
    drive: Duration,
    /// The last one did not have to be unpacked: the store had it.
    was_kept: bool,
    /// Whose bytes it has in hand ([`super::unpack_cost`]).
    whose: usize,
}

/// How high our threads stand but while they unpack. Where the processor is full the game's threads have all of it that they want (on few threads
/// they are above normal, `threads.rs`), and one that waited for the drive does not get back to work: a read took 1 to 1.7 ms instead of 0.1 in a
/// player's log. So ours stand beside them for reading, which is mostly waiting, and for what others wait for. Unpacking is work, and is done
/// behind them, the helpers' behind everybody's unless the read is urgent.
const READS_AT: THREAD_PRIORITY = THREAD_PRIORITY_ABOVE_NORMAL;

/// Whether it stands there now.
fn stand(at: THREAD_PRIORITY) -> bool {
    // SAFETY: this thread's own priority.
    unsafe { SetThreadPriority(GetCurrentThread(), at) != 0 }
}

/// Does what is done under a lock that threads wait for which read, or which ask for reads. Whoever holds one does not stand behind the game's: where the processor is full he
/// would be put aside with it in his hand, and they would wait until his turn comes again.
pub(super) fn ahead<T>(does: impl FnOnce() -> T) -> T {
    /// (Also where it fails in a way nobody thought of.)
    struct Back(THREAD_PRIORITY);
    impl Drop for Back {
        fn drop(&mut self) {
            stand(self.0);
        }
    }
    // SAFETY: this thread's own priority.
    let before = unsafe { GetThreadPriority(GetCurrentThread()) };
    // (Made only where it was raised: one that is made and thrown away sets the priority, too.)
    let _back = (before < READS_AT && stand(READS_AT)).then(|| Back(before));
    does()
}

/// [`unpacked_at_with`] where what brings textures stands beside the engine's workers ([`xiaohu_native_core::few::eight_as_four`]): what has waited is unpacked there, not
/// under them, or it would wait on while it is unpacked. Not by the helpers: many reads would take the processor from the frame.
fn beside_the_workers(helps: bool, waited: Duration, else_at: THREAD_PRIORITY) -> THREAD_PRIORITY {
    if helps || waited < LATE_FEW { else_at } else { READS_AT }
}

impl Room {
    fn for_worker() -> Room {
        Room { unpacks_at: Some(THREAD_PRIORITY_NORMAL), now_at: Some(READS_AT), ..Room::default() }
    }

    /// Moves this worker thread to `target`, skipping the OS call when it is already there (or on a non-worker thread).
    fn stand_at(&mut self, target: THREAD_PRIORITY) {
        if let Some(now) = &mut self.now_at
            && *now != target
            && stand(target)
        {
            *now = target;
            #[cfg(test)]
            {
                self.transitions += 1;
            }
        }
    }

    /// What only one read in many has needed goes again.
    fn tidy(&mut self) {
        const KEPT: usize = 16 << 20;
        for buffer in [&mut self.packed, &mut self.other] {
            if buffer.capacity() > KEPT {
                *buffer = Vec::new();
            }
        }
    }
}

#[cfg(test)]
#[path = "reads_batch_tests.rs"]
mod batch_tests;

/// What is wrong with a read.
enum Wrong {
    /// Its bytes are not to be had.
    Gone(String),
    /// They make no sense.
    Damaged(String),
}

impl<T: Into<String>> From<T> for Wrong {
    fn from(why: T) -> Wrong {
        Wrong::Damaged(why.into())
    }
}

/// The first so many bytes of a buffer, which grows for them.
fn part(buffer: &mut Vec<u8>, bytes: usize) -> &mut [u8] {
    if buffer.len() < bytes {
        buffer.resize(bytes, 0);
    }
    &mut buffer[..bytes]
}

impl Reads {
    /// With `threads` threads and [`helpers`].
    fn new(threads: usize, store: Option<Store>) -> Reads {
        Self::with_burst(threads, store, burst_reads())
    }

    fn with_burst(threads: usize, store: Option<Store>, burst: bool) -> Reads {
        let tables = Tables::builtin().inspect_err(|why| tracing::error!("files: no packed texture can be read: {why:?}")).ok();
        let help_from = if burst {
            threads
        } else if no_starve() {
            threads * 2
        } else {
            threads * 4
        };
        Reads {
            lanes: Mutex::default(),
            more: Condvar::new(),
            help: Condvar::new(),
            help_from,
            enough: threads,
            packed_together: if burst { Lanes::TOGETHER_BURST } else { Lanes::TOGETHER },
            burst,
            places: Mutex::default(),
            numbers: AtomicU64::new(1),
            store,
            prepared: OnceLock::new(),
            tables,
            batches: batches(),
            counts: Counts::default(),
        }
    }

    /// (Both locks are taken here alone, so that somebody can count who waits for them: [`reads_waits`].)
    fn places(&self) -> MutexGuard<'_, Places> {
        reads_waits::lock(At::Places, &self.places)
    }

    fn lanes(&self) -> MutexGuard<'_, Lanes> {
        reads_waits::lock(At::Lanes, &self.lanes)
    }

    /// Begins with these, when their turn comes.
    fn start(&self, lane: usize, mut reads: Vec<Underway>) {
        let first = self.numbers.fetch_add(reads.len() as u64, Relaxed);
        {
            let mut places = self.places();
            for (underway, number) in reads.iter_mut().zip(first..) {
                underway.number = number;
                if matches!(underway.landing, Landing::There) {
                    places.add(underway.read.to, number, underway.read.bytes as usize);
                }
            }
        }
        let n = reads.len();
        let waiting = {
            let mut lanes = self.lanes();
            lanes.add(lane, reads.into_iter());
            lanes.waiting()
        };
        if waiting >= YIELD_MAX_WAITING && crate::engine::order::stream_yield_active() {
            crate::engine::order::wake_stream_yield();
        }
        if self.burst && n < self.enough {
            for _ in 0..n {
                self.more.notify_one();
            }
        } else if n == 1 {
            self.more.notify_one();
        } else {
            self.more.notify_all();
        }
        if waiting >= self.help_from {
            if self.burst {
                let need = waiting - self.help_from + 1;
                if need < helpers(self.enough) {
                    for _ in 0..need {
                        self.help.notify_one();
                    }
                } else {
                    self.help.notify_all();
                }
            } else {
                self.help.notify_all();
            }
        }
    }

    /// What each thread does. `helps`: only when many reads wait.
    fn work(&self, helps: bool) {
        stand(READS_AT);
        let hybrid = super::cores::hybrid_on();
        let mut on_slow = hybrid;
        let mut room = Room::for_worker();
        loop {
            let (lane, next, behind) = {
                let mut lanes = self.lanes();
                let mut yielded = false;
                let (lane, next) = loop {
                    let has_work = if helps { lanes.waiting() >= self.help_from } else { lanes.waiting() > 0 };
                    if has_work && !yielded && should_yield_read(crate::engine::order::stream_yield_active(), lanes.waiting(), lanes.longest()) {
                        drop(lanes);
                        crate::engine::order::wait_for_gap_counted(crate::engine::order::YieldKind::Reads);
                        yielded = true;
                        lanes = self.lanes();
                        continue;
                    }
                    let next = if helps { lanes.next_for_help(self.help_from) } else { lanes.take() };
                    if let Some(next) = next {
                        break next;
                    }
                    let wakes = if helps { &self.help } else { &self.more };
                    lanes = wakes.wait(lanes).unwrap_or_else(|e| e.into_inner());
                };
                let packed_most = if crate::engine::order::stream_yield_active() {
                    self.packed_together.min(Lanes::TOGETHER_BURST)
                } else {
                    self.packed_together
                };
                let behind = if lanes.waiting() > self.enough { lanes.behind_up_to(lane, &next.read, packed_most) } else { Vec::new() };
                (lane, next, behind)
            };
            let waited = next.since.elapsed();
            if hybrid {
                let want_slow = reads_use_slow(crate::render::frames::world_drawn(), lane, waited);
                if want_slow != on_slow {
                    on_slow = want_slow;
                    if on_slow {
                        super::cores::background();
                    } else {
                        super::cores::clear_preference();
                    }
                }
            }
            self.counts.waited.fetch_max(waited.as_micros() as u64, Relaxed);
            self.counts.late.fetch_add(if waited < LATE { 0 } else { 1 + behind.len() as u64 }, Relaxed);
            self.counts.helped.fetch_add(if helps { 1 + behind.len() as u64 } else { 0 }, Relaxed);
            let ns = no_starve();
            let yielding = crate::engine::order::stream_yield_active() && lane != URGENT;
            let at = unpacked_at_yielding(unpacked_at_with(helps, lane, waited, ns), yielding, waited, LATE_FEW);
            if yielding && at == THREAD_PRIORITY_BELOW_NORMAL {
                crate::engine::order::note_unpack_low();
            }
            room.unpacks_at = Some(if xiaohu_native_core::few::eight_as_four() { beside_the_workers(helps, waited, at) } else { at });
            if behind.is_empty() {
                self.finish(next, None, &mut room);
            } else {
                self.finish_all(next, behind, &mut room);
            }
        }
    }

    /// Does reads that lie one behind the other ([`Lanes::behind`]), with one read of the drive.
    fn finish_all(&self, first: Underway, behind: Vec<Underway>, room: &mut Room) {
        let ends = behind.last().and_then(|last| last.read.piece());
        let (Some((file, from, _)), Some((_, _, end))) = (first.read.piece(), ends) else {
            return std::iter::once(first).chain(behind).for_each(|one| self.finish(one, None, room));
        };
        // (Where all of them are in memory nothing is read for them.)
        if super::hot_rpf::is_on() && first.read.kept.is_none() && std::iter::once(&first).chain(&behind).all(|one| super::hot_rpf::has(&one.read)) {
            return std::iter::once(first).chain(behind).for_each(|one| self.finish(one, None, room));
        }
        // (What was prepared can be had from the game's own file, too: nobody waits for it.)
        let kept = first.read.kept.is_some();
        if first.read.kept.as_ref().is_some_and(|kept| self.prepared.get().is_some_and(|p| p.is_off_for(kept))) {
            return std::iter::once(first).chain(behind).for_each(|one| self.finish(one, None, room));
        }
        room.stand_at(READS_AT);
        let (mut together, mut sectors) = (std::mem::take(&mut room.together), std::mem::take(&mut room.sectors));
        let len = (end - from) as usize;
        let began = Instant::now();
        let bytes: Option<&[u8]> = if kept && self.batches {
            sectors.read_once(file, from, len).ok()
        } else {
            let bytes = part(&mut together, len);
            let read = if kept { file.read_once(from, bytes) } else { file.read(from, bytes) }.is_ok();
            if read { Some(&*bytes) } else { None }
        };
        let took = began.elapsed();
        self.counts.reading.fetch_add(took.as_micros() as u64, Relaxed);
        self.counts.together.fetch_add(behind.len() as u64, Relaxed);
        let mut done = Vec::with_capacity(1 + behind.len());
        for one in std::iter::once(first).chain(behind) {
            // (If it could not be read, each is by itself: perhaps some can.)
            let had = bytes.and_then(|bytes| one.read.piece().map(|(_, at, end)| &bytes[(at - from) as usize..(end - from) as usize]));
            room.drive = had.map_or(Duration::ZERO, |had| took.mul_f64(had.len() as f64 / len.max(1) as f64));
            let ok = self.run_one(&one, had, room);
            done.push((one, ok));
        }
        room.stand_at(READS_AT);
        (room.together, room.sectors) = (together, sectors);
        if self.batches {
            return self.complete_all(done);
        }
        for (one, ok) in done {
            self.complete(one, ok);
        }
    }

    /// Does a read, and says so. `had`: its bytes as they are stored, if somebody has read them already.
    fn finish(&self, underway: Underway, had: Option<&[u8]>, room: &mut Room) {
        let ok = self.run_one(&underway, had, room);
        room.stand_at(READS_AT);
        self.complete(underway, ok);
    }

    /// Runs `do_it` for one read without touching shared completion locks; restores worker priority state on panic.
    fn run_one(&self, underway: &Underway, had: Option<&[u8]>, room: &mut Room) -> bool {
        // (Somebody waits for each of them without an end. One that fails in a way nobody thought of counts as one that did not work, and its thread
        // goes on.)
        !matches!(underway.landing, Landing::Across) && {
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.do_it(&underway.read, had, room)));
            done.unwrap_or_else(|_| {
                // (Where its thread stands now, not where it stood before: it may have failed while it unpacked.)
                *room = Room { unpacks_at: room.unpacks_at, now_at: room.now_at, ..Room::default() };
                room.stand_at(READS_AT);
                false
            })
        }
    }

    /// How long it was from the moment a read was asked for until its bytes were in their place ([`ahead_measure`]).
    fn took(&self, read: &Read, since: Instant) {
        if !ahead_measure() {
            return;
        }
        let took = since.elapsed().as_micros() as u64;
        self.counts.asked_reads.fetch_add(1, Relaxed);
        self.counts.asked_us.fetch_add(took, Relaxed);
        self.counts.asked_most_us.fetch_max(took, Relaxed);
        if read.kept.is_some() {
            self.counts.asked_kept_reads.fetch_add(1, Relaxed);
            self.counts.asked_kept_us.fetch_add(took, Relaxed);
        } else if read.packing != Packing::None {
            self.counts.asked_unpacked_reads.fetch_add(1, Relaxed);
            self.counts.asked_unpacked_us.fetch_add(took, Relaxed);
        }
    }

    /// Marks one read finished at [`READS_AT`], so locks shared with engine threads are never held at `BELOW_NORMAL`.
    fn complete(&self, underway: Underway, ok: bool) {
        let Underway { read, landing, left, since, number } = underway;
        let there = matches!(landing, Landing::There);
        self.counts.reads.fetch_add(1, Relaxed);
        if !ok {
            self.counts.failed.fetch_add(1, Relaxed);
        }
        landed(landing, read.bytes as usize, ok);
        if there {
            self.places().remove(read.to, number);
        }
        left.one_less(ok);
        self.took(&read, since);
    }

    /// [`Self::complete`] for all that one read of the drive was for: none of them is being read into any more before anybody hears of one.
    fn complete_all(&self, done: Vec<(Underway, bool)>) {
        self.counts.reads.fetch_add(done.len() as u64, Relaxed);
        self.counts.failed.fetch_add(done.iter().filter(|(_, ok)| !*ok).count() as u64, Relaxed);
        if done.iter().any(|(one, _)| matches!(one.landing, Landing::There)) {
            let mut places = self.places();
            for (one, _) in done.iter().filter(|(one, _)| matches!(one.landing, Landing::There)) {
                places.remove(one.read.to, one.number);
            }
        }
        // (Those one behind the other that the same one waits for. They come in the order they were read in.)
        let mut last: Option<(Arc<Left>, u32, u32)> = None;
        for (Underway { read, landing, left, since, .. }, ok) in done {
            landed(landing, read.bytes as usize, ok);
            self.took(&read, since);
            let failed = u32::from(!ok);
            last = Some(match last.take() {
                Some((same, reads, bad)) if Arc::ptr_eq(&same, &left) => (same, reads + 1, bad + failed),
                other => {
                    if let Some((other, reads, bad)) = other {
                        other.less(reads, bad);
                    }
                    (left, 1, failed)
                }
            });
        }
        if let Some((left, reads, bad)) = last {
            left.less(reads, bad);
        }
    }

    /// Whether the bytes are in their place. If not, there are noughts.
    fn do_it(&self, read: &Read, had: Option<&[u8]>, room: &mut Room) -> bool {
        let drive = std::mem::take(&mut room.drive);
        if read.bytes == 0 {
            return true;
        }
        if read.to == 0 {
            said(read, "there is no place for it");
            return false;
        }
        // SAFETY: the place is the engine's for this read, or the renderer's, which has as many bytes; nobody else touches it until it has landed.
        let out = unsafe { std::slice::from_raw_parts_mut(read.to as *mut u8, read.bytes as usize) };
        // (What was prepared goes first. If that is not what it was, all goes on as if there were nothing.)
        let had = match &read.kept {
            Some(kept) => {
                // (Also where its bytes are there: the one before it may have been damaged and unpacked, and this one may take locks others wait for.)
                room.stand_at(READS_AT);
                if self.from_prepared(kept, had, drive, out, room) {
                    return true;
                }
                None
            }
            None => had,
        };
        if super::hot_rpf::is_on() {
            room.stand_at(READS_AT);
            if let Some(n) = super::hot_rpf::get(read, out) {
                self.counts.kept.fetch_add(1, Relaxed);
                self.counts.stored.fetch_add(u64::from(read.stored), Relaxed);
                self.counts.bytes.fetch_add(n as u64, Relaxed);
                // (What stays in memory is asked for most. If the drive had no time for it before, it is laid in now, or the next start has to unpack it again.)
                if let Some(prepared) = self.prepared.get()
                    && prepared.lays_in()
                {
                    prepared.keep(read, &out[..n], None);
                }
                super::archives::was_read(read, &out[..n]);
                return true;
            }
        }
        room.whose = super::unpack_cost::whose(read);
        let began = Instant::now();
        let (mut why, mut damaged) = (String::new(), true);
        // (Damaged bytes are read once more.)
        for from in [had.map(|had| Source::Memory(had.as_ptr() as usize)).unwrap_or(read.from), read.from] {
            let done = self.unpacked(&Read { from, ..*read }, out, room);
            room.tidy();
            match done {
                Ok(n) => {
                    out[n..].fill(0);
                    self.counts.stored.fetch_add(u64::from(read.stored), Relaxed);
                    self.counts.bytes.fetch_add(n as u64, Relaxed);
                    if super::hot_rpf::is_on() {
                        // (This thread stays where it unpacks: a large copy is work, too. It stands higher only while it has a lock.)
                        super::hot_rpf::put(read, &out[..n]);
                    }
                    if let Some(prepared) = self.prepared.get() {
                        // (The other threads wait for that lock. Whoever holds it is not to stand behind the game's.)
                        if prepared.lays_in() {
                            room.stand_at(READS_AT);
                        }
                        prepared.keep(read, &out[..n], (!room.was_kept).then(|| began.elapsed() + drive));
                    }
                    if read.packing == Packing::None && super::archives::is_on() {
                        room.stand_at(READS_AT);
                    }
                    super::archives::was_read(read, &out[..n]);
                    return true;
                }
                Err(Wrong::Damaged(wrong)) => why = wrong,
                Err(Wrong::Gone(wrong)) => {
                    (why, damaged) = (wrong, false);
                    break;
                }
            }
        }
        if let (true, Source::File(file, at)) = (damaged, read.from) {
            match self.from_drive(read, out, room) {
                Some(Ok(n)) => {
                    room.tidy();
                    out[n..].fill(0);
                    self.counts.stored.fetch_add(u64::from(read.stored), Relaxed);
                    self.counts.bytes.fetch_add(n as u64, Relaxed);
                    static SAID: AtomicU64 = AtomicU64::new(0);
                    if SAID.fetch_add(1, Relaxed) < 32 {
                        room.stand_at(READS_AT);
                        tracing::warn!(
                            "files: {} bytes of {} at {at:#x} are damaged in the PC's memory ({why}); on the drive they are as they should be, and were taken from there",
                            read.stored,
                            file.name
                        );
                    }
                    return true;
                }
                Some(Err(Wrong::Damaged(_))) => why += "; the same from the drive itself",
                Some(Err(Wrong::Gone(wrong))) => why = format!("{why}; from the drive itself: {wrong}"),
                None => {}
            }
            room.stand_at(READS_AT);
            tell_of(&file.name);
        }
        room.stand_at(READS_AT);
        said(read, &why);
        out.fill(0);
        false
    }

    /// Fills `out` with what was prepared, and noughts behind it. `false`: it cannot be read, or is not what was laid in. `had`: as in [`Self::do_it`],
    /// and `drive` what this one had of the time that took.
    fn from_prepared(&self, kept: &Kept, had: Option<&[u8]>, drive: Duration, out: &mut [u8], room: &mut Room) -> bool {
        // (Hundreds may wait that were told of it before the drive was given up. Not each of them has to find that out.)
        if self.prepared.get().is_some_and(|p| p.is_off_for(kept)) {
            return false;
        }
        if kept.form == Form::Packed {
            return self.from_packed(kept, had, drive, out, room);
        }
        let began = Instant::now();
        let n = kept.bytes as usize;
        let Some((there, behind)) = out.split_at_mut_checked(n) else { return false };
        let read = match had.and_then(|had| had.get(..n)) {
            Some(had) => {
                there.copy_from_slice(had);
                true
            }
            None => kept.file.read_once(kept.at, there).is_ok(),
        };
        let reading = began.elapsed();
        let right = read && kept.is(there);
        if let Some(prepared) = self.prepared.get() {
            if right { prepared.was_there(kept, began.elapsed() + drive) } else { prepared.was_wrong(kept, read) }
        }
        if right {
            behind.fill(0);
            self.counts.reading.fetch_add(reading.as_micros() as u64, Relaxed);
            self.counts.kept.fetch_add(1, Relaxed);
            self.counts.stored.fetch_add(n as u64, Relaxed);
            self.counts.bytes.fetch_add(n as u64, Relaxed);
        }
        right
    }

    /// The same of a piece that lies there packed ([`super::packed`]). It is unpacked where the game's own streams are, and stands there in the time it took.
    fn from_packed(&self, kept: &Kept, had: Option<&[u8]>, drive: Duration, out: &mut [u8], room: &mut Room) -> bool {
        let began = Instant::now();
        let mut own = std::mem::take(&mut room.packed);
        let (read, stored) = match had.and_then(|had| had.get(..kept.stored as usize)) {
            Some(had) => (true, had),
            None => {
                let there = part(&mut own, kept.stored as usize);
                (kept.file.read_once(kept.at, there).is_ok(), &*there)
            }
        };
        let reading = began.elapsed();
        let mut n = None;
        if read {
            if let Some(at) = room.unpacks_at {
                room.stand_at(at);
            }
            let began = Instant::now();
            n = kept.unpack(stored, out);
            self.counts.unpacking.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        }
        let took = began.elapsed() + drive;
        room.packed = own;
        room.tidy();
        if n.is_none() {
            // (That is written down under a lock the others wait for: whoever has it is not to stand behind the game's.)
            room.stand_at(READS_AT);
        }
        if let Some(prepared) = self.prepared.get() {
            if n.is_some() { prepared.was_there(kept, took) } else { prepared.was_wrong(kept, read) }
        }
        let Some(n) = n else { return false };
        out[n..].fill(0);
        self.counts.reading.fetch_add(reading.as_micros() as u64, Relaxed);
        self.counts.kept.fetch_add(1, Relaxed);
        self.counts.stored.fetch_add(u64::from(kept.stored), Relaxed);
        self.counts.bytes.fetch_add(n as u64, Relaxed);
        true
    }

    /// The same with the bytes the drive has, past Windows' copy in memory, which may be what is damaged. `None`: a mod changes what is read, and does
    /// not know of such a read.
    fn from_drive(&self, read: &Read, out: &mut [u8], room: &mut Room) -> Option<Result<usize, Wrong>> {
        let Source::File(file, at) = read.from else { return None };
        if file.each_by_itself() || read.through_others() {
            return None;
        }
        room.stand_at(READS_AT);
        Some(match file.from_drive(at, read.stored as usize) {
            Ok(bytes) => self.unpacked(&Read { from: Source::Memory(bytes.as_ptr() as usize), ..*read }, out, room),
            Err(why) => Err(Wrong::Gone(why.to_string())),
        })
    }

    /// Fills `out` from its beginning on, and says how far.
    fn unpacked(&self, read: &Read, out: &mut [u8], room: &mut Room) -> Result<usize, Wrong> {
        let stored = read.stored as usize;
        room.was_kept = false;
        if read.packing == Packing::None {
            let out = out.get_mut(..stored).ok_or("it is longer than its place")?;
            if matches!(read.from, Source::File(..)) {
                room.stand_at(READS_AT);
            }
            self.have(read, out)?;
            return Ok(stored);
        }
        if matches!(read.from, Source::File(..)) {
            room.stand_at(READS_AT);
        }
        let key = match (read.packing, read.from, &self.store) {
            // (Who has written a jump over Windows' reads is seen by the second question alone.)
            (Packing::Blocks(format), Source::File(file, at), Some(store)) if !file.each_by_itself() && !super::file_reads::came_with_mods() => {
                let key = Key::new(file, at, read.stored, read.bytes, format);
                let began = Instant::now();
                let n = store.get(&key, &file.name, out, &mut room.other);
                self.counts.reading.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
                if let Some(n) = n {
                    self.counts.kept.fetch_add(1, Relaxed);
                    room.was_kept = true;
                    return Ok(n);
                }
                Some((store, key, file))
            }
            _ => None,
        };
        if let Source::File(..) = read.from {
            let packed = part(&mut room.packed, stored);
            self.have(read, packed)?;
        }
        if let Some(at) = room.unpacks_at {
            room.stand_at(at);
        }
        let packed = match read.from {
            // SAFETY: the engine's memory, which has as many bytes until the read has landed, or what `do_it` was given.
            Source::Memory(at) => unsafe { std::slice::from_raw_parts(at as *const u8, stored) },
            Source::File(..) => &room.packed[..stored],
        };
        let cost = super::unpack_cost::begins();
        let began = Instant::now();
        let n = match read.packing {
            Packing::Blocks(format) => {
                let tables = self.tables.as_ref().ok_or("there are no tables for it")?;
                bcpack::decode(format, packed, out, tables).map(|()| out.len()).map_err(|e| format!("a packed texture: {e:?}"))
            }
            _ => {
                if room.unpacker.is_none() {
                    room.unpacker = xiaohu_native_deflate::Decompressor::new();
                }
                room.unpacker.as_mut().ok_or("no memory to unpack it")?.zlib(packed, out).map_err(|e| format!("a packed stream: {e:?}"))
            }
        };
        let took = began.elapsed();
        let n = n?;
        super::unpack_cost::is_over(cost, room.whose, n);
        self.counts.unpacking.fetch_add(took.as_micros() as u64, Relaxed);
        // (Asked once more: a mod may have come while this was read, and what it changed is not to be there at the next start without it.)
        if let Some((store, key, file)) = key.filter(|_| !super::file_reads::came_with_mods()) {
            room.stand_at(READS_AT);
            store.keep(key, &file.name, &out[..n]);
        }
        Ok(n)
    }

    /// The bytes as they are stored.
    fn have(&self, read: &Read, out: &mut [u8]) -> Result<(), Wrong> {
        match read.from {
            Source::File(file, at) => {
                let began = Instant::now();
                let done = if read.through_others() { super::storage::read(file, at, out) } else { file.read(at, out) };
                done.map_err(|e| match e.kind() {
                    ErrorKind::UnexpectedEof => Wrong::Damaged(format!("the file ends before that: {e}")),
                    _ => Wrong::Gone(e.to_string()),
                })?;
                self.counts.reading.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
            }
            // SAFETY: the engine's memory, which has as many bytes until the read has landed, or what `do_it` was given.
            Source::Memory(at) => out.copy_from_slice(unsafe { std::slice::from_raw_parts(at as *const u8, out.len()) }),
        }
        Ok(())
    }
}

/// A read went wrong.
fn said(read: &Read, why: &str) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if SAID.fetch_add(1, Relaxed) < 32 {
        let from = match read.from {
            Source::File(file, at) => format!("{} at {at:#x}", file.name),
            Source::Memory(at) => format!("memory at {at:#x}"),
        };
        tracing::error!("files: {} bytes of {from} ({:?}, {} unpacked) cannot be read: {why}", read.stored, read.packing, read.bytes);
    }
}

/// A file of the game's is damaged on the player's drive. The engine may wait for what was in it for good, with a black picture and no word: so the
/// player is told which one it is, once for each. (Only of the game's archives: what else it reads it can do without, or makes itself.) Whether it was
/// told now.
fn tell_of(name: &str) -> bool {
    static TOLD: Mutex<Vec<Box<str>>> = Mutex::new(Vec::new());
    let name = name.split_once(":\\").map_or(name, |(_, name)| name);
    let mut told = lock(&TOLD);
    if !name.ends_with(".rpf") || told.iter().any(|one| **one == *name) {
        return false;
    }
    told.push(name.into());
    drop(told);
    crate::panels::lasting_notice(format!("Damaged game file: {name}"), "The game may hang until an undamaged copy is in its place.");
    true
}

fn reads() -> &'static Reads {
    READS.get().expect("the threads are there before the game")
}

/// Begins with these, when their turn comes.
pub(super) fn start(lane: usize, all: Vec<Underway>) {
    reads().start(lane, all);
}

/// Does these, comes back when all of them are done, and says whether all of them worked.
pub(super) fn now(all: Vec<Read>) -> bool {
    thread_local! {
        static ROOM: std::cell::RefCell<Room> = std::cell::RefCell::default();
    }
    /// So many whoever asks does alone: the threads would not have woken up sooner.
    const ALONE: usize = 2;
    let left = Arc::new(Left::default());
    left.add(all.len());
    let mut all: Vec<Underway> = all.into_iter().map(|read| Underway::new(read, left.clone())).collect();
    let mine = if all.len() <= ALONE { all.split_off(0) } else { Vec::new() };
    if !all.is_empty() {
        start(URGENT, all);
    }
    for read in mine {
        ROOM.with_borrow_mut(|room| reads().finish(read, None, room));
    }
    left.wait();
    left.failed.load(SeqCst) == 0
}

/// Whether something is being read into these bytes.
pub(super) fn into(at: usize, bytes: usize) -> bool {
    READS.get().is_some_and(|reads| reads.places().any_in(at, bytes))
}

/// How many were read with the one before, since somebody asked how it goes.
#[cfg(test)]
pub(super) fn together() -> u64 {
    reads().counts.together.load(Relaxed)
}

/// How long the read has waited for its turn that waits the longest now.
pub(super) fn longest_now() -> Duration {
    READS.get().map_or(Duration::ZERO, |reads| reads.lanes().longest())
}

/// How many pieces of textures were asked for since the start, and how many of them were prepared; nothing: nothing prepared is used.
pub(super) fn prepared_so_far() -> Option<[u64; 2]> {
    READS.get()?.prepared.get()?.so_far()
}

/// Whether the game's reading threads have any reads waiting in queue (or a read waiting >= 10 ms).
pub(super) fn busy_now() -> bool {
    READS.get().is_some_and(|reads| {
        ahead(|| {
            let lanes = reads.lanes();
            lanes.waiting() > 0 || lanes.longest() >= Duration::from_millis(10)
        })
    })
}

/// How it goes, for the log.
pub(super) fn line() -> String {
    let Some(reads) = READS.get() else { return "files: none yet".into() };
    let take = |count: &AtomicU64| count.swap(0, Relaxed);
    let (counts, mb) = (&reads.counts, |bytes: u64| bytes as f64 / (1 << 20) as f64);
    let waiting = reads.lanes().waiting();
    let asked_line = if ahead_measure() {
        let n = take(&counts.asked_reads);
        let all = take(&counts.asked_us);
        let most = take(&counts.asked_most_us);
        let kn = take(&counts.asked_kept_reads);
        let kus = take(&counts.asked_kept_us);
        let un = take(&counts.asked_unpacked_reads);
        let uus = take(&counts.asked_unpacked_us);
        if n > 0 {
            format!(
                "; asked to there: {:.2} ms ({:.1} max, {n} reads; prepared {:.2} ms of {kn}, unpacked {:.2} ms of {un})",
                all as f64 / 1000.0 / n as f64,
                most as f64 / 1000.0,
                kus as f64 / 1000.0 / kn.max(1) as f64,
                uus as f64 / 1000.0 / un.max(1) as f64,
            )
        } else {
            String::new()
        }
    } else {
        String::new()
    };
    format!(
        "files: {} reads, {:.1} MiB to {:.1} MiB, {} textures as they were kept, {} by helpers; {} ms reading, {} ms unpacking, {} ms the longest wait, {waiting} waiting, {} tried again, {} failed, {} together with the one before, {} late; {}{}{}{}{}",
        take(&counts.reads),
        mb(take(&counts.stored)),
        mb(take(&counts.bytes)),
        take(&counts.kept),
        take(&counts.helped),
        take(&counts.reading) / 1000,
        take(&counts.unpacking) / 1000,
        take(&counts.waited) / 1000,
        super::files::AGAIN.load(Relaxed),
        take(&counts.failed),
        take(&counts.together),
        take(&counts.late),
        reads.store.as_ref().map_or_else(|| "nothing is kept".into(), Store::line),
        reads.prepared.get().map_or_else(String::new, |prepared| format!("; {}", prepared.line())),
        super::hot_rpf::line(),
        super::unpack_cost::line(),
        asked_line
    )
}

/// How many help so many threads: as many again, and four at least. (With two and two on 6 threads three of the four were busy all the time, half of
/// it waiting for a SATA drive, which does several reads at once as fast as one. Unpacking itself is a quarter of a core's work there.)
fn helpers(threads: usize) -> usize {
    threads.max(4)
}

/// Starts the threads, and [`helpers`]. Most of a read's time goes by waiting for the drive, so on a processor with few threads all of ours can
/// wait at once while hundreds of reads do (a player's log, 6 cores: 3 threads busy nearly all the time, the longest wait 1.5 s).
pub(super) fn install(threads: usize, store: Option<Store>) -> Result<(), String> {
    let threads = threads.max(1);
    if READS.set(Reads::new(threads, store)).is_err() {
        return Err("the threads that read are there already".into());
    }
    for i in 0..threads + helpers(threads) {
        std::thread::Builder::new()
            .name(format!("pc-reads-{i}"))
            .spawn(move || {
                super::cores::background();
                reads().work(i >= threads)
            })
            .map_err(|e| format!("a thread that reads files: {e}"))?;
    }
    if reads().store.is_some() {
        std::thread::Builder::new()
            .name("pc-kept".into())
            .spawn(|| {
                super::cores::background();
                reads().store.as_ref().map(Store::work)
            })
            .map_err(|e| format!("the thread that keeps textures: {e}"))?;
    }
    Ok(())
}

/// The game ends: what prepared textures were asked for is written down, if that takes no longer than this.
pub(super) fn ends(limit: Duration) {
    /// Where the game lays nothing in there is only that to be written down, and nobody waits longer for it.
    const COUNTS: Duration = Duration::from_millis(500);
    if let Some(prepared) = READS.get().and_then(|reads| reads.prepared.get())
        && !prepared.ends(if prepared.may_fill() { limit } else { limit.min(COUNTS) })
    {
        tracing::info!("files: which prepared textures were asked for last is not written down: there was no time");
    }
}

/// Uses the textures that were prepared in this folder, and lays in what is unpacked from now on, up to so many bytes in all. (What is there is looked through
/// beside the start: until that is done all is unpacked as ever. Without it the game runs just the same, so whatever fails here is only said.)
pub(super) fn uses_prepared(folder: std::path::PathBuf, fills: Fill) {
    let prepared = reads().prepared.get_or_init(|| Prepared::with_fill(folder, fills));
    let work = move || {
        super::cores::background();
        // (Nobody waits for what is done here. But not in Windows' background mode: this thread first looks through all that was prepared, also where nothing is laid in, and
        // would do that behind everything else the drive has to do while the game loads. And in that mode nobody is to share a lock: these are shared with the threads
        // that read.)
        stand(THREAD_PRIORITY_BELOW_NORMAL);
        prepared.work();
    };
    if let Err(why) = std::thread::Builder::new().name("pc-prepared".into()).spawn(work) {
        tracing::warn!("files: no prepared textures are used: {why}");
    }
}

#[cfg(test)]
#[path = "reads_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "deflate_tests.rs"]
mod deflate_tests;
