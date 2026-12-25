//! One tracing setup for every Xiaohu binary.
//!
//! Filter with `XIAOHU_LOG` (falls back to `VICTORY_LOG`, then `RUST_LOG`), e.g.
//! `XIAOHU_LOG=xiaohu_loader=trace,info`. A plain release build logs info
//! and above whatever the filter asks for; a build with the `diagnostics`
//! feature can log every level and by default logs the layer's own debug
//! lines too.
//!
//! File logging: set `XIAOHU_LOG_FILE=<path>` (or `VICTORY_LOG_FILE=<path>`).
//! Xiaohu `run --execute` and `play` automatically log to
//! `%LOCALAPPDATA%\victory\logs\xiaohu-v3-<timestamp>-<pid>.log` (keeping the
//! 10 newest logs).
//!
//! Who writes a line: until the title presents, the thread that logs it, so
//! that a start that fails leaves every line behind. From then on
//! ([`title_runs`]) a thread per destination: a write that stands (a drive busy
//! with something else, a launcher that does not read) held up whichever title
//! threads had something to say, 1.36 s of one frame in a bench run.
//! An error is in the file, with every line before it, when the call that says
//! it returns: the process may end right after without running anything of ours
//! (`abort`, a fast-fail in a driver). A warning is given two milliseconds to
//! get there and never written by the thread that says it: warnings come when
//! something is slow already, and one more write that stands would be the
//! title's frame again. Many are said with a lock held that the frame's
//! threads want, so the two milliseconds are given once for each write that
//! stands, not once for each warning. A panic, a reported crash and the process's own end
//! drain what waits, within a limit. What a kill or a fast-fail can still take
//! is the last lines that are no errors.
//! `XIAOHU_ASYNC_LOG=0` keeps every write on the thread that logs;
//! `XIAOHU_ASYNC_LOG=1` puts every line, from the first on, through one
//! `xiaohu-log` thread.
//! The legacy LOG_THREAD switches retain their pipeline breadcrumb waits.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, TryLockError, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::writer::MakeWriterExt;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::policy::ensure_outside_repo;

/// Filename prefix for Xiaohu v3 run log files under `%LOCALAPPDATA%\victory\logs`.
pub const LOG_PREFIX: &str = "xiaohu-v3-";

thread_local! {
    // Only the presenting thread's periodic report is deferred. A nested
    // scope contributes to the same batch.
    static REPORT: RefCell<Option<Vec<u8>>> = const { RefCell::new(None) };
}

struct InfoWriter;

impl Write for InfoWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let buffered = REPORT.try_with(|slot| {
            let mut slot = slot.borrow_mut();
            let Some(batch) = slot.as_mut() else {
                return false;
            };
            batch.extend_from_slice(bytes);
            true
        });
        if matches!(buffered, Ok(true)) {
            Ok(bytes.len())
        } else {
            std::io::stderr().write(bytes)
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Collects informational lines until the guard drops on this thread.
/// A slow log file or launcher pipe must not hold up the next present.
/// Warnings, errors and crash output still go directly to stderr.
#[must_use]
pub fn frame_report() -> impl Drop {
    struct Guard(bool, std::marker::PhantomData<std::rc::Rc<()>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            if self.0
                && let Some(batch) = REPORT.take().filter(|b| !b.is_empty())
            {
                submit(batch);
            }
        }
    }
    Guard(
        REPORT.with_borrow_mut(|slot| {
            if slot.is_some() {
                return false;
            }
            *slot = Some(Vec::new());
            true
        }),
        std::marker::PhantomData,
    )
}

fn submit(batch: Vec<u8>) {
    // Keep at most eight reports queued even if the reader stops entirely.
    const BACKLOG: usize = 8;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static OMITTED: AtomicU64 = AtomicU64::new(0);
    static QUEUE: OnceLock<Option<mpsc::SyncSender<Vec<u8>>>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(BACKLOG);
        std::thread::Builder::new()
            .name("frame reports".into())
            .spawn(move || {
                for report in rx {
                    let _ = std::io::stderr().write_all(&report);
                    let missed = OMITTED.swap(0, Relaxed);
                    if missed != 0 {
                        crate::out::stderr(format_args!(
                            "frame reports: skipped {missed} reports while stderr was busy"
                        ));
                    }
                }
            })
            .ok()
            .map(|_| tx)
    });
    if let Some(queue) = queue {
        if queue.try_send(batch).is_err() {
            OMITTED.fetch_add(1, Relaxed);
        }
    } else {
        let _ = std::io::stderr().write_all(&batch);
    }
}
/// The most verbose level this build can log.
const CAP: LevelFilter = if cfg!(feature = "diagnostics") {
    LevelFilter::TRACE
} else {
    LevelFilter::INFO
};

/// The filter without `XIAOHU_LOG`/`VICTORY_LOG`: info, and in a diagnostics
/// build the debug lines of the layer's own crates (every target starting `xiaohu`).
const DEFAULT: &str = if cfg!(feature = "diagnostics") {
    "info,xiaohu=debug"
} else {
    "info"
};

/// Maximum number of queued sink writes across console and file.
const QUEUE: usize = 16_384;

static DROPPED: AtomicU64 = AtomicU64::new(0);
static ASYNC_LOG: AtomicBool = AtomicBool::new(false);
static ISSUED: AtomicU64 = AtomicU64::new(0);
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// The most bytes of lines that wait for one lane's thread, some 2,500 lines:
/// past it a line is left out and counted. The memory is taken once, before
/// the first line waits: nothing is allocated under a lane's lock.
const LANE_BYTES: usize = 1 << 20;
/// Room past [`LANE_BYTES`] for warnings and errors alone.
const WARN_BYTES: usize = 64 << 10;
/// How long a thread that says a warning waits for the lane's thread to write
/// it, and one that says an error for the write another thread is at.
const WARN_WAIT: Duration = Duration::from_millis(2);
const ERROR_WAIT: Duration = Duration::from_millis(250);
/// A write this long is said in the log.
const LONG_WRITE: Duration = Duration::from_millis(50);
/// The most [`flush`] waits.
const FLUSH_MOST: Duration = Duration::from_millis(250);
/// The most the end of the process waits for the file: longer than the
/// longest write seen to stand (1.36 s). The console gets [`FLUSH_MOST`]: a
/// launcher that stopped reading may never come back.
const LAST_LINES_MOST: Duration = Duration::from_secs(2);

/// Whether the lanes' threads write ([`title_runs`]).
static OFF_THREAD: AtomicBool = AtomicBool::new(false);
static LANES: OnceLock<Vec<&'static Lane>> = OnceLock::new();

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

