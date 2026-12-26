//! Deferred translation of the title's command lists (`XIAOHU_THIN_LISTS`:
//! off by default at every processor count, `=1` turns it on for every
//! list, `=lighting` for those of the title's lighting alone; see
//! [`decide`]).
//!
//! Why: on a six-core CPU the frame waits for one title worker that records
//! the lighting phase (13.6 ms, 59 % of it this layer's translation of the
//! list calls, ~22 % the driver below it, ~8 % the title's own code). With
//! the switch on, a list call made by the title only writes its arguments,
//! and copies of what they point at, into a stream of words of the list's
//! (a few tens of nanoseconds); threads of ours (`xiaohu-thin-N`) make the
//! very calls there were before, from the stream, in order, on the SAME
//! title list object ([`List`]). The title's worker goes on to its next job
//! while its list is translated beside it.
//!
//! What stays exactly as it was:
//! - Every list method runs the same code with the same arguments in the
//!   same order on the same list: the stream holds the call and the
//!   translator calls the method the table had before.
//! - What D3D12 reads at the call is read at the call: arrays and
//!   structures passed by pointer are copied into the stream; render-target
//!   and depth views (title descriptor slots the title may write again at
//!   once) are resolved at the call ([`crate::descriptor::rtv_record`]).
//! - What the title's thread told the layer just before a call, in
//!   thread-local state, is taken at the call: the table a fill just made
//!   (`crate::tablefill::noted`), a root view's size (`crate::rootsize`),
//!   the frame number (`crate::frame::current`, replayed per call), the
//!   phase the title records (`crate::cardzones`).
//! - Anything else that touches a title list first waits until everything
//!   recorded into it so far is translated, and translates it itself if no
//!   thread of ours has begun ([`settle_list`]): the queue's submission
//!   ([`submitted`]), the list's reset (made at once after the wait), an
//!   upscaler's or ray-tracing build's recording through
//!   `crate::list::with_state` / `with_recording`, and the list's release.
//! - A rewrite of a persistent descriptor table (`CopyDescriptorsSimple`
//!   into one of the title's global blocks' tables, once a frame) first
//!   waits for every recording that bound that table and is not yet
//!   translated ([`before_view_write`]): a draw recorded before the rewrite
//!   reads the table as it was, as when it was translated at its call.
//! - COM objects named by pointer (pipelines, resources, those of targets and
//!   cleared views too, heaps, query heaps, signatures) are held (`AddRef`)
//!   from the call until the recording is translated, so a release by the
//!   title in between cannot free one under the translator.
//!
//! What may differ (and why it does not change the picture): the moment of
//! translation lies between the call and the submission instead of at the
//! call. Memory the console's card reads (descriptor heaps, tables,
//! constants, upload memory, indirect arguments) must stay as it is until
//! the list has run on the console, which is after its submission, so it
//! reads the same at both moments; caches of the layer that are shared
//! between lists are already met in any order by the title's eight
//! recording threads.

use super::*;
use std::cell::{Cell, UnsafeCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::descriptor::RtvRecord;
use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

/// Whether the switch is on (set once, before the first thin list is made).
pub(crate) static ACTIVE: AtomicBool = AtomicBool::new(false);
static SUBMIT_ORDER: AtomicBool = AtomicBool::new(false);
static EARLY_LARGE_ON: AtomicBool = AtomicBool::new(false);
static TAIL_BOOST_ON: AtomicBool = AtomicBool::new(false);

/// Words of a standard block of a stream (32 KiB).
const BLOCK_WORDS: usize = 4096;
/// Words written after which the writer makes them visible to translators.
const PUBLISH_EVERY: u64 = 64;
/// Words written after which the writer asks a translator to run.
const KICK_EVERY: u64 = 512;
/// Maximum buffered words kept together for whole-stream native compute
/// classification before flushing early to DIRECT (4 MiB in prod, 16 KiB in test).
const BACKLOG: u64 = if cfg!(test) { 4 * KICK_EVERY } else { 1024 * KICK_EVERY };
/// The most standard blocks kept for reuse (8 MiB).
const POOL_MOST: usize = 256;
/// The most translating threads.
const MOST_THREADS: usize = 16;

/// The recording thread translates its own list when our threads are
/// behind (`XIAOHU_THIN_SELF`; unset, as [`plan`] says): see [`Front::kick`].
static SELF_ON: AtomicBool = AtomicBool::new(false);
/// Translating threads started.
static THREADS_N: AtomicUsize = AtomicUsize::new(0);
/// Recordings waiting in [`READY`] (its length, kept beside it).
static QUEUED_LEN: AtomicUsize = AtomicUsize::new(0);

/// The title's number for its lighting phase, the longest a recording thread
/// has: the frame waits for it alone (13.6 ms in the parking scene, last of
/// all recorders in 1,648 of 1,653 frames).
const LIGHTING: u32 = 1;

/// Render phases, by the title's numbers for them (below 256).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Phases([u64; 4]);

impl Phases {
    fn with(mut self, id: u32) -> Option<Phases> {
        *self.0.get_mut(id as usize / 64)? |= 1 << (id % 64);
        Some(self)
    }

    fn has(&self, id: u32) -> bool {
        self.0.get(id as usize / 64).is_some_and(|word| (word >> (id % 64)) & 1 != 0)
    }

    /// `lighting`, or `phases:` and numbers with commas between them.
    fn read(asked: &str) -> Option<Phases> {
        if asked == "lighting" {
            return Phases::default().with(LIGHTING);
        }
        asked
            .strip_prefix("phases:")?
            .split(',')
            .try_fold(Phases::default(), |phases, id| phases.with(id.trim().parse().ok()?))
    }
}

/// Whether the title's lists are translated by threads of ours, which, and
/// why (said once).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Decision {
    pub(super) on: bool,
    /// Only the recordings begun in these phases (none: every recording).
    phases: Option<Phases>,
    pub(super) reason: &'static str,
}

/// `asked`: the value of `XIAOHU_THIN_LISTS` (or `VICTORY_THIN_LISTS`),
/// empty when unset. `1` (on/true/yes) turns it on for every list,
/// `lighting` for the recordings of the title's lighting alone and
/// `phases:1,11` for those of these phases; anything else leaves it off, at
/// every processor count.
///
/// Why off by default: in the city (10-11k draws a frame) our translating
/// threads fall behind and the frame waits on them. A bench of the 12-or-more
/// processors default against the released build gave +10.9 % fps but six
/// hitch windows against one, and the owner's rule is never more stutter by
/// default. (Earlier camera-turn runs: 12 logical processors +9 % fps, 4 no
/// gain with more hitches.) `lighting` is the answer to that: the one thread
/// the frame waits for is relieved, and our threads get a fraction of the
/// lists. Measured on 24 Dec 2026, before [`plan`]: 7 % less a frame at 12
/// processors with no more long frames, 3 % at 8 with more of them.
pub(super) fn decide(asked: &str) -> Decision {
    let asked = asked.trim().to_ascii_lowercase();
    if let Some(phases) = Phases::read(&asked) {
        return Decision {
            on: true,
            phases: Some(phases),
            reason: "XIAOHU_THIN_LISTS asks for the lists of these render phases alone",
        };
    }
    match asked.as_str() {
        "1" | "on" | "true" | "yes" => {
            Decision { on: true, phases: None, reason: "XIAOHU_THIN_LISTS=1 asks for it on" }
        }
        "0" | "off" | "false" | "no" => {
            Decision { on: false, phases: None, reason: "XIAOHU_THIN_LISTS=0 asks for it off" }
        }
        _ => Decision {
            on: false,
            phases: None,
            reason: "default: off at every processor count (our threads fall behind in the city at 10-11k draws a frame: more hitches; XIAOHU_THIN_LISTS=1 turns it on)",
        },
    }
}

/// What `XIAOHU_THIN_LISTS` (or `VICTORY_THIN_LISTS`) asks for.
fn decided() -> Decision {
    static DECIDED: OnceLock<Decision> = OnceLock::new();
    *DECIDED.get_or_init(|| {
        let said = ["XIAOHU_THIN_LISTS", "VICTORY_THIN_LISTS"].map(|name| std::env::var(name).unwrap_or_default());
        decide(first_said(&said))
    })
}

/// The first of `values` that is not empty, without the quotes `cmd` keeps
/// around it (`set X="1"`), as the switches with two words are read.
fn first_said(values: &[String]) -> &str {
    let mut said = values.iter().map(|v| {
        let v = v.trim();
        v.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(v).trim()
    });
    said.find(|v| !v.is_empty()).unwrap_or_default()
}

/// Only recordings begun in chosen phases are written down (set before
/// [`ACTIVE`]).
static BY_PHASE: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The title records a chosen phase on this thread now.
    static IN_CHOSEN: Cell<bool> = const { Cell::new(false) };
}

/// Whether the render phases must be told ([`phase_begins`]): the switch
/// names some. Asked before the title runs.
pub(super) fn by_phase() -> bool {
    decided().phases.is_some()
}

/// The title begins to record phase `id` on this thread. Returns what
/// [`phase_ends`] is to put back.
pub(super) fn phase_begins(id: u32) -> bool {
    IN_CHOSEN.replace(decided().phases.is_some_and(|phases| phases.has(id)))
}

pub(super) fn phase_ends(before: bool) {
    IN_CHOSEN.set(before);
}

/// Whether a recording begun on this thread now is written down for our
/// threads. One begun is written down to its close, wherever that comes.
pub(super) fn chosen_here() -> bool {
    #[cfg(test)]
    if FORCE_BY_PHASE.get() {
        return IN_CHOSEN.get();
    }
    (!BY_PHASE.load(Ordering::Relaxed) || IN_CHOSEN.get()) && crate::live_words::THIN_LIGHT.asked() != Some(false)
}

/// Whether threads of ours translate lists, later than the title records
/// them.
pub(super) fn translates_later() -> bool {
    THREADS_N.load(Ordering::Relaxed) != 0
}

/// `XIAOHU_THIN_BIND`; `None`: nothing said, or no switch word.
fn bind_asked() -> Option<bool> {
    xiaohu_core::switch::asked_either("XIAOHU_THIN_BIND", "VICTORY_THIN_BIND")
}

/// `XIAOHU_THIN_SELF`, as [`bind_asked`].
fn self_asked() -> Option<bool> {
    xiaohu_core::switch::asked_either("XIAOHU_THIN_SELF", "VICTORY_THIN_SELF")
}

/// `XIAOHU_THIN_LOAD`, off by default.
fn load_asked() -> bool {
    xiaohu_core::switch::asked_either("XIAOHU_THIN_LOAD", "VICTORY_THIN_LOAD").unwrap_or(false)
}

/// `XIAOHU_THIN_SUBMIT_ORDER`, off by default.
fn submit_order_asked() -> bool {
    xiaohu_core::switch::asked_either("XIAOHU_THIN_SUBMIT_ORDER", "VICTORY_THIN_SUBMIT_ORDER").unwrap_or(false)
}

/// Buffer compute calls until their first chunk can be classified before
/// Reset. Translation stays on the calling thread unless `XIAOHU_THIN_LISTS`
/// is also enabled.
pub(super) fn native_compute(kind: u32) -> bool {
    kind == 2
        && crate::queues::native_compute_queue()
        && crate::host::late()
        && crate::host::host().is_some()
}

/// Whether the title's lists are translated by threads of ours: see
/// [`decide`] (`XIAOHU_THIN_LISTS=1`, also `VICTORY_THIN_LISTS`, turns it on).
/// Decided and said once, with the reason, when the first list is made
/// (after the host device).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let processors = allowed_processors();
        let decision = decided();
        if !decision.on {
            tracing::info!(
                on = false,
                processors,
                reason = decision.reason,
                "perf: deferred list translation by threads of ours (XIAOHU_THIN_LISTS)"
            );
            return false;
        }
        if crate::host::host().is_none() {
            tracing::warn!("perf: XIAOHU_THIN_LISTS asked for before the host device was made: off for this run");
            return false;
        }
        let plan = plan(processors, xiaohu_core::threads::hybrid_fast_processors(), decision.phases.is_some());
        let bind = bind_asked().unwrap_or(plan.bind);
        let load = load_asked();
        let submit_order = submit_order_asked();
        let early_large = crate::perf_flags::thin_early_large();
        let tail_boost = crate::perf_flags::thin_tail_boost();
        let requested = threads(plan.threads);
        let diag = queue_diag::start();
        let check = check::start();
        if early_large {
            held(&READY).early_large = EarlyLarge::Scan;
        }
        EARLY_LARGE_ON.store(early_large, Ordering::Relaxed);
        TAIL_BOOST_ON.store(tail_boost, Ordering::Relaxed);
        let Some(threads) = start(requested, bind, load, diag, tail_boost) else {
            tracing::warn!(on = false, threads = 0, requested, "deferred lists: no workers started, using ordinary recording");
            return false;
        };
        SUBMIT_ORDER.store(submit_order, Ordering::Relaxed);
        let self_translate = self_asked().unwrap_or(plan.self_translate);
        THREADS_N.store(threads.get(), Ordering::Relaxed);
        SELF_ON.store(self_translate, Ordering::Relaxed);
        crate::frame::enable_override();
        BY_PHASE.store(decision.phases.is_some(), Ordering::Relaxed);
        ACTIVE.store(true, Ordering::SeqCst);
        tracing::info!(
            on = true,
            by_phase = decision.phases.is_some(),
            threads = threads.get(),
            processors,
            reason = decision.reason,
            self_translate,
            requested,
            bind,
            load,
            submit_order,
            early_large,
            tail_boost,
            check,
            "perf: deferred list translation by threads of ours (XIAOHU_THIN_LISTS)"
        );
        true
    })
}

/// Our threads are behind: at least as many recordings wait for one as
/// there are threads.
fn behind(queued: usize, threads: usize) -> bool {
    queued >= threads.max(1)
}

#[cfg(test)]
thread_local! {
    /// Tests: this thread's kicks act as with `XIAOHU_THIN_SELF=1` and our
    /// threads behind.
    static FORCE_SELF: Cell<bool> = const { Cell::new(false) };
    /// Tests: this thread's resets act as with `XIAOHU_THIN_LISTS=lighting`.
    static FORCE_BY_PHASE: Cell<bool> = const { Cell::new(false) };
}

/// Whether a kick on this thread translates here ([`Front::kick`]).
fn translate_here_now() -> bool {
    #[cfg(test)]
    if FORCE_SELF.get() {
        return true;
    }
    SELF_ON.load(Ordering::Relaxed)
        && behind(QUEUED_LEN.load(Ordering::Relaxed), THREADS_N.load(Ordering::Relaxed))
}

/// Translates `rec` on this thread, up to what is published, if no thread
/// is translating it now (one of ours may have it queued: it finds it idle
/// and lets it be). Whether it did.
fn translate_here(rec: &Arc<Rec>) -> bool {
    let state = rec.state.load(Ordering::Acquire);
    if state != RUNNING && rec.state.compare_exchange(state, RUNNING, Ordering::SeqCst, Ordering::Relaxed).is_ok() {
        run(rec);
        return true;
    }
    false
}

/// Translating threads: `XIAOHU_THIN_THREADS` (1-16), else `planned`.
fn threads(planned: usize) -> usize {
    if let Some(n) = std::env::var("XIAOHU_THIN_THREADS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&n| n >= 1)
    {
        return n.min(MOST_THREADS);
    }
    planned
}

/// How our threads translate on this PC, where no switch says otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Plan {
    threads: usize,
    /// `XIAOHU_THIN_BIND`: placed as the frame's threads are, one step above
    /// normal.
    bind: bool,
    /// `XIAOHU_THIN_SELF`: the recording thread helps while ours are behind.
    self_translate: bool,
}

/// `processors`: the logical ones the process may run on; `fast`: of a CPU with
/// two kinds of cores, those of the fast ones (one or two a core), where the
/// title's threads run and, with `bind`, ours.
///
/// Every list: half the processors, 2 to 6, at the priority of any thread.
///
/// The lists of chosen phases are few, and the frame waits for each of them:
///
/// - One step above normal. All of the title's threads stand at normal, and
///   more of them are ready to run than a PC with 4 to 8 cores has processors
///   for. A translator the system takes off its processor for one of them
///   keeps the submission waiting that long (99th percentile at 8 processors
///   30 ms against 25.5 without deferred lists, at normal).
/// - Three from 12 processors on, five from 16. With two at 12 the submission
///   still found 6 of 19 lists untranslated and spent 1.5 ms a frame on them.
/// - Below 12 there is no idle processor to hand the work to, and the title's
///   sound and job threads stand at normal too. One thread, so that no more
///   than one processor is ever taken from them, as the title's recorder took
///   one. The recorder itself goes on with its own list, as without deferred
///   lists, while a recording waits for that thread.
///
/// (Read from the waits of those runs; this plan itself is not measured.)
fn plan(processors: usize, fast: Option<usize>, by_phase: bool) -> Plan {
    if !by_phase {
        return Plan { threads: (processors / 2).clamp(2, 6), bind: false, self_translate: false };
    }
    let room = fast.map_or(processors, |fast| processors.min(fast));
    let threads = match room {
        0..=11 => 1,
        12..=15 => 3,
        _ => 5,
    };
    Plan { threads, bind: true, self_translate: room < 12 }
}

