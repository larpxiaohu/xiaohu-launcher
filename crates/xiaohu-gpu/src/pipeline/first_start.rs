//! The first start of all, and the start after a full rebuild
//! (`XIAOHU_FIRST_START`, default ON with NVIDIA cards; a child of `make`).
//!
//! Two starts with an empty cache on one PC (8 cores, 16 pipeline threads):
//! 416 and 441 s to the world, 6,200 thread-seconds of work, about 85 % of it
//! in the driver's compiler. 2,450 of them went into compute pipelines no
//! dispatch has ever asked for: the title creates 2,682, all runs on that PC
//! together dispatched 1,179. The rest were made before the world was shown.
//!
//! With the switch on (measured there: 419 s became 301 s):
//! - what real sessions used ([`super::super::first_use`], the shipped list,
//!   and this PC's own lists) is known before the title asks: a start with no
//!   catalog of its own reads those shaders from the title's archive
//!   ([`super::collect_archive_listed`]) and queues them in first-use order;
//! - a compute pipeline nothing ever dispatched is put off ([`put_off`]): the
//!   world does not wait for it. It is made and kept in the background, one at
//!   a time, from the end of the start's own work on. A dispatch that asks for
//!   it first waits for it as for any other: nothing is left out of the picture;
//! - ray tracing programs are never put off ([`traces_rays`]): which of them the
//!   world asks for goes with its settings and the place, and each takes long;
//! - on a start that finds its blobs, what was put off is made before the world
//!   after all ([`queue_those_with_blobs`]). The first start of a new version is
//!   one: its warm map is empty, so nothing told that the blobs were there. One
//!   that has no blob after all stays put off ([`leave_those_without`]);
//! - on a cold start the background workers stay below the title's threads,
//!   which build their half of the world meanwhile;
//! - the panel at the top says how far it is and about how long it takes.
//!
//! Graphics pipelines are never put off here: a draw without one is dropped.
//!
//! With AMD and Intel cards the switch is off unless asked for. There it also
//! - holds the compile threads to what those drivers have been seen to stand
//!   ([`amd_pool`], [`intel_pool`]);
//! - makes the ones put off unasked only on AMD, under its guard
//!   ([`may_make_unasked`]);
//! - remembers over a crash what the compiler was at, unless
//!   `XIAOHU_COMPILE_JOURNAL=0` says not to ([`crash_journal`]).

use super::*;
use crate::pipeline::{blobs, created, first_use};

#[inline]
pub(in crate::pipeline) fn on() -> bool {
    crate::perf_flags::first_start()
}

/// The compute pipelines dispatches of earlier runs on this PC asked for.
fn dispatched_here() -> &'static HashSet<String> {
    static HERE: OnceLock<HashSet<String>> = OnceLock::new();
    HERE.get_or_init(created::dispatched)
}

/// Whether a compute pipeline may be put off: nothing is known to dispatch
/// it. `shipped` holds the computes of the shipped list; without them nothing
/// is known about any, and none is put off.
fn never_dispatched(key: &str, shipped: &HashMap<String, usize>, here: &HashSet<String>) -> bool {
    !shipped.is_empty() && !shipped.contains_key(key) && !here.contains(key)
}

/// Whether the start leaves the compute pipeline `key` for later: never
/// dispatched as far as known, and not on disk either (one that is loads in
/// milliseconds and is made as before).
pub(super) fn waits_for_nobody(key: &str) -> bool {
    on()
        && first_use::active()
            .is_some_and(|m| never_dispatched(key, &m.compute_ranks, dispatched_here()))
        && !blobs::warm_map_hit(key)
}

/// Whether the catalog of this PC (`keys`) lacks so much of the shipped list
/// that the title's archive must be read: there is none yet, or an earlier
/// first start was ended before the world. A whole catalog lacks some (about
/// one in twelve: states of older versions).
pub(super) fn catalog_lacks_first_use(keys: &HashSet<[u8; 16]>) -> bool {
    on()
        && !crate::perf_flags::archive_precompile_ruled_out()
        && first_use::active().is_some_and(|m| lacks(keys, m.draw_order.iter().chain(&m.compute_order)))
}

fn lacks<'a>(keys: &HashSet<[u8; 16]>, listed: impl Iterator<Item = &'a String>) -> bool {
    let (mut all, mut missing) = (0usize, 0usize);
    for key in listed {
        all += 1;
        missing += usize::from(!created::parse_hex16(key).is_some_and(|k| keys.contains(&k)));
    }
    missing * 5 > all
}

/// The compile threads of a start on an AMD or Intel card: `extra` are there
/// only while the start's pipelines are made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Pool {
    pub(super) bg: usize,
    pub(super) urgent: usize,
    pub(super) extra: usize,
}

const GIB: u64 = 1 << 30;

