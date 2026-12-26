//! The waits inside a running game: a save loaded, a retry, a cutscene, a
//! door with a fade, a journey. One line in the log for each, in every
//! build: how long the title showed no world, what was read and made
//! meanwhile, and whether the drive's readers were what it waited for.
//!
//! **The sign.** Every frame that draws the world passes over the view heap's
//! buffer views once ([`crate::draw::last_heap_pass`]); a black screen, a
//! loading screen and a movie draw without it. A stretch of presents with no
//! new pass is dark. The title also holds the game while it streams what
//! lies around a point (`crate::pager::STREAMING_PAUSE`), with or without a
//! picture; that counts to the same stretch. Stretches less than
//! [`JOIN_US`] apart are one.
//!
//! **`XIAOHU_LOAD_BOOST`** (off by default) lets the storage module's spare
//! readers work while the screen is dark ([`boosting`]). It ends when the
//! first list of the first frame with a world is recorded, before that
//! frame is submitted, without a call from the recording thread.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// What the storage module and the layer count, all since the start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    reads: u64,
    file_bytes: u64,
    title_bytes: u64,
    drive_ns: u64,
    busy_ns: u64,
    full_us: u64,
    spare_reads: u64,
    textures: u64,
    textures_ns: u64,
    pipelines: u64,
    refused: u64,
    reflex_us: u64,
}

static READS: AtomicU64 = AtomicU64::new(0);
static FILE_BYTES: AtomicU64 = AtomicU64::new(0);
static TITLE_BYTES: AtomicU64 = AtomicU64::new(0);
static DRIVE_NS: AtomicU64 = AtomicU64::new(0);
static BUSY_NS: AtomicU64 = AtomicU64::new(0);
static FULL_US: AtomicU64 = AtomicU64::new(0);
/// When every reader became busy ([`clock_us`] plus one; 0: one is idle).
static FULL_SINCE: AtomicU64 = AtomicU64::new(0);
static SPARE_READS: AtomicU64 = AtomicU64::new(0);
static REFLEX_US: AtomicU64 = AtomicU64::new(0);

/// The storage module's readers, without the spare ones.
static READERS: AtomicU64 = AtomicU64::new(0);
/// Whether the drive of the title's files has moving heads.
static DRIVE_SEEKS: OnceLock<Option<bool>> = OnceLock::new();

fn epoch() -> std::time::Instant {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    *EPOCH.get_or_init(std::time::Instant::now)
}

fn clock_us() -> u64 {
    epoch().elapsed().as_micros() as u64
}

/// A time of [`clock_us`] as `crate::host::now_us` has it. No clock is read.
fn on_the_hosts_clock(us: u64) -> u64 {
    crate::host::us_of(epoch() + std::time::Duration::from_micros(us))
}

/// The storage module started `readers` threads.
pub fn storage_readers(readers: usize) {
    READERS.store(readers as u64, Relaxed);
}

/// The drive of the title's files has moving heads or not (`None`: it does
/// not say).
pub fn storage_drive(seeks: Option<bool>) {
    let _ = DRIVE_SEEKS.set(seeks);
}

/// A storage request ran for `busy` on a reader: it took `file_bytes` of a
/// file (as packed there) and gave the title `title_bytes`.
pub fn storage_ran(file_bytes: u64, title_bytes: u64, busy: std::time::Duration, spare: bool) {
    READS.fetch_add(1, Relaxed);
    FILE_BYTES.fetch_add(file_bytes, Relaxed);
    TITLE_BYTES.fetch_add(title_bytes, Relaxed);
    BUSY_NS.fetch_add(busy.as_nanos() as u64, Relaxed);
    if spare {
        SPARE_READS.fetch_add(1, Relaxed);
    }
}

/// A reader waited `took` for the drive.
pub fn storage_waited(took: std::time::Duration) {
    DRIVE_NS.fetch_add(took.as_nanos() as u64, Relaxed);
}

/// Every reader is busy from now on, or one is idle again. Called under the
/// storage module's lock.
pub fn storage_full(full: bool) {
    let now = clock_us();
    let since = FULL_SINCE.swap(if full { now + 1 } else { 0 }, Relaxed);
    if since != 0 {
        FULL_US.fetch_add((now + 1).saturating_sub(since), Relaxed);
    }
}