/// One destination of the log (the console, the run's file) and the lines
/// that wait for it. Each has a thread of its own: a console that stands does
/// not keep the file from its lines.
struct Lane {
    console: bool,
    /// Taken before `waiting` where both are held, and never by a thread that
    /// only has a line to give.
    out: Mutex<Out>,
    waiting: Mutex<Waiting>,
    more: Condvar,
    /// Lines given, and lines written: apart, so that a crash handler can wait
    /// for them without a lock.
    given: AtomicU64,
    written: AtomicU64,
    /// The longest long write ([`LONG_WRITE`]), in milliseconds, that another
    /// thread than the lane's did itself and the log does not say yet.
    own_long_ms: AtomicU64,
    /// The lines given ([`Lane::given`]) when a warning last waited in vain:
    /// until they are written no other warning waits.
    in_vain: AtomicU64,
}

struct Out {
    to: Box<dyn Write + Send>,
    taken: Vec<u8>,
}

struct Waiting {
    lines: Vec<u8>,
    left_out: u64,
    asleep: bool,
}

impl Lane {
    fn new(console: bool, to: Box<dyn Write + Send>) -> Self {
        Self {
            console,
            out: Mutex::new(Out { to, taken: Vec::new() }),
            waiting: Mutex::new(Waiting { lines: Vec::new(), left_out: 0, asleep: false }),
            more: Condvar::new(),
            given: AtomicU64::new(0),
            written: AtomicU64::new(0),
            own_long_ms: AtomicU64::new(0),
            in_vain: AtomicU64::new(0),
        }
    }

    /// Takes the memory the waiting lines go to.
    fn make_ready(&self) {
        held(&self.out).taken = Vec::with_capacity(LANE_BYTES + WARN_BYTES);
        held(&self.waiting).lines = Vec::with_capacity(LANE_BYTES + WARN_BYTES);
    }

    /// Takes a line of `level`: left to the lane's thread, but an error is in
    /// the file when this returns, and a warning is given a moment to get
    /// there. The console's reader may be slow, so there only an error waits.
    fn say(&self, line: &[u8], level: tracing::Level) {
        let warning = level <= tracing::Level::WARN;
        self.give(line, warning);
        if level == tracing::Level::ERROR {
            self.write_now(ERROR_WAIT, !self.console);
        } else if warning && !self.console && self.written.load(Ordering::Acquire) >= self.in_vain.load(Ordering::Relaxed) {
            let upto = self.given.load(Ordering::Acquire);
            self.write_now(WARN_WAIT, false);
            if self.written.load(Ordering::Acquire) < upto {
                self.in_vain.fetch_max(upto, Ordering::Relaxed);
            }
        }
    }

    /// Leaves a line to the lane's thread. Waits for no write.
    fn give(&self, line: &[u8], warning: bool) {
        let room = if warning { LANE_BYTES + WARN_BYTES } else { LANE_BYTES };
        let asleep = {
            let mut waiting = held(&self.waiting);
            if waiting.lines.len() + line.len() > room {
                waiting.left_out += 1;
                return;
            }
            waiting.lines.extend_from_slice(line);
            self.given.fetch_add(1, Ordering::Release);
            waiting.asleep
        };
        if asleep {
            self.more.notify_one();
        }
    }