/// AMD under Windows: 8 threads in all, urgent ones included. That many made
/// a cold cache on an RX 9000 card without a crash; more have not been seen
/// there, and its compiler is known to crash under load. 6 with 16 GiB of
/// memory and 4 with less than 12 (a compile takes 400 to 600 MB).
pub(super) fn amd_pool(bg: usize, urgent: usize, logical: usize, total_phys: Option<u64>) -> Pool {
    let by_memory = match total_phys {
        Some(t) if t < 12 * GIB => 4,
        Some(t) if t <= 16 * GIB + GIB / 2 => 6,
        _ => 8,
    };
    let total = logical.clamp(2, 8).min(by_memory);
    let urgent = urgent.min(total / 2);
    let bg = bg.clamp(1, total - urgent);
    Pool { bg, urgent, extra: total - urgent - bg }
}

/// Intel: the driver still makes one pipeline at a time
/// (`intelgen::igc_lock`), and the threads beside the one that waits for it
/// translate what comes next. 2 where memory is short or shared with the
/// card, else 3. One stays after the start, as without the switch.
pub(super) fn intel_pool(logical: usize, total_phys: Option<u64>, uma: bool) -> Pool {
    let short = uma || total_phys.is_none_or(|t| t <= 16 * GIB + GIB / 2);
    let by_memory: usize = if short { 2 } else { 3 };
    let total = by_memory.min((logical / 2).max(1));
    Pool { bg: 1, urgent: 0, extra: total - 1 }
}

/// Whether a load from a blob takes Intel's compile lock too: with
/// [`intel_pool`]'s extra threads it could else run beside a compile, which
/// the one thread there was before never did. Not where the player asked for
/// compiles side by side.
pub(in crate::pipeline) fn one_driver_call() -> bool {
    on()
        && INTEL_SERIALIZED.load(Ordering::Acquire)
        && another_may_compile(
            HOLD.load(Ordering::Relaxed) || AT_PHASES.load(Ordering::Relaxed),
            WORKERS.load(Ordering::Relaxed),
        )
}

/// An extra thread leaves only after the compile it is at, which can outlast
/// the start's hold by a minute.
fn another_may_compile(holding: bool, workers: u64) -> bool {
    holding || workers > 1
}

/// Whether `container` holds one of the title's ray tracing programs. A world
/// stood 1.4 s for two of them (`CS_RaytracingResolve_*`) that no run had
/// dispatched before. The title has 34 in all.
fn traces_rays(container: &[u8]) -> bool {
    crate::pipeline::entry_name(container).is_some_and(|name| name.contains("Raytrac"))
}

/// Whether this start finds its blobs: enough were loaded to tell, and hardly
/// any had to be compiled.
fn finds_blobs(loaded: u64, compiled: u64) -> bool {
    loaded >= 64 && compiled.saturating_mul(20) <= loaded
}

/// Where the title waits for all its pipelines before the world: queues those
/// put off with the rest if this start finds its blobs. They were put off
/// because the warm map does not name them, and it names none on the first
/// start of a version. Each is loaded, never compiled here: on the start after
/// the first of all the ones put off are those that have no blob yet, hundreds
/// of compiles before the world. Returns them for [`leave_those_without`].
pub(super) fn queue_those_with_blobs() -> Vec<Arc<Pending>> {
    let (loaded, compiled) =
        (blobs::LOADED.load(Ordering::Relaxed), blobs::MADE.load(Ordering::Relaxed));
    if !on() || pipelines_serialized() || !finds_blobs(loaded, compiled) {
        return Vec::new();
    }
    let items = std::mem::take(&mut LATER.lock().unwrap_or_else(|e| e.into_inner()).items);
    if items.is_empty() {
        return items;
    }
    for p in &items {
        if p.queue_state.load(Ordering::Acquire) == NOT_QUEUED {
            // Made from its blob and kept, or let go again where it has none;
            // compiled all the same once a dispatch asks (`Pending::make_with`).
            p.carry_kind.store(CARRY_TIER2_RESIDENT, Ordering::Release);
        }
        queue(p, false);
    }
    tracing::info!(
        queued = items.len(),
        loaded,
        compiled,
        "pipelines (XIAOHU_FIRST_START): this start finds its blobs, those put off are made before the world too"
    );
    items
}

/// Whether nobody made `p` and nobody is about to.
fn is_left(p: &Pending) -> bool {
    !p.is_resolved()
        && !p.warmed.load(Ordering::Acquire)
        && p.queue_state.load(Ordering::Acquire) == NOT_QUEUED
}

/// Of those [`queue_those_with_blobs`] queued, now that the queue is empty: the
/// ones without a blob are put off again, for the background ([`make_them`]).
pub(super) fn leave_those_without(mut queued: Vec<Arc<Pending>>) {
    queued.retain(|p| is_left(p));
    if queued.is_empty() {
        return;
    }
    let left = queued.len();
    let start = {
        let mut later = LATER.lock().unwrap_or_else(|e| e.into_inner());
        later.items.append(&mut queued);
        wants_a_thread(&mut later)
    };
    if start {
        start_thread();
    }
    tracing::info!(left, "pipelines (XIAOHU_FIRST_START): of those put off these have no blob, they stay put off");
}

/// The pipelines put off, and whether the thread that makes them runs.
struct Later {
    /// Every one ever put off (by address: `SHARED` keeps them for good).
    seen: HashSet<usize>,
    items: Vec<Arc<Pending>>,
    running: bool,
}

static LATER: LazyLock<Mutex<Later>> =
    LazyLock::new(|| Mutex::new(Later { seen: HashSet::new(), items: Vec::new(), running: false }));