/// Since the start: reads, the bytes the title got by them, and for how long every reader was
/// busy (microseconds).
pub(crate) fn storage_so_far() -> [u64; 3] {
    let since = FULL_SINCE.load(Relaxed);
    let now = if since == 0 { 0 } else { (clock_us() + 1).saturating_sub(since) };
    [READS.load(Relaxed), TITLE_BYTES.load(Relaxed), FULL_US.load(Relaxed) + now]
}

/// The readers' time at work since the start.
pub(crate) fn storage_busy_us() -> u64 {
    BUSY_NS.load(Relaxed) / 1_000
}

/// Whether someone asks [`load_state`]: without it the readers' idle time
/// is not noted.
static STATE_WANTED: AtomicBool = AtomicBool::new(false);
static READING: Mutex<Reading> = Mutex::new(Reading { us: 0, since: None });

/// The time with at least one reader at work: the stretches that are over,
/// and when the one that runs began.
struct Reading {
    us: u64,
    since: Option<u64>,
}

impl Reading {
    fn set(&mut self, reading: bool, now: u64) {
        if reading {
            self.since.get_or_insert(now);
        } else if let Some(since) = self.since.take() {
            self.us += now.saturating_sub(since);
        }
    }

    fn until(&self, now: u64) -> u64 {
        self.us + self.since.map_or(0, |since| now.saturating_sub(since))
    }
}

/// How loading stands now, for whoever wants to know whether the world is
/// ready (`XIAOHU_LOAD_TIP`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoadState {
    /// The storage module's readers; 0: it has not started.
    pub readers: u64,
    /// Whether one of them is at work, and for how long one or more were
    /// since the start. A reader sleeps only when no request waits.
    pub reading: bool,
    pub reading_us: u64,
    /// Whether the title holds the game for its streaming; `None`: not known
    /// in this build.
    pub held: Option<bool>,
    /// Pipelines queued and not made yet.
    pub pipelines: u64,
}

/// Has the storage module say when its readers sleep. Call at the start.
pub fn want_load_state() {
    STATE_WANTED.store(true, Relaxed);
}

/// `idle` readers sleep, as no request waits for them. Called under the
/// storage module's lock.
pub fn storage_idle(idle: usize) {
    if STATE_WANTED.load(Relaxed) {
        let reading = idle as u64 != READERS.load(Relaxed);
        READING.lock().unwrap_or_else(|e| e.into_inner()).set(reading, clock_us());
    }
}

pub fn load_state() -> LoadState {
    let (reading, reading_us) = {
        let r = READING.lock().unwrap_or_else(|e| e.into_inner());
        (r.since.is_some(), r.until(clock_us()))
    };
    LoadState {
        readers: READERS.load(Relaxed),
        reading,
        reading_us,
        held: crate::pager::streaming_hold(),
        pipelines: crate::pipeline::waiting_now(),
    }
}

/// When the title last asked, in one of its blocking loads, whether its files are there
/// ([`clock_us`] plus one; 0: never).
static ASKED_FOR_FILES: AtomicU64 = AtomicU64::new(0);
/// It asks again after a nap of 0.5 ms (2.5 ms on average on a full processor) and a step of its
/// own streaming. Longer than this without a question: it goes on with something else.
const STANDS_US: u64 = 20_000;

/// The title stands in a blocking load and asks for its files (`xiaohu` `load_polls`).
pub fn title_asks_for_files() {
    ASKED_FOR_FILES.store(clock_us() + 1, Relaxed);
}

/// Whether the title stands in a blocking load now. False where its polls are not known.
pub(crate) fn title_stands_for_files() -> bool {
    stands_for_files(ASKED_FOR_FILES.load(Relaxed), clock_us())
}

fn stands_for_files(asked: u64, now: u64) -> bool {
    asked != 0 && (now + 1).saturating_sub(asked) < STANDS_US
}

/// A sleep of `us` before a game tick (`crate::reflex`).
pub(crate) fn reflex_slept(us: u64) {
    REFLEX_US.fetch_add(us, Relaxed);
}

/// All of them since the start, in microseconds.
pub(crate) fn reflex_slept_so_far() -> u64 {
    REFLEX_US.load(Relaxed)
}