    /// Returns once what was given so far is written: with `own` by the calling
    /// thread, unless another is writing, else by the lane's thread alone. For
    /// another thread's write it waits at most `most`; its own has no limit.
    fn write_now(&self, most: Duration, own: bool) {
        let upto = self.given.load(Ordering::Acquire);
        let began = Instant::now();
        let mut looks = 0u32;
        while self.written.load(Ordering::Acquire) < upto {
            if own {
                let free = match self.out.try_lock() {
                    Ok(out) => Some(out),
                    Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
                    Err(TryLockError::WouldBlock) => None,
                };
                if let Some(out) = free {
                    self.note_own(self.write_from(out));
                    return;
                }
            }
            if began.elapsed() >= most {
                return;
            }
            // Most writes take microseconds: a sleep would be far longer.
            looks += 1;
            if looks < 200 {
                std::thread::yield_now();
            } else {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// Keeps a long write another thread than the lane's did itself, for the
    /// lane's thread to say: that thread is inside a log call here.
    fn note_own(&self, took: Duration) {
        if took >= LONG_WRITE {
            self.own_long_ms.fetch_max(took.as_millis() as u64, Ordering::Relaxed);
        }
    }

    /// Writes what waits, on the calling thread; how long the write took.
    fn write_out(&self) -> Duration {
        self.write_from(held(&self.out))
    }

    fn write_from(&self, mut out: MutexGuard<'_, Out>) -> Duration {
        let out = &mut *out;
        let (left_out, upto) = {
            let mut waiting = held(&self.waiting);
            if waiting.lines.is_empty() {
                return Duration::ZERO;
            }
            std::mem::swap(&mut waiting.lines, &mut out.taken);
            (std::mem::take(&mut waiting.left_out), self.given.load(Ordering::Relaxed))
        };
        let began = Instant::now();
        let _ = out.to.write_all(&out.taken);
        if left_out != 0 {
            let _ = writeln!(out.to, "xiaohu-log: left out {left_out} lines here: the log could not be written fast enough");
        }
        out.taken.clear();
        self.written.store(upto, Ordering::Release);
        began.elapsed()
    }

    /// The lane's thread.
    fn run(&self) {
        static LONG_WRITES: AtomicU64 = AtomicU64::new(0);
        loop {
            {
                let mut waiting = held(&self.waiting);
                while waiting.lines.is_empty() {
                    waiting.asleep = true;
                    waiting = self.more.wait(waiting).unwrap_or_else(|e| e.into_inner());
                }
                waiting.asleep = false;
            }
            let took = self.write_out();
            let own_ms = self.own_long_ms.swap(0, Ordering::Relaxed);
            if own_ms != 0 {
                tracing::info!(
                    ms = own_ms,
                    to = if self.console { "the console or launcher" } else { "the file" },
                    "log: a thread that said an error, or left a pipeline breadcrumb, wrote it itself and stood in the write"
                );
            }
            if took >= LONG_WRITE {
                // Not each: with a console that is always slow, the line about
                // one long write would be the next.
                let times = LONG_WRITES.fetch_add(1, Ordering::Relaxed) + 1;
                if times.is_power_of_two() {
                    tracing::info!(
                        ms = took.as_millis() as u64,
                        times,
                        to = if self.console { "the console or launcher" } else { "the file" },
                        "log: a write stood; the title did not wait for it (XIAOHU_ASYNC_LOG)"
                    );
                }
            }
        }
    }

    #[cfg(test)]
    fn settled(&self) -> bool {
        self.written.load(Ordering::Acquire) == self.given.load(Ordering::Acquire)
    }
}

/// The title presents: from here on no thread of its own writes to the log
/// (module comment). Every later call does nothing.
pub fn title_runs() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let Some(lanes) = LANES.get() else { return };
    ONCE.call_once(|| {
        for &lane in lanes {
            lane.make_ready();
            if std::thread::Builder::new()
                .name("xiaohu-log".to_owned())
                .spawn(move || lane.run())
                .is_err()
            {
                // Without its thread nobody would write the lines.
                return;
            }
        }
        OFF_THREAD.store(true, Ordering::Release);
        tracing::info!("log: written by threads of its own from now on (XIAOHU_ASYNC_LOG=0: by the threads that log)");
    });
}

struct LaneWriter(&'static Lane);

/// Where one line goes. The formatter hands a whole line over in one write.
struct LaneLine {
    lane: &'static Lane,
    level: tracing::Level,
}

impl Write for LaneLine {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        if OFF_THREAD.load(Ordering::Acquire) {
            self.lane.say(line, self.level);
        } else if !self.lane.console {
            held(&self.lane.out).to.write_all(line)?;
        } else if self.level == tracing::Level::INFO {
            InfoWriter.write_all(line)?;
        } else {
            std::io::stderr().write_all(line)?;
        }
        Ok(line.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LaneWriter {
    type Writer = LaneLine;

    fn make_writer(&'a self) -> LaneLine {
        LaneLine { lane: self.0, level: tracing::Level::WARN }
    }

    fn make_writer_for(&'a self, meta: &tracing::Metadata<'_>) -> LaneLine {
        LaneLine { lane: self.0, level: *meta.level() }
    }
}

fn leaked_lane(console: bool, to: Box<dyn Write + Send>) -> &'static Lane {
    Box::leak(Box::new(Lane::new(console, to)))
}

fn init_lanes(filter: EnvFilter, file: Option<std::fs::File>) {
    let console = leaked_lane(true, Box::new(std::io::stderr()));
    let file = file.map(|f| leaked_lane(false, Box::new(f)));
    let file_layer = file.map(|lane| {
        tracing_subscriber::fmt::layer()
            .with_target(true)
            .with_ansi(false)
            .with_writer(LaneWriter(lane))
    });
    let installed = tracing_subscriber::registry()
        .with(CAP)
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_target(true).with_writer(LaneWriter(console)))
        .with(file_layer)
        .try_init();
    if installed.is_ok() {
        let _ = LANES.set(std::iter::once(console).chain(file).collect());
    }
}

/// Waits until queued log lines are flushed (at most 250 ms); instant no-op
/// while the threads that log write themselves.
pub fn flush() {
    drain(FLUSH_MOST);
}

/// [`flush`] with up to `file_most` for the file's lane. Whether every lane
/// wrote what it had been given by now. Takes no lock and no memory: crash
/// handlers call it.
fn drain(file_most: Duration) -> bool {
    let target = ISSUED.load(Ordering::Acquire);
    let queue_done = || {
        let done = FINISHED.load(Ordering::Acquire);
        if ASYNC_LOG.load(Ordering::Relaxed) {
            done == ISSUED.load(Ordering::Acquire)
        } else {
            done >= target
        }
    };
    // The console and the file.
    let mut goals = [0u64; 2];
    for (goal, lane) in goals.iter_mut().zip(LANES.get().into_iter().flatten()) {
        *goal = lane.given.load(Ordering::Acquire);
    }
    let began = Instant::now();
    loop {
        let waited = began.elapsed();
        let (mut written, mut wait) = (true, false);
        for (&goal, lane) in goals.iter().zip(LANES.get().into_iter().flatten()) {
            if lane.written.load(Ordering::Acquire) < goal {
                written = false;
                let most = if lane.console { FLUSH_MOST } else { file_most };
                wait |= waited < most;
            }
        }
        if !wait && (queue_done() || waited >= FLUSH_MOST) {
            return written;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A breadcrumb has to be written before the driver is called: the calling
/// thread writes what waits itself. Not with `XIAOHU_ASYNC_LOG=1`; the legacy
/// LOG_THREAD switches wait for their thread.
pub fn flush_pipeline_breadcrumb() {
    if OFF_THREAD.load(Ordering::Acquire) {
        if let Some(lanes) = LANES.get() {
            write_breadcrumb(lanes);
        }
    } else if !ASYNC_LOG.load(Ordering::Relaxed) {
        flush();
    }
}

/// Writes what waits for the file, on the calling thread. The console's lines
/// are left to its own thread: thousands of breadcrumbs come in one start on an
/// Intel card, each from a thread that makes a pipeline, and a launcher that
/// stands would stop them all. Without a file the console has to keep them.
fn write_breadcrumb(lanes: &[&'static Lane]) {
    let file = lanes.iter().any(|lane| !lane.console);
    for lane in lanes.iter().filter(|lane| !(file && lane.console)) {
        lane.note_own(lane.write_out());
    }
}

/// Best-effort termination drain. Never take the sender lock from a crash handler.
pub fn flush_on_termination() {
    if ASYNC_LOG.load(Ordering::Acquire) {
        flush();
    } else if OFF_THREAD.load(Ordering::Acquire) {
        // The long wait once: an exit comes here several times.
        static WAITED_LONG: AtomicBool = AtomicBool::new(false);
        let most = if WAITED_LONG.load(Ordering::Relaxed) { FLUSH_MOST } else { LAST_LINES_MOST };
        // What is said from here on is written by who says it: the process may
        // end the lanes' threads first. Not while one of them still stands in
        // a write, or the end of the process would wait for it too.
        if drain(most) {
            OFF_THREAD.store(false, Ordering::Release);
        } else {
            WAITED_LONG.store(true, Ordering::Relaxed);
        }
    }
}

/// Formats a UTC Unix timestamp as `YYYYMMDD-HHMMSS`.
fn stamp_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rest = secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60
    )
}

/// Prepares a fresh `xiaohu-v3-<YYYYMMDD-HHMMSS>-<pid>.log` path inside `logs_dir`,
/// ensuring `logs_dir` is outside the source tree and pruning older `xiaohu-v3-*.log`
/// files so at most the 10 newest remain.
pub fn prepare_run_log(logs_dir: &Path) -> Result<PathBuf> {
    ensure_outside_repo(logs_dir)?;
    std::fs::create_dir_all(logs_dir)
        .with_context(|| format!("creating {}", logs_dir.display()))?;
    let mut old: Vec<PathBuf> = std::fs::read_dir(logs_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(LOG_PREFIX))
                && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("log"))
        })
        .collect();
    old.sort();
    for gone in old.iter().rev().skip(9) {
        let _ = std::fs::remove_file(gone);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    Ok(logs_dir.join(format!("{LOG_PREFIX}{}-{}.log", stamp_utc(now), std::process::id())))
}

#[derive(Clone, Copy)]
enum Dest {
    Console,
    File,
    Diagnostic(fn(&[u8])),
}

static DIAGNOSTICS: std::sync::OnceLock<SyncSender<(Dest, Vec<u8>)>> = std::sync::OnceLock::new();

pub fn async_diagnostics_enabled() -> bool {
    DIAGNOSTICS.get().is_some()
}

/// Returns true when the async worker owns this diagnostic (including a queue-full drop).
pub fn queue_diagnostic(bytes: &[u8], write: fn(&[u8])) -> bool {
    let Some(queue) = DIAGNOSTICS.get() else { return false };
    drop(QueuedLine {
        dest: Dest::Diagnostic(write),
        bytes: bytes.to_vec(),
        queue: queue.clone(),
    });
    true
}

static TRIGGER_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

pub fn trigger_trace_enabled() -> bool {
    static ENABLED: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        ["XIAOHU_TRIGGER_TRACE", "VICTORY_TRIGGER_TRACE"].into_iter()
            .filter_map(|key| std::env::var(key).ok())
            .find(|value| !value.trim().is_empty())
            .is_some_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
    });
    *ENABLED
}

fn trigger_logs_dir() -> PathBuf {
    crate::config::Config::load()
        .map(|c| c.logs_dir)
        .unwrap_or_else(|_| std::env::temp_dir())
}

pub fn open_trigger_trace() -> Option<std::fs::File> {
    match TRIGGER_DIR.get() {
        Some(dir) => open_trigger_trace_in(dir),
        None => open_trigger_trace_in(&trigger_logs_dir()),
    }
}

fn open_trigger_trace_in(logs_dir: &Path) -> Option<std::fs::File> {
    let _ = std::fs::create_dir_all(logs_dir);
    let path = logs_dir.join("trigger-trace.log");
    let mut file = std::fs::File::create(&path).ok();
    if let Some(f) = file.as_mut() {
        let _ = writeln!(
            f,
            "# DualSense trigger trace (XIAOHU_TRIGGER_TRACE=1) path={}",
            path.display()
        );
        let _ = f.flush();
        tracing::info!(path = %path.display(), "trigger_trace: logging to file");
    } else {
        tracing::warn!(path = %path.display(), "trigger_trace: could not create file");
    }
    file
}

struct QueuedLine {
    dest: Dest,
    bytes: Vec<u8>,
    queue: SyncSender<(Dest, Vec<u8>)>,
}

impl Write for QueuedLine {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for QueuedLine {
    fn drop(&mut self) {
        if self.bytes.is_empty() {
            return;
        }
        let bytes = std::mem::take(&mut self.bytes);
        // In async-log mode reserve before publication. A concurrent drain
        // must see the line even if try_send has not returned to this thread.
        let reserve = ASYNC_LOG.load(Ordering::Relaxed);
        if reserve {
            ISSUED.fetch_add(1, Ordering::AcqRel);
        }
        match self.queue.try_send((self.dest, bytes)) {
            Ok(()) if !reserve => {
                ISSUED.fetch_add(1, Ordering::AcqRel);
            }
            Ok(()) => {}
            Err(_) => {
                let prior = DROPPED.fetch_add(1, Ordering::Relaxed);
                if reserve {
                    // The worker can empty the queue between try_send and
                    // the counter increment. Wake it for the first unreported
                    // drop, transferring this reservation to the empty write.
                    if prior == 0 && self.queue.try_send((self.dest, Vec::new())).is_ok() {
                        return;
                    }
                    FINISHED.fetch_add(1, Ordering::Release);
                }
            }
        }
    }
}

struct QueuedWriter {
    dest: Dest,
    queue: SyncSender<(Dest, Vec<u8>)>,
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for QueuedWriter {
    type Writer = QueuedLine;

    fn make_writer(&'a self) -> QueuedLine {
        QueuedLine {
            dest: self.dest,
            bytes: Vec::with_capacity(256),
            queue: self.queue.clone(),
        }
    }
}

fn write_loop(lines: Receiver<(Dest, Vec<u8>)>, mut file: Option<std::fs::File>) {
    let mut console = std::io::stderr();
    while let Ok((dest, bytes)) = lines.recv() {
        match dest {
            Dest::Diagnostic(write) => {
                if !bytes.is_empty() { write(&bytes); }
            }
            Dest::Console => {
                let _ = console.write_all(&bytes);
            }
            Dest::File => {
                if let Some(f) = file.as_mut() {
                    let _ = f.write_all(&bytes);
                }
            }
        }
        let dropped = DROPPED.swap(0, Ordering::Relaxed);
        if dropped > 0 {
            let note = format!("xiaohu-log: dropped {dropped} log lines (queue full)\n");
            let _ = console.write_all(note.as_bytes());
            if let Some(f) = file.as_mut() {
                let _ = f.write_all(note.as_bytes());
            }
        }
        FINISHED.fetch_add(1, Ordering::AcqRel);
    }
}

fn open_log_file(path: &OsStr) -> Option<std::fs::File> {
    let p = Path::new(path);
    if let Some(parent) = p.parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    for attempt in 0..4 {
        match std::fs::OpenOptions::new().create(true).append(true).open(p) {
            Ok(f) => return Some(f),
            Err(_) if attempt < 3 => std::thread::sleep(std::time::Duration::from_millis(50)),
            Err(e) => {
                eprintln!(
                    "Xiaohu log file could not be opened ({}): {e}; logging to console only",
                    p.display()
                );
                return None;
            }
        }
    }
    None
}

fn log_file_env() -> Option<std::ffi::OsString> {
    std::env::var_os("XIAOHU_LOG_FILE")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("VICTORY_LOG_FILE").filter(|v| !v.is_empty()))
}

fn enabled(key: &str) -> bool {
    std::env::var(key).is_ok_and(|v| v.trim() == "1")
}

pub fn init() {
    let filter = filter(
        std::env::var("XIAOHU_LOG").ok(),
        std::env::var("VICTORY_LOG").ok(),
        std::env::var("RUST_LOG").ok(),
    );

    let file = log_file_env().and_then(|p| open_log_file(&p));

    let async_log = enabled("XIAOHU_ASYNC_LOG");
    if async_log || enabled("XIAOHU_LOG_THREAD") || enabled("VICTORY_LOG_THREAD") {
        let (queue, lines) = std::sync::mpsc::sync_channel::<(Dest, Vec<u8>)>(QUEUE);
        let has_file = file.is_some();
        if async_log && trigger_trace_enabled() { let _ = TRIGGER_DIR.set(trigger_logs_dir()); }
        let started = std::thread::Builder::new()
            .name("xiaohu-log".to_owned())
            .spawn(move || write_loop(lines, file))
            .is_ok();
        if started {
            let file_layer = has_file.then(|| {
                tracing_subscriber::fmt::layer()
                    .with_target(true)
                    .with_ansi(false)
                    .with_writer(QueuedWriter {
                        dest: Dest::File,
                        queue: queue.clone(),
                    })
            });
            let installed = tracing_subscriber::registry()
                .with(CAP)
                .with(filter)
                .with(
                    tracing_subscriber::fmt::layer()
                        .with_target(true)
                        .with_writer(QueuedWriter {
                            dest: Dest::Console,
                            queue: queue.clone(),
                        }),
                )
                .with(file_layer)
                .try_init();
            if installed.is_ok() && async_log {
                ASYNC_LOG.store(true, Ordering::Release);
                let _ = DIAGNOSTICS.set(queue);
            }
            return;
        }
        let retry_file = log_file_env().and_then(|p| open_log_file(&p));
        init_sync(filter, retry_file);
        return;
    }

    // Read by hand: the shared switch reader warns through the log made here.
    let direct = std::env::var("XIAOHU_ASYNC_LOG")
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
    if direct {
        init_sync(filter, file);
    } else {
        init_lanes(filter, file);
    }
}

/// Put this guard at the outermost process entry point, outside recovery handlers.
pub struct DrainOnPanic;

impl Drop for DrainOnPanic {
    fn drop(&mut self) {
        if std::thread::panicking() {
            flush_on_termination();
        }
    }
}

fn init_sync(filter: EnvFilter, file: Option<std::fs::File>) {
    let file_layer = file.map(|f| {
        tracing_subscriber::fmt::layer()
            .with_target(true)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(f))
    });
    let _ = tracing_subscriber::registry()
        .with(CAP)
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(true)
                .with_writer(
                    std::io::stderr
                        .with_filter(|metadata| *metadata.level() != tracing::Level::INFO)
                        .or_else(|| InfoWriter),
                ),
        )
        .with(file_layer)
        .try_init();
}