static PUT_OFF: AtomicU64 = AtomicU64::new(0);
static MADE_LATER: AtomicU64 = AtomicU64::new(0);
static MADE_LATER_MS: AtomicU64 = AtomicU64::new(0);
static ON_DISK: AtomicU64 = AtomicU64::new(0);
/// Asked for by a dispatch before they were made.
static ASKED_FIRST: AtomicU64 = AtomicU64::new(0);

/// At the title's creation of `p`: whether it is left for later instead of
/// being queued.
pub(super) fn put_off(p: &Arc<Pending>) -> bool {
    // (One created in play may be dispatched soon: it is queued as ever, and
    // has the time between.)
    if !on()
        || !p.computes()
        || PHASES_DONE.load(Ordering::Acquire)
        || p.is_resolved()
        || p.asked.load(Ordering::Acquire) != u64::MAX
        || p.queue_state.load(Ordering::Acquire) != NOT_QUEUED
        || p.warmed.load(Ordering::Acquire)
        || !two_tier()
        || preload_env_enabled()
        || !waits_for_nobody(&p.key)
        || p.shaders.iter().any(|s| traces_rays(&s.container))
    {
        return false;
    }
    let start = {
        let mut later = LATER.lock().unwrap_or_else(|e| e.into_inner());
        if later.seen.insert(Arc::as_ptr(p) as usize) {
            PUT_OFF.fetch_add(1, Ordering::Relaxed);
            later.items.push(p.clone());
        }
        wants_a_thread(&mut later)
    };
    if start {
        start_thread();
    }
    true
}

/// Whether [`start_thread`] is to be called: there is work for [`make_them`],
/// it may be done, and no thread is at it (from now on one counts as running).
fn wants_a_thread(later: &mut Later) -> bool {
    let windows_amd = xiaohu_shader::emit::host_is_amd() && !crate::host::on_wine();
    // Intel by name too: with `XIAOHU_INTEL_WORKER_CAP` its compiles are not made one at a time.
    let intel = pipelines_serialized() || crate::intelgen::is_intel_host();
    let may = may_make_unasked(intel, windows_amd, amd_guard::installed());
    may && !later.items.is_empty() && !std::mem::replace(&mut later.running, true)
}

fn start_thread() {
    let spawned = std::thread::Builder::new().name("xiaohu-pipelines-later".into()).spawn(make_them);
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines (XIAOHU_FIRST_START): no thread for the ones put off; each is made when asked for");
        LATER.lock().unwrap_or_else(|e| e.into_inner()).running = false;
    }
}

/// Whether pipelines put off may be made before anything asks for them. Not
/// with Intel's driver, or one compile at a time: a long one nobody needs would
/// stand before one the title waits for, and Intel's compiler takes the game
/// with it when it crashes; on AMD under Windows only where the guard catches that.
/// Else each is made when a dispatch asks, on the usual ways.
fn may_make_unasked(intel: bool, windows_amd: bool, guarded: bool) -> bool {
    !intel && (!windows_amd || guarded)
}

fn was_put_off(p: &Arc<Pending>) -> bool {
    LATER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .seen
        .contains(&(Arc::as_ptr(p) as usize))
}

/// Whether the title's thread that waits for `p` leaves its compile to a
/// worker. It makes a compute pipeline itself as a rule, but AMD's guard
/// catches a crash in the compiler on the workers alone, and without the
/// switch this one would have been made there, before the world.
pub(super) fn left_to_a_worker(p: &Arc<Pending>) -> bool {
    on()
        && needs_a_guarded_thread(
            amd_guard::installed(),
            WORKERS.load(Ordering::Relaxed),
            // (One with its blob does not reach the compiler.)
            || p.warmed.load(Ordering::Acquire) || blobs::warm_map_hit(&p.key),
        )
        && was_put_off(p)
}

/// Whether a compile goes to a worker because AMD's guard is `guarded` there: not
/// where there is none of them, and not for one that `has_blob`, which the
/// compiler does not see.
pub(super) fn needs_a_guarded_thread(guarded: bool, workers: u64, has_blob: impl FnOnce() -> bool) -> bool {
    guarded && workers > 0 && !has_blob()
}

/// A dispatch asks for `p` for the first time.
pub(super) fn asked(p: &Arc<Pending>) {
    if !was_put_off(p) || p.is_resolved() || p.warmed.load(Ordering::Acquire) {
        return;
    }
    let nth = ASKED_FIRST.fetch_add(1, Ordering::Relaxed) + 1;
    if nth <= 16 || nth.is_power_of_two() {
        tracing::info!(
            nth,
            key = %p.key,
            shaders = %p.named(),
            "pipelines (XIAOHU_FIRST_START): a dispatch asks for one that was put off; it is made now"
        );
    }
}

/// Whether one may be made while a world is on the screen: on a PC with
/// processors to spare, and memory for a compile (up to 600 MB) beside the game.
/// The game keeps 12 busy in the city: with no more than that this thread, the
/// lowest of all, could lose its processor inside a lock of the driver's.
fn beside_a_world(logical: usize, available: Option<u64>) -> bool {
    logical >= 16 && available.is_some_and(|a| a >= 4 * GIB)
}