/// Logical processors in the process's affinity mask (the bench pins runs
/// to 4 or 12), else all of them.
fn allowed_processors() -> usize {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
    let (mut process, mut system) = (0usize, 0usize);
    // SAFETY: the current process's pseudo-handle and two out-parameters.
    let ok = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) } != 0;
    if ok && process != 0 {
        return (process.count_ones() as usize).min(xiaohu_core::sim_pc::logical_processors(8));
    }
    xiaohu_core::sim_pc::logical_processors(8)
}

// ---------------------------------------------------------------------------
// Streams.

/// A block of a stream's words. The writer writes past what it published;
/// readers read only what was published.
struct Block {
    next: AtomicPtr<Block>,
    words: *mut u64,
    cap: usize,
}

// SAFETY: the words are written by one thread before they are published
// (release) and read by others after (acquire).
unsafe impl Send for Block {}
unsafe impl Sync for Block {}

impl Block {
    fn new(cap: usize) -> Box<Block> {
        let words = Box::into_raw(vec![0u64; cap].into_boxed_slice()).cast::<u64>();
        Box::new(Block { next: AtomicPtr::new(std::ptr::null_mut()), words, cap })
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        // SAFETY: made by `Block::new` from a boxed slice of `cap` words.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.words, self.cap)) });
    }
}

static POOL: Mutex<Vec<Box<Block>>> = Mutex::new(Vec::new());

/// Per-queue-type (`[direct, compute]`) stream-block pools used when
/// `XIAOHU_THIN_POOL_SPLIT=1` so direct and compute thin-list threads never
/// contend on one `POOL` mutex. Each bucket caps at `POOL_MOST / 2` blocks
/// (preserving the same 256-block / 8 MiB total ceiling).
#[repr(align(64))]
struct BlockBucket(Mutex<Vec<Box<Block>>>);

struct SplitBlockPools {
    buckets: [BlockBucket; 2],
    cap_per_bucket: usize,
}

impl SplitBlockPools {
    const fn new(cap_per_bucket: usize) -> Self {
        Self {
            buckets: [BlockBucket(Mutex::new(Vec::new())), BlockBucket(Mutex::new(Vec::new()))],
            cap_per_bucket,
        }
    }

    fn pop(&self, compute: bool) -> Option<Box<Block>> {
        held(&self.buckets[usize::from(compute)].0).pop()
    }

    fn push_all(&self, compute: bool, keep: Vec<Box<Block>>) {
        let mut pool = held(&self.buckets[usize::from(compute)].0);
        let room = self.cap_per_bucket.saturating_sub(pool.len());
        pool.extend(keep.into_iter().take(room));
    }
}

static POOL_SPLIT: SplitBlockPools = SplitBlockPools::new(POOL_MOST / 2);

/// Whether title list `this` is a compute-queue list (`D3D12_COMMAND_LIST_TYPE_COMPUTE == 2`).
fn is_compute_list(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    // SAFETY: one of our lists; its kind is set when it is made.
    unsafe { (*this.cast::<List>()).kind == 2 }
}

fn take_block(words: usize, compute: bool) -> *mut Block {
    let block = if words <= BLOCK_WORDS {
        if crate::perf_flags::thin_pool_split() {
            POOL_SPLIT.pop(compute).unwrap_or_else(|| Block::new(BLOCK_WORDS))
        } else {
            held(&POOL).pop().unwrap_or_else(|| Block::new(BLOCK_WORDS))
        }
    } else {
        Block::new(words)
    };
    block.next.store(std::ptr::null_mut(), Ordering::Relaxed);
    Box::into_raw(block)
}

/// Frees a chain of blocks from `first` on (standard ones kept for reuse).
fn give_back(mut first: *mut Block, compute: bool) {
    let mut keep = Vec::new();
    while !first.is_null() {
        // SAFETY: made by `take_block`; nobody reads the chain any more.
        let block = unsafe { Box::from_raw(first) };
        first = block.next.load(Ordering::Acquire);
        if block.cap == BLOCK_WORDS {
            keep.push(block);
        }
    }
    if !keep.is_empty() {
        if crate::perf_flags::thin_pool_split() {
            POOL_SPLIT.push_all(compute, keep);
        } else {
            let mut pool = held(&POOL);
            let room = POOL_MOST.saturating_sub(pool.len());
            pool.extend(keep.into_iter().take(room));
        }
    }
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

const IDLE: u8 = 0;
const QUEUED: u8 = 1;
const RUNNING: u8 = 2;

/// Where a translator stands in a stream.
struct Reader {
    block: *mut Block,
    pos: usize,
    total: u64,
    /// The frame and the title's phase the calls read so far were made in.
    frame: u64,
    scope: Option<&'static str>,
    /// With [`check`]: the filled tables bound now, and what they held.
    fills: Vec<[u64; 4]>,
}

/// One recording of a title list: its stream, how far it is published and
/// translated, and who translates it.
pub(super) struct Rec {
    list: usize,
    /// Queue kind (`true`: compute list, `false`: direct list) for returning
    /// stream blocks to the matching split pool bucket.
    compute: bool,
    /// True when this recording deferred `Reset` until stream classification
    /// selects a COMPUTE or DIRECT host list (`XIAOHU_NATIVE_COMPUTE_QUEUE=1`).
    deferred_reset: bool,
    /// Set once the first translation pass has chosen the host list kind.
    native_decided: AtomicBool,
    #[cfg(feature = "diagnostics")]
    route: Mutex<Option<Route>>,
    first: *mut Block,
    published: AtomicU64,
    /// How far it is written, told at every call once it has bound a
    /// persistent table: whoever is about to rewrite that table publishes up
    /// to here, from any thread, without touching the front
    /// ([`Rec::show_recorded`]).
    recorded: AtomicU64,
    translated: AtomicU64,
    state: AtomicU8,
    reader: UnsafeCell<Reader>,
    /// Its close was translated.
    done: AtomicBool,
    /// Submission or settle requested this recording; speculative reordering
    /// must not jump ahead of it (`XIAOHU_THIN_EARLY_LARGE`).
    demanded: AtomicBool,
    /// Active background translator worker token (`pack_owner(idx, epoch)`),
    /// or 0 when idle or translated inline (`XIAOHU_THIN_TAIL_BOOST`).
    owner: AtomicU64,
    /// Submission found this recording behind. Its next reuse can record inline.
    late_at_submit: AtomicBool,
    /// Persistent tables it bound (index modulo 128).
    tables: [AtomicU64; 2],
    registered: AtomicBool,
    waiters: AtomicU32,
    lock: Mutex<()>,
    moved: Condvar,
    /// Objects held for the calls, released once the close is translated.
    refs: Mutex<Vec<usize>>,
}

// SAFETY: the reader is touched only by the thread that set `state` to
// RUNNING; the rest is atomic or locked.
unsafe impl Send for Rec {}
unsafe impl Sync for Rec {}

impl Drop for Rec {
    fn drop(&mut self) {
        give_back(self.first, self.compute);
        release_refs(std::mem::take(self.refs.get_mut().unwrap_or_else(|e| e.into_inner())));
    }
}

impl Rec {
    fn table_bits(&self) -> u128 {
        u128::from(self.tables[0].load(Ordering::Acquire)) | u128::from(self.tables[1].load(Ordering::Acquire)) << 64
    }

    fn remaining_work(&self) -> u64 {
        self.published
            .load(Ordering::Acquire)
            .saturating_sub(self.translated.load(Ordering::Acquire))
    }

    fn is_demanded(&self) -> bool {
        self.demanded.load(Ordering::Acquire) || self.waiters.load(Ordering::Acquire) != 0
    }

    /// How far any thread may have it translated: what the writer published,
    /// and what it recorded since it bound a persistent table
    /// ([`Rec::recorded`]), which is published here. The writer's own later
    /// publishing never lies behind it.
    fn show_recorded(&self) -> u64 {
        // Acquire: the words up to there were written before the store.
        let recorded = self.recorded.load(Ordering::Acquire);
        self.published.fetch_max(recorded, Ordering::SeqCst).max(recorded)
    }

    /// Takes it from the translators for good: waits for the one that is at
    /// it, and no other begins again. For the front that lets it go, once.
    fn halt(&self) {
        loop {
            let state = self.state.load(Ordering::SeqCst);
            if state != RUNNING {
                if self.state.compare_exchange(state, RUNNING, Ordering::SeqCst, Ordering::Relaxed).is_ok() {
                    return;
                }
                continue;
            }
            let guard = held(&self.lock);
            self.waiters.fetch_add(1, Ordering::SeqCst);
            if self.state.load(Ordering::SeqCst) == RUNNING {
                let _ = self.moved.wait_timeout(guard, std::time::Duration::from_millis(1));
            }
            self.waiters.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// What a title list keeps for its calls: the recording it writes.
pub(super) struct Front {
    rec: Option<Arc<Rec>>,
    block: *mut Block,
    pos: usize,
    written: u64,
    published: u64,
    kicked: u64,
    frame: u64,
    scope: Option<&'static str>,
    refs: Vec<usize>,
    last_ref: usize,
    tables: u128,
    /// The last table bound with no fill, and its bit (0: not persistent).
    last_table: (u64, u128),
    /// A recording is open (reset and not closed).
    open: bool,
    /// Queue kind of the current recording (`true`: compute, `false`: direct).
    compute: bool,
    /// True when this list uses deferred native-compute classification.
    native_compute: bool,
    /// Keep an eligible native-compute recording together until Close, bounded
    /// by [`BACKLOG`].
    classify_whole: bool,
}

impl Front {
    pub(super) fn new() -> Box<Front> {
        Box::new(Front {
            rec: None,
            block: std::ptr::null_mut(),
            pos: 0,
            written: 0,
            published: 0,
            kicked: 0,
            frame: 0,
            scope: None,
            refs: Vec::new(),
            last_ref: 0,
            tables: 0,
            last_table: (0, 0),
            open: false,
            compute: false,
            native_compute: false,
            classify_whole: false,
        })
    }

    fn rec(&self) -> &Arc<Rec> {
        self.rec.as_ref().expect("an open recording")
    }

    /// Holds `object` until the recording is translated.
    #[inline]
    fn retain(&mut self, object: This) {
        if object.is_null() || object as usize == self.last_ref {
            return;
        }
        // SAFETY: an object of ours the title passes in a call.
        unsafe { com_add_ref(object) };
        self.refs.push(object as usize);
        self.last_ref = object as usize;
    }

    /// Holds the resource of a target or depth view taken at the call: the
    /// title may let go of it before the recording is translated.
    fn retain_view(&mut self, view: &Option<RtvRecord>) {
        if let Some(view) = view
            && crate::resource::is_resource(view.resource)
        {
            self.retain(view.resource);
        }
    }

    /// Room for `n` words in the current block (keeping one for a link).
    fn reserve(&mut self, n: usize) -> *mut u64 {
        // SAFETY: the writer's block of an open recording.
        let block = unsafe { &*self.block };
        if self.pos + n + 1 > block.cap {
            // SAFETY: the word at `pos` is free (one is always kept).
            unsafe { block.words.add(self.pos).write(u64::from(NEXT)) };
            self.written += 1;
            let fresh = take_block(n + 1, self.compute);
            block.next.store(fresh, Ordering::Release);
            self.block = fresh;
            self.pos = 0;
        }
        // SAFETY: as above.
        unsafe { (*self.block).words.add(self.pos) }
    }

    /// Writes a call: `op`, its words, then the bytes of some things.
    fn put(&mut self, op: u16, args: &[u64], blobs: &[&[u8]]) {
        if crate::frame::global_plus_one() != self.frame {
            self.frame = crate::frame::global_plus_one();
            self.raw(FRAME, &[self.frame], &[]);
        }
        let scope = crate::cardzones::recording_scope();
        if scope.map(str::as_ptr) != self.scope.map(str::as_ptr) {
            self.scope = scope;
            let (at, len) = scope.map_or((0, 0), |s| (s.as_ptr() as u64, s.len() as u64));
            self.raw(SCOPE, &[at, len], &[]);
        }
        if self.classify_whole {
            let need = 1 + args.len() + blobs.iter().map(|b| b.len().div_ceil(8)).sum::<usize>();
            if self.written.saturating_add(need as u64) > BACKLOG && self.written > 0 {
                self.classify_whole = false;
                self.kick();
            }
        }
        if check::on() && self.tables != 0 && check::reads_tables(op) {
            self.raw(CHECK_TABLES, &check::tables(self.tables, crate::tablefill::writes), &[]);
        }
        self.raw(op, args, blobs);
        if self.tables != 0 {
            self.rec().recorded.store(self.written, Ordering::Release);
        }
        if !self.classify_whole {
            if self.written - self.published >= PUBLISH_EVERY {
                self.publish();
            }
            if self.written - self.kicked >= KICK_EVERY {
                self.kick();
            }
        }
    }

    fn raw(&mut self, op: u16, args: &[u64], blobs: &[&[u8]]) {
        let n = args.len() + blobs.iter().map(|b| b.len().div_ceil(8)).sum::<usize>();
        let at = self.reserve(1 + n);
        // SAFETY: `reserve` made room for 1 + n words past `at`, which no
        // reader reads before they are published.
        unsafe {
            at.write(u64::from(op) | (n as u64) << 16);
            std::ptr::copy_nonoverlapping(args.as_ptr(), at.add(1), args.len());
            let mut to = at.add(1 + args.len());
            for blob in blobs {
                let words = blob.len().div_ceil(8);
                if words > 0 {
                    to.add(words - 1).write(0);
                    std::ptr::copy_nonoverlapping(blob.as_ptr(), to.cast::<u8>(), blob.len());
                }
                to = to.add(words);
            }
        }
        self.pos += 1 + n;
        self.written += 1 + n as u64;
    }

    fn publish(&mut self) {
        self.published = self.written;
        self.rec().published.store(self.written, Ordering::SeqCst);
    }

    /// Publishes and asks a thread of ours to translate. With
    /// `XIAOHU_THIN_SELF=1` and our threads behind, this (the title's
    /// recording) thread translates what it published itself instead, as it
    /// did with the switch off: on a CPU with no processor to spare the
    /// work stays spread over the title's recording threads rather than
    /// piling up for the submitting thread ([`submitted`]).
    fn kick(&mut self) {
        self.publish();
        self.kicked = self.written;
        let rec = self.rec();
        if self.native_compute && !(on() && chosen_here()) {
            let rec = rec.clone();
            let target = self.written;
            settle_rec(&rec, target);
            return;
        }
        if translate_here_now() && translate_here(rec) {
            add(N::SelfRuns, 1);
            return;
        }
        schedule(rec);
    }

    /// Starts a recording (the list was reset at once).
    pub(super) fn begin(&mut self, list: This) {
        crate::live_words::THIN_LIGHT.did();
        self.begin_inner(list, false);
    }

    /// Starts a deferred native-compute recording whose `Reset` waits until
    /// stream classification chooses a COMPUTE or DIRECT host list.
    pub(super) fn begin_native_compute(&mut self, list: This, pipeline: This) {
        self.native_compute = true;
        self.begin_inner(list, true);
        self.classify_whole = true;
        self.retain(pipeline);
        self.raw(RESET, &[pipeline as u64], &[]);
    }

    fn begin_inner(&mut self, list: This, deferred_reset: bool) {
        add(N::Recordings, 1);
        let compute = is_compute_list(list);
        let first = take_block(BLOCK_WORDS, compute);
        let frame = crate::frame::global_plus_one();
        let scope = crate::cardzones::recording_scope();
        let rec = Arc::new(Rec {
            list: list as usize,
            compute,
            deferred_reset,
            native_decided: AtomicBool::new(false),
            #[cfg(feature = "diagnostics")]
            route: Mutex::new(None),
            first,
            published: AtomicU64::new(0),
            recorded: AtomicU64::new(0),
            translated: AtomicU64::new(0),
            state: AtomicU8::new(IDLE),
            reader: UnsafeCell::new(Reader { block: first, pos: 0, total: 0, frame, scope, fills: Vec::new() }),
            done: AtomicBool::new(false),
            demanded: AtomicBool::new(false),
            owner: AtomicU64::new(0),
            late_at_submit: AtomicBool::new(false),
            tables: [AtomicU64::new(0), AtomicU64::new(0)],
            registered: AtomicBool::new(false),
            waiters: AtomicU32::new(0),
            lock: Mutex::new(()),
            moved: Condvar::new(),
            refs: Mutex::new(Vec::new()),
        });
        self.rec = Some(rec);
        self.block = first;
        self.pos = 0;
        self.written = 0;
        self.published = 0;
        self.kicked = 0;
        self.frame = frame;
        self.scope = scope;
        self.last_ref = 0;
        self.tables = 0;
        self.last_table = (0, 0);
        self.open = true;
        self.compute = compute;
        self.classify_whole = false;
    }

    /// Lets go of the recording there is (translated to its end first:
    /// [`settle_list`]). Behind this no thread touches the list for it: a
    /// translator still at it is waited for, whichever way the list came here.
    fn end(&mut self) {
        if let Some(rec) = self.rec.take() {
            rec.halt();
            unregister(&rec);
            // A submitter can take a queued recording without popping it.
            // No new kick can follow halt, so discard every stale queue entry.
            if Arc::strong_count(&rec) > 1 {
                let mut ready = held(&READY);
                ready.lists.retain(|r| !Arc::ptr_eq(r, &rec));
                QUEUED_LEN.store(ready.lists.len(), Ordering::Relaxed);
            }
            if self.written > rec.translated.load(Ordering::Acquire) {
                // SAFETY: `halt` took the reader; nobody else reads `rec`.
                let reader = unsafe { &*rec.reader.get() };
                drop_untranslated(reader.block, reader.pos, reader.total, self.written);
            }
            // Another thread may wait for it still (a table it bound is about
            // to be rewritten): there is nothing left to wait for.
            rec.translated.fetch_max(self.written, Ordering::SeqCst);
            release_refs(std::mem::take(&mut *held(&rec.refs)));
        }
        release_refs(std::mem::take(&mut self.refs));
        self.block = std::ptr::null_mut();
        self.open = false;
        self.last_ref = 0;
    }

    /// Notes that the recording bound the table at `handle` with no fill
    /// before it: a persistent table's bit ([`before_view_write`]).
    fn bound_table(&mut self, handle: u64) {
        let bit = if self.last_table.0 == handle && handle != 0 {
            self.last_table.1
        } else {
            let bit = match crate::tablefill::unfilled(handle) {
                crate::tablefill::Described::Persistent(i) => 1u128 << (i % 128),
                _ => 0,
            };
            self.last_table = (handle, bit);
            bit
        };
        if bit == 0 || self.tables & bit != 0 {
            return;
        }
        self.tables |= bit;
        let rec = self.rec();
        let lane = usize::from(bit >> 64 != 0);
        rec.tables[lane].fetch_or((bit >> (64 * lane)) as u64, Ordering::SeqCst);
        if !rec.registered.swap(true, Ordering::SeqCst) {
            held(&TABLE_RECS).push(rec.clone());
        }
    }
}

impl Drop for Front {
    fn drop(&mut self) {
        self.end();
    }
}

/// Recordings that bound a persistent table and are not translated to
/// their close ([`before_view_write`]).
static TABLE_RECS: Mutex<Vec<Arc<Rec>>> = Mutex::new(Vec::new());

fn unregister(rec: &Arc<Rec>) {
    if rec.registered.swap(false, Ordering::SeqCst) {
        held(&TABLE_RECS).retain(|r| !Arc::ptr_eq(r, rec));
    }
}

/// Calls `AddRef` (slot 1 of an object's table).
///
/// # Safety
/// `object` is a live object of ours.
unsafe fn com_add_ref(object: This) {
    // SAFETY: every object of ours begins with its table; slot 1 is AddRef.
    let add_ref: extern "system" fn(This) -> u32 = unsafe { std::mem::transmute(*(*object).table().add(1)) };
    add_ref(object);
}

fn release_refs(refs: Vec<usize>) {
    for object in refs {
        let object = object as This;
        // SAFETY: held by `Front::retain`; slot 2 is Release.
        let release: extern "system" fn(This) -> u32 = unsafe { std::mem::transmute(*(*object).table().add(2)) };
        release(object);
    }
}

// ---------------------------------------------------------------------------
// What the waits cost (a line every 10 s).

/// Submissions; of their lists, those not translated to their end when
/// submitted; microseconds the submitting thread waited or translated;
/// waits before a persistent-table rewrite and their microseconds; other
/// waits (a reset, an upscaler's recording, ...) and their microseconds;
/// kicks a recording thread translated itself (`XIAOHU_THIN_SELF=1`).
#[derive(Clone, Copy)]
#[repr(usize)]
enum N {
    Submissions,
    ListsBehind,
    SubmitUs,
    RewriteWaits,
    RewriteUs,
    OtherWaits,
    OtherUs,
    IndirectCallsSaved,
    SelfRuns,
    EarlyLargePicks,
    Recordings,
}
static COUNTS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];
fn add(n: N, v: u64) {
    COUNTS[n as usize].fetch_add(v, Ordering::Relaxed);
}

/// Says the counts since the last line, at most every 10 s (from the
/// submitting thread).
fn report() {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let now = std::time::Instant::now();
    {
        let mut last = held(&LAST);
        match *last {
            Some(t) if now.duration_since(t) < std::time::Duration::from_secs(10) => return,
            None => {
                *last = Some(now);
                return;
            }
            _ => *last = Some(now),
        }
    }
    let c: [u64; 11] = std::array::from_fn(|i| COUNTS[i].swap(0, Ordering::Relaxed));
    let subs = c[N::Submissions as usize].max(1) as f64;
    let tail_on = TAIL_BOOST_ON.load(Ordering::Relaxed);
    tracing::info!(
        submissions = c[N::Submissions as usize],
        recordings = c[N::Recordings as usize],
        lists_behind = c[N::ListsBehind as usize],
        submit_wait_us_per_submission = format_args!("{:.1}", c[N::SubmitUs as usize] as f64 / subs),
        submit_wait_ms_total = format_args!("{:.1}", c[N::SubmitUs as usize] as f64 / 1000.0),
        rewrite_waits = c[N::RewriteWaits as usize],
        rewrite_wait_ms_total = format_args!("{:.1}", c[N::RewriteUs as usize] as f64 / 1000.0),
        other_waits = c[N::OtherWaits as usize],
        indirect_calls_saved = merge_draws_enabled().then_some(c[N::IndirectCallsSaved as usize]),
        other_wait_ms_total = format_args!("{:.1}", c[N::OtherUs as usize] as f64 / 1000.0),
        self_translations = c[N::SelfRuns as usize],
        early_large_picks = EARLY_LARGE_ON.load(Ordering::Relaxed).then_some(c[N::EarlyLargePicks as usize]),
        tail_boost_grants = tail_on.then_some(TAIL_BOOST.grants.swap(0, Ordering::Relaxed)),
        tail_boost_restores = tail_on.then_some(TAIL_BOOST.restores.swap(0, Ordering::Relaxed)),
        tail_boost_failures = tail_on.then_some(TAIL_BOOST.failures.swap(0, Ordering::Relaxed)),
        "deferred lists (XIAOHU_THIN_LISTS): waits for translation over the last 10 s"
    );
    check::report();
}

// ---------------------------------------------------------------------------
// Translating.

mod queue_diag;
pub(crate) mod check;

/// Bounded lookahead window and size threshold for `XIAOHU_THIN_EARLY_LARGE`.
const EARLY_LARGE_WINDOW: usize = 8;
const EARLY_LARGE_MIN_WORDS: u64 = 1536;

/// Shared alternation state under [`READY`]: after one speculative large pick,
/// the very next dequeue takes the FIFO front so smaller front lists never starve.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EarlyLarge {
    Off,
    Scan,
    Front,
}

struct Ready {
    lists: VecDeque<Arc<Rec>>,
    has_reserve: bool,
    // Only tracked when load-sensitive scheduling is requested.
    waiting_regular: usize,
    early_large: EarlyLarge,
}

static READY: Mutex<Ready> = Mutex::new(Ready {
    lists: VecDeque::new(),
    has_reserve: false,
    waiting_regular: 0,
    early_large: EarlyLarge::Off,
});
static WORK: Condvar = Condvar::new();
// A shallow queue must wake a worker that can take its last item.
static RESERVE_WORK: Condvar = Condvar::new();

// Limit total search work under READY, including all misses in the submission.
const PROMOTION_BUDGET: usize = 256;

impl Ready {
    /// Move queued members of this submission to the front in submit order.
    /// Removing from the suffix preserves FIFO order for all other entries.
    fn prioritize(&mut self, pending: &[(Arc<Rec>, u64)]) {
        // Check before moving anything so an over-budget batch retains FIFO.
        if pending.len().saturating_mul(self.lists.len()) > PROMOTION_BUDGET {
            return;
        }
        let mut prefix = 0;
        for (rec, _) in pending {
            if prefix == self.lists.len() {
                break;
            }
            if let Some(offset) = self.lists.range(prefix..).position(|queued| Arc::ptr_eq(queued, rec)) {
                if offset != 0 {
                    let queued = self.lists.remove(prefix + offset).expect("position in queue");
                    self.lists.insert(prefix, queued);
                }
                prefix += 1;
            }
        }
    }

    /// Dequeue the next recording. Pure FIFO when `early_large` is `Off`;
    /// otherwise inspects at most [`EARLY_LARGE_WINDOW`] entries using only
    /// atomics and alternates early large picks with FIFO front picks.
    fn take(&mut self) -> Option<Arc<Rec>> {
        if matches!(self.early_large, EarlyLarge::Off) {
            return self.lists.pop_front();
        }
        if matches!(self.early_large, EarlyLarge::Front) || self.lists.len() < 2 {
            self.early_large = EarlyLarge::Scan;
            return self.lists.pop_front();
        }
        let mut best = 0usize;
        let mut front_words = 0u64;
        let mut largest_words = 0u64;
        for (i, rec) in self.lists.iter().take(EARLY_LARGE_WINDOW).enumerate() {
            if rec.is_demanded() {
                return self.lists.pop_front();
            }
            let words = rec.remaining_work();
            if i == 0 {
                front_words = words;
            } else if words >= EARLY_LARGE_MIN_WORDS
                && words / 2 >= front_words
                && words > largest_words
                && !rec.done.load(Ordering::Acquire)
            {
                best = i;
                largest_words = words;
            }
        }
        if best == 0 {
            return self.lists.pop_front();
        }
        self.early_large = EarlyLarge::Front;
        add(N::EarlyLargePicks, 1);
        self.lists.remove(best)
    }

    fn can_take(&self, reserve: bool) -> bool {
        self.lists.len() > if reserve { self.waiting_regular } else { 0 }
    }
}

/// Stall threshold before `XIAOHU_THIN_TAIL_BOOST` upgrades the single stalled
/// translator worker by one OS priority step.
const TAIL_BOOST_STALL_MS: u64 = 5;
const OWNER_INDEX_MASK: u64 = 0xFF;
const OWNER_EPOCH_SHIFT: u32 = 8;

fn pack_owner(worker_idx: usize, epoch: u64) -> u64 {
    debug_assert!(worker_idx < MOST_THREADS && epoch != 0);
    (epoch << OWNER_EPOCH_SHIFT) | ((worker_idx as u64) + 1)
}

fn unpack_owner(token: u64) -> Option<(usize, u64)> {
    if token == 0 {
        return None;
    }
    let idx = usize::try_from((token & OWNER_INDEX_MASK).checked_sub(1)?).ok()?;
    let epoch = token >> OWNER_EPOCH_SHIFT;
    (idx < MOST_THREADS && epoch != 0).then_some((idx, epoch))
}

#[cfg(windows)]
fn boost_priority_level(base_level: i32) -> i32 {
    use windows_sys::Win32::System::Threading::{THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST};
    if base_level >= THREAD_PRIORITY_ABOVE_NORMAL {
        THREAD_PRIORITY_HIGHEST
    } else {
        THREAD_PRIORITY_ABOVE_NORMAL
    }
}

#[cfg(not(windows))]
fn boost_priority_level(base_level: i32) -> i32 {
    base_level + 1
}

#[cfg(windows)]
fn duplicate_current_thread_handle() -> usize {
    use windows_sys::Win32::Foundation::{DuplicateHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_INFORMATION,
    };
    let mut dup: HANDLE = std::ptr::null_mut();
    let access = THREAD_SET_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION;
    // SAFETY: pseudo-handles identify this process and worker thread; `dup` is an out-parameter.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentThread(),
            GetCurrentProcess(),
            &mut dup,
            access,
            0,
            0,
        )
    };
    if ok != 0 { dup as usize } else { 0 }
}