/// The filter `XIAOHU_LOG`'s value asks for, else `VICTORY_LOG`'s, else `RUST_LOG`'s, else
/// [`DEFAULT`]. Whitespace goes, as cmd keeps it (`set XIAOHU_LOG=info && ...`
/// stores `"info "`, which the filter would read as a target named `info `)
/// and as a user writes it after commas or around `=`; an empty value, or
/// one with only commas and spaces, is as unset (the filter reads it as no
/// level at all, not even errors). A value that is set but does not parse
/// is reported on stderr (tracing is not installed yet) before [`DEFAULT`]
/// is used.
fn filter(xiaohu: Option<String>, victory: Option<String>, rust: Option<String>) -> EnvFilter {
    filter_to(xiaohu, victory, rust, &mut std::io::stderr())
}

/// [`filter`], with the warning for an unparseable value going to `warn`.
/// Write errors are ignored so a closed or detached stderr (a GUI launch
/// without a console) never turns a bad env value into a panic.
fn filter_to(xiaohu: Option<String>, victory: Option<String>, rust: Option<String>, warn: &mut impl Write) -> EnvFilter {
    let Some((source, v)) = [("XIAOHU_LOG", xiaohu), ("VICTORY_LOG", victory), ("RUST_LOG", rust)]
        .into_iter()
        .filter_map(|(source, value)| normalize_filter_value(&value?).map(|v| (source, v)))
        .next()
    else {
        return EnvFilter::new(DEFAULT);
    };
    let parsed = if v.split(',').any(is_invalid_bare_numeric_level) {
        Err("invalid bare numeric level".to_owned())
    } else {
        EnvFilter::try_new(&v).map_err(|error| error.to_string())
    };
    match parsed {
        Ok(filter) => filter,
        Err(error) => {
            let shown = truncated_filter_value(&v);
            let _ = writeln!(
                warn,
                "xiaohu: {source} value {shown:?} could not be parsed ({error}); \
                 using the default filter"
            );
            EnvFilter::new(DEFAULT)
        }
    }
}

