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
//!   world does not wait for it. It is made while no world is on the screen,
//!   for its blob, one at a time. A dispatch that asks for it first waits for
//!   it as for any other: nothing is left out of the picture;
//! - on a cold start the background workers stay below the title's threads,
//!   which build their half of the world meanwhile;
//! - the panel at the top says how far it is and about how long it takes.
//!
//! Graphics pipelines are never put off here: a draw without one is dropped.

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
    on() && first_use::active().is_some_and(|m| lacks(keys, m.draw_order.iter().chain(&m.compute_order)))
}

fn lacks<'a>(keys: &HashSet<[u8; 16]>, listed: impl Iterator<Item = &'a String>) -> bool {
    let (mut all, mut missing) = (0usize, 0usize);
    for key in listed {
        all += 1;
        missing += usize::from(!created::parse_hex16(key).is_some_and(|k| keys.contains(&k)));
    }
    missing * 5 > all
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
    {
        return false;
    }
    let start = {
        let mut later = LATER.lock().unwrap_or_else(|e| e.into_inner());
        if later.seen.insert(Arc::as_ptr(p) as usize) {
            PUT_OFF.fetch_add(1, Ordering::Relaxed);
            later.items.push(p.clone());
        }
        // One driver compile at a time is the rule on Intel, and a crash in
        // AMD's compiler is caught only on the pipeline workers: there they
        // are made when a dispatch asks, on the usual ways.
        let may = !pipelines_serialized() && !xiaohu_shader::emit::host_is_amd();
        may && !later.items.is_empty() && !std::mem::replace(&mut later.running, true)
    };
    if start {
        let spawned = std::thread::Builder::new().name("xiaohu-pipelines-later".into()).spawn(make_them);
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "pipelines (XIAOHU_FIRST_START): no thread for the ones put off; each is made when asked for");
            LATER.lock().unwrap_or_else(|e| e.into_inner()).running = false;
        }
    }
    true
}

/// A dispatch asks for `p` for the first time.
pub(super) fn asked(p: &Arc<Pending>) {
    let was_put_off = LATER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .seen
        .contains(&(Arc::as_ptr(p) as usize));
    if !was_put_off || p.is_resolved() || p.warmed.load(Ordering::Acquire) {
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

/// Whether one put off may be made now: nothing anybody waits for is being
/// made, the PC has memory left, and no world is on the screen.
fn may_make() -> bool {
    LISTED_QUEUED.load(Ordering::Acquire)
        && crate::loadwatch::no_world()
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

fn make_them() {
    IS_PIPELINE_WORKER.with(|c| c.set(true));
    xiaohu_core::threads::hint_background();
    set_current_thread_priority(-1);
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
        {
            continue;
        }
        let began = Instant::now();
        // For its blob only: nothing is kept in memory for a pipeline nobody
        // asks for, and a dispatch finds the blob.
        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            blobs::unless_on_disk_all(true, true, || HostPipeline::preload_one(&p.shaders, None, false, &p.key))
        }));
        match made {
            Ok((_, true)) => {
                ON_DISK.fetch_add(1, Ordering::Relaxed);
                p.warmed.store(true, Ordering::Release);
            }
            Ok((true, false)) => {
                MADE_LATER.fetch_add(1, Ordering::Relaxed);
                MADE_LATER_MS.fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
                p.warmed.store(true, Ordering::Release);
            }
            // Refused or failed: a dispatch that asks says why.
            Ok((false, false)) => {}
            Err(_) => tracing::warn!(key = %p.key, "pipelines (XIAOHU_FIRST_START): making one put off panicked"),
        }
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
    queued: AtomicU64,
    done: AtomicU64,
    ns: AtomicU64,
}

impl Work {
    const fn new() -> Work {
        Work { queued: AtomicU64::new(0), done: AtomicU64::new(0), ns: AtomicU64::new(0) }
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