#[cfg(not(windows))]
fn duplicate_current_thread_handle() -> usize {
    0
}

#[cfg(windows)]
fn set_worker_priority_os(handle: usize, is_self: bool, level: i32) -> bool {
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    let target: HANDLE = if is_self {
        // SAFETY: pseudo-handle for the calling thread.
        unsafe { GetCurrentThread() }
    } else if handle != 0 {
        handle as HANDLE
    } else {
        return false;
    };
    // SAFETY: `target` is either this thread's pseudo-handle or a live worker handle.
    unsafe { SetThreadPriority(target, level) != 0 }
}

#[cfg(not(windows))]
fn set_worker_priority_os(_handle: usize, _is_self: bool, _level: i32) -> bool {
    false
}

struct WorkerSlot {
    handle: AtomicUsize,
    base_level: AtomicI32,
    next_epoch: AtomicU64,
    active_epoch: AtomicU64,
    boosted: AtomicBool,
    priority_mu: Mutex<()>,
}

impl WorkerSlot {
    const fn new() -> Self {
        Self {
            handle: AtomicUsize::new(0),
            base_level: AtomicI32::new(0),
            next_epoch: AtomicU64::new(1),
            active_epoch: AtomicU64::new(0),
            boosted: AtomicBool::new(false),
            priority_mu: Mutex::new(()),
        }
    }

    fn register(&self, handle: usize, base_level: i32) {
        let _g = held(&self.priority_mu);
        self.handle.store(handle, Ordering::Release);
        self.base_level.store(base_level, Ordering::Release);
    }

    fn begin_recording(&self) -> u64 {
        let _g = held(&self.priority_mu);
        let epoch = self.next_epoch.fetch_add(1, Ordering::Relaxed);
        let epoch = if epoch == 0 {
            self.next_epoch.fetch_add(1, Ordering::Relaxed).max(1)
        } else {
            epoch
        };
        self.active_epoch.store(epoch, Ordering::Release);
        epoch
    }
}

static WORKER_SLOTS: [WorkerSlot; MOST_THREADS] = [const { WorkerSlot::new() }; MOST_THREADS];

/// Exclusive single-worker priority upgrade for a required thin recording
/// still owned by the same worker after [`TAIL_BOOST_STALL_MS`].
struct TailBoost {
    owner: AtomicU64,
    grants: AtomicU64,
    restores: AtomicU64,
    failures: AtomicU64,
}

impl TailBoost {
    const fn new() -> Self {
        Self {
            owner: AtomicU64::new(0),
            grants: AtomicU64::new(0),
            restores: AtomicU64::new(0),
            failures: AtomicU64::new(0),
        }
    }

    fn try_boost_with(
        &self,
        rec: &Rec,
        observed_token: u64,
        slots: &[WorkerSlot],
        set_prio: impl FnOnce(usize, bool, i32) -> bool,
    ) -> bool {
        let Some((idx, epoch)) = unpack_owner(observed_token) else {
            return false;
        };
        if idx >= slots.len() || self.owner.load(Ordering::Acquire) != 0 {
            return false;
        }
        if rec.owner.load(Ordering::Acquire) != observed_token {
            return false;
        }
        if self
            .owner
            .compare_exchange(0, observed_token, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        let slot = &slots[idx];
        let _g = held(&slot.priority_mu);
        let still_valid = slot.active_epoch.load(Ordering::Acquire) == epoch
            && rec.owner.load(Ordering::Acquire) == observed_token
            && !slot.boosted.load(Ordering::Acquire);
        let handle = slot.handle.load(Ordering::Acquire);
        if !still_valid || handle == 0 {
            let _ = self.owner.compare_exchange(observed_token, 0, Ordering::AcqRel, Ordering::Relaxed);
            return false;
        }
        let level = boost_priority_level(slot.base_level.load(Ordering::Acquire));
        if set_prio(handle, false, level) {
            slot.boosted.store(true, Ordering::Release);
            self.grants.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            self.failures.fetch_add(1, Ordering::Relaxed);
            let _ = self.owner.compare_exchange(observed_token, 0, Ordering::AcqRel, Ordering::Relaxed);
            false
        }
    }

    fn finish_with(
        &self,
        worker_idx: usize,
        token: u64,
        slots: &[WorkerSlot],
        set_prio: impl FnOnce(usize, bool, i32) -> bool,
    ) {
        let slot = &slots[worker_idx];
        let _g = held(&slot.priority_mu);
        slot.active_epoch.store(0, Ordering::Release);
        if slot.boosted.load(Ordering::Acquire) {
            let base = slot.base_level.load(Ordering::Acquire);
            if set_prio(slot.handle.load(Ordering::Acquire), true, base) {
                slot.boosted.store(false, Ordering::Release);
                self.restores.fetch_add(1, Ordering::Relaxed);
                let _ = self.owner.compare_exchange(token, 0, Ordering::AcqRel, Ordering::Relaxed);
            } else {
                // Keep `owner` claimed so no second worker is boosted while restore failed.
                self.failures.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            let _ = self.owner.compare_exchange(token, 0, Ordering::AcqRel, Ordering::Relaxed);
        }
    }
}

static TAIL_BOOST: TailBoost = TailBoost::new();

struct TailOwnerGuard<'a> {
    worker_idx: usize,
    token: u64,
    rec: &'a Rec,
}

impl Drop for TailOwnerGuard<'_> {
    fn drop(&mut self) {
        let _ = self.rec.owner.compare_exchange(self.token, 0, Ordering::AcqRel, Ordering::Relaxed);
        TAIL_BOOST.finish_with(self.worker_idx, self.token, &WORKER_SLOTS, set_worker_priority_os);
    }
}