/// Each comma-separated directive trimmed, empty ones dropped, rejoined with
/// `,`, or `None` when nothing remains. Trimming before `try_new` matters:
/// upstream splits on `,` and `Directive::parse` slices its input by offsets
/// from the trimmed string, so a leading space after a comma can slice
/// inside a multibyte character and panic. For a directive without `[`,
/// spaces around the first `=` go too; span/field directives upstream
/// already split naively on `,` and are not rescued here.
fn normalize_filter_value(value: &str) -> Option<String> {
    let chunks: Vec<String> = value
        .split(',')
        .map(|chunk| {
            let chunk = chunk.trim();
            if chunk.contains('[') {
                chunk.to_owned()
            } else if let Some(eq) = chunk.find('=') {
                let (target, level) = chunk.split_at(eq);
                format!("{}={}", target.trim_end(), level[1..].trim_start())
            } else {
                chunk.to_owned()
            }
        })
        .filter(|chunk| !chunk.is_empty())
        .collect();
    (!chunks.is_empty()).then(|| chunks.join(","))
}

/// A bare chunk of digits (optionally `-`-led) outside `0`..=`5`, the levels
/// `LevelFilter` parses. Upstream would read it as a dead target at `TRACE`
/// with no warning, unlike `xiaohu=6`, which fails to parse.
fn is_invalid_bare_numeric_level(chunk: &str) -> bool {
    let digits = chunk.strip_prefix('-').unwrap_or(chunk);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    if chunk.starts_with('-') {
        return true;
    }
    let digits = digits.trim_start_matches('0');
    match digits.as_bytes() {
        [] => false,
        [digit] => *digit > b'5',
        _ => true,
    }
}