impl Counts {
    const NONE: Counts = Counts {
        reads: 0,
        file_bytes: 0,
        title_bytes: 0,
        drive_ns: 0,
        busy_ns: 0,
        full_us: 0,
        spare_reads: 0,
        textures: 0,
        textures_ns: 0,
        pipelines: 0,
        refused: 0,
        reflex_us: 0,
    };

    fn now(now_us: u64) -> Counts {
        let since = FULL_SINCE.load(Relaxed);
        let running = if since == 0 { 0 } else { (now_us + 1).saturating_sub(since) };
        let (textures, textures_ns) = crate::mips::made_so_far();
        Counts {
            reads: READS.load(Relaxed),
            file_bytes: FILE_BYTES.load(Relaxed),
            title_bytes: TITLE_BYTES.load(Relaxed),
            drive_ns: DRIVE_NS.load(Relaxed),
            busy_ns: BUSY_NS.load(Relaxed),
            full_us: FULL_US.load(Relaxed) + running,
            spare_reads: SPARE_READS.load(Relaxed),
            textures,
            textures_ns,
            pipelines: crate::pipeline::finished_so_far(),
            refused: crate::pager::refused_so_far(),
            reflex_us: REFLEX_US.load(Relaxed),
        }
    }

    fn since(self, from: Counts) -> Counts {
        Counts {
            reads: self.reads.saturating_sub(from.reads),
            file_bytes: self.file_bytes.saturating_sub(from.file_bytes),
            title_bytes: self.title_bytes.saturating_sub(from.title_bytes),
            drive_ns: self.drive_ns.saturating_sub(from.drive_ns),
            busy_ns: self.busy_ns.saturating_sub(from.busy_ns),
            full_us: self.full_us.saturating_sub(from.full_us),
            spare_reads: self.spare_reads.saturating_sub(from.spare_reads),
            textures: self.textures.saturating_sub(from.textures),
            textures_ns: self.textures_ns.saturating_sub(from.textures_ns),
            pipelines: self.pipelines.saturating_sub(from.pipelines),
            refused: self.refused.saturating_sub(from.refused),
            reflex_us: self.reflex_us.saturating_sub(from.reflex_us),
        }
    }
}

/// A stretch is told from this length on.
const TELL_US: u64 = 1_000_000;
/// Two stretches with less than this of play between them are one.
const JOIN_US: u64 = 500_000;
/// One that read less than this and in which the title did not hold the game
/// is a menu, a map or a movie: told at DEBUG.
const LOAD_BYTES: u64 = 16 << 20;
/// The screen is dark after this many presents in a row with no new pass. A
/// world frame's lists are recorded beside the present of the frame before,
/// so in play one present may see two passes and the next none.
const DARK_FRAMES: u64 = 4;
/// Dark for this long, the spare readers start.
const BOOST_US: u64 = 300_000;

/// A stretch that is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stretch {
    /// It ended with the first world of the run.
    first: bool,
    us: u64,
    dark_us: u64,
    held_us: u64,
    frames: u64,
    longest_us: u64,
    counts: Counts,
}

/// The stretch being watched.
#[derive(Clone, Copy, Debug)]
struct Open {
    first: bool,
    began_us: u64,
    from: Counts,
    dark_us: u64,
    held_us: u64,
    frames: u64,
    longest_us: u64,
    /// Play again: since when, and the counts then.
    resumed: Option<(u64, Counts)>,
}

impl Open {
    const fn at(first: bool, began_us: u64, from: Counts) -> Open {
        Open { first, began_us, from, dark_us: 0, held_us: 0, frames: 0, longest_us: 0, resumed: None }
    }
}

/// Presents in a row with no new pass over the heap.
#[derive(Clone, Copy, Debug)]
struct Quiet {
    since_us: u64,
    from: Counts,
    frames: u64,
    longest_us: u64,
}

struct Watch {
    /// The last present, and the counts then.
    last_us: u64,
    before: Counts,
    /// The last pass seen ([`crate::draw::last_heap_pass`]).
    pass: u64,
    quiet: Option<Quiet>,
    open: Option<Open>,
    /// The last present showed the world (and the one before it).
    world: bool,
    /// Our wait for a minimized window lies in the frame that ends now.
    waited: bool,
    /// Always-on lightweight hitch log (>100 ms in world, <=1/5 s, <=200/session).
    hitch: crate::hitch_light::HitchLight,
}