/// How long the thread rests after one that took `took`: not at all in a menu
/// or a load, as long again in the world.
fn rest_after(no_world: bool, took: Duration) -> Duration {
    if no_world { Duration::ZERO } else { took.clamp(Duration::from_millis(20), Duration::from_secs(5)) }
}

/// Whether one put off may be made now: nothing anybody waits for is being
/// made, and the PC has memory and time left.
fn may_make() -> bool {
    LISTED_QUEUED.load(Ordering::Acquire)
        && (crate::loadwatch::no_world()
            || beside_a_world(
                xiaohu_core::sim_pc::logical_processors(4),
                host_memory_status().map(|(_, available, _)| available),
            ))
        && !trickle_should_pause(
            IN_WAIT.load(Ordering::Relaxed),
            queue_has_requested(),
            HOLD.load(Ordering::Relaxed)
                || AT_PHASES.load(Ordering::Relaxed)
                || IN_PHASES_CREATE.load(Ordering::Relaxed),
            WAITING.load(Ordering::Relaxed),
            host_memory_status(),
        )
}

/// The smallest left (a menu's or a load's few seconds finish most that way),
/// or `None` with the thread signed off.
fn take_smallest() -> Option<Arc<Pending>> {
    let mut later = LATER.lock().unwrap_or_else(|e| e.into_inner());
    let at = (0..later.items.len())
        .min_by_key(|&i| later.items[i].shaders.iter().map(|s| s.container_len()).sum::<usize>());
    let Some(at) = at else {
        later.running = false;
        return None;
    };
    Some(later.items.swap_remove(at))
}

/// What [`make_them`] makes now: the pipeline's address and the thread.
static NOW: Mutex<Option<(usize, u32)>> = Mutex::new(None);

/// [`NOW`] is this pipeline and thread while it lives; then the thread is back
/// at [`LOW`] ([`hurry`] may have raised it).
struct AtWork;

impl AtWork {
    fn on(p: &Arc<Pending>) -> AtWork {
        *NOW.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((Arc::as_ptr(p) as usize, crate::host::thread_id()));
        AtWork
    }
}

impl Drop for AtWork {
    fn drop(&mut self) {
        *NOW.lock().unwrap_or_else(|e| e.into_inner()) = None;
        set_current_thread_priority(LOW);
    }
}

/// A title thread waits for `p`: if [`make_them`] is at it, its thread goes on
/// at the title's priority until it is made.
pub(super) fn hurry(p: &Arc<Pending>) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenThread, SetThreadPriority, THREAD_PRIORITY_NORMAL, THREAD_SET_INFORMATION,
    };
    let now = NOW.lock().unwrap_or_else(|e| e.into_inner());
    let Some((_, thread)) = now.filter(|&(at, _)| at == Arc::as_ptr(p) as usize) else {
        return;
    };
    // SAFETY: a thread of this process, still at `p` while `NOW` is held; the
    // handle is closed here.
    unsafe {
        let handle = OpenThread(THREAD_SET_INFORMATION, 0, thread);
        if !handle.is_null() {
            SetThreadPriority(handle, THREAD_PRIORITY_NORMAL);
            CloseHandle(handle);
        }
    }
}

/// Takes `p` for this thread unless somebody asked for it meanwhile. A
/// dispatch that asks from now on waits until it is made ([`wait_for`]).
fn take_over(p: &Pending) -> bool {
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.queue_state.load(Ordering::Relaxed) != NOT_QUEUED {
        return false;
    }
    p.queue_state.store(MAKING, Ordering::Release);
    true
}

/// Makes `p` on this thread and keeps it, as the workers keep every compute
/// pipeline: a blob alone still costs the dispatch that asks 0.4 to 1 s. It is
/// not among the queued, so nothing that waits for those waits for it.
fn make_and_keep(p: &Arc<Pending>) {
    if take_over(p) {
        p.make(None);
    }
}

/// The priority of [`make_them`]'s thread: below the workers, two under normal.
const LOW: i32 = -2;