fn truncated_filter_value(value: &str) -> String {
    const MAX_CHARS: usize = 200;
    if value.chars().count() <= MAX_CHARS {
        value.to_owned()
    } else {
        let truncated: String = value.chars().take(MAX_CHARS).collect();
        format!("{truncated}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(xiaohu: Option<&str>, victory: Option<&str>, rust: Option<&str>) -> String {
        filter(
            xiaohu.map(str::to_owned),
            victory.map(str::to_owned),
            rust.map(str::to_owned),
        )
        .to_string()
    }

    // The subscriber, panic hook and queue counters are process-wide. A fresh
    // test process also lets us exercise termination without changing the
    // logger or environment of concurrently running tests.
    #[test]
    fn async_log_routes_drains_and_counts_drops() {
        const MODE: &str = "XIAOHU_TEST_ASYNC_LOG_CHILD";
        const LAST: &str = "async logger final record";
        const AFTER: &str = "said after the drain";
        if let Ok(mode) = std::env::var(MODE) {
            let path = PathBuf::from(std::env::var_os("XIAOHU_LOG_FILE").unwrap());
            if mode == "overflow" {
                ASYNC_LOG.store(true, Ordering::Release);
                let (queue, lines) = std::sync::mpsc::sync_channel(1);
                for text in ["kept\n", "dropped\n", "also dropped\n"] {
                    drop(QueuedLine {
                        dest: Dest::File,
                        bytes: text.as_bytes().to_vec(),
                        queue: queue.clone(),
                    });
                }
                assert_eq!(ISSUED.load(Ordering::Acquire) - FINISHED.load(Ordering::Acquire), 1);
                drop(queue);
                write_loop(lines, Some(std::fs::File::create(path).unwrap()));
                assert_eq!(ISSUED.load(Ordering::Acquire), FINISHED.load(Ordering::Acquire));
                return;
            }
            init();
            assert_eq!(ASYNC_LOG.load(Ordering::Acquire), matches!(mode.as_str(), "exit" | "panic"));
            assert_eq!(LANES.get().is_some(), matches!(mode.as_str(), "off" | "title"));
            if mode == "title" {
                tracing::info!("before the title");
                let given = || LANES.get().unwrap().iter().map(|lane| lane.given.load(Ordering::Acquire)).min();
                assert_eq!(given(), Some(0), "a start's lines are written at once");
                title_runs();
                assert!(OFF_THREAD.load(Ordering::Acquire));
                tracing::info!("{LAST}");
                assert!(given() >= Some(2));
                flush_pipeline_breadcrumb();
                flush_on_termination();
                assert!(!OFF_THREAD.load(Ordering::Acquire));
                let before = given();
                tracing::warn!("{AFTER}");
                assert_eq!(given(), before, "written by the thread that says it");
                return;
            }
            tracing::info!("{LAST}");
            if mode == "panic" {
                // Hold a diagnostic on the worker until a caught panic has returned.
                static GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
                let gate = GATE.lock().unwrap();
                assert!(queue_diagnostic(b"wait", |_| { drop(GATE.lock().unwrap()); }));
                let boundary = DrainOnPanic;
                let started = std::time::Instant::now();
                assert!(std::panic::catch_unwind(|| panic!("recover")).is_err());
                assert!(started.elapsed() < std::time::Duration::from_millis(200));
                drop(gate);
                assert!(std::panic::catch_unwind(move || {
                    let _boundary = boundary;
                    panic!("leaving process boundary");
                }).is_err());
                assert_eq!(ISSUED.load(Ordering::Acquire), FINISHED.load(Ordering::Acquire));
            }
            flush_on_termination();
            assert_eq!(ISSUED.load(Ordering::Acquire), FINISHED.load(Ordering::Acquire));
            return;
        }

        for mode in ["off", "direct", "title", "exit", "panic", "overflow"] {
            let path = std::env::temp_dir().join(format!("xiaohu-async-{}-{mode}.log", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", "logging::tests::async_log_routes_drains_and_counts_drops", "--nocapture"])
                .env(MODE, mode)
                .env_remove("XIAOHU_LOG_THREAD")
                .env_remove("VICTORY_LOG_THREAD")
                .env_remove("XIAOHU_ASYNC_LOG")
                .env("XIAOHU_LOG", "info")
                .env("XIAOHU_LOG_FILE", &path);
            match mode {
                "off" | "title" => {}
                "direct" => {
                    child.env("XIAOHU_ASYNC_LOG", "0 ");
                }
                _ => {
                    child.env("XIAOHU_ASYNC_LOG", "1 ");
                }
            }
            let output = child.output().unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{mode}: {stderr}");
            let file = std::fs::read_to_string(&path).unwrap();
            std::fs::remove_file(path).unwrap();
            if mode == "overflow" {
                let note = "xiaohu-log: dropped 2 log lines (queue full)";
                assert_eq!(file, format!("kept\n{note}\n"));
                assert!(stderr.contains(note));
            } else {
                assert!(file.contains(LAST), "{mode}: {file}");
                assert!(stderr.contains(LAST), "{mode}: {stderr}");
            }
            if mode == "title" {
                for text in [file.as_str(), &stderr] {
                    let at = |line: &str| text.find(line).unwrap_or_else(|| panic!("{line}: {text}"));
                    assert!(at("before the title") < at(LAST) && at(LAST) < at(AFTER), "{text}");
                }
            }
        }
    }

    /// A sink whose writes stand while the test holds the lock.
    struct Gated(&'static Mutex<Vec<u8>>);

    impl Write for Gated {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            held(self.0).extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn gated() -> (&'static Lane, &'static Mutex<Vec<u8>>) {
        gated_as(false)
    }

    fn gated_as(console: bool) -> (&'static Lane, &'static Mutex<Vec<u8>>) {
        let to: &'static Mutex<Vec<u8>> = Box::leak(Box::new(Mutex::new(Vec::new())));
        let lane = leaked_lane(console, Box::new(Gated(to)));
        lane.make_ready();
        (lane, to)
    }

    #[test]
    fn a_line_does_not_wait_for_a_write_that_stands() {
        let (lane, to) = gated();
        std::thread::spawn(move || lane.run());
        let gate = held(to);
        // With the write on this thread the first line would never come back.
        for n in 0..100 {
            lane.give(format!("line {n}\n").as_bytes(), false);
        }
        assert!(!lane.settled());
        drop(gate);
        let began = std::time::Instant::now();
        while !lane.settled() {
            assert!(began.elapsed() < std::time::Duration::from_secs(20), "the lane's thread never wrote");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let wanted: String = (0..100).map(|n| format!("line {n}\n")).collect();
        assert_eq!(String::from_utf8(held(to).clone()).unwrap(), wanted, "every line, in order");
    }

    /// No thread of the lane's runs here, as if the process ended before it
    /// woke: an `abort` right after an error must not take the line along.
    #[test]
    fn an_error_is_written_with_what_came_before_when_the_call_returns() {
        let (lane, to) = gated();
        lane.say(b"note\n", tracing::Level::INFO);
        lane.say(b"warning\n", tracing::Level::WARN);
        assert!(held(to).is_empty(), "left to the lane's thread");
        lane.say(b"error\n", tracing::Level::ERROR);
        assert_eq!(held(to).as_slice(), b"note\nwarning\nerror\n");
    }

    /// The write would stand and nobody is at it yet: the thread that says the
    /// warning must not begin it.
    #[test]
    fn a_warning_is_never_written_by_the_thread_that_says_it() {
        let (lane, to) = gated();
        let gate = held(to);
        let (told, back) = mpsc::channel();
        std::thread::spawn(move || {
            let took: Vec<Duration> = (0..10)
                .map(|_| {
                    let began = Instant::now();
                    lane.say(b"warning\n", tracing::Level::WARN);
                    began.elapsed()
                })
                .collect();
            let _ = told.send(took);
        });
        let took = back.recv_timeout(Duration::from_secs(20)).expect("it stood in the write");
        assert!(took[0] >= WARN_WAIT, "{took:?}");
        // The quickest of the others: the test's own thread can lose the
        // processor for longer than the limit.
        assert!(took[1..].iter().min().unwrap() < &WARN_WAIT, "one wait for the write that stands: {took:?}");
        assert!(gate.is_empty());
        drop(gate);

        // The lane's thread writes them, without another line to wake it.
        std::thread::spawn(move || lane.run());
        let began = Instant::now();
        while !lane.settled() {
            assert!(began.elapsed() < Duration::from_secs(20), "the lane's thread never wrote");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(held(to).as_slice(), b"warning\n".repeat(10).as_slice());
        // The write that stood has ended: the next warning is waited for.
        let written = (0..1000).any(|_| {
            lane.say(b"later\n", tracing::Level::WARN);
            lane.settled()
        });
        assert!(written, "a warning is in the file again when the call returns");
    }

    #[test]
    fn a_breadcrumb_is_in_the_file_though_the_console_stands() {
        let (console, shown) = gated_as(true);
        let (file, kept) = gated();
        for lane in [console, file] {
            lane.give(b"creating\n", false);
        }
        let stands = held(shown);
        let (told, back) = mpsc::channel();
        std::thread::spawn(move || {
            write_breadcrumb(&[console, file]);
            let _ = told.send(());
        });
        back.recv_timeout(Duration::from_secs(20)).expect("it stood in the console's write");
        assert_eq!(held(kept).as_slice(), b"creating\n");
        assert!(stands.is_empty() && !console.settled(), "left to the console's own thread");
        drop(stands);

        // Without a file the console is all there is.
        write_breadcrumb(&[console]);
        assert_eq!(held(shown).as_slice(), b"creating\n");
    }

    #[test]
    fn a_long_write_of_the_thread_that_logs_is_kept_for_the_log() {
        let (lane, _) = gated();
        lane.note_own(LONG_WRITE - Duration::from_millis(1));
        assert_eq!(lane.own_long_ms.load(Ordering::Relaxed), 0);
        lane.note_own(Duration::from_millis(300));
        lane.note_own(Duration::from_millis(60));
        assert_eq!(lane.own_long_ms.load(Ordering::Relaxed), 300, "the longest");
    }

    #[test]
    fn a_warning_waits_only_so_long_for_a_write_that_stands() {
        let (lane, to) = gated();
        std::thread::spawn(move || lane.run());
        let gate = held(to);
        lane.say(b"note\n", tracing::Level::INFO);
        // Until the lane's thread stands in the write: it holds `out` then.
        let began = Instant::now();
        while !(held(&lane.waiting).lines.is_empty() && lane.out.try_lock().is_err()) {
            assert!(began.elapsed() < Duration::from_secs(20), "the lane's thread never wrote");
            std::thread::sleep(Duration::from_millis(1));
        }
        let began = Instant::now();
        lane.say(b"warning\n", tracing::Level::WARN);
        assert!(began.elapsed() >= WARN_WAIT, "it waited for the write");
        assert!(held(&lane.waiting).lines.ends_with(b"warning\n"), "and left the line to the lane's thread");
        drop(gate);
    }

    #[test]
    fn a_full_lane_counts_what_it_leaves_out_and_goes_on() {
        let (lane, to) = gated();
        let line = vec![b'a'; LANE_BYTES / 4];
        for _ in 0..6 {
            lane.give(&line, false);
        }
        assert_eq!(lane.given.load(Ordering::Acquire), 4);
        lane.give(b"a warning\n", true);
        assert_eq!(lane.given.load(Ordering::Acquire), 5, "a warning still has room");
        lane.write_out();
        assert!(lane.settled());
        lane.give(b"next\n", false);
        lane.write_out();
        let text = String::from_utf8(held(to).clone()).unwrap();
        assert!(text[LANE_BYTES..].starts_with("a warning\nxiaohu-log: left out 2 lines here"), "{}", &text[LANE_BYTES..]);
        assert!(text.ends_with("next\n"));
        assert!(held(&lane.waiting).lines.capacity() >= LANE_BYTES, "the memory is kept");
    }

    #[test]
    fn utc_stamp_formats_known_epoch() {
        assert_eq!(stamp_utc(0), "19700101-000000");
        assert_eq!(stamp_utc(1_735_689_600), "20250101-000000");
    }

    #[test]
    fn prepare_run_log_uses_xiaohu_v3_prefix_and_prunes_old() {
        let dir = std::env::temp_dir().join(format!("xiaohu-log-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..12 {
            std::fs::write(dir.join(format!("{LOG_PREFIX}20260101-0000{i:02}-1.log")), "x")
                .unwrap();
        }
        let next = prepare_run_log(&dir).unwrap();
        assert!(
            next.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(LOG_PREFIX)
        );
        let remaining: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "log"))
            .collect();
        assert_eq!(remaining.len(), 9);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nested_frame_reports_keep_one_batch_until_the_outer_scope_ends() {
        let report = super::frame_report();
        let mut writer = super::InfoWriter;
        writer.write_all(b"first").unwrap();
        {
            let _nested = super::frame_report();
            writer.write_all(b"second").unwrap();
        }
        let batch = super::REPORT.take();
        drop(report);
        assert_eq!(batch.as_deref(), Some(b"firstsecond".as_slice()));
        assert!(super::REPORT.take().is_none());
    }

    #[test]
    fn an_empty_value_is_as_unset() {
        assert_eq!(read(Some(""), None, None), DEFAULT);
        assert_eq!(read(Some("  "), None, None), DEFAULT);
        assert_eq!(read(Some(""), Some("  "), Some("warn")), "warn");
        assert_eq!(read(Some(""), Some("debug"), Some("warn")), "debug");
        let off = filter(Some(String::new()), None, None).max_level_hint();
        assert_ne!(
            off,
            Some(LevelFilter::OFF),
            "an empty XIAOHU_LOG must not silence every line"
        );
    }

    #[test]
    fn the_spaces_cmd_keeps_are_not_part_of_the_filter() {
        assert_eq!(read(Some("info "), None, None), "info");
        assert_eq!(
            read(Some("xiaohu_loader=trace,info "), None, None),
            "xiaohu_loader=trace,info"
        );
        assert_eq!(read(None, Some(" warn "), None), "warn");
        assert_eq!(read(None, None, Some(" debug\r")), "debug");
    }

    #[test]
    fn xiaohu_log_wins_over_victory_and_rust_log() {
        assert_eq!(read(Some("warn"), Some("debug"), Some("trace")), "warn");
        assert_eq!(read(None, Some("debug"), Some("trace")), "debug");
        assert_eq!(read(None, None, Some("trace")), "trace");
        assert_eq!(read(None, None, None), DEFAULT);
    }

    fn read_warning(xiaohu: Option<&str>, rust: Option<&str>) -> (String, String) {
        let mut buf = Vec::new();
        let f = filter_to(xiaohu.map(str::to_owned), None, rust.map(str::to_owned), &mut buf);
        (f.to_string(), String::from_utf8(buf).expect("UTF-8 warning"))
    }

    #[test]
    fn an_unparseable_value_warns_and_falls_back_to_default() {
        let (filter, warning) = read_warning(Some("xiaohu_gpu=trac"), None);
        assert_eq!(filter, DEFAULT);
        assert!(warning.contains("\"xiaohu_gpu=trac\""));
        assert!(warning.contains("default filter"));
    }

    #[test]
    fn the_selected_value_is_the_one_reported() {
        // XIAOHU_LOG wins, so a good RUST_LOG does not rescue a bad XIAOHU_LOG.
        let (filter, warning) = read_warning(Some("xiaohu_gpu=trac"), Some("warn"));
        assert_eq!(filter, DEFAULT);
        assert!(warning.contains("xiaohu_gpu=trac"));
        // A bad RUST_LOG behind an unset XIAOHU_LOG is reported too.
        let (_, warning) = read_warning(Some(" "), Some("xiaohu_gpu=trac"));
        assert!(warning.contains("xiaohu_gpu=trac"));
    }

    #[test]
    fn unset_empty_and_valid_values_do_not_warn() {
        for (xiaohu, rust) in [
            (None, None),
            (Some(""), None),
            (Some("  "), Some("")),
            (Some("info "), None),
            (None, Some("warn")),
        ] {
            let (_, warning) = read_warning(xiaohu, rust);
            assert!(warning.is_empty(), "{xiaohu:?}/{rust:?} warned: {warning}");
        }
    }

    #[test]
    fn the_warning_survives_a_broken_stderr() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        // Must not panic when stderr is closed.
        let f = filter_to(Some("xiaohu_gpu=trac".into()), None, None, &mut Broken);
        assert_eq!(f.to_string(), DEFAULT);
    }

    #[test]
    fn spaces_after_commas_do_not_panic_or_discard_a_directive() {
        let (filter, warning) = read_warning(Some("info, xiaohu=debug"), None);
        assert!(warning.is_empty(), "valid value warned: {warning}");
        assert_eq!(filter, "xiaohu=debug,info");
        // A leading space before a multibyte character used to slice inside
        // it and panic in upstream parsing; it must simply parse now.
        let (filter, warning) = read_warning(Some("info, é=info"), None);
        assert!(warning.is_empty(), "valid value warned: {warning}");
        assert_eq!(filter, "é=info,info");
    }

    #[test]
    fn spaces_around_equals_are_not_part_of_the_filter() {
        for value in ["xiaohu =trace", "xiaohu= trace", "xiaohu = trace", "xiaohu=trace ,info"] {
            let (filter, warning) = read_warning(Some(value), None);
            assert!(warning.is_empty(), "{value:?} warned: {warning}");
            if value == "xiaohu=trace ,info" {
                assert_eq!(filter, "xiaohu=trace,info", "{value:?}");
            } else {
                assert_eq!(filter, "xiaohu=trace", "{value:?}");
            }
        }
        let (shown, warning) = read_warning(Some("info, debug"), None);
        assert!(warning.is_empty(), "valid value warned: {warning}");
        assert_eq!(shown, "debug");
        let level = filter(Some("info, debug".into()), None, None).max_level_hint();
        assert_eq!(level, Some(LevelFilter::DEBUG));
    }

    #[test]
    fn a_comma_only_value_is_as_unset() {
        for value in [",", ",,", " , "] {
            let (filter, warning) = read_warning(Some(value), None);
            assert_eq!(filter, DEFAULT, "{value:?}");
            assert!(warning.is_empty(), "{value:?} warned: {warning}");
        }
        assert_eq!(read(Some(","), None, Some("warn")), "warn");
        assert_eq!(read(Some("info,"), None, None), "info");
        let level = filter(Some(",".into()), None, None).max_level_hint();
        assert_ne!(
            level,
            Some(LevelFilter::OFF),
            "a comma-only XIAOHU_LOG must not silence every line"
        );
    }

    #[test]
    fn bare_numeric_levels_outside_0_to_5_warn_and_fall_back_to_default() {
        for value in ["6", "99", "-1", "info,6"] {
            let (filter, warning) = read_warning(Some(value), None);
            assert_eq!(filter, DEFAULT, "{value:?}");
            assert!(warning.contains("default filter"), "{value:?}: {warning}");
        }
        // Within 0..=5 the numbers are levels themselves: 5 is trace, 0 off.
        assert_eq!(read(Some("5"), None, None), "trace");
        assert_eq!(read(Some("0"), None, None), "off");
        let (_, warning) = read_warning(Some("5"), None);
        assert!(warning.is_empty(), "valid value warned: {warning}");
    }

    #[test]
    fn a_bare_typo_word_stays_a_dead_target_at_trace() {
        // Pinned: upstream reads a bare word it does not know as a target at
        // trace, silently. Only the level after `=` (or a bare number) warns.
        let (filter, warning) = read_warning(Some("trac"), None);
        assert!(warning.is_empty(), "pinned behaviour warned: {warning}");
        assert_eq!(filter, "trac=trace");
    }

    #[test]
    fn an_empty_level_stays_trace() {
        // Pinned: upstream reads `a=` as target `a` at trace.
        let (filter, warning) = read_warning(Some("a="), None);
        assert!(warning.is_empty(), "pinned behaviour warned: {warning}");
        assert_eq!(filter, "a=trace");
    }

    #[test]
    fn the_warning_names_the_variable_and_truncates_the_value() {
        let (_, warning) = read_warning(Some("xiaohu_gpu=trac"), None);
        assert!(warning.contains("XIAOHU_LOG"), "{warning}");
        assert!(warning.contains("error parsing"), "{warning}");
        let (_, warning) = read_warning(None, Some("xiaohu_gpu=trac"));
        assert!(warning.contains("RUST_LOG"), "{warning}");
        let mut buf = Vec::new();
        let _ = filter_to(None, Some("xiaohu_gpu=trac".into()), None, &mut buf);
        let warning = String::from_utf8(buf).expect("UTF-8 warning");
        assert!(warning.contains("VICTORY_LOG"), "{warning}");

        let long = format!("{}=trac", "x".repeat(300));
        let (_, warning) = read_warning(Some(&long), None);
        assert!(!warning.contains(&"x".repeat(201)), "value not truncated");
        assert!(warning.contains('…'), "{warning}");
    }
}