thread_local! {
    /// The title list this thread translates now (0: none).
    static TRANSLATING: Cell<usize> = const { Cell::new(0) };
}

fn schedule(rec: &Arc<Rec>) {
    if rec.state.load(Ordering::SeqCst) == IDLE
        && rec.state.compare_exchange(IDLE, QUEUED, Ordering::SeqCst, Ordering::Relaxed).is_ok()
    {
        let mut ready = held(&READY);
        ready.lists.push_back(rec.clone());
        QUEUED_LEN.store(ready.lists.len(), Ordering::Relaxed);
        if queue_diag::enabled() {
            queue_diag::depth(ready.lists.len());
        }
        let wake_reserve = ready.has_reserve && ready.can_take(true);
        let wake_regular = !ready.has_reserve || ready.waiting_regular > 0;
        drop(ready);
        if wake_regular {
            WORK.notify_one();
        }
        if wake_reserve {
            RESERVE_WORK.notify_one();
        }
    }
}

fn start(n: usize, bind: bool, load: bool, diag: bool, tail_boost: bool) -> Option<std::num::NonZeroUsize> {
    start_workers(n, load, |i, reserve| {
        let worker = move || {
            let mut base_level = 0i32;
            if bind {
                // Bound where the title's threads and the layer's frame
                // threads run (the host's better cores), as they are.
                crate::host::frame_thread();
                use windows_sys::Win32::System::Threading::{
                    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
                };
                // SAFETY: the pseudo-handle identifies this worker.
                if unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) } == 0 {
                    tracing::warn!(worker = i, error = %std::io::Error::last_os_error(), "thin worker priority");
                } else {
                    base_level = THREAD_PRIORITY_ABOVE_NORMAL;
                }
                xiaohu_core::threads::promote_critical_thread(
                    xiaohu_core::threads::CriticalTier::FrameCore,
                );
            } else if let Some(start) = super::TRANSLATION_THREAD_START.get() {
                start();
            }
            if tail_boost && i < MOST_THREADS {
                let handle = duplicate_current_thread_handle();
                WORKER_SLOTS[i].register(handle, base_level);
            }
            let work = if reserve { &RESERVE_WORK } else { &WORK };
            let stall = crate::perf_flags::test_thin_stall();
            let mut taken = 0u32;
            loop {
                let rec = {
                    let mut ready = held(&READY);
                    loop {
                        if ready.can_take(reserve) {
                            let r = ready.take().expect("nonempty ready queue");
                            QUEUED_LEN.store(ready.lists.len(), Ordering::Relaxed);
                            if diag {
                                queue_diag::depth(ready.lists.len());
                            }
                            break r;
                        }
                        if load && !reserve {
                            ready.waiting_regular += 1;
                        }
                        ready = work.wait(ready).unwrap_or_else(|e| e.into_inner());
                        if load && !reserve {
                            ready.waiting_regular -= 1;
                        }
                    }
                };
                // Test only. Seven times of eight the recording is left lying
                // for whoever needs it first: the submission. The eighth time
                // it is taken and held, as by a thread the system stops.
                taken = taken.wrapping_add(1);
                let hold = stall.filter(|_| taken.is_multiple_of(8));
                if let Some(stall) = stall.filter(|_| hold.is_none()) {
                    std::thread::sleep(stall);
                }
                if rec.state.compare_exchange(QUEUED, RUNNING, Ordering::SeqCst, Ordering::Relaxed).is_ok() {
                    if let Some(stall) = hold {
                        std::thread::sleep(stall);
                    }
                    if diag {
                        queue_diag::BUSY.fetch_add(1, Ordering::Relaxed);
                    }
                    let _tail_guard = (tail_boost && i < MOST_THREADS).then(|| {
                        let epoch = WORKER_SLOTS[i].begin_recording();
                        let token = pack_owner(i, epoch);
                        rec.owner.store(token, Ordering::Release);
                        TailOwnerGuard { worker_idx: i, token, rec: &rec }
                    });
                    run(&rec);
                    drop(_tail_guard);
                    if diag {
                        queue_diag::BUSY.fetch_sub(1, Ordering::Relaxed);
                    }
                } else if diag {
                    queue_diag::STALE.fetch_add(1, Ordering::Relaxed);
                }
            }
        };
        std::thread::Builder::new().name(format!("xiaohu-thin-{i}")).spawn(worker)?;
        if diag {
            queue_diag::WORKERS.fetch_add(1, Ordering::Relaxed);
        }
        if reserve {
            held(&READY).has_reserve = true;
        }
        Ok(())
    })
}

fn start_workers(
    n: usize,
    load: bool,
    mut spawn: impl FnMut(usize, bool) -> std::io::Result<()>,
) -> Option<std::num::NonZeroUsize> {
    let mut started = 0;
    for i in 0..n {
        let reserve = load && started >= n.div_ceil(2);
        match spawn(i, reserve) {
            Ok(()) => started += 1,
            Err(e) => tracing::warn!(worker = i, error = %e, "deferred lists: a translating thread less"),
        }
    }
    std::num::NonZeroUsize::new(started)
}

/// Translates what is published of `rec`; the caller set its state to
/// RUNNING. Leaves it IDLE.
fn run(rec: &Arc<Rec>) {
    let before = TRANSLATING.replace(rec.list);
    let frame_before = crate::frame::set_override(0);
    let scope_before = crate::cardzones::title_records(None);
    // A table bind's replay sets this thread's fill note: on a title thread
    // (a submission, a reset, `XIAOHU_THIN_SELF`) the note of a fill it made
    // and has not bound yet is kept for its own bind.
    let note_before = crate::tablefill::swap_note((0, 0));
    loop {
        // SAFETY: this thread set the state to RUNNING; nobody else touches
        // the reader until it is IDLE again.
        let reader = unsafe { &mut *rec.reader.get() };
        crate::frame::set_override(reader.frame);
        crate::cardzones::title_records(reader.scope);
        if check::on() {
            check::piece(reader.frame);
        }
        let target = rec.published.load(Ordering::Acquire);
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| translate(rec, reader, target))).is_err() {
            crate::host::fail(format_args!("a thread that translates lists panicked"));
        }
        let total = reader.total;
        rec.translated.store(total, Ordering::SeqCst);
        // Idle before the waiters are told: one that needs more than this
        // finds the recording free and goes on with it, instead of sleeping
        // until its time is up.
        rec.state.store(IDLE, Ordering::SeqCst);
        if rec.waiters.load(Ordering::SeqCst) != 0 {
            let _g = held(&rec.lock);
            rec.moved.notify_all();
        }
        if rec.published.load(Ordering::SeqCst) > total
            && rec.state.compare_exchange(IDLE, RUNNING, Ordering::SeqCst, Ordering::Relaxed).is_ok()
        {
            continue;
        }
        break;
    }
    crate::tablefill::swap_note(note_before);
    crate::cardzones::title_records(scope_before);
    crate::frame::set_override(frame_before);
    TRANSLATING.set(before);
}