fn make_them() {
    IS_PIPELINE_WORKER.with(|c| c.set(true));
    xiaohu_core::threads::hint_background();
    set_current_thread_priority(LOW);
    // Nobody asks for these: one that ever ended the compiler is not tried.
    let struck = amd_guard::struck();
    loop {
        while !may_make() {
            std::thread::sleep(Duration::from_millis(250));
        }
        let Some(p) = take_smallest() else {
            summary_line("all made");
            return;
        };
        // Asked for or made meanwhile, or never to be made.
        if p.is_resolved()
            || p.queue_state.load(Ordering::Acquire) != NOT_QUEUED
            || left_out(&p.shaders).is_some()
            || crate::pipeline::skipped_shader(&p.shaders).is_some()
            || struck.contains(&p.key)
            || p.shaders.first().is_some_and(|s| crash_journal::suspected(s.stage, &s.hash))
        {
            continue;
        }
        let began = Instant::now();
        // From here on, not only while it is kept: the long compile is the one
        // for its blob, and who asks meanwhile waits for that.
        let at_work = AtWork::on(&p);
        // With AMD's guard first for its blob: a crash in the driver parks this
        // thread here, and nobody waits for the pipeline yet; the rest is made
        // when asked for.
        if amd_guard::installed() {
            let _compile = amd_guard::Compile::begin_spare(&p);
            let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                blobs::unless_on_disk_all(true, true, || HostPipeline::preload_one(&p.shaders, None, false, &p.key))
            }));
            match made {
                Ok((_, true)) => {
                    ON_DISK.fetch_add(1, Ordering::Relaxed);
                    p.warmed.store(true, Ordering::Release);
                }
                Ok((true, false)) => p.warmed.store(true, Ordering::Release),
                // Refused or failed: a dispatch that asks says why.
                Ok((false, false)) => continue,
                Err(_) => {
                    tracing::warn!(key = %p.key, "pipelines (XIAOHU_FIRST_START): making one put off panicked");
                    continue;
                }
            }
        }
        make_and_keep(&p);
        drop(at_work);
        let took = began.elapsed();
        if p.get_live().is_some() {
            MADE_LATER.fetch_add(1, Ordering::Relaxed);
            MADE_LATER_MS.fetch_add(took.as_millis() as u64, Ordering::Relaxed);
        }
        std::thread::sleep(rest_after(crate::loadwatch::no_world(), took));
    }
}

/// One line that shows what the switch did (silent when off).
pub(in crate::pipeline) fn summary_line(when: &str) {
    if !on() {
        return;
    }
    let left = LATER.lock().unwrap_or_else(|e| e.into_inner()).items.len();
    tracing::info!(
        when,
        put_off = PUT_OFF.load(Ordering::Relaxed),
        made_later = MADE_LATER.load(Ordering::Relaxed),
        made_later_s = MADE_LATER_MS.load(Ordering::Relaxed) / 1000,
        already_on_disk = ON_DISK.load(Ordering::Relaxed),
        asked_before_made = ASKED_FIRST.load(Ordering::Relaxed),
        left,
        compute_made = COMPUTE.made.load(Ordering::Relaxed),
        compute_thread_s = COMPUTE.ns.load(Ordering::Relaxed) / 1_000_000_000,
        graphics_made = GRAPHICS.made.load(Ordering::Relaxed),
        graphics_thread_s = GRAPHICS.ns.load(Ordering::Relaxed) / 1_000_000_000,
        "pipelines (XIAOHU_FIRST_START): compute pipelines no dispatch is known to use, not waited for"
    );
}

// ---------------------------------------------------------------------------
// How far, and about how long
// ---------------------------------------------------------------------------

/// The work of one kind of pipeline. A compute pipeline's units are the bytes
/// of its shader; a graphics pipeline's are the shaders it brings that none
/// before it had (its variants take next to nothing).
struct Work {
    /// Pipelines, for the log.
    made: AtomicU64,
    queued: AtomicU64,
    done: AtomicU64,
    ns: AtomicU64,
}

impl Work {
    const fn new() -> Work {
        Work {
            made: AtomicU64::new(0),
            queued: AtomicU64::new(0),
            done: AtomicU64::new(0),
            ns: AtomicU64::new(0),
        }
    }

    fn read(&self) -> Seen {
        let queued = self.queued.load(Ordering::Relaxed);
        Seen { queued, done: self.done.load(Ordering::Relaxed).min(queued), ns: self.ns.load(Ordering::Relaxed) }
    }
}

static COMPUTE: Work = Work::new();
static GRAPHICS: Work = Work::new();

fn work_of(p: &Pending, new_shaders: u64) -> (&'static Work, u64) {
    if p.computes() {
        (&COMPUTE, p.shaders.iter().map(|s| s.container_len() as u64).sum())
    } else {
        (&GRAPHICS, new_shaders)
    }
}

/// `p` is new in the queue.
pub(super) fn note_queued(p: &Pending, new_shaders: u64) {
    if on() {
        let (work, units) = work_of(p, new_shaders);
        work.queued.fetch_add(units, Ordering::Relaxed);
    }
}

/// `p` left the queue made.
pub(super) fn note_finished(p: &Pending, new_shaders: u64) {
    if on() {
        let (work, units) = work_of(p, new_shaders);
        work.done.fetch_add(units, Ordering::Relaxed);
        work.made.fetch_add(1, Ordering::Relaxed);
    }
}