impl Watch {
    /// All until the first world is a stretch of its own.
    const fn new() -> Watch {
        Watch {
            last_us: 0,
            before: Counts::NONE,
            pass: 0,
            quiet: None,
            open: Some(Open::at(true, 0, Counts::NONE)),
            world: false,
            waited: false,
            hitch: crate::hitch_light::HitchLight::new(),
        }
    }

    /// The title presented a frame at `now_us`; `pass` is the last pass so
    /// far, `held` whether the title holds the game. Returns the stretch
    /// that ended, whether the screen has been dark long enough for the
    /// boost, and any lightweight hitch line approved for this frame.
    #[allow(clippy::too_many_arguments)]
    fn present(
        &mut self,
        frame: u64,
        now_us: u64,
        pass: u64,
        held: bool,
        counts: Counts,
        snap: Option<crate::hitch_light::Snap>,
        take_landing_max_ns: impl FnOnce() -> u64,
    ) -> (Option<Stretch>, bool, Option<crate::hitch_light::Report>) {
        let (last_us, before) = (self.last_us, self.before);
        let took = now_us.saturating_sub(last_us);
        let was_dark = self.quiet.is_some_and(|q| q.frames >= DARK_FRAMES);
        self.quiet = (pass == self.pass).then(|| {
            let mut q =
                self.quiet.unwrap_or(Quiet { since_us: last_us, from: before, frames: 0, longest_us: 0 });
            q.frames += 1;
            q.longest_us = q.longest_us.max(took);
            q
        });
        let dark = self.quiet.filter(|q| q.frames >= DARK_FRAMES);
        let world_shown = self.pass > 0 && !was_dark && dark.is_none();
        self.world = world_shown;
        let hitch = snap.and_then(|s| {
            self.hitch.step(frame, now_us, took, world_shown && !self.waited, held, s, take_landing_max_ns)
        });
        let mut told = None;
        if let Some(q) = dark.filter(|_| !was_dark) {
            // Dark since the first of these presents.
            let open = self.open.get_or_insert(Open::at(false, q.since_us, q.from));
            open.frames += q.frames;
            open.longest_us = open.longest_us.max(q.longest_us);
            open.dark_us += now_us.saturating_sub(q.since_us);
            open.resumed = None;
        } else if dark.is_some() || was_dark || held {
            // (The first frame of a world was made with the screen still
            // dark.)
            let open = self.open.get_or_insert(Open::at(false, last_us, before));
            open.frames += 1;
            open.longest_us = open.longest_us.max(took);
            if dark.is_some() || was_dark {
                open.dark_us += took;
            }
            open.resumed = (dark.is_none() && !held).then_some((now_us, counts));
        } else if pass > 0
            && let Some(open) = &mut self.open
        {
            // (Before the first pass there was no world to be back: the first presents
            // of a run, too few to be dark, would end its first stretch otherwise.)
            // (A hold has no last frame that says so: it ended at the
            // present before.)
            let (at, then) = *open.resumed.get_or_insert((last_us, before));
            if now_us.saturating_sub(at) >= JOIN_US {
                told = Some(Stretch {
                    first: open.first,
                    us: at.saturating_sub(open.began_us),
                    dark_us: open.dark_us,
                    held_us: open.held_us,
                    frames: open.frames,
                    longest_us: open.longest_us,
                    counts: then.since(open.from),
                });
                self.open = None;
            }
        }
        if held && let Some(open) = &mut self.open {
            open.held_us += took;
        }
        (self.last_us, self.before, self.pass) = (now_us, counts, pass);
        let boost = dark.is_some_and(|q| now_us.saturating_sub(q.since_us) >= BOOST_US);
        (told.filter(|s| s.us >= TELL_US), boost, hitch)
    }

    /// After [`Self::present`]: a frame of play, whose length says something.
    fn judged(&self, held: bool) -> bool {
        self.world && !held && !self.waited
    }

    /// After [`Self::present`]: nothing loads. A world is on the screen and the title does
    /// not hold the game for its streaming, or there is none (a menu, the map) and nothing
    /// was read since the present before (`reads`) nor is a pipeline to be made (`making`).
    /// Never before the first world.
    fn settled(&self, held: bool, reads: u64, making: impl FnOnce() -> bool) -> bool {
        !held && self.open.as_ref().is_none_or(|open| !open.first && reads == 0 && !making())
    }
}