/// Waits until `rec` is translated up to `target` (at most what is
/// published), translating it here if no thread of ours has begun.
fn settle_rec(rec: &Arc<Rec>, target: u64) {
    let _hitch = crate::hitch::Kind::ThinSettle.enter();
    rec.demanded.store(true, Ordering::Release);
    loop {
        if rec.translated.load(Ordering::Acquire) >= target {
            return;
        }
        let state = rec.state.load(Ordering::Acquire);
        if state != RUNNING
            && rec.state.compare_exchange(state, RUNNING, Ordering::SeqCst, Ordering::Relaxed).is_ok()
        {
            run(rec);
            continue;
        }
        let guard = held(&rec.lock);
        rec.waiters.fetch_add(1, Ordering::SeqCst);
        if rec.translated.load(Ordering::SeqCst) < target && rec.state.load(Ordering::SeqCst) == RUNNING {
            let _ = rec.moved.wait_timeout(guard, std::time::Duration::from_millis(1));
        }
        rec.waiters.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The front of a title list, if its calls are written down.
fn front_of<'a>(this: This) -> Option<&'a mut Front> {
    if this.is_null() {
        return None;
    }
    // SAFETY: one of our lists; the front is made with it and freed with it.
    let front = unsafe { (*this.cast::<List>()).thin.load(Ordering::Relaxed) };
    // SAFETY: as above.
    (!front.is_null()).then(|| unsafe { &mut *front })
}

/// Before the layer touches title list `this` from outside its stream:
/// everything recorded into it so far is translated (here, if no thread of
/// ours has begun). Nothing on the thread that translates it.
pub(crate) fn settle_list(this: This) {
    settle_list_with(this, false);
}

/// Flush the stream for an external ray tracing build or dispatch.
pub(super) fn settle_for_rt(this: This) {
    settle_list_with(this, true);
}

fn settle_list_with(this: This, _rt: bool) {
    if TRANSLATING.get() == this as usize {
        return;
    }
    let Some(front) = front_of(this) else {
        return;
    };
    let Some(rec) = front.rec.clone() else {
        return;
    };
    #[cfg(feature = "diagnostics")]
    let mut rt_first = false;
    // Whoever is here has the list to itself: it may have been handed over
    // open, with its last calls not published and none made on this thread.
    let target = if front.open {
        #[cfg(feature = "diagnostics")]
        {
            rt_first = _rt && front.classify_whole && front.written > 0;
        }
        front.classify_whole = false;
        front.publish();
        front.written
    } else {
        rec.show_recorded()
    };
    if rec.translated.load(Ordering::Acquire) < target {
        let t0 = std::time::Instant::now();
        settle_rec(&rec, target);
        add(N::OtherWaits, 1);
        add(N::OtherUs, t0.elapsed().as_micros() as u64);
    }
    #[cfg(feature = "diagnostics")]
    if rt_first {
        let mut route = held(&rec.route);
        if *route == Some(Route::EarlyFed) {
            *route = Some(Route::Rt);
        }
    }
}

/// The queue submits `lists`: each translated to its end first, the
/// submitting thread translating those no thread of ours has begun.
pub(crate) fn submitted(lists: &[This]) {
    static INLINE_LATE: OnceLock<bool> = OnceLock::new();
    let inline_late = crate::perf_flags::env_bool_default_off(
        &INLINE_LATE,
        "XIAOHU_THIN_INLINE_LATE",
        "record a late thin list inline on its next reset",
    );
    submitted_with_policy(lists, inline_late);
}

fn submitted_with_policy(lists: &[This], inline_late: bool) {
    let t0 = std::time::Instant::now();
    add(N::Submissions, 1);
    let mut pending: Vec<(Arc<Rec>, u64)> = Vec::new();
    for &l in lists {
        let Some(front) = front_of(l) else {
            #[cfg(feature = "diagnostics")]
            if is_compute_list(l) {
                count_route(Route::DirectEnv);
            }
            continue;
        };
        let Some(rec) = front.rec.clone() else {
            #[cfg(feature = "diagnostics")]
            if is_compute_list(l) {
                count_route(Route::DirectEnv);
            }
            continue;
        };
        let target = if front.open {
            front.classify_whole = false;
            front.publish();
            front.written
        } else {
            rec.show_recorded()
        };
        if rec.translated.load(Ordering::Acquire) < target {
            rec.demanded.store(true, Ordering::Release);
            if inline_late {
                rec.late_at_submit.store(true, Ordering::Relaxed);
            }
            pending.push((rec, target));
        }
    }
    if pending.is_empty() {
        #[cfg(feature = "diagnostics")]
        count_submitted_routes(lists);
        if check::on() {
            check::submitted(lists);
        }
        report();
        return;
    }
    let _hitch = crate::hitch::Kind::ThinSettle.enter();
    let diag = queue_diag::enabled();
    let mut times = queue_diag::SubmitTimes::default();
    add(N::ListsBehind, pending.len() as u64);
    if SUBMIT_ORDER.load(Ordering::Relaxed) {
        held(&READY).prioritize(&pending);
    }
    let tail_boost_on = TAIL_BOOST_ON.load(Ordering::Relaxed);
    let mut tail_watch: Option<(usize, u64, std::time::Instant, bool)> = None;
    while !pending.is_empty() {
        // Those no thread has begun, here, in order.
        for (rec, target) in &pending {
            if rec.translated.load(Ordering::Acquire) >= *target {
                continue;
            }
            let state = rec.state.load(Ordering::Acquire);
            if state != RUNNING
                && rec.state.compare_exchange(state, RUNNING, Ordering::SeqCst, Ordering::Relaxed).is_ok()
            {
                let since = diag.then(std::time::Instant::now);
                run(rec);
                if let Some(since) = since {
                    if state == QUEUED {
                        times.queued += since.elapsed();
                    } else {
                        times.idle += since.elapsed();
                    }
                }
            }
        }
        pending.retain(|(rec, target)| rec.translated.load(Ordering::Acquire) < *target);
        if let Some((rec, target)) = pending.first() {
            let guard = held(&rec.lock);
            rec.waiters.fetch_add(1, Ordering::SeqCst);
            if rec.translated.load(Ordering::SeqCst) < *target && rec.state.load(Ordering::SeqCst) == RUNNING {
                let since = diag.then(std::time::Instant::now);
                let _ = rec.moved.wait_timeout(guard, std::time::Duration::from_millis(1));
                if let Some(since) = since {
                    times.running += since.elapsed();
                }
            }
            rec.waiters.fetch_sub(1, Ordering::SeqCst);
            if tail_boost_on && rec.translated.load(Ordering::Acquire) < *target {
                let owner_token = rec.owner.load(Ordering::Acquire);
                let rec_ptr = Arc::as_ptr(rec) as usize;
                if owner_token != 0 {
                    match tail_watch {
                        Some((p, t, since, attempted)) if p == rec_ptr && t == owner_token => {
                            if !attempted && since.elapsed() >= std::time::Duration::from_millis(TAIL_BOOST_STALL_MS) {
                                let _ = TAIL_BOOST.try_boost_with(
                                    rec,
                                    owner_token,
                                    &WORKER_SLOTS,
                                    set_worker_priority_os,
                                );
                                tail_watch = Some((p, t, since, true));
                            }
                        }
                        _ => {
                            tail_watch = Some((rec_ptr, owner_token, std::time::Instant::now(), false));
                        }
                    }
                } else {
                    tail_watch = None;
                }
            }
        }
    }
    let elapsed = t0.elapsed();
    if diag {
        times.record(elapsed);
    }
    add(N::SubmitUs, elapsed.as_micros() as u64);
    #[cfg(feature = "diagnostics")]
    count_submitted_routes(lists);
    if check::on() {
        check::submitted(lists);
    }
    report();
}

#[cfg(feature = "diagnostics")]
fn count_submitted_routes(lists: &[This]) {
    for &l in lists {
        let Some(front) = front_of(l) else { continue };
        let Some(rec) = front.rec.as_ref() else { continue };
        if rec.compute {
            let route = held(&rec.route).unwrap_or(Route::EarlyFed);
            count_route(route);
        }
    }
}

/// Before view descriptors `[dst, dst + len)` are written by the device
/// (`CopyDescriptorsSimple`, or a view made right there): if they fall in
/// persistent tables, every recording that bound one of those tables is
/// translated up to what it recorded so far, so its draws read the tables as
/// they were.
pub(crate) fn before_view_write(dst: u64, len: u64) {
    let mask = crate::tablefill::persistent_bits(dst, len);
    if mask != 0 {
        wait_for_tables(mask);
    }
}

/// Every recording that bound one of the persistent tables in `mask` is
/// translated up to what it recorded so far, whichever thread records it.
/// (Its front is not touched: that is its writer's, and once the recording is
/// closed the list may be reset or freed at any moment.)
fn wait_for_tables(mask: u128) {
    let pending: Vec<Arc<Rec>> = held(&TABLE_RECS)
        .iter()
        .filter(|r| r.table_bits() & mask != 0 && !r.done.load(Ordering::Acquire))
        .cloned()
        .collect();
    for rec in pending {
        let target = rec.show_recorded();
        if rec.translated.load(Ordering::Acquire) < target {
            let t0 = std::time::Instant::now();
            settle_rec(&rec, target);
            add(N::RewriteWaits, 1);
            add(N::RewriteUs, t0.elapsed().as_micros() as u64);
        }
    }
}

/// The thin tables, for `with_recording`'s check that an object is a list
/// of ours.
pub(super) fn is_thin_table(table: *const ()) -> bool {
    table == THIN_FUNCTIONS.0.as_ptr().cast() || table == NEWER_THIN_FUNCTIONS.0.as_ptr().cast()
}

/// The table for a new list.
pub(super) fn table_for(newer: bool) -> &'static Table<160> {
    if newer { &NEWER_THIN_FUNCTIONS } else { &THIN_FUNCTIONS }
}

// ---------------------------------------------------------------------------
// The calls, as words.

const NEXT: u16 = 0;
const FRAME: u16 = 1;
const SCOPE: u16 = 2;
const CLOSE: u16 = 3;
const TOPOLOGY: u16 = 4;
const VIEWPORTS: u16 = 5;
const SCISSORS: u16 = 6;
const BLEND_FACTOR: u16 = 7;
const STENCIL_REF: u16 = 8;
const DEPTH_BOUNDS: u16 = 9;
const QUAD_MASK: u16 = 10;
const HEAPS: u16 = 11;
const TABLE: u16 = 12;
const CONSTANT: u16 = 13;
const CONSTANTS: u16 = 14;
const CBV: u16 = 15;
const ROOT_VIEW: u16 = 16;
const INDEX_BUFFER: u16 = 17;
const VERTEX_BUFFERS: u16 = 18;
const TARGETS: u16 = 19;
const DRAW: u16 = 20;
const DRAW_INDEXED: u16 = 21;
const DISPATCH: u16 = 22;
const DISPATCH_X: u16 = 23;
const DISPATCH_MESH: u16 = 24;
const DISPATCH_MESH_X: u16 = 25;
const SET_PIPELINE: u16 = 26;
const BARRIER: u16 = 27;
const BARRIER_GROUPS: u16 = 28;
const COPY_BUFFER: u16 = 29;
const COPY_TEXTURE: u16 = 30;
const COPY_RESOURCE: u16 = 31;
const RESOLVE: u16 = 32;
const CLEAR_RTV: u16 = 33;
const CLEAR_DSV: u16 = 34;
const BEGIN_QUERY: u16 = 35;
const END_QUERY: u16 = 36;
const RESOLVE_QUERIES: u16 = 37;
const EXECUTE_INDIRECT: u16 = 38;
const COPY_MEMORY: u16 = 39;
const WRITE32: u16 = 40;
const WRITE64: u16 = 41;
const WAIT32: u16 = 42;
const WAIT64: u16 = 43;
const SYNC_CACHE: u16 = 44;
const SYNC_WAIT: u16 = 45;
const UPLOAD: u16 = 46;
const MARKER: u16 = 47;
const RESET: u16 = 48;
/// Hair colour-table copy with CPU footprint bytes snapshotted on the recording
/// thread (`XIAOHU_HAIR_TABLE_SNAPSHOT=1`).
const COPY_TEXTURE_SNAPSHOT: u16 = 49;
/// Marks of `XIAOHU_THIN_CHECK=1` before a draw and before a table's bind
/// ([`check`]); no calls.
const CHECK_TABLES: u16 = 50;
const CHECK_FILL: u16 = 51;

struct HairCopySnapshot(Box<[u8]>);

/// Frees any `UPLOAD`, `MARKER`, or `COPY_TEXTURE_SNAPSHOT` boxes in
/// untranslated words of a stream dropped before translation finished.
fn drop_untranslated(mut block: *mut Block, mut pos: usize, mut total: u64, written: u64) {
    while total < written && !block.is_null() {
        // SAFETY: words written by this Front before drop/end.
        let head = unsafe { (*block).words.add(pos).read() };
        let (op, len) = ((head & 0xffff) as u16, (head >> 16) as usize);
        if op == NEXT {
            // SAFETY: NEXT links to the following block.
            block = unsafe { (*block).next.load(Ordering::Acquire) };
            pos = 0;
            total += 1;
            continue;
        }
        // SAFETY: header covers `len` payload words inside this block.
        let w = unsafe { std::slice::from_raw_parts((*block).words.add(pos + 1), len) };
        pos += 1 + len;
        total += 1 + len as u64;
        if op == UPLOAD && !w.is_empty() && w[0] != 0 {
            // SAFETY: owned `Box<Upload>` written by `t_allocate_upload`.
            unsafe { drop(Box::from_raw(w[0] as *mut Upload)) };
        } else if op == MARKER && !w.is_empty() && w[0] != 0 {
            // SAFETY: owned `Box<DecodedMarker>` written by `marker`.
            unsafe { drop(Box::from_raw(w[0] as *mut crate::pix::DecodedMarker)) };
        } else if op == COPY_TEXTURE_SNAPSHOT && !w.is_empty() && w[0] != 0 {
            // SAFETY: owned `Box<HairCopySnapshot>` written by `t_copy_texture_region`.
            unsafe { drop(Box::from_raw(w[0] as *mut HairCopySnapshot)) };
        }
    }
}

/// Transfers owned `UPLOAD` blocks borrowed during a clean speculative compute
/// pass onto `this`'s `uploads` list.
fn take_uploads_blocks(this: This, mut block: *mut Block, mut pos: usize, mut total: u64, target: u64) {
    // SAFETY: `this` is exclusively owned by this translating thread.
    let uploads = unsafe { &(*this.cast::<List>()).uploads };
    let mut list_uploads = None;
    while total < target && !block.is_null() {
        // SAFETY: published words of a live block.
        let head = unsafe { (*block).words.add(pos).read() };
        let (op, len) = ((head & 0xffff) as u16, (head >> 16) as usize);
        if op == NEXT {
            // SAFETY: NEXT links to the following block.
            block = unsafe { (*block).next.load(Ordering::Acquire) };
            pos = 0;
            total += 1;
            continue;
        }
        // SAFETY: published words of a live block.
        let w = unsafe { std::slice::from_raw_parts((*block).words.add(pos + 1), len) };
        pos += 1 + len;
        total += 1 + len as u64;
        if op == UPLOAD && !w.is_empty() && w[0] != 0 {
            // SAFETY: made by `t_allocate_upload`, borrowed during speculative pass.
            let Upload { block: bytes, .. } = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            list_uploads
                .get_or_insert_with(|| uploads.lock().unwrap_or_else(|e| e.into_inner()))
                .push(bytes);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Route {
    Native,
    Idle,
    EarlyFed,
    GraphicsCmd,
    LegacyBarrier,
    Indirect,
    #[cfg(feature = "diagnostics")]
    Rt,
    Copyback,
    #[cfg(feature = "diagnostics")]
    DirectEnv,
}

impl Route {
    fn native(self) -> bool {
        matches!(self, Self::Native | Self::Idle)
    }
}

#[cfg(feature = "diagnostics")]
type RouteCounts = [AtomicU64; Route::DirectEnv as usize + 1];

#[cfg(feature = "diagnostics")]
static ROUTES: RouteCounts = [const { AtomicU64::new(0) }; Route::DirectEnv as usize + 1];

#[cfg(feature = "diagnostics")]
fn count_route(route: Route) {
    ROUTES[route as usize].fetch_add(1, Ordering::Relaxed);
}

/// Submitted compute title lists since the previous report, including repeats.
#[cfg(feature = "diagnostics")]
pub(crate) fn report_routes() {
    let [native, idle, early, graphics, barriers, indirect, rt, copy, env] =
        ROUTES.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    let [dispatch, single, gfx, invalid, payload, split, alias, unknown, resource, twin, uav, state, after_i, after_b] =
        DETAILS.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
    tracing::debug!(
        "compute scan: indirect_dispatch={dispatch} indirect_single={single} indirect_graphics={gfx} indirect_invalid={invalid} blocked_after_indirect={after_i} blocked_after_legacy={after_b} legacy_barrier payload={payload} split={split} alias={alias} unknown={unknown} resource={resource} twin={twin} texture_uav={uav} state={state}"
    );
    tracing::debug!(
        "compute lists: native={} DIRECT early_fed={early} graphics_cmd={graphics} legacy_barrier={barriers} indirect={indirect} rt={rt} copyback={copy} direct_env={env}",
        native + idle
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Detail {
    Dispatch,
    Single,
    Graphics,
    Invalid,
    Payload,
    Split,
    Alias,
    Unknown,
    Resource,
    Twin,
    TextureUav,
    State,
    #[cfg(feature = "diagnostics")]
    AfterIndirect,
    #[cfg(feature = "diagnostics")]
    AfterLegacy,
}

#[cfg(feature = "diagnostics")]
static DETAILS: [AtomicU64; Detail::AfterLegacy as usize + 1] = [const { AtomicU64::new(0) }; Detail::AfterLegacy as usize + 1];

#[cfg(feature = "diagnostics")]
fn detail(reason: Detail) {
    DETAILS[reason as usize].fetch_add(1, Ordering::Relaxed);
}

fn compute_indirect(words: &[u64]) -> Detail {
    let &[sig, max, arguments, offset, count, count_offset] = words else { return Detail::Invalid };
    let Ok(max) = u32::try_from(max) else { return Detail::Invalid };
    let Some((stride, args)) = crate::signature::layout(sig as This) else { return Detail::Invalid };
    let Some(bytes) = super::indirect_record_bytes(args, stride, max.max(1)) else { return Detail::Invalid };
    let kind = args[0][0];
    if super::host_argument(kind) != 2 {
        return Detail::Graphics;
    }
    if max != 0
        && (bytes > u64::from(u32::MAX)
            || super::indirect_address(arguments as This, offset, bytes).is_none()
            || (count != 0 && super::indirect_address(count as This, count_offset, 4).is_none()))
    {
        return Detail::Invalid;
    }
    if kind == 105 { Detail::Single } else { Detail::Dispatch }
}

fn compute_transition(states: [u32; 2], buffer: bool) -> bool {
    const COMPUTE_TEXTURE_STATES: u32 = 0x008 | 0x040 | 0x400 | 0x800;
    const COMPUTE_BUFFER_STATES: u32 = COMPUTE_TEXTURE_STATES | 1 | 0x200;
    let mask = if buffer { COMPUTE_BUFFER_STATES } else { COMPUTE_TEXTURE_STATES };
    // state_layout folds PIXEL_SHADER_RESOURCE into the same layout as non-pixel.
    states.into_iter().all(|s| s & !mask == 0 && (s & 0x408 == 0 || s.is_power_of_two()))
        && (buffer || crate::barriers::compute_layouts(states.map(crate::barriers::state_layout)))
}

/// Whether a list of the compute type takes the title's barriers as they are.
pub(super) fn compute_barriers(barriers: &[Barrier]) -> bool {
    compute_legacy_of(barriers).is_ok()
}

fn compute_legacy(words: &[u64]) -> Result<(), Detail> {
    compute_legacy_of(Barrier::decode(words).ok_or(Detail::Payload)?)
}

fn compute_legacy_of(barriers: &[Barrier]) -> Result<(), Detail> {
    for b in barriers {
        if b.flags != 0 {
            return Err(Detail::Split);
        }
        match b.kind {
            1 => return Err(Detail::Alias),
            2 if b.first.is_null() => continue,
            0 | 2 => {}
            _ => return Err(Detail::Unknown),
        }
        if !crate::resource::is_resource(b.first) {
            return Err(Detail::Resource);
        }
        let buffer = crate::resource::buffer_bytes(b.first).is_some();
        let texture = if buffer {
            None
        } else {
            let (_, desc) = crate::resource::texture_memory(b.first).ok_or(Detail::Resource)?;
            if crate::resource::depth_and_unordered(b.first) {
                return Err(Detail::Twin);
            }
            if b.kind == 2 {
                return Err(Detail::TextureUav);
            }
            Some(desc)
        };
        if b.kind == 0 {
            let states = [(b.second >> 32) as u32, b.last as u32];
            if !compute_transition(states, buffer) {
                return Err(Detail::State);
            }
            if (states[0] | states[1]) & 0x008 != 0 && texture.is_some_and(|desc| desc.flags() & 0x4 == 0) {
                return Err(Detail::TextureUav);
            }
        }
    }
    Ok(())
}

/// Classifies a published stream from `first` up to `target` before Reset.
/// A list cannot change type after Reset, so only a complete recording ending
/// at `CLOSE` with compute-safe commands and barriers is eligible.
fn classify_blocks(block: *mut Block, target: u64) -> Route {
    #[cfg(feature = "diagnostics")]
    let mut allowed = [false; 2];
    let route = scan_blocks(
        block,
        target,
        #[cfg(feature = "diagnostics")]
        &mut allowed,
    );
    #[cfg(feature = "diagnostics")]
    if !route.native() {
        if allowed[0] {
            detail(Detail::AfterIndirect);
        }
        if allowed[1] {
            detail(Detail::AfterLegacy);
        }
    }
    route
}

fn scan_blocks(mut block: *mut Block, target: u64, #[cfg(feature = "diagnostics")] allowed: &mut [bool; 2]) -> Route {
    #[cfg(feature = "diagnostics")]
    if crate::passrec::on() {
        return Route::DirectEnv;
    }
    let mut pos = 0usize;
    let mut total = 0u64;
    let mut route = Route::Idle;
    while total < target && !block.is_null() {
        // SAFETY: published words of a live block.
        let head = unsafe { (*block).words.add(pos).read() };
        let (op, len) = ((head & 0xffff) as u16, (head >> 16) as usize);
        if op == NEXT {
            // SAFETY: NEXT links to the following block.
            block = unsafe { (*block).next.load(Ordering::Acquire) };
            pos = 0;
            total += 1;
            continue;
        }
        if total + 1 + len as u64 > target {
            return Route::EarlyFed;
        }
        // SAFETY: published words of a live block.
        let w = unsafe { std::slice::from_raw_parts((*block).words.add(pos + 1), len) };
        pos += 1 + len;
        total += 1 + len as u64;
        match op {
            CLOSE if total == target => return route,
            FRAME | SCOPE | RESET | UPLOAD | HEAPS | CHECK_TABLES | CHECK_FILL => {}
            TABLE | CONSTANT | CONSTANTS | CBV | ROOT_VIEW if w.first().is_some_and(|v| v & 1 != 0) => {}
            BARRIER_GROUPS if compute_groups(w) => route = Route::Native,
            BARRIER => {
                if let Err(_reason) = compute_legacy(w) {
                    #[cfg(feature = "diagnostics")]
                    detail(_reason);
                    return Route::LegacyBarrier;
                }
                #[cfg(feature = "diagnostics")]
                {
                    allowed[1] = true;
                }
                route = Route::Native;
            }
            EXECUTE_INDIRECT => {
                let reason = compute_indirect(w);
                #[cfg(feature = "diagnostics")]
                detail(reason);
                if !matches!(reason, Detail::Dispatch | Detail::Single) {
                    return Route::Indirect;
                }
                #[cfg(feature = "diagnostics")]
                {
                    allowed[0] = true;
                }
                route = Route::Native;
            }
            COPY_TEXTURE | COPY_TEXTURE_SNAPSHOT | COPY_BUFFER | COPY_RESOURCE | COPY_MEMORY => return Route::Copyback,
            SET_PIPELINE | SYNC_CACHE => {}
            DISPATCH | DISPATCH_X | WRITE32 | WRITE64 | WAIT32 | WAIT64 | SYNC_WAIT => route = Route::Native,
            _ => return Route::GraphicsCmd,
        }
    }
    Route::EarlyFed
}

#[cfg(test)]
fn compute_stream_blocks(block: *mut Block, target: u64) -> bool {
    classify_blocks(block, target).native()
}

/// Validates a `BARRIER_GROUPS` packet encoded by `t_barrier_groups` for
/// execution on a native D3D12 COMPUTE command list.
fn compute_groups(w: &[u64]) -> bool {
    let [n, 1, rest @ ..] = w else { return false };
    let n = *n as usize;
    let Some((headers, mut records)) = rest.split_at_checked(2 * n) else { return false };
    for pair in headers.chunks_exact(2) {
        let head = pair[0];
        let given = pair[1];
        let (kind, count) = (head as u32, (head >> 32) as u32);
        if count == 0 {
            continue;
        }
        if given != 1 {
            return false;
        }
        let Some(bytes) = group_record_size(kind) else { return false };
        for _ in 0..count {
            let Some((record, tail)) = records.split_at_checked(bytes.div_ceil(8)) else { return false };
            if !crate::barriers::compute_record(kind, record) {
                return false;
            }
            records = tail;
        }
    }
    records.is_empty()
}

/// The bytes of `count` things at `items` (none if null).
fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

/// Words that hold a `T` (plain data).
const fn words_of<T>() -> usize {
    size_of::<T>().div_ceil(8)
}

/// The `T` at word `from` of `w` (plain data, copied out).
fn read_at<T: Copy>(w: &[u64], from: usize) -> T {
    assert!(from + words_of::<T>() <= w.len(), "a call's words are short");
    // SAFETY: in bounds (checked); plain data the writer copied there.
    unsafe { w.as_ptr().add(from).cast::<T>().read_unaligned() }
}

/// A pointer to `count` things at word `from` of `w` (null for none).
fn ptr_at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

/// An optional view record as words: present, then the record.
const RECORD_WORDS: usize = words_of::<RtvRecord>();
fn record_bytes(record: &Option<RtvRecord>) -> &[u8] {
    match record {
        Some(r) => bytes_of(std::ptr::from_ref(r), 1),
        None => &[],
    }
}
fn record_at(w: &[u64], present: bool, from: usize) -> Option<RtvRecord> {
    present.then(|| read_at::<RtvRecord>(w, from))
}

/// A `TARGETS` call's words: count, depth handle, depth present, depth
/// record, then per target its handle, present and record.
struct Targets {
    handles: Vec<u64>,
    views: Vec<Option<RtvRecord>>,
    depth: u64,
    depth_view: Option<RtvRecord>,
}

impl Targets {
    fn words(handles: &[u64], views: &[Option<RtvRecord>], depth: u64, depth_view: &Option<RtvRecord>) -> Vec<u64> {
        let step = 2 + RECORD_WORDS;
        let mut words = Vec::with_capacity(3 + RECORD_WORDS + handles.len() * step);
        words.extend_from_slice(&[handles.len() as u64, depth, u64::from(depth_view.is_some())]);
        push_record(&mut words, depth_view);
        for (&h, view) in handles.iter().zip(views) {
            words.extend_from_slice(&[h, u64::from(view.is_some())]);
            push_record(&mut words, view);
        }
        words
    }

    fn read(w: &[u64]) -> Targets {
        let count = w[0] as usize;
        let step = 2 + RECORD_WORDS;
        let (handles, views) = (0..count)
            .map(|i| {
                let at = 3 + RECORD_WORDS + i * step;
                (w[at], record_at(w, w[at + 1] != 0, at + 2))
            })
            .unzip();
        Targets { handles, views, depth: w[1], depth_view: record_at(w, w[2] != 0, 3) }
    }
}

/// A block handed out by [`allocate_upload`]: the list takes it in order.
struct Upload {
    block: Vec<u8>,
    at: u64,
    size: u64,
}

/// Adjacent draw packets may use a single GPU range if both consume all
/// their records. Independent GPU counts each truncate their own range.
fn merged_draw_max(a: &[u64], b: &[u64], stride: u32, bytes: u64) -> Option<u32> {
    if a[0] != b[0] || a[2] != b[2] || a[4] != 0 || b[4] != 0
        || a[1] == 0 || b[1] == 0 || stride == 0 || !stride.is_multiple_of(4) || !a[3].is_multiple_of(4)
    {
        return None;
    }
    let stride = u64::from(stride);
    let next = a[3].checked_add(a[1].checked_mul(stride)?)?;
    let end = next.checked_add(b[1].checked_mul(stride)?)?;
    if next != b[3] || end > bytes {
        return None;
    }
    u32::try_from(a[1].checked_add(b[1])?).ok()
}

/// Each indirect packet has six argument words after its header.
const INDIRECT_PACKET_WORDS: usize = 7;

impl Reader {
    fn following_indirect(&self, target: u64) -> impl Iterator<Item = &[u64; 6]> {
        let mut pos = self.pos;
        let mut left = target - self.total;
        std::iter::from_fn(move || {
            if left < INDIRECT_PACKET_WORDS as u64 {
                return None;
            }
            // SAFETY: target is published. NEXT has a header of its own
            // before the block changes; no packet straddles a block.
            let header = unsafe { (*self.block).words.add(pos) };
            if unsafe { header.read() } != (6u64 << 16 | u64::from(EXECUTE_INDIRECT)) {
                return None;
            }
            pos += INDIRECT_PACKET_WORDS;
            left -= INDIRECT_PACKET_WORDS as u64;
            // SAFETY: the header covers these six published words and
            // translation holds their recording alive.
            Some(unsafe { &*header.add(1).cast::<[u64; 6]>() })
        })
    }
}

fn merge_draws_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !cfg!(feature = "diagnostics") && xiaohu_core::switch::on("XIAOHU_EI_MERGE")
            && super::list_cut() == 0 && !crate::cardzones::is_on() && !crate::host::dred_on()
            && crate::perf_flags::fast_indirect() == crate::perf_flags::SwitchMode::On
            && crate::perf_flags::indirect_state_cache() && crate::perf_flags::opt_indirect_no_arc()
            && crate::perf_flags::bind_stage_skip().is_on()
    })
}

/// The number of compatible following packets, excluding the current call.
enum MergeRun {
    Executed(usize),
    Replay(usize),
}

fn try_merge_draws<const CAMERA: bool>(this: This, r: &Reader, target: u64, first: &[u64]) -> Option<MergeRun> {
    if first[4] != 0 {
        return None;
    }
    let mut following = r.following_indirect(target);
    let second = following.next()?;
    if first[0] != second[0] || first[2] != second[2] || second[4] != 0 {
        return None;
    }
    let (kind, stride, sig) = crate::signature::cached_single(first[0] as This)?;
    if kind == 2 || stride < crate::indirect::min_stride(kind)? || sig.get()?.is_none() {
        return None;
    }
    let (base, bytes) = crate::resource::buffer_bytes(first[2] as This)?;
    let bytes = bytes.min(u64::MAX - base as u64);
    let mut max = merged_draw_max(first, second, stride, bytes)?;
    let address = (base as u64).checked_add(first[3])?;
    let fed = crate::heapfeed::copy_holding(address, u64::from(max) * u64::from(stride))?;
    if !fed.offset(address).is_multiple_of(4) {
        return None;
    }
    let bytes = bytes.min(first[3].saturating_add(fed.left(address)));
    let mut combined: [u64; 6] = first.try_into().ok()?;
    let mut merged = None;
    super::with_state(this, |list, state| {
        if !state.can_merge_indirect_draws(list, kind) {
            return;
        }
        let mut extra = 1;
        for packet in following {
            combined[1] = u64::from(max);
            let Some(next) = merged_draw_max(&combined, packet, stride, bytes) else { break };
            max = next;
            extra += 1;
        }
        if state
            .execute_indirect_with_sig::<CAMERA>(list, (kind, stride, max), address, None, Some(sig))
            .ran()
        {
            for _ in 0..extra {
                crate::draw::add_drawn();
            }
            merged = Some(MergeRun::Executed(extra));
        } else {
            merged = Some(MergeRun::Replay(extra));
        }
    });
    merged
}

/// Finalizes a recording once its `CLOSE` op has been translated (and confirmed
/// not to need a compute->DIRECT replay).
fn finalize_close(rec: &Rec) {
    // A table writer that observes completion must see the translated close.
    rec.done.store(true, Ordering::Release);
    // `rec` is an `Arc`'s inside; unregistering compares pointers.
    let refs = std::mem::take(&mut *held(&rec.refs));
    if rec.registered.swap(false, Ordering::SeqCst) {
        held(&TABLE_RECS).retain(|x| !std::ptr::eq(Arc::as_ptr(x), rec));
    }
    release_refs(refs);
}

/// Runs the calls of `rec`'s stream up to `target` on its list.
fn translate(rec: &Rec, r: &mut Reader, target: u64) {
    if target <= r.total {
        return;
    }
    let this = rec.list as This;
    let (speculative, idle) = if rec.deferred_reset && !rec.native_decided.swap(true, Ordering::AcqRel) {
        let route = classify_blocks(rec.first, target);
        #[cfg(feature = "diagnostics")]
        {
            *held(&rec.route) = Some(route);
        }
        let compute = route.native() && !crate::queue_beside::one();
        super::ensure_host_kind(this, compute);
        (compute, route == Route::Idle)
    } else {
        (false, false)
    };
    if !speculative {
        let closed = translate_dispatch(rec, r, target, true);
        if closed {
            finalize_close(rec);
        }
        return;
    }
    let saved_block = r.block;
    let saved_pos = r.pos;
    let saved_total = r.total;
    let saved_frame = r.frame;
    let saved_scope = r.scope;
    let closed = translate_dispatch(rec, r, target, false);
    if super::compute_fallback(this) {
        #[cfg(feature = "diagnostics")]
        {
            *held(&rec.route) = Some(Route::GraphicsCmd);
        }
        super::discard_native_fallback(this, closed);
        r.block = saved_block;
        r.pos = saved_pos;
        r.total = saved_total;
        r.frame = saved_frame;
        r.scope = saved_scope;
        // (The first pass begins at the reset, with nothing bound.)
        r.fills.clear();
        crate::frame::set_override(saved_frame);
        crate::cardzones::title_records(saved_scope);
        let closed = translate_dispatch(rec, r, target, true);
        if closed {
            finalize_close(rec);
        }
    } else {
        take_uploads_blocks(this, saved_block, saved_pos, saved_total, target);
        if idle && closed {
            for part in super::host_lists_of(this) {
                part.mark_binding_only();
            }
        }
        if closed {
            finalize_close(rec);
        }
    }
}

fn translate_dispatch(rec: &Rec, r: &mut Reader, target: u64, consume_uploads: bool) -> bool {
    if !*xiaohu_core::mod_api::ENABLED {
        translate_mode::<false, false>(rec, r, target, consume_uploads)
    } else if *super::CAMERA_DUMP {
        translate_mode::<true, true>(rec, r, target, consume_uploads)
    } else {
        translate_mode::<true, false>(rec, r, target, consume_uploads)
    }
}

fn translate_mode<const CAMERA: bool, const DUMP: bool>(
    rec: &Rec,
    r: &mut Reader,
    target: u64,
    consume_uploads: bool,
) -> bool {
    let this = rec.list as This;
    // (Each draw is looked at by itself then.)
    let merge_draws = merge_draws_enabled() && !check::on();
    let mut closed = false;
    let merged = translate_packets::<DUMP>(
        r,
        target,
        merge_draws,
        |r, w| try_merge_draws::<CAMERA>(this, r, target, w),
        |r, op, w| {
            if call::<CAMERA, DUMP>(r, this, op, w, consume_uploads) {
                closed = true;
            }
            !consume_uploads && super::compute_fallback(this)
        },
    );
    if merged != 0 {
        add(N::IndirectCallsSaved, merged);
    }
    closed
}

fn translate_packets<const DUMP: bool>(
    r: &mut Reader,
    target: u64,
    merge_draws: bool,
    mut try_merge: impl FnMut(&Reader, &[u64]) -> Option<MergeRun>,
    mut ordinary: impl FnMut(&mut Reader, u16, &[u64]) -> bool,
) -> u64 {
    let mut replay_end = 0;
    let mut merged = 0;
    while r.total < target {
        // SAFETY: published words of a live block.
        let head = unsafe { (*r.block).words.add(r.pos).read() };
        let (op, len) = ((head & 0xffff) as u16, (head >> 16) as usize);
        if op == NEXT {
            // SAFETY: the writer linked the next block before publishing past this word.
            r.block = unsafe { (*r.block).next.load(Ordering::Acquire) };
            r.pos = 0;
            r.total += 1;
            continue;
        }
        // SAFETY: published words of a live block.
        let w = unsafe { std::slice::from_raw_parts((*r.block).words.add(r.pos + 1), len) };
        r.pos += 1 + len;
        r.total += 1 + len as u64;
        // A dump samples each original indirect call with its replay-time state.
        if !DUMP && merge_draws && op == EXECUTE_INDIRECT && r.total > replay_end {
            match try_merge(r, w) {
                Some(MergeRun::Executed(extra)) => {
                    let words = extra * INDIRECT_PACKET_WORDS;
                    r.pos += words;
                    r.total += words as u64;
                    merged += extra as u64;
                    continue;
                }
                // Replay the rejected packets individually without scanning their suffixes.
                Some(MergeRun::Replay(extra)) => replay_end = r.total + (extra * INDIRECT_PACKET_WORDS) as u64,
                None => {}
            }
        }
        if ordinary(r, op, w) {
            break;
        }
    }
    merged
}

fn call<const CAMERA: bool, const DUMP: bool>(
    r: &mut Reader,
    this: This,
    op: u16,
    w: &[u64],
    consume_uploads: bool,
) -> bool {
    let b = |i: usize| w[i] != 0;
    let lo = |i: usize| w[i] as u32;
    let hi = |i: usize| (w[i] >> 32) as u32;
    if !r.fills.is_empty() && check::reads_tables(op) {
        check::fills_now(&mut r.fills, op);
    }
    match op {
        FRAME => {
            r.frame = w[0];
            crate::frame::set_override(w[0]);
        }
        SCOPE => {
            r.scope = (w[0] != 0).then(|| {
                // SAFETY: a `&'static str` the writer split into address and length.
                unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(w[0] as *const u8, w[1] as usize)) }
            });
            crate::cardzones::title_records(r.scope);
        }
        CHECK_TABLES => check::tables_now(w),
        CHECK_FILL => check::bind(&mut r.fills, w),
        RESET => super::reset_list(this, w[0] as This),
        CLOSE => {
            super::close(this);
            return true;
        }
        TOPOLOGY => state::topology(this, lo(0)),
        VIEWPORTS => state::viewports(this, lo(0), ptr_at::<D3D12_VIEWPORT>(w, 1, w[0] as usize)),
        SCISSORS => state::scissors(this, lo(0), ptr_at::<RECT>(w, 1, w[0] as usize)),
        BLEND_FACTOR => state::blend_factor(this, ptr_at::<[f32; 4]>(w, 1, usize::from(b(0)))),
        STENCIL_REF => state::stencil_ref(this, lo(0)),
        DEPTH_BOUNDS => state::depth_bounds(this, f32::from_bits(lo(0)), f32::from_bits(hi(0))),
        QUAD_MASK => state::quad_mask(this, w[0]),
        HEAPS => state::heaps(this, lo(0), ptr_at::<This>(w, 1, w[0] as usize)),
        TABLE => {
            // w: compute | noted << 1, slot, handle, layout
            let (compute, noted) = (w[0] & 1 != 0, w[0] & 2 != 0);
            crate::tablefill::replay_note(w[2], if noted { w[3] } else { 0 });
            if compute {
                state::compute_table(this, lo(1), w[2]);
            } else {
                state::graphics_table(this, lo(1), w[2]);
            }
        }
        CONSTANT => {
            // w: compute, slot, value, offset
            if b(0) {
                state::compute_constant(this, lo(1), lo(2), lo(3));
            } else {
                state::graphics_constant(this, lo(1), lo(2), lo(3));
            }
        }
        CONSTANTS => {
            // w: compute, slot, count, offset, values
            let values = ptr_at::<u32>(w, 4, w[2] as usize);
            if b(0) {
                state::compute_constants(this, lo(1), lo(2), values, lo(3));
            } else {
                state::graphics_constants(this, lo(1), lo(2), values, lo(3));
            }
        }
        CBV => {
            if b(0) {
                state::compute_view(this, lo(1), w[2]);
            } else {
                state::graphics_view(this, lo(1), w[2]);
            }
        }
        ROOT_VIEW => {
            // w: compute, slot, address, size (taken at the call)
            let (compute, slot, address, size) = (b(0), lo(1), w[2], w[3]);
            state::root_view_sized(this, compute, slot, address, size);
        }
        INDEX_BUFFER => state::index_buffer(this, ptr_at::<IndexView>(w, 1, usize::from(b(0)))),
        VERTEX_BUFFERS => {
            // w: start, count, given, views
            let views = if b(2) { ptr_at::<VertexView>(w, 3, w[1] as usize) } else { std::ptr::null() };
            state::vertex_buffers_given(this, lo(0), lo(1), views, b(2));
        }
        TARGETS => {
            let t = Targets::read(w);
            state::targets_resolved(this, &t.handles, &t.views, t.depth, t.depth_view);
        }
        DRAW => state::draw_mode::<CAMERA>(this, lo(0), lo(1), lo(2), lo(3)),
        DRAW_INDEXED => state::draw_indexed_mode::<CAMERA>(this, lo(0), lo(1), lo(2), lo(3) as i32, lo(4)),
        DISPATCH => state::dispatch_mode::<CAMERA>(this, lo(0), lo(1), lo(2)),
        DISPATCH_X => super::dispatch_x_mode::<CAMERA>(this, lo(0), lo(1), lo(2), lo(3)),
        DISPATCH_MESH if DUMP => super::camera_mesh(this, lo(0), lo(1), lo(2)),
        DISPATCH_MESH => state::dispatch_mesh_mode::<CAMERA>(this, lo(0), lo(1), lo(2)),
        DISPATCH_MESH_X if DUMP => super::camera_mesh_x(this, lo(0), w[1], w[2], w[3]),
        DISPATCH_MESH_X => state::dispatch_mesh_x_mode::<CAMERA>(this, lo(0), w[1], w[2], w[3]),
        SET_PIPELINE => {
            let pipeline = w[0] as This;
            with_state(this, |list, s| s.set_pipeline_on(list, pipeline));
        }
        BARRIER => {
            // w: count, given, barriers. A zero-count call is preserved as a
            // flush marker even when the pointer is null.
            super::barrier(this, lo(0), if b(1) { ptr_at::<Barrier>(w, 2, w[0] as usize) } else { std::ptr::null() });
        }
        BARRIER_GROUPS => {
            // w: count, carried (0: groups null), then per group (kind |
            // count << 32, records given), then the records.
            let count = lo(0);
            match read_groups(w) {
                None => super::barrier_groups(this, count, std::ptr::null()),
                Some(groups) => super::barrier_groups(this, count, groups.as_ptr().cast()),
            }
        }
        COPY_BUFFER => super::copy_buffer_region(this, w[0] as This, w[1], w[2] as This, w[3], w[4]),
        COPY_TEXTURE => {
            // w: x, y, z, dst given, src given, box given, then each.
            let step = words_of::<CopyLocation>();
            let dst = if b(3) { ptr_at::<CopyLocation>(w, 6, 1) } else { std::ptr::null() };
            let src_at = 6 + if b(3) { step } else { 0 };
            let src = if b(4) { ptr_at::<CopyLocation>(w, src_at, 1) } else { std::ptr::null() };
            let box_at = src_at + if b(4) { step } else { 0 };
            let source_box = if b(5) { ptr_at::<[u32; 6]>(w, box_at, 1) } else { std::ptr::null() };
            super::copy_texture_region(this, dst, lo(0), lo(1), lo(2), src, source_box);
        }
        COPY_TEXTURE_SNAPSHOT => {
            // w: snapshot ptr, x, y, z, dst given, src given, box given, then each.
            // SAFETY: owned `Box<HairCopySnapshot>` written once by `t_copy_texture_region`.
            let snapshot = unsafe { Box::from_raw(w[0] as *mut HairCopySnapshot) };
            let step = words_of::<CopyLocation>();
            let dst = if b(4) { ptr_at::<CopyLocation>(w, 7, 1) } else { std::ptr::null() };
            let src_at = 7 + if b(4) { step } else { 0 };
            let src = if b(5) { ptr_at::<CopyLocation>(w, src_at, 1) } else { std::ptr::null() };
            let box_at = src_at + if b(5) { step } else { 0 };
            let source_box = if b(6) { ptr_at::<[u32; 6]>(w, box_at, 1) } else { std::ptr::null() };
            super::copy_texture_region_snapshot(
                this,
                dst,
                lo(1),
                lo(2),
                lo(3),
                src,
                source_box,
                Some(&snapshot.0),
            );
        }
        COPY_RESOURCE => super::copy_resource(this, w[0] as This, w[1] as This),
        RESOLVE => super::resolve(this, w[0] as This, lo(1), w[2] as This, lo(3), lo(4)),
        CLEAR_RTV => {
            // w: record present, color given, count, record, color, rects
            let record = record_at(w, b(0), 3);
            let color = if b(1) { ptr_at::<[f32; 4]>(w, 3 + RECORD_WORDS, 1) } else { std::ptr::null() };
            let rects_at = 3 + RECORD_WORDS + 2;
            super::clear_rtv_with(this, record, color, lo(2), ptr_at::<Rect>(w, rects_at, w[2] as usize));
        }
        CLEAR_DSV => {
            // w: record present, flags, depth, stencil, count, record, rects
            let record = record_at(w, b(0), 5);
            let rects_at = 5 + RECORD_WORDS;
            super::clear_dsv_with(
                this,
                record,
                lo(1),
                f32::from_bits(lo(2)),
                w[3] as u8,
                lo(4),
                ptr_at::<Rect>(w, rects_at, w[4] as usize),
            );
        }
        BEGIN_QUERY => super::begin_query(this, w[0] as This, lo(1), lo(2)),
        END_QUERY => super::end_query(this, w[0] as This, lo(1), lo(2)),
        RESOLVE_QUERIES => super::resolve_queries(this, w[0] as This, lo(1), lo(2), lo(3), w[4] as This, w[5]),
        EXECUTE_INDIRECT if DUMP => super::camera_indirect(this, w[0] as This, lo(1), w[2] as This, w[3], w[4] as This, w[5]),
        EXECUTE_INDIRECT => super::execute_indirect_mode::<CAMERA>(this, w[0] as This, lo(1), w[2] as This, w[3], w[4] as This, w[5]),
        COPY_MEMORY => super::copy_memory(this, w[0], w[1], w[2], lo(3)),
        WRITE32 => super::write32(this, w[0], lo(1), lo(2), lo(3)),
        WRITE64 => super::write64(this, w[0], w[1], lo(2), lo(3)),
        WAIT32 => super::wait_value(this, w[0], lo(1), lo(2), lo(3), lo(4)),
        WAIT64 => super::wait_value64(this, w[0], lo(1), w[2]),
        SYNC_CACHE => super::sync_cache(this, lo(0), lo(1), w[2], w[3]),
        SYNC_WAIT => super::sync_wait(this, lo(0), lo(1), w[2], w[3]),
        UPLOAD => {
            if consume_uploads {
                // SAFETY: made by `t_allocate_upload`, named once.
                let Upload { block, at, size } = *unsafe { Box::from_raw(w[0] as *mut Upload) };
                // SAFETY: the list this thread translates.
                let uploads = unsafe { &(*this.cast::<List>()).uploads };
                uploads.lock().unwrap_or_else(|e| e.into_inner()).push(block);
                with_state(this, |_, s| s.upload_block(at, size));
            } else {
                // SAFETY: borrowed during a speculative compute pass; owned until
                // `take_uploads_blocks` or a DIRECT replay consumes it once.
                let Upload { at, size, .. } = unsafe { &*(w[0] as *const Upload) };
                with_state(this, |_, s| s.upload_block(*at, *size));
            }
        }
        MARKER => {
            // SAFETY: made by the marker methods below, named once.
            let marker = *unsafe { Box::from_raw(w[0] as *mut crate::pix::DecodedMarker) };
            super::apply_pix_marker_if(this, marker, true);
        }
        _ => {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::error!(op, "deferred lists: a call of no known kind (said once)"));
        }
    }
    false
}