/// Making `p` took a thread `ns`.
pub(super) fn note_time(p: &Pending, ns: u64) {
    if on() {
        work_of(p, 0).0.ns.fetch_add(ns, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Seen {
    queued: u64,
    done: u64,
    ns: u64,
}

/// What a graphics pipeline's new shader takes a thread, until
/// [`GRAPHICS_KNOWN`] are made (the computes come first).
const GRAPHICS_GUESS_NS: u64 = 500_000_000;
const GRAPHICS_KNOWN: u64 = 128;

/// Thread time spent and thread time left. `None` while nothing says what a
/// compute pipeline takes.
fn estimate(compute: Seen, graphics: Seen) -> Option<(u64, u64)> {
    let left = |s: Seen, each: u128| u64::try_from(u128::from(s.queued - s.done) * each / 1024).unwrap_or(u64::MAX);
    // (Per unit, times 1024: a compute's unit is a byte.)
    let each = |s: Seen| u128::from(s.ns) * 1024 / u128::from(s.done.max(1));
    let compute_left = match compute {
        s if s.queued == s.done => 0,
        s if s.done == 0 => return None,
        s => left(s, each(s)),
    };
    let graphics_each = if graphics.done >= GRAPHICS_KNOWN {
        each(graphics)
    } else {
        u128::from(GRAPHICS_GUESS_NS) * 1024
    };
    Some((compute.ns.saturating_add(graphics.ns), compute_left.saturating_add(left(graphics, graphics_each))))
}

/// What the panel says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Told {
    percent: u64,
    minutes: u64,
    lighting: bool,
}

/// The first estimates rest on a few small pipelines: none is told before
/// this long and this much of the work.
const TELL_AFTER: Duration = Duration::from_secs(20);
const TELL_FROM_PERCENT: u64 = 3;
/// How often the log has the line.
const LOG_EVERY: Duration = Duration::from_secs(30);

/// The progress thread's side of the line: what it said last.
#[derive(Default)]
pub(super) struct Line {
    since: Option<Instant>,
    told: Option<Told>,
    logged: Option<Instant>,
}

impl Line {
    /// The line for now, or `None`: the switch is off, the start is not a
    /// cold one, nobody waits for the queue, or too little is known.
    pub(super) fn now(&mut self, waited_for: bool) -> Option<Told> {
        if !on() || !waited_for || !is_cold_session() {
            return None;
        }
        let since = *self.since.get_or_insert_with(Instant::now);
        let compute = COMPUTE.read();
        let (spent, left) = estimate(compute, GRAPHICS.read())?;
        let workers = WORKERS.load(Ordering::Relaxed).max(1);
        let told = settle(self.told, spent, left, workers, compute.done < compute.queued);
        if self.told.is_none() && (since.elapsed() < TELL_AFTER || told.percent < TELL_FROM_PERCENT) {
            return None;
        }
        self.told = Some(told);
        if self.logged.is_none_or(|at| at.elapsed() >= LOG_EVERY) {
            self.logged = Some(Instant::now());
            tracing::info!(
                percent = told.percent,
                minutes_left = told.minutes,
                thread_s_spent = spent / 1_000_000_000,
                thread_s_left = left / 1_000_000_000,
                workers,
                put_off = PUT_OFF.load(Ordering::Relaxed),
                "pipelines (XIAOHU_FIRST_START): progress of the shader build"
            );
        }
        Some(told)
    }
}

/// The next line after `before`: the percentage never falls, and the minutes
/// rise again only when the estimate is off by two or more.
fn settle(before: Option<Told>, spent: u64, left: u64, workers: u64, lighting: bool) -> Told {
    let all = u128::from(spent) + u128::from(left);
    let percent = (u128::from(spent) * 100).checked_div(all).map_or(0, |p| p.min(99) as u64);
    let minutes = (left / workers.max(1)).div_ceil(60_000_000_000).max(1);
    match before {
        None => Told { percent, minutes, lighting },
        Some(b) => Told {
            percent: percent.max(b.percent),
            minutes: if minutes < b.minutes || minutes >= b.minutes + 2 { minutes } else { b.minutes },
            lighting,
        },
    }
}

/// Puts the line into the pipelines' panel, above its bar.
pub(super) fn add_rows(panel: &mut crate::overlay::Panel, told: Told) {
    use crate::overlay::{Band, Row, Span, Tone};
    use xiaohu_core::i18n::{display_width, format, text};
    let what = text(if told.lighting { "overlay.first_start_lighting" } else { "overlay.first_start_world" });
    let time = if told.minutes <= 1 {
        text("overlay.first_start_last_minute").to_owned()
    } else {
        format("overlay.first_start_minutes", &[&told.minutes])
    };
    let lines = [
        (format("overlay.first_start", &[&told.percent]), Tone::Value),
        (format!("{what}  {time}"), Tone::Text),
    ];
    let bar = panel.rows.len().saturating_sub(1);
    for (i, (line, tone)) in lines.into_iter().enumerate() {
        panel.columns = panel.columns.max(display_width(&line) as u16);
        panel.rows.insert(bar + i, Row { band: Band::Plain, spans: vec![Span { column: 0, text: line, tone }] });
    }
    // The count stays at the right edge of the wider panel.
    if let Some(count) = panel.rows[0].spans.get_mut(1) {
        count.column = panel.columns - display_width(&count.text) as u16;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amd_never_gets_more_threads_than_have_been_seen_to_hold() {
        let pool = |bg, urgent, extra| Pool { bg, urgent, extra };
        // 8 cores, 32 GiB: the launcher asks for 12, and 4 urgent ones came on top.
        assert_eq!(amd_pool(12, 4, 16, Some(32 * GIB)), pool(4, 4, 0));
        // 6 cores, 32 GiB: as without the switch.
        assert_eq!(amd_pool(4, 4, 12, Some(31 * GIB)), pool(4, 4, 0));
        // 16 GiB (told a little under it): as without the switch.
        assert_eq!(amd_pool(4, 2, 16, Some(16 * GIB - 1)), pool(4, 2, 0));
        // A profile that asks for fewer in play gets the rest while the start lasts.
        assert_eq!(amd_pool(2, 2, 12, Some(16 * GIB)), pool(2, 2, 2));
        assert_eq!(amd_pool(12, 4, 16, Some(8 * GIB)), pool(2, 2, 0));
        for logical in 1..=64 {
            for gib in [4u64, 8, 12, 16, 24, 32, 64, 128] {
                for (bg, urgent) in [(0, 0), (1, 0), (4, 2), (12, 4), (32, 4)] {
                    let p = amd_pool(bg, urgent, logical, Some(gib * GIB));
                    assert!(p.bg >= 1 && (2..=8).contains(&(p.bg + p.urgent + p.extra)), "{p:?}");
                }
            }
        }
    }

    #[test]
    fn who_waits_raises_the_thread_at_work_until_it_is_done() {
        use windows::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
        // SAFETY: a plain query.
        let mine = || unsafe { GetThreadPriority(GetCurrentThread()) };
        std::thread::spawn(move || {
            let [p, other] = [(); 2].map(|()| Arc::new(Pending::new(Vec::new(), None)));
            let waits_for = |p: &Arc<Pending>| std::thread::scope(|s| s.spawn(|| hurry(p)).join().unwrap());
            set_current_thread_priority(LOW);
            let at_work = AtWork::on(&p);
            waits_for(&other);
            assert_eq!(mine(), LOW);
            waits_for(&p);
            assert_eq!(mine(), 0);
            drop(at_work);
            assert_eq!(mine(), LOW);
            waits_for(&p);
            assert_eq!(mine(), LOW, "done: nothing to hurry");
        })
        .join()
        .unwrap();
    }

    #[test]
    fn intel_translates_beside_the_one_compile() {
        let extra = |logical: usize, gib: u64, uma: bool| intel_pool(logical, Some(gib * GIB), uma).extra;
        assert_eq!(intel_pool(12, Some(32 * GIB), false), Pool { bg: 1, urgent: 0, extra: 2 });
        assert_eq!(extra(12, 16, false), 1);
        assert_eq!(extra(22, 32, true), 1, "shares its memory with the card");
        assert_eq!(extra(4, 32, false), 1);
        assert_eq!(extra(2, 32, false), 0);
        assert_eq!(intel_pool(12, None, false).extra, 1);
    }

    #[test]
    fn a_load_stands_back_until_the_last_extra_thread_has_left() {
        assert!(another_may_compile(true, 1));
        assert!(another_may_compile(false, 2), "still at a compile it began before the hold ended");
        assert!(!another_may_compile(false, 1), "as without the switch");
    }

    #[test]
    fn one_put_off_is_compiled_where_the_guard_sees_it() {
        assert!(needs_a_guarded_thread(true, 8, || false));
        assert!(!needs_a_guarded_thread(false, 8, || false), "NVIDIA, Intel, AMD without the guard");
        assert!(!needs_a_guarded_thread(true, 0, || false), "nobody else would make it");
        assert!(!needs_a_guarded_thread(true, 8, || true), "a load is quickest here");
    }

    #[test]
    fn nothing_unasked_is_compiled_where_a_crash_would_end_the_game() {
        assert!(may_make_unasked(false, false, false), "NVIDIA");
        assert!(may_make_unasked(false, true, true), "AMD with the guard");
        assert!(!may_make_unasked(false, true, false), "AMD without it");
        assert!(!may_make_unasked(true, false, false), "Intel");
    }

    #[test]
    fn ray_tracing_programs_are_never_put_off() {
        for name in [
            &b"\0x:CS_RaytracingResolve_b1139868_Wrapped\0"[..],
            b"CS_RaytracingResolve_ae7b7f3c_Wrapped",
            b"CS_RaytraceVBuffer_Voxels_0123abcd_Wrapped",
            b"CS_LaserLightShadowRaytracing_0123abcd_Wrapped",
        ] {
            assert!(traces_rays(name));
        }
        assert!(!traces_rays(b"CS_BatchCullMeshlets_445ed429_Wrapped"));
        assert!(!traces_rays(b"no name"));
    }

    #[test]
    fn a_start_that_loads_its_blobs_puts_nothing_off() {
        assert!(finds_blobs(3300, 0), "the first start of a version");
        assert!(finds_blobs(3300, 6), "a few new programs in it");
        assert!(!finds_blobs(0, 0), "nothing is known yet");
        assert!(!finds_blobs(20, 0));
        assert!(!finds_blobs(0, 3000), "the first start of all");
        assert!(!finds_blobs(3000, 3000), "half of the programs are new");
    }

    #[test]
    fn one_without_a_blob_is_put_off_again() {
        let p = Pending::new(vec![crate::pipeline::shader("compute", b"compute-no-blob")], None);
        assert!(is_left(&p), "let go by the worker that found no blob");
        p.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(!is_left(&p), "a dispatch asked meanwhile");
        p.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        p.warmed.store(true, Ordering::Relaxed);
        assert!(!is_left(&p), "its blob is there");
        p.warmed.store(false, Ordering::Relaxed);
        p.set_failed();
        assert!(!is_left(&p), "refused: it has its answer");
    }

    #[test]
    fn the_background_leaves_a_world_its_time() {
        assert!(beside_a_world(16, Some(10 * GIB)));
        assert!(!beside_a_world(8, Some(10 * GIB)));
        assert!(!beside_a_world(12, Some(10 * GIB)), "the game keeps 12 busy");
        assert!(!beside_a_world(16, Some(3 * GIB)));
        assert!(!beside_a_world(16, None));
        let ms = Duration::from_millis;
        assert_eq!(rest_after(true, ms(900)), ms(0));
        assert_eq!(rest_after(false, ms(900)), ms(900));
        assert_eq!(rest_after(false, ms(1)), ms(20));
        assert_eq!(rest_after(false, ms(60_000)), ms(5_000));
    }

    #[test]
    fn one_a_dispatch_asked_for_is_left_to_it() {
        let p = Pending::new(vec![crate::pipeline::shader("compute", b"compute-put-off")], None);
        assert!(take_over(&p));
        assert_eq!(p.queue_state.load(Ordering::Relaxed), MAKING);
        assert!(!take_over(&p), "taken once");
        p.queue_state.store(REQUESTED, Ordering::Relaxed);
        assert!(!take_over(&p));
        assert_eq!(p.queue_state.load(Ordering::Relaxed), REQUESTED);
    }

    #[test]
    fn only_a_compute_nobody_dispatched_waits() {
        let shipped = HashMap::from([("aa".to_owned(), 0)]);
        let here = HashSet::from(["bb".to_owned()]);
        assert!(!never_dispatched("aa", &shipped, &here));
        assert!(!never_dispatched("bb", &shipped, &here));
        assert!(never_dispatched("cc", &shipped, &here));
        // Without the shipped list nothing is known, so nothing waits.
        assert!(!never_dispatched("cc", &HashMap::new(), &here));
    }

    #[test]
    fn the_archive_is_read_only_for_a_catalog_with_large_gaps() {
        let listed: Vec<String> = (0..100u32).map(|n| format!("{n:032x}")).collect();
        let keys = |n: usize| listed[..n].iter().filter_map(|k| created::parse_hex16(k)).collect::<HashSet<_>>();
        assert!(lacks(&keys(0), listed.iter()));
        assert!(lacks(&keys(79), listed.iter()));
        assert!(!lacks(&keys(80), listed.iter()));
        assert!(!lacks(&keys(100), listed.iter()));
        assert!(!lacks(&keys(0), [].iter()));
    }

    #[test]
    fn the_estimate_follows_what_the_work_took() {
        let s = 1_000_000_000u64;
        // Nothing made yet: nothing is known.
        assert_eq!(estimate(Seen { queued: 10, done: 0, ns: 0 }, Seen::default()), None);
        // Half the bytes took 100 s of thread time: 100 s are left.
        let compute = Seen { queued: 2000, done: 1000, ns: 100 * s };
        let (spent, left) = estimate(compute, Seen::default()).unwrap();
        assert_eq!((spent / s, left / s), (100, 100));
        // Graphics by the guess until enough are made, then by their time.
        let few = Seen { queued: 1010, done: 10, ns: s };
        let (_, left) = estimate(Seen::default(), few).unwrap();
        assert_eq!(left, 1000 * GRAPHICS_GUESS_NS);
        let known = Seen { queued: 1200, done: 200, ns: 20 * s };
        let (_, left) = estimate(Seen::default(), known).unwrap();
        assert_eq!(left / s, 100);
        // All made.
        let (_, left) = estimate(Seen { queued: 5, done: 5, ns: s }, Seen::default()).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn the_line_does_not_jump() {
        let s = 1_000_000_000u64;
        let first = settle(None, 100 * s, 2900 * s, 10, true);
        assert_eq!(first, Told { percent: 3, minutes: 5, lighting: true });
        // New work: the percentage stays, a minute more is not told.
        let next = settle(Some(first), 100 * s, 3500 * s, 10, true);
        assert_eq!((next.percent, next.minutes), (3, 5));
        // Two minutes more are.
        assert_eq!(settle(Some(first), 100 * s, 4100 * s, 10, true).minutes, 7);
        // Down at once; never 100 % and never 0 minutes while something is left.
        let last = settle(Some(first), 3000 * s, 0, 10, false);
        assert_eq!(last, Told { percent: 99, minutes: 1, lighting: false });
    }

    #[test]
    fn the_rows_stand_above_the_bar_and_fit() {
        use crate::overlay::Band;
        use xiaohu_core::i18n::display_width;
        let mut panel = progress_panel(12, 3400, CacheCounts::default(), 9);
        let before = panel.rows.len();
        for minutes in [1, 12] {
            add_rows(&mut panel, Told { percent: 42, minutes, lighting: minutes > 1 });
        }
        assert_eq!(panel.rows.len(), before + 4);
        assert!(matches!(panel.rows.last().unwrap().band, Band::Meter { .. }));
        for row in &panel.rows {
            for span in &row.spans {
                assert!(usize::from(span.column) + display_width(&span.text) <= usize::from(panel.columns));
            }
        }
    }
}