impl Stretch {
    fn a_load(&self) -> bool {
        self.first || self.held_us > 0 || self.counts.title_bytes >= LOAD_BYTES
    }

    /// The logged line.
    fn text(&self, readers: u64, seeks: Option<bool>) -> String {
        let s = |us: u64| us as f64 / 1e6;
        let c = &self.counts;
        let what = if self.first {
            "loading: the first world after"
        } else {
            "loading:"
        };
        let drive = match seeks {
            Some(true) => "hard disk",
            Some(false) => "SSD",
            None => "drive of unknown kind",
        };
        format!(
            "{what} {:.1} s ({:.1} s without a world on the screen, {:.1} s held by the title for its streaming; {} \
             frames, the longest {:.0} ms); {} storage reads, {:.0} MB of the files ({drive}), {:.0} MB unpacked; of \
             {readers} readers {:.1} busy on average ({:.0}% of that waiting for the drive), all of them for {:.1} s, {} \
             reads by spare ones; {} textures made, {:.1} s of the readers' time; {} pipelines; {} streamed loads \
             refused; Reflex slept {:.2} s",
            s(self.us),
            s(self.dark_us),
            s(self.held_us),
            self.frames,
            self.longest_us as f64 / 1e3,
            c.reads,
            c.file_bytes as f64 / 1e6,
            c.title_bytes as f64 / 1e6,
            c.busy_ns as f64 / 1e3 / self.us.max(1) as f64,
            100.0 * c.drive_ns as f64 / c.busy_ns.max(1) as f64,
            s(c.full_us),
            c.spare_reads,
            c.textures,
            c.textures_ns as f64 / 1e9,
            c.pipelines,
            c.refused,
            s(c.reflex_us),
        )
    }
}

static WATCH: Mutex<Watch> = Mutex::new(Watch::new());

/// The last pass when the boost began, plus one; 0: no boost.
static BOOST_AT: AtomicU64 = AtomicU64::new(0);
static BOOST: OnceLock<bool> = OnceLock::new();

/// Resolves `XIAOHU_LOAD_BOOST` (alias `VICTORY_LOAD_BOOST`) on the startup
/// thread (default OFF).
pub fn init_load_boost() {
    crate::perf_flags::env_bool_default_off_with_alias(
        &BOOST,
        "XIAOHU_LOAD_BOOST",
        "VICTORY_LOAD_BOOST",
        "spare DirectStorage readers while no world is on the screen",
    );
}

/// Whether the switch is on.
pub fn load_boost() -> bool {
    BOOST.get().copied().unwrap_or(false)
}

/// Whether the spare readers may work now: the switch is on and the screen
/// is dark. False again from the first pass of the next world's first frame.
pub fn boosting() -> bool {
    let at = BOOST_AT.load(Relaxed);
    at != 0 && crate::draw::last_heap_pass() + 1 == at
}

/// Whether no world is on the screen (kept with `XIAOHU_FIRST_START` only).
static NO_WORLD: AtomicBool = AtomicBool::new(false);

/// Whether a menu, a movie or a loading screen is shown: no frame of the last
/// [`BOOST_US`] drew the world. False without `XIAOHU_FIRST_START`.
pub(crate) fn no_world() -> bool {
    NO_WORLD.load(Relaxed)
}

/// The same whatever the switches say, once a world has been drawn.
static DARK: AtomicBool = AtomicBool::new(false);

/// Whether no frame of the last [`BOOST_US`] drew the world. False before the
/// first world of the run.
pub(crate) fn is_dark() -> bool {
    DARK.load(Relaxed)
}

/// Whether nothing loaded at the last present ([`Watch::settled`]).
static SETTLED: AtomicBool = AtomicBool::new(false);

/// As of the title's last present: no loading, so nothing hangs on how fast it presents.
/// (Kept for `crate::minimised` alone, and only while that is on.)
pub(crate) fn settled() -> bool {
    SETTLED.load(Relaxed)
}