/// `D3D12_BARRIER_GROUP` as `crate::barriers` reads it.
#[repr(C)]
struct GroupCopy {
    kind: u32,
    count: u32,
    records: *const u8,
}
const _: () = assert!(size_of::<GroupCopy>() == 16);

/// The groups of a `BARRIER_GROUPS` call's words, pointing into them (none:
/// the title passed null groups or too many).
fn read_groups(w: &[u64]) -> Option<Vec<GroupCopy>> {
    if w[1] == 0 {
        return None;
    }
    let n = w[0] as usize;
    let mut groups: Vec<GroupCopy> = Vec::with_capacity(n);
    let mut from = 2 + 2 * n;
    for k in 0..n {
        let (head, given) = (w[2 + 2 * k], w[3 + 2 * k]);
        let (kind, records) = (head as u32, (head >> 32) as u32);
        let bytes = if given == 1 { group_record_size(kind).unwrap_or(0) * records as usize } else { 0 };
        let at: *const u8 = match given {
            0 => std::ptr::null(),
            1 if bytes > 0 => w[from..].as_ptr().cast(),
            // Given and never read (`crate::barriers` takes the group as a
            // full barrier by its kind or count): any non-null place.
            _ => std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast(),
        };
        groups.push(GroupCopy { kind, count: records, records: at });
        from += bytes.div_ceil(8);
    }
    Some(groups)
}

/// A group's record size by kind (global, texture, buffer), as
/// `crate::barriers` reads them.
fn group_record_size(kind: u32) -> Option<usize> {
    match kind {
        0 => Some(16),
        1 => Some(64),
        2 => Some(40),
        _ => None,
    }
}
/// `crate::barriers`' limits: past them a call or group is taken as a full
/// barrier without its records being read.
const MOST_GROUPS: u32 = 256;
const MOST_RECORDS: u32 = 1024;

// ---------------------------------------------------------------------------
// The methods that write their calls down.

/// The front of an open recording of `this`, or (not open: a call outside
/// a recording, as the title may make) none, after the list is settled: the
/// caller then makes the call at once, as without the switch.
#[inline]
fn open_front<'a>(this: This) -> Option<&'a mut Front> {
    let front = front_of(this)?;
    front.rec.as_ref()?;
    if front.open {
        return Some(front);
    }
    settle_list(this);
    None
}

macro_rules! plain {
    ($($name:ident = $was:expr, $op:ident, ($($a:ident: $t:ty),*) => [$($w:expr),*] $(, retain($($r:ident),*))?;)*) => {
        $(extern "system" fn $name(this: This $(, $a: $t)*) {
            let Some(f) = open_front(this) else {
                return ($was)(this $(, $a)*);
            };
            $($(f.retain($r);)*)?
            f.put($op, &[$($w),*], &[]);
        })*
    };
}

plain! {
    t_topology = state::topology, TOPOLOGY, (v: u32) => [u64::from(v)];
    t_stencil_ref = state::stencil_ref, STENCIL_REF, (v: u32) => [u64::from(v)];
    t_depth_bounds = state::depth_bounds, DEPTH_BOUNDS, (min: f32, max: f32) => [u64::from(min.to_bits()) | u64::from(max.to_bits()) << 32];
    t_quad_mask = state::quad_mask, QUAD_MASK, (mask: u64) => [mask];
    t_compute_constant = state::compute_constant, CONSTANT, (slot: u32, value: u32, offset: u32) => [1, u64::from(slot), u64::from(value), u64::from(offset)];
    t_graphics_constant = state::graphics_constant, CONSTANT, (slot: u32, value: u32, offset: u32) => [0, u64::from(slot), u64::from(value), u64::from(offset)];
    t_compute_view = state::compute_view, CBV, (slot: u32, address: u64) => [1, u64::from(slot), address];
    t_graphics_view = state::graphics_view, CBV, (slot: u32, address: u64) => [0, u64::from(slot), address];
    t_draw = super::LIST_MODE.draw(), DRAW, (vertices: u32, instances: u32, first: u32, first_instance: u32) => [u64::from(vertices), u64::from(instances), u64::from(first), u64::from(first_instance)];
    t_draw_indexed = super::LIST_MODE.draw_indexed(), DRAW_INDEXED, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32) => [u64::from(indices), u64::from(instances), u64::from(first), u64::from(base as u32), u64::from(first_instance)];
    t_dispatch = super::LIST_MODE.dispatch(), DISPATCH, (x: u32, y: u32, z: u32) => [u64::from(x), u64::from(y), u64::from(z)];
    t_dispatch_x = super::LIST_MODE.dispatch_x(), DISPATCH_X, (x: u32, y: u32, z: u32, flags: u32) => [u64::from(x), u64::from(y), u64::from(z), u64::from(flags)];
    t_dispatch_mesh = super::LIST_MODE.dispatch_mesh(), DISPATCH_MESH, (x: u32, y: u32, z: u32) => [u64::from(x), u64::from(y), u64::from(z)];
    t_dispatch_mesh_x = super::LIST_MODE.dispatch_mesh_x(), DISPATCH_MESH_X, (x: u32, flags: u64, indirect: u64, payload: u64) => [u64::from(x), flags, indirect, payload];
    t_copy_buffer_region = super::copy_buffer_region, COPY_BUFFER, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64) => [dst as u64, dst_offset, src as u64, src_offset, len], retain(dst, src);
    t_copy_resource = super::copy_resource, COPY_RESOURCE, (dst: This, src: This) => [dst as u64, src as u64], retain(dst, src);
    t_resolve = super::resolve, RESOLVE, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32) => [dst as u64, u64::from(dst_sub), src as u64, u64::from(src_sub), u64::from(format)], retain(dst, src);
    t_begin_query = super::begin_query, BEGIN_QUERY, (heap: This, kind: u32, index: u32) => [heap as u64, u64::from(kind), u64::from(index)], retain(heap);
    t_end_query = super::end_query, END_QUERY, (heap: This, kind: u32, index: u32) => [heap as u64, u64::from(kind), u64::from(index)], retain(heap);
    t_resolve_queries = super::resolve_queries, RESOLVE_QUERIES, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64) => [heap as u64, u64::from(kind), u64::from(first), u64::from(count), buffer as u64, offset], retain(heap, buffer);
    t_execute_indirect = super::LIST_MODE.execute_indirect(), EXECUTE_INDIRECT, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64) => [signature as u64, u64::from(max), arguments as u64, offset, count as u64, count_offset], retain(signature, arguments, count);
    t_copy_memory = super::copy_memory, COPY_MEMORY, (dst: u64, src: u64, len: u64, flags: u32) => [dst, src, len, u64::from(flags)];
    t_write32 = super::write32, WRITE32, (address: u64, value: u32, flush: u32, flags: u32) => [address, u64::from(value), u64::from(flush), u64::from(flags)];
    t_write64 = super::write64, WRITE64, (address: u64, value: u64, flush: u32, flags: u32) => [address, value, u64::from(flush), u64::from(flags)];
    t_wait_value = super::wait_value, WAIT32, (address: u64, comparison: u32, reference: u32, mask: u32, flags: u32) => [address, u64::from(comparison), u64::from(reference), u64::from(mask), u64::from(flags)];
    t_wait_value64 = super::wait_value64, WAIT64, (address: u64, comparison: u32, reference: u64) => [address, u64::from(comparison), reference];
    t_sync_cache = super::sync_cache, SYNC_CACHE, (flags: u32, control: u32, address: u64, size: u64) => [u64::from(flags), u64::from(control), address, size];
    t_sync_wait = super::sync_wait, SYNC_WAIT, (flags: u32, control: u32, address: u64, size: u64) => [u64::from(flags), u64::from(control), address, size];
}

extern "system" fn t_copy_resource_x(this: This, dst: This, src: This, _flags: u32) {
    t_copy_resource(this, dst, src);
}

extern "system" fn t_close(this: This) -> HRESULT {
    let Some(f) = open_front(this) else {
        return super::close(this);
    };
    // The objects held go with the recording, released when its close is
    // translated.
    let refs = std::mem::take(&mut f.refs);
    held(&f.rec().refs).extend(refs);
    f.classify_whole = false;
    f.raw(CLOSE, &[], &[]);
    f.open = false;
    f.kick();
    S_OK
}

extern "system" fn t_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    let Some(front) = front_of(this) else {
        return super::reset(this, allocator, pipeline);
    };
    // What was recorded before is translated (a list reset unsubmitted is
    // translated as it was at its calls), then the reset is made here, at
    // once, as without the switch.
    settle_list(this);
    let inline = !front.native_compute && front.rec.as_ref().is_some_and(|rec| rec.late_at_submit.load(Ordering::Relaxed));
    front.end();
    if front.native_compute {
        front.begin_native_compute(this, pipeline);
        return S_OK;
    }
    let hr = super::reset(this, allocator, pipeline);
    // Without a stream the thin methods use their ordinary inline implementations.
    // The following reset probes deferred recording again. Outside the chosen
    // phases the list is recorded at its calls, as without the switch.
    if !inline && chosen_here() {
        front.begin(this);
    }
    hr
}

extern "system" fn t_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    t_reset(this, allocator, pipeline)
}

extern "system" fn t_release(this: This) -> u32 {
    // Only the decrement knows which release is last. Settle before Drop
    // takes the front pointer that a translating close can still read.
    object::release_boxed_held::<List, _>(this, || settle_list(this))
}

extern "system" fn t_set_pipeline(this: This, pipeline: This) {
    let Some(f) = open_front(this) else {
        return super::set_pipeline(this, pipeline);
    };
    // (Noted for the compilers at the call, as before.)
    crate::pipeline::bound(pipeline);
    f.retain(pipeline);
    f.put(SET_PIPELINE, &[pipeline as u64], &[]);
}

extern "system" fn t_viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let Some(f) = open_front(this) else {
        return state::viewports(this, count, items);
    };
    let count = if items.is_null() { 0 } else { count };
    f.put(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}

extern "system" fn t_scissors(this: This, count: u32, items: *const RECT) {
    let Some(f) = open_front(this) else {
        return state::scissors(this, count, items);
    };
    let count = if items.is_null() { 0 } else { count };
    f.put(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}

extern "system" fn t_blend_factor(this: This, factor: *const [f32; 4]) {
    let Some(f) = open_front(this) else {
        return state::blend_factor(this, factor);
    };
    let given = !factor.is_null();
    f.put(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}

extern "system" fn t_heaps(this: This, count: u32, items: *const This) {
    let Some(f) = open_front(this) else {
        return state::heaps(this, count, items);
    };
    let count = if items.is_null() { 0 } else { count };
    for &heap in bytes_as::<This>(items, count as usize) {
        f.retain(heap);
    }
    f.put(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}

/// `count` things at `items` as a slice (none if null).
fn bytes_as<'a, T>(items: *const T, count: usize) -> &'a [T] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items, count) }
}