/// The title presented a frame (`crate::queue`, on its own thread).
pub(crate) fn presented(frame: u64) {
    crate::guard::note_present();
    let now = clock_us();
    let pass = crate::draw::last_heap_pass();
    let held = crate::pager::held_for_streaming();
    let counts = Counts::now(now);
    let (told, dark, hitch, took, world, storage) = {
        let mut w = WATCH.lock().unwrap_or_else(|e| e.into_inner());
        let took = now.saturating_sub(w.last_us);
        let ran = counts.since(w.before);
        let storage = crate::long_frames::Storage { reads: ran.reads, busy_us: ran.busy_ns / 1_000 };
        w.waited = crate::minimised::slowed();
        let snap = w.hitch.active().then(crate::hitch_light::Snap::now);
        let (told, dark, hitch) = w.present(
            frame,
            now,
            pass,
            held,
            counts,
            snap,
            crate::mips::take_landing_frame_max_ns,
        );
        if crate::minimised::on() {
            SETTLED.store(w.settled(held, ran.reads, || crate::pipeline::waiting_now() != 0), Relaxed);
        }
        (told, dark, hitch, took, w.judged(held), storage)
    };
    crate::long_frames::presented(frame, now, on_the_hosts_clock(now), took, world, storage);
    crate::late::presented(frame, world);
    DARK.store(dark && pass > 0, Relaxed);
    if crate::perf_flags::first_start() {
        NO_WORLD.store(dark, Relaxed);
    }
    if load_boost() {
        // Not while the start's pipelines are made: they use every core.
        let on = dark && !crate::pipeline::warming_up();
        BOOST_AT.store(if on { pass + 1 } else { 0 }, Relaxed);
    }
    if let Some(stretch) = told {
        let text = stretch.text(READERS.load(Relaxed), DRIVE_SEEKS.get().copied().flatten());
        if stretch.a_load() {
            tracing::info!("{text}");
        } else {
            tracing::debug!("{text} (little was read: a menu, a map or a movie)");
        }
    }
    if let Some(report) = hitch {
        let live = crate::hitch_light::Live::sample(report.streaming_hold);
        tracing::info!("{}", report.text(&live));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1000;

    fn mb(n: u64) -> Counts {
        Counts { reads: n, title_bytes: n << 20, ..Counts::default() }
    }

    struct Run {
        watch: Watch,
        at: u64,
        frame: u64,
        hitches: Vec<crate::hitch_light::Report>,
    }

    impl Run {
        /// Presents `n` frames of `ms` each; with `world`, each has a pass.
        fn play(&mut self, n: u64, ms: u64, world: bool, held: bool, counts: Counts) -> (Vec<Stretch>, bool) {
            let (mut told, mut boost) = (Vec::new(), false);
            for _ in 0..n {
                self.at += ms * MS;
                self.frame += 1;
                let pass = self.watch.pass + u64::from(world);
                let snap = self.watch.hitch.active().then(crate::hitch_light::Snap::default);
                let (t, b, h) = self.watch.present(self.frame, self.at, pass, held, counts, snap, || 0);
                told.extend(t);
                boost = b;
                if let Some(h) = h {
                    self.hitches.push(h);
                }
            }
            (told, boost)
        }

        /// A run that has had its first world and a second of play.
        fn in_the_world() -> Run {
            let mut r = Run { watch: Watch::new(), at: 0, frame: 0, hitches: Vec::new() };
            r.play(100, 20, false, false, mb(0));
            let (told, _) = r.play(50, 20, true, false, mb(100));
            assert_eq!(told.len(), 1);
            assert!(told[0].first && told[0].a_load());
            assert_eq!(told[0].us, 2020 * MS);
            r
        }
    }

    #[test]
    fn the_time_with_a_reader_at_work_is_summed() {
        let mut r = Reading { us: 0, since: None };
        r.set(true, 1_000);
        r.set(true, 2_000);
        assert_eq!((r.us, r.until(2_500)), (0, 1_500));
        r.set(false, 4_000);
        r.set(false, 9_000);
        r.set(true, 10_000);
        r.set(false, 10_500);
        assert_eq!((r.since, r.until(20_000)), (None, 3_500));
    }

    #[test]
    fn a_dark_stretch_is_told_once_with_what_was_read_in_it() {
        let mut r = Run::in_the_world();
        let (told, boost) = r.play(4000, 1, false, false, mb(400));
        assert!(told.is_empty() && boost);
        // The first frame of the world takes 300 ms, still behind the dark.
        let (told, boost) = r.play(1, 300, true, false, mb(450));
        assert!(told.is_empty() && !boost, "the boost ends with the first world frame");
        let (told, _) = r.play(60, 20, true, false, mb(900));
        assert_eq!(told.len(), 1);
        let s = told[0];
        assert!(!s.first && s.a_load());
        assert_eq!((s.us, s.dark_us, s.held_us), (4300 * MS, 4300 * MS, 0));
        assert_eq!((s.frames, s.longest_us), (4001, 300 * MS));
        assert_eq!(s.counts, mb(350), "what is read after the stretch is not its own");
    }

    #[test]
    fn a_flash_of_the_world_does_not_cut_a_stretch_in_two() {
        let mut r = Run::in_the_world();
        r.play(100, 20, false, false, mb(200));
        r.play(10, 20, true, false, mb(200));
        r.play(100, 20, false, false, mb(300));
        let (told, _) = r.play(60, 20, true, false, mb(300));
        assert_eq!(told.len(), 1);
        assert_eq!((told[0].us, told[0].dark_us), (4220 * MS, 4040 * MS));
    }

    /// The first presents of a run come long after the clock began and far apart.
    #[test]
    fn a_slow_start_is_one_stretch_until_the_first_world() {
        let mut r = Run { watch: Watch::new(), at: 0, frame: 0, hitches: Vec::new() };
        let mut told = r.play(1, 4000, false, false, mb(0)).0;
        told.extend(r.play(2, 700, false, false, mb(0)).0);
        told.extend(r.play(500, 20, false, false, mb(50)).0);
        assert!(told.is_empty());
        let (told, _) = r.play(60, 20, true, false, mb(100));
        assert_eq!(told.len(), 1);
        assert!(told[0].first && told[0].a_load());
        assert_eq!(told[0].us, 15_420 * MS);
        assert!(told[0].text(12, None).starts_with("loading: the first world after 15.4 s ("));
    }

    /// Lists recorded beside the presents: a present may see no new pass.
    #[test]
    fn uneven_passes_in_play_are_not_dark() {
        let mut r = Run::in_the_world();
        for _ in 0..200 {
            let (told, boost) = r.play(1, 20, true, false, mb(200));
            assert!(told.is_empty() && !boost);
            let (told, boost) = r.play(3, 20, false, false, mb(200));
            assert!(told.is_empty() && !boost);
        }
        assert!(r.watch.open.is_none());
    }

    #[test]
    fn the_title_stands_for_files_while_it_keeps_asking() {
        assert!(!stands_for_files(0, 5), "never asked");
        assert!(stands_for_files(1, 0));
        assert!(stands_for_files(1_001, 1_000 + STANDS_US - 1));
        assert!(!stands_for_files(1_001, 1_000 + STANDS_US));
        // Another thread read its clock a little earlier.
        assert!(stands_for_files(1_001, 990));
    }

    #[test]
    fn a_short_fade_and_a_long_world_frame_are_not_told() {
        let mut r = Run::in_the_world();
        let (told, boost) = r.play(10, 20, false, false, mb(200));
        assert!(told.is_empty() && !boost);
        assert!(r.play(60, 20, true, false, mb(300)).0.is_empty());
        assert!(r.play(1, 3000, true, false, mb(300)).0.is_empty());
        assert!(r.play(60, 20, true, false, mb(300)).0.is_empty());
    }

    #[test]
    fn a_hold_with_the_world_on_the_screen_is_told_and_does_not_boost() {
        let mut r = Run::in_the_world();
        let (told, boost) = r.play(100, 20, true, true, mb(101));
        assert!(told.is_empty() && !boost);
        let (told, _) = r.play(60, 20, true, false, mb(101));
        assert_eq!(told.len(), 1);
        assert_eq!((told[0].us, told[0].dark_us, told[0].held_us), (2000 * MS, 0, 2000 * MS));
        assert!(told[0].a_load());
    }

    #[test]
    fn a_menu_that_reads_little_is_no_load() {
        let mut r = Run::in_the_world();
        r.play(200, 20, false, false, mb(101));
        let (told, _) = r.play(60, 20, true, false, mb(101));
        assert_eq!(told.len(), 1);
        assert!(!told[0].a_load());
    }

    #[test]
    fn the_line_names_each_figure_in_its_unit() {
        let s = Stretch {
            first: false,
            us: 6_400_000,
            dark_us: 6_000_000,
            held_us: 5_100_000,
            frames: 3704,
            longest_us: 111_000,
            counts: Counts {
                reads: 12_400,
                file_bytes: 480_000_000,
                title_bytes: 910_000_000,
                drive_ns: 19_200_000_000,
                busy_ns: 25_600_000_000,
                full_us: 3_100_000,
                spare_reads: 7,
                textures: 10_921,
                textures_ns: 1_500_000_000,
                pipelines: 3,
                refused: 2,
                reflex_us: 100_000,
            },
        };
        let t = s.text(6, Some(false));
        for part in [
            "loading: 6.4 s (6.0 s without a world on the screen, 5.1 s held by the title",
            "3704 frames, the longest 111 ms",
            "12400 storage reads, 480 MB of the files (SSD), 910 MB unpacked",
            "of 6 readers 4.0 busy on average (75% of that waiting for the drive), all of them for 3.1 s, 7 reads by spare",
            "10921 textures made, 1.5 s of the readers' time; 3 pipelines; 2 streamed loads refused",
            "Reflex slept 0.10 s",
        ] {
            assert!(t.contains(part), "{part:?} in {t:?}");
        }
    }

    /// `XIAOHU_MINIMISED_FPS=10`: a frame of 100 ms and more is what was asked for.
    #[test]
    fn a_minimized_windows_frames_are_no_hitches_and_not_judged() {
        let mut r = Run::in_the_world();
        r.watch.waited = true;
        r.play(200, 110, true, false, mb(100));
        assert!(r.hitches.is_empty() && !r.watch.judged(false));
        assert!(r.watch.settled(false, 0, || false), "and it goes on resting");
        r.watch.waited = false;
        r.play(1, 110, true, false, mb(100));
        assert_eq!(r.hitches.len(), 1);
        assert!(r.watch.judged(false) && !r.watch.judged(true));
    }

    #[test]
    fn nothing_loads_in_a_world_and_in_a_quiet_menu_after_the_first() {
        let mut r = Run { watch: Watch::new(), at: 0, frame: 0, hitches: Vec::new() };
        let quiet = || false;
        r.play(10, 250, false, false, mb(0));
        assert!(!r.watch.settled(false, 0, quiet), "the start");
        r.play(100, 20, true, false, mb(10));
        assert!(r.watch.settled(false, 5, || panic!("a world streams and makes pipelines")));
        assert!(!r.watch.settled(true, 0, quiet), "held for its streaming");
        r.play(100, 20, false, false, mb(10));
        assert!(r.watch.settled(false, 0, quiet), "the map");
        assert!(!r.watch.settled(false, 1, quiet), "a save loads");
        assert!(!r.watch.settled(false, 0, || true), "pipelines are made for the next world");
    }

    #[test]
    fn hitch_light_ignores_boot_dark_and_first_world_frame_and_fires_in_play() {
        let mut r = Run { watch: Watch::new(), at: 0, frame: 0, hitches: Vec::new() };
        // Slow frames during boot (no world yet) must not log.
        r.play(10, 250, false, false, mb(0));
        // First world frame after boot (still ends the boot stretch) must not log.
        r.play(1, 300, true, false, mb(10));
        assert!(r.hitches.is_empty(), "boot and first world frame must not log");

        // Normal world frames, then a 200 ms hitch in play: logs once.
        r.play(5, 20, true, false, mb(10));
        r.play(1, 200, true, false, mb(10));
        assert_eq!(r.hitches.len(), 1);
        assert_eq!(r.hitches[0].took_us, 200 * MS);

        // Dark loading stretch with slow frames + slow first world frame after dark: must not log.
        r.play(10, 600, false, false, mb(50));
        r.play(1, 300, true, false, mb(50));
        assert_eq!(r.hitches.len(), 1, "dark stretch and first frame back must not log");

        // Next world frame > 100 ms (past 5 s cooldown): logs second hitch.
        r.play(1, 150, true, false, mb(50));
        assert_eq!(r.hitches.len(), 2);
        assert_eq!(r.hitches[1].took_us, 150 * MS);
        assert_eq!(r.hitches[1].seq, 2);
    }
}