fn table(this: This, compute: bool, slot: u32, handle: u64) {
    let Some(f) = open_front(this) else {
        return if compute { state::compute_table(this, slot, handle) } else { state::graphics_table(this, slot, handle) };
    };
    // The note of the fill this thread made just before, taken now (it is
    // this thread's), as the bind would have taken it.
    let noted = crate::tablefill::noted(handle);
    if noted.is_none() {
        f.bound_table(handle);
    }
    if check::on() {
        f.put(CHECK_FILL, &check::fill(compute, slot, handle, noted), &[]);
    }
    f.put(
        TABLE,
        &[u64::from(compute) | u64::from(noted.is_some()) << 1, u64::from(slot), handle, noted.unwrap_or(0)],
        &[],
    );
}
extern "system" fn t_compute_table(this: This, slot: u32, handle: u64) {
    table(this, true, slot, handle);
}
extern "system" fn t_graphics_table(this: This, slot: u32, handle: u64) {
    table(this, false, slot, handle);
}

fn constants(this: This, compute: bool, slot: u32, count: u32, values: *const u32, offset: u32) {
    let Some(f) = open_front(this) else {
        return if compute {
            state::compute_constants(this, slot, count, values, offset)
        } else {
            state::graphics_constants(this, slot, count, values, offset)
        };
    };
    let count = if values.is_null() { 0 } else { count };
    f.put(
        CONSTANTS,
        &[u64::from(compute), u64::from(slot), u64::from(count), u64::from(offset)],
        &[bytes_of(values, count as usize)],
    );
}
extern "system" fn t_compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, true, slot, count, values, offset);
}
extern "system" fn t_graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, false, slot, count, values, offset);
}

/// A root shader resource or unordered access view, with the size the
/// engine's setter stored on this thread, taken now.
fn root_view(this: This, compute: bool, uav: bool, slot: u32, address: u64) {
    let Some(f) = open_front(this) else {
        return match (compute, uav) {
            (true, false) => state::compute_srv(this, slot, address),
            (false, false) => state::graphics_srv(this, slot, address),
            (true, true) => state::compute_uav(this, slot, address),
            (false, true) => state::graphics_uav(this, slot, address),
        };
    };
    let size = state::root_size_now(compute, uav, slot, address);
    f.put(ROOT_VIEW, &[u64::from(compute), u64::from(slot), address, size], &[]);
}
extern "system" fn t_compute_srv(this: This, slot: u32, address: u64) {
    root_view(this, true, false, slot, address);
}
extern "system" fn t_graphics_srv(this: This, slot: u32, address: u64) {
    root_view(this, false, false, slot, address);
}
extern "system" fn t_compute_uav(this: This, slot: u32, address: u64) {
    root_view(this, true, true, slot, address);
}
extern "system" fn t_graphics_uav(this: This, slot: u32, address: u64) {
    root_view(this, false, true, slot, address);
}

extern "system" fn t_index_buffer(this: This, view: *const IndexView) {
    let Some(f) = open_front(this) else {
        return state::index_buffer(this, view);
    };
    let given = !view.is_null();
    f.put(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}

extern "system" fn t_vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let Some(f) = open_front(this) else {
        return state::vertex_buffers(this, start, count, views);
    };
    let given = !views.is_null();
    f.put(
        VERTEX_BUFFERS,
        &[u64::from(start), u64::from(count), u64::from(given)],
        &[bytes_of(views, if given { count as usize } else { 0 })],
    );
}

extern "system" fn t_targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let Some(f) = open_front(this) else {
        return state::targets(this, count, handles, one_range, depth);
    };
    // The handles as the method takes them, then each one's view as it is
    // now (the title may write the slot again at once).
    let handles: Vec<u64> = state::target_handles(count, handles, one_range);
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let depth_view = crate::descriptor::dsv_record(depth);
    let views: Vec<Option<RtvRecord>> = handles.iter().map(|&h| crate::descriptor::rtv_record(h)).collect();
    f.retain_view(&depth_view);
    for view in &views {
        f.retain_view(view);
    }
    f.put(TARGETS, &Targets::words(&handles, &views, depth, &depth_view), &[]);
}

/// A record's words (zeros for none), always [`RECORD_WORDS`] of them.
fn push_record(words: &mut Vec<u64>, record: &Option<RtvRecord>) {
    let from = words.len();
    words.resize(from + RECORD_WORDS, 0);
    let bytes = record_bytes(record);
    // SAFETY: the words just made hold the record's bytes.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), words[from..].as_mut_ptr().cast::<u8>(), bytes.len()) };
}

extern "system" fn t_barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    let Some(f) = open_front(this) else {
        return super::barrier(this, count, barriers);
    };
    let given = !barriers.is_null();
    let items = bytes_as(barriers, if given { count as usize } else { 0 });
    for b in items {
        f.retain(b.first);
        if b.kind == 1 {
            f.retain(b.second as This);
        }
    }
    f.put(BARRIER, &[u64::from(count), u64::from(given)], &[bytes_of(barriers, items.len())]);
    0
}

extern "system" fn t_barrier_groups(this: This, count: u32, groups: *const u8) {
    let Some(f) = open_front(this) else {
        return super::barrier_groups(this, count, groups);
    };
    // As `crate::barriers` reads them: null groups or too many, a full
    // barrier read from nothing.
    if groups.is_null() || count > MOST_GROUPS {
        f.put(BARRIER_GROUPS, &[u64::from(count), 0], &[]);
        return;
    }
    let gs = bytes_as(groups.cast::<GroupCopy>(), count as usize);
    let mut words = Vec::with_capacity(2 + 2 * gs.len());
    words.extend_from_slice(&[u64::from(count), 1]);
    let mut blobs: Vec<&[u8]> = Vec::with_capacity(gs.len());
    for g in gs {
        // 0: records null; 1: copied; 2: given and not read.
        let readable = !g.records.is_null() && g.count != 0 && g.count <= MOST_RECORDS;
        let size = group_record_size(g.kind);
        let given = match (g.records.is_null(), readable, size) {
            (true, _, _) => 0,
            (false, true, Some(_)) => 1,
            _ => 2,
        };
        words.extend_from_slice(&[u64::from(g.kind) | u64::from(g.count) << 32, given]);
        if given == 1 {
            let size = size.unwrap_or(0);
            let bytes = bytes_of(g.records, size * g.count as usize);
            let resource_at = match g.kind {
                1 => Some(24usize),
                2 => Some(16usize),
                _ => None,
            };
            if let Some(off) = resource_at {
                for record in bytes.chunks_exact(size) {
                    let raw = usize::from_ne_bytes(record[off..off + 8].try_into().unwrap_or([0; 8]));
                    f.retain(raw as This);
                }
            }
            blobs.push(bytes);
        }
    }
    f.put(BARRIER_GROUPS, &words, &blobs);
}

extern "system" fn t_copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    let Some(f) = open_front(this) else {
        return super::copy_texture_region(this, dst, x, y, z, src, source_box);
    };
    // SAFETY: the title passes copy locations or null.
    let snapshot = unsafe {
        if let Some(d) = dst.as_ref() {
            f.retain(d.resource);
        }
        if let Some(s) = src.as_ref() {
            f.retain(s.resource);
        }
        match (dst.as_ref(), src.as_ref()) {
            (Some(d), Some(s)) => super::snapshot_hair_footprint(d, s),
            _ => None,
        }
    };
    let (d, s, b) = (!dst.is_null(), !src.is_null(), !source_box.is_null());
    if let Some(bytes) = snapshot {
        let ptr = Box::into_raw(Box::new(HairCopySnapshot(bytes))) as u64;
        f.put(
            COPY_TEXTURE_SNAPSHOT,
            &[ptr, u64::from(x), u64::from(y), u64::from(z), u64::from(d), u64::from(s), u64::from(b)],
            &[bytes_of(dst, usize::from(d)), bytes_of(src, usize::from(s)), bytes_of(source_box, usize::from(b))],
        );
    } else {
        f.put(
            COPY_TEXTURE,
            &[u64::from(x), u64::from(y), u64::from(z), u64::from(d), u64::from(s), u64::from(b)],
            &[bytes_of(dst, usize::from(d)), bytes_of(src, usize::from(s)), bytes_of(source_box, usize::from(b))],
        );
    }
}

#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn t_copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    t_copy_texture_region(this, dst, x, y, z, src, source_box);
}

// Both clear commands have five scalar words split around a fixed-size view.
fn clear_packet(header: &[u64], record: &Option<RtvRecord>, tail: &[u64]) -> [u64; 5 + RECORD_WORDS] {
    let mut packet = [0; 5 + RECORD_WORDS];
    packet[..header.len()].copy_from_slice(header);
    let (slot, after) = packet[header.len()..].split_at_mut(RECORD_WORDS);
    let bytes = record_bytes(record);
    // SAFETY: the slot is rounded up to hold one record and is zeroed for None.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), slot.as_mut_ptr().cast::<u8>(), bytes.len()) };
    after.copy_from_slice(tail);
    packet
}

fn put_clear(f: &mut Front, op: u16, header: &[u64], record: &Option<RtvRecord>, tail: &[u64], rects: &[u8]) {
    static STACK: OnceLock<bool> = OnceLock::new();
    if *STACK.get_or_init(|| std::env::var("XIAOHU_STACK_CLEAR_PACKETS").as_deref() == Ok("1")) {
        f.put(op, &clear_packet(header, record, tail), &[rects]);
    } else {
        let mut words = header.to_vec();
        push_record(&mut words, record);
        words.extend_from_slice(tail);
        f.put(op, &words, &[rects]);
    }
}

extern "system" fn t_clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    let Some(f) = open_front(this) else {
        return super::clear_rtv(this, handle, color, count, rects);
    };
    let record = crate::descriptor::rtv_record(handle);
    f.retain_view(&record);
    let rects_count = if rects.is_null() { 0 } else { count as usize };
    let header = [u64::from(record.is_some()), u64::from(!color.is_null()), u64::from(count)];
    let mut color_words = [0u64; 2];
    if !color.is_null() {
        // SAFETY: the title passes four floats.
        unsafe { std::ptr::copy_nonoverlapping(color.cast::<u8>(), color_words.as_mut_ptr().cast::<u8>(), 16) };
    }
    put_clear(f, CLEAR_RTV, &header, &record, &color_words, bytes_of(rects, rects_count));
}

extern "system" fn t_clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    let Some(f) = open_front(this) else {
        return super::clear_dsv(this, handle, flags, depth, stencil, count, rects);
    };
    let record = crate::descriptor::dsv_record(handle);
    f.retain_view(&record);
    let rects_count = if rects.is_null() { 0 } else { count as usize };
    let header = [
        u64::from(record.is_some()),
        u64::from(flags),
        u64::from(depth.to_bits()),
        u64::from(stencil),
        u64::from(count),
    ];
    put_clear(f, CLEAR_DSV, &header, &record, &[], bytes_of(rects, rects_count));
}

extern "system" fn t_allocate_upload(this: This, size: u32, alignment: u32) -> *mut u8 {
    // (Both 32 bits wide, as the method takes them.)
    let (size64, align) = (u64::from(size), (alignment as usize).max(16));
    let Some(len) = usize::try_from(size64).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let Some(f) = open_front(this) else {
        return super::allocate_upload(this, size, alignment);
    };
    // The block is made now (the title writes it at once); the list takes
    // it, and its state is told its range, in order.
    let mut block = vec![0u8; len];
    let start = block.as_mut_ptr();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let at = unsafe { start.add(start.align_offset(align)) };
    // (Moving the vector keeps its heap block where it is.)
    let upload = Box::new(Upload { block, at: at as u64, size: size64 });
    f.put(UPLOAD, &[Box::into_raw(upload) as u64], &[]);
    at
}

/// A PIX marker: forwarded to the host list in order when markers are
/// forwarded; else only logged at the call, as before.
fn marker(this: This, decoded: Option<crate::pix::DecodedMarker>) {
    let Some(decoded) = decoded else {
        return;
    };
    if !crate::pix::forward_enabled() {
        // Logged only (`apply_pix_marker_if` touches no list unforwarded).
        super::apply_pix_marker_if(this, decoded, false);
        return;
    }
    let Some(f) = open_front(this) else {
        return super::apply_pix_marker(this, decoded);
    };
    // (Logged when it is applied, in order.)
    f.put(MARKER, &[Box::into_raw(Box::new(decoded)) as u64], &[]);
}

extern "system" fn t_set_marker(this: This, metadata: u32, data: *const std::ffi::c_void, size: u32) {
    // SAFETY: the title passes `data` readable for `size` bytes (or null/0).
    marker(this, unsafe { crate::pix::decode_marker_ptr(crate::pix::EventKind::SetMarker, metadata, data, size) });
}
extern "system" fn t_begin_event(this: This, metadata: u32, data: *const std::ffi::c_void, size: u32) {
    // SAFETY: as above.
    marker(this, unsafe { crate::pix::decode_marker_ptr(crate::pix::EventKind::BeginEvent, metadata, data, size) });
}
extern "system" fn t_end_event(this: This) {
    if crate::pix::enabled() {
        marker(this, Some(crate::pix::DecodedMarker::end_event()));
    }
}
extern "system" fn t_insert_gpu_marker(this: This, opcode: u8, data: *const std::ffi::c_void, size: u32) {
    // SAFETY: as above.
    marker(this, unsafe { crate::pix::decode_gpu_marker_ptr(opcode, data, size) });
}

// ---------------------------------------------------------------------------
// The tables.

/// The table of a list whose calls are written down: the plain list's with
/// the methods that touch the list replaced (slots as in [`super::METHODS`]).
const fn thin_table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        let mut i = 0;
        while i < MINE_NEWER.len() {
            f[MINE_NEWER[i].0] = MINE_NEWER[i].1;
            i += 1;
        }
    }
    f
}

static THIN_FUNCTIONS: Table<160> = Table(thin_table(false));
static NEWER_THIN_FUNCTIONS: Table<160> = Table(thin_table(true));

/// Slots in the older titles' numbering (as [`super::METHODS`]).
const MINE: [(usize, *const ()); 56] = [
    (2, t_release as *const ()),
    (9, t_close as *const ()),
    (10, t_reset as *const ()),
    (12, t_draw as *const ()),
    (13, t_draw_indexed as *const ()),
    (14, t_dispatch as *const ()),
    (15, t_copy_buffer_region as *const ()),
    (16, t_copy_texture_region as *const ()),
    (17, t_copy_resource as *const ()),
    (19, t_resolve as *const ()),
    (20, t_topology as *const ()),
    (21, t_viewports as *const ()),
    (22, t_scissors as *const ()),
    (23, t_blend_factor as *const ()),
    (24, t_stencil_ref as *const ()),
    (25, t_set_pipeline as *const ()),
    (26, t_barrier as *const ()),
    (28, t_begin_query as *const ()),
    (29, t_end_query as *const ()),
    (30, t_resolve_queries as *const ()),
    (32, t_heaps as *const ()),
    (35, t_compute_table as *const ()),
    (36, t_graphics_table as *const ()),
    (37, t_compute_constant as *const ()),
    (38, t_graphics_constant as *const ()),
    (39, t_compute_constants as *const ()),
    (40, t_graphics_constants as *const ()),
    (41, t_compute_view as *const ()),
    (42, t_graphics_view as *const ()),
    (43, t_compute_srv as *const ()),
    (44, t_graphics_srv as *const ()),
    (45, t_compute_uav as *const ()),
    (46, t_graphics_uav as *const ()),
    (47, t_index_buffer as *const ()),
    (48, t_vertex_buffers as *const ()),
    (50, t_targets as *const ()),
    (51, t_clear_dsv as *const ()),
    (52, t_clear_rtv as *const ()),
    (56, t_set_marker as *const ()),
    (57, t_begin_event as *const ()),
    (58, t_end_event as *const ()),
    (59, t_execute_indirect as *const ()),
    (60, t_copy_memory as *const ()),
    (68, t_depth_bounds as *const ()),
    (69, t_write32 as *const ()),
    (70, t_write64 as *const ()),
    (71, t_wait_value as *const ()),
    (72, t_wait_value64 as *const ()),
    (78, t_dispatch_x as *const ()),
    (83, t_copy_texture_region_x as *const ()),
    (84, t_copy_resource_x as *const ()),
    (98, t_dispatch_mesh_x as *const ()),
    (127, t_dispatch_mesh as *const ()),
    (129, t_sync_cache as *const ()),
    (130, t_sync_wait as *const ()),
    (137, t_reset_x as *const ()),
];

/// Slots only newer titles' lists have (absolute, as [`super::NEWER_METHODS`]).
const MINE_NEWER: [(usize, *const ()); 4] = [
    (59, t_insert_gpu_marker as *const ()),
    (142, t_quad_mask as *const ()),
    (146, t_barrier_groups as *const ()),
    (148, t_allocate_upload as *const ()),
];

#[cfg(test)]
mod tests;
