//! XGameSave: the user's game saves, kept on the host under the title's
//! data directory, next to persistent local storage (`runtime::Title::
//! saves`), never in the cache. A provider is a folder per user and
//! service configuration, a container a folder in it.
//!
//! An update is all or nothing, as documented: each one writes a complete
//! new version of the container (`v<N>.new/`, unchanged blobs hard-linked
//! from the previous version), flushed to disk, and one directory rename
//! commits it (`v<N>`); the highest committed version is the container.
//! A crash leaves the old version or the new one, never a mix; leftovers
//! are removed on sight. Deleting a container renames it away first.
//!
//! Names are exact: a version's `manifest` holds the container's name, its
//! display name and the blob names (blob `i` is the file `i`), so case,
//! characters the host forbids, reserved device names and length never
//! reach a file name. Beside it, `blobs` holds the number of blob names
//! (u32 LE): a manifest that lost its tail can still parse, with fewer
//! names, and the count tells it from a whole one. Versions written before
//! the count have no `blobs` file and are read as before. A container's
//! folder is its name made safe (and shortened) plus a hash of the exact
//! name, so names differing only in case get different folders. Offline there is no cloud copy, so nothing
//! ever needs a sync.
//!
//! An update or a deletion is written on a thread of its own ([`submit_async`]):
//! the title submits with its save lock held and looks at the same lock in
//! each frame while a save is under way, so a frame stood until the drive had
//! taken the last flush. Its call ends only when the save is on the drive. All
//! operations take their turn in the order they were asked for ([`Order`]), so
//! a read, a quota question or a deletion asked for after a submit sees that
//! save, as when the title's own thread wrote it.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::BTreeSet;
use std::ffi::{CString, c_char, c_void};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use super::xasync::{self, AsyncBlock, E_INVALIDARG};
use super::xgameruntime::{
    Guid, HRESULT, Interface, Methods, Object, S_OK, add_ref, missing, put, text,
};
use super::{storage, xuser};
use crate::runtime;
use xiaohu_core::host_files::{copy_writable, remove_dir_all};

pub const PROVIDER: Guid = Guid::new(
    0x704c_3f58,
    0xe629,
    0x4cc2,
    [0xb1, 0x97, 0x30, 0x51, 0x1b, 0x99, 0x6f, 0xe2],
);
/// As the title (2026) asks for it; every slot it calls takes
/// the public API's arguments in the same order as under the provider's
/// own id (older titles).
pub const IID_2026: Guid = Guid::new(
    0x1bff_f3af,
    0xf14a,
    0x40a3,
    [0x8e, 0x35, 0x9a, 0xda, 0x90, 0x65, 0x93, 0xf9],
);

pub static OBJECT: Object = Object::new("game save", &VTABLE);
pub const INTERFACES: &[Interface] =
    &[(PROVIDER, PROVIDER, &OBJECT), (PROVIDER, IID_2026, &OBJECT)];

// The public API's error codes.
pub const INVALID_CONTAINER_NAME: HRESULT = 0x8083_0001_u32 as i32;
pub const NO_ACCESS: HRESULT = 0x8083_0002_u32 as i32;
pub const OUT_OF_LOCAL_STORAGE: HRESULT = 0x8083_0003_u32 as i32;
pub const UPDATE_TOO_BIG: HRESULT = 0x8083_0005_u32 as i32;
pub const QUOTA_EXCEEDED: HRESULT = 0x8083_0006_u32 as i32;
pub const BUFFER_TOO_SMALL: HRESULT = 0x8083_0007_u32 as i32;
pub const BLOB_NOT_FOUND: HRESULT = 0x8083_0008_u32 as i32;

/// Per user and title, as documented.
const QUOTA: u64 = 256 << 20;
/// What one update may write in all, as documented.
const MAX_UPDATE: usize = 16 << 20;
const MANIFEST: &str = "manifest";
/// The number of blob names in the version's manifest (u32 LE). Not a
/// number, so no blob file can have this name.
const BLOB_COUNT: &str = "blobs";
/// Readable part of a container's folder name, at most.
const READABLE: usize = 100;

/// Every save operation, so none sees another's half-made version.
static SAVES: Mutex<()> = Mutex::new(());

/// Count of active `XGameSave` write commits (and container deletes) currently in
/// flight. Checked by `lifecycle::end()` and the exit watchdog so the process is
/// never terminated mid-save.
static SAVES_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
/// Entering a commit and deciding that the last one has finished take this
/// same lock. Only final process teardown sets the flag. No lock is held
/// across a save, its place in the queue, or a title callback here.
static SAVE_DONE_LOCK: Mutex<bool> = Mutex::new(false);
static SAVE_DONE_CV: Condvar = Condvar::new();

/// Set for good by [`write_no_more`].
static WRITES_NONE: AtomicBool = AtomicBool::new(false);

/// From here on no game save is written or deleted in this process; the title is told that it
/// was. For the bench's test drive (`XIAOHU_TEST_DRIVE`), which moves the player about in the
/// loaded game: no player's save may ever hold that.
pub fn write_no_more() {
    WRITES_NONE.store(true, Ordering::SeqCst);
}

fn writes() -> bool {
    !WRITES_NONE.load(Ordering::SeqCst)
}

struct SaveCommitGuard;

impl SaveCommitGuard {
    fn enter() -> Option<Self> {
        begin_commit(&SAVES_IN_FLIGHT, &SAVE_DONE_LOCK).then(|| Self)
    }
}

fn begin_commit(in_flight: &AtomicUsize, closed: &Mutex<bool>) -> bool {
    let closed = closed.lock().unwrap_or_else(|e| e.into_inner());
    if *closed {
        return false;
    }
    in_flight.fetch_add(1, Ordering::SeqCst);
    true
}

impl Drop for SaveCommitGuard {
    fn drop(&mut self) {
        let prev = SAVES_IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
        if prev == 1 {
            let _guard = SAVE_DONE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            SAVE_DONE_CV.notify_all();
        }
    }
}

/// Returns the number of `XGameSave` commits currently in flight.
pub(crate) fn in_flight_saves() -> usize {
    SAVES_IN_FLIGHT.load(Ordering::SeqCst)
}

fn wait_for_in_flight_saves_in(
    in_flight: &AtomicUsize,
    done_lock: &Mutex<bool>,
    done_cv: &Condvar,
    saves: &Mutex<()>,
) {
    if in_flight.load(Ordering::SeqCst) == 0 {
        return;
    }
    let mut guard = done_lock.lock().unwrap_or_else(|e| e.into_inner());
    while in_flight.load(Ordering::SeqCst) > 0 {
        guard = done_cv.wait(guard).unwrap_or_else(|e| e.into_inner());
    }
    drop(guard);
    let _saves = saves.lock().unwrap_or_else(|e| e.into_inner());
}

fn try_lock_saves_for_exit_in<'a>(
    in_flight: &AtomicUsize,
    saves: &'a Mutex<()>,
) -> Result<std::sync::MutexGuard<'a, ()>, usize> {
    let active = in_flight.load(Ordering::SeqCst);
    if active > 0 {
        return Err(active);
    }
    let guard = saves.lock().unwrap_or_else(|e| e.into_inner());
    let active = in_flight.load(Ordering::SeqCst);
    if active > 0 {
        drop(guard);
        return Err(active);
    }
    Ok(guard)
}

/// Blocks until every in-flight `XGameSave` commit has completed and released
/// [`SAVES`].
pub(crate) fn wait_for_in_flight_saves() {
    wait_for_in_flight_saves_in(&SAVES_IN_FLIGHT, &SAVE_DONE_LOCK, &SAVE_DONE_CV, &SAVES);
}

/// Attempts to lock [`SAVES`] for process exit while verifying atomically that
/// no `XGameSave` commit is in flight.
///
/// Returns `Ok(guard)` only when `SAVES` is held and `in_flight_saves() == 0`;
/// keeping `guard` live across `TerminateProcess` ensures no title thread can
/// write to disk in the window before termination. Returns `Err(in_flight)`
/// (without holding `SAVES`) if a commit is active or entered before `SAVES`
/// was acquired.
pub(crate) fn try_lock_saves_for_exit() -> Result<std::sync::MutexGuard<'static, ()>, usize> {
    try_lock_saves_for_exit_in(&SAVES_IN_FLIGHT, &SAVES)
}

/// Blocks until every in-flight `XGameSave` commit finishes and returns a held
/// `saves` guard with `in_flight == 0` for atomic process exit.
#[cfg(test)]
fn lock_saves_for_exit_in<'a>(
    in_flight: &AtomicUsize,
    done_lock: &Mutex<bool>,
    done_cv: &Condvar,
    saves: &'a Mutex<()>,
) -> std::sync::MutexGuard<'a, ()> {
    loop {
        wait_for_in_flight_saves_in(in_flight, done_lock, done_cv, saves);
        if let Ok(guard) = try_lock_saves_for_exit_in(in_flight, saves) {
            return guard;
        }
    }
}

/// Waits until no `XGameSave` commit is in flight, `limit` at most; false if
/// one still is. For the ways the process ends that do not go through
/// [`super::lifecycle`]'s, which waits without a limit.
pub(crate) fn finish_in_flight_saves(limit: Duration) -> bool {
    hold_idle_saves(limit).is_ok()
}

/// Keep new commits out through termination. If TerminateProcess fails,
/// dropping the guard allows the title to keep saving.
pub(crate) fn hold_idle_saves(limit: Duration) -> Result<std::sync::MutexGuard<'static, bool>, usize> {
    hold_idle_in(&SAVES_IN_FLIGHT, &SAVE_DONE_LOCK, &SAVE_DONE_CV, limit)
}

fn hold_idle_in<'a>(
    in_flight: &AtomicUsize,
    closed: &'a Mutex<bool>,
    done: &Condvar,
    limit: Duration,
) -> Result<std::sync::MutexGuard<'a, bool>, usize> {
    let until = Instant::now() + limit;
    let mut guard = closed.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let active = in_flight.load(Ordering::SeqCst);
        if active == 0 {
            return Ok(guard);
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(active);
        }
        guard = done
            .wait_timeout(guard, left)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

/// The turns of the save operations: first asked for, first done, whichever
/// thread does it.
struct Order {
    turns: Mutex<Turns>,
    moved: Condvar,
}

struct Turns {
    /// The next place to give out.
    next: u64,
    /// The place whose turn it is.
    now: u64,
    /// Places after `now` that were given up before their turn.
    left: BTreeSet<u64>,
}

static ORDER: Order = Order::new();

impl Order {
    const fn new() -> Self {
        Self {
            turns: Mutex::new(Turns {
                next: 0,
                now: 0,
                left: BTreeSet::new(),
            }),
            moved: Condvar::new(),
        }
    }

    fn place(&'static self) -> Place {
        let mut turns = self.turns.lock().unwrap_or_else(|e| e.into_inner());
        let number = turns.next;
        turns.next += 1;
        Place {
            order: self,
            number,
        }
    }
}

/// A place in the [`Order`]. Dropping it lets the next one have its turn, also
/// when its own never came.
struct Place {
    order: &'static Order,
    number: u64,
}

impl Place {
    fn wait(&self) {
        let turns = self.order.turns.lock().unwrap_or_else(|e| e.into_inner());
        drop(
            self.order
                .moved
                .wait_while(turns, |turns| turns.now != self.number)
                .unwrap_or_else(|e| e.into_inner()),
        );
    }

    /// Waits for its turn and holds [`SAVES`].
    fn lock(self) -> Held {
        self.wait();
        Held {
            _saves: SAVES.lock().unwrap_or_else(|e| e.into_inner()),
            _place: self,
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut turns = self.order.turns.lock().unwrap_or_else(|e| e.into_inner());
        turns.left.insert(self.number);
        loop {
            let now = turns.now;
            if !turns.left.remove(&now) {
                break;
            }
            turns.now += 1;
        }
        self.order.moved.notify_all();
    }
}

/// [`SAVES`] held in one's turn; let go in this order.
struct Held {
    _saves: std::sync::MutexGuard<'static, ()>,
    _place: Place,
}

/// For an operation done now, on the calling thread: after every one asked for
/// before it.
fn saves_lock() -> Held {
    ORDER.place().lock()
}

/// Does `work` while no save is written or deleted: after all that were asked
/// for before, and those asked for meanwhile wait. For the menu's copies of the
/// save folders. `work` must not ask for a save operation itself.
pub(crate) fn with_saves_at_rest<T>(work: impl FnOnce() -> T) -> T {
    let _saves = saves_lock();
    work()
}

/// An update or a deletion from the moment the title asks for it: it has its
/// place in the order, and the process does not end in an orderly way before
/// it is done.
struct Commit {
    place: Place,
    in_flight: SaveCommitGuard,
    asked: Instant,
}

impl Commit {
    fn asked() -> Option<Self> {
        // Counted first: an exit that sees no commit must find none waiting.
        let in_flight = SaveCommitGuard::enter()?;
        Some(Self {
            place: ORDER.place(),
            in_flight,
            asked: Instant::now(),
        })
    }

    /// Does `work` in its turn and says what it wrote and how long it took.
    fn carry_out(self, what: &str, name: &str, bytes: usize, work: impl FnOnce() -> HRESULT) -> HRESULT {
        self.carry_out_if(writes(), what, name, bytes, work)
    }

    fn carry_out_if(
        self,
        writes: bool,
        what: &str,
        name: &str,
        bytes: usize,
        work: impl FnOnce() -> HRESULT,
    ) -> HRESULT {
        if !writes {
            // Its place in the order goes with it, so nothing waits for it.
            tracing::warn!(container = name, "game save: NOT {what}, as a test drive is on");
            return S_OK;
        }
        let Self {
            place,
            in_flight,
            asked,
        } = self;
        let _in_flight = in_flight;
        let _held = place.lock();
        let began = Instant::now();
        let hr = work();
        let ms = |time: Duration| format!("{:.1}", time.as_secs_f64() * 1000.0);
        let (took, waited) = (ms(began.elapsed()), ms(began - asked));
        if hr < 0 {
            tracing::warn!(
                container = name,
                bytes,
                ms = %took,
                waited_ms = %waited,
                error = format_args!("{hr:#010x}"),
                "game save: not {what}; the save before it stays"
            );
        } else {
            tracing::info!(container = name, bytes, ms = %took, waited_ms = %waited, "game save: {what}");
        }
        hr
    }
}

/// How long one operation waits in all for files another program holds.
const LOCKED_WAIT: Duration = Duration::from_millis(64);
/// The same for an update of the title's. When it gives up the player's save
/// is not made, and a virus scanner or a backup program can hold a file that
/// was just written for longer than [`LOCKED_WAIT`].
const LOCKED_WAIT_SUBMIT: Duration = Duration::from_secs(2);

/// One budget per save operation, starting at its first transient error.
/// A directory full of locked files must not cost one wait per file under SAVES.
///
/// Removing what is not needed any more ([`SaveIo::tidy`]) has a budget of its
/// own: a leftover that stays locked must not use up the wait of the save.
struct SaveIo {
    budget: Duration,
    waited: Waited,
    tidied: Waited,
}

/// The time since the first transient error that counts against a budget.
#[derive(Default)]
struct Waited {
    counted: std::cell::Cell<Duration>,
    /// Up to when that is; `None`: no error yet.
    until: std::cell::Cell<Option<Instant>>,
}

/// A step that took this long was no wait of ours: the PC slept, or the whole
/// process stood.
const STOOD_AFTER: Duration = Duration::from_secs(10);

impl Waited {
    /// What is left of `budget` at `now`. Windows' clock goes on while the PC
    /// sleeps: a save that found its file held as the lid was closed was given
    /// up at the first look after it, hours later. With `guard`
    /// (`XIAOHU_SLEEP_GUARD`) such a step
    /// counts a quarter of the budget. (Not nothing: a drive that takes that
    /// long for each refusal is not asked for ever.)
    fn left(&self, budget: Duration, now: Instant, guard: bool) -> Duration {
        let step = self.until.replace(Some(now)).map_or(Duration::ZERO, |then| now.saturating_duration_since(then));
        let step = if guard && step >= STOOD_AFTER { step.min(budget / 4) } else { step };
        let counted = self.counted.get().saturating_add(step);
        self.counted.set(counted);
        budget.saturating_sub(counted)
    }
}

impl Default for SaveIo {
    fn default() -> Self {
        Self::within(LOCKED_WAIT)
    }
}

impl SaveIo {
    fn within(budget: Duration) -> Self {
        Self {
            budget,
            waited: Waited::default(),
            tidied: Waited::default(),
        }
    }

    fn for_submit() -> Self {
        Self::within(LOCKED_WAIT_SUBMIT)
    }

    fn retry<T>(&self, op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
        self.retry_with(op, Instant::now, std::thread::sleep)
    }

    fn retry_with<T>(
        &self,
        op: impl FnMut() -> std::io::Result<T>,
        now: impl Fn() -> Instant,
        sleep: impl Fn(Duration),
    ) -> std::io::Result<T> {
        Self::retry_until(&self.waited, self.budget, super::dstorage::sleep_guard(), op, now, sleep)
    }

    fn retry_until<T>(
        waited: &Waited,
        budget: Duration,
        guard: bool,
        mut op: impl FnMut() -> std::io::Result<T>,
        now: impl Fn() -> Instant,
        sleep: impl Fn(Duration),
    ) -> std::io::Result<T> {
        use windows_sys::Win32::Foundation::{
            ERROR_ACCESS_DENIED, ERROR_DIR_NOT_EMPTY, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
        };

        const PAUSE: Duration = Duration::from_millis(4);

        loop {
            let error = match op() {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            if !cfg!(windows)
                || !matches!(
                    error.raw_os_error().map(|code| code as u32),
                    Some(
                        ERROR_ACCESS_DENIED
                            | ERROR_SHARING_VIOLATION
                            | ERROR_LOCK_VIOLATION
                            | ERROR_DIR_NOT_EMPTY
                    )
                )
            {
                return Err(error);
            }
            let left = waited.left(budget, now(), guard);
            if left.is_zero() {
                return Err(error);
            }
            sleep(PAUSE.min(left));
            // The scheduler can wake us late. Never start another retry then.
            if waited.left(budget, now(), guard).is_zero() {
                return Err(error);
            }
        }
    }

    fn remove(&self, dir: &Path) -> std::io::Result<()> {
        self.retry(|| remove_dir_all(dir))
    }

    /// Removes a folder nothing needs any more. What stays is removed at a
    /// later scan, so this waits [`LOCKED_WAIT`] in all, also for an update.
    fn tidy(&self, dir: &Path) -> std::io::Result<()> {
        if !writes() {
            return Ok(());
        }
        Self::retry_until(
            &self.tidied,
            LOCKED_WAIT,
            super::dstorage::sleep_guard(),
            || remove_dir_all(dir),
            Instant::now,
            std::thread::sleep,
        )
    }
}

#[cfg(all(test, windows))]
#[test]
fn save_io_retries_only_transient_windows_errors() {
    let now = std::cell::Cell::new(Instant::now());
    let sleep = |delay| now.set(now.get() + delay);
    let mut errors = [32, 33, 5, 145].into_iter();
    let result = SaveIo::default().retry_with(
        || {
            errors
                .next()
                .map_or(Ok(7), |code| Err(std::io::Error::from_raw_os_error(code)))
        },
        || now.get(),
        sleep,
    );
    assert_eq!(result.unwrap(), 7);

    let result = SaveIo::default().retry_with(
        || Err::<(), _>(std::io::Error::from_raw_os_error(112)),
        || now.get(),
        |_| panic!("a full disk must fail immediately"),
    );
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::StorageFull);
}

#[cfg(all(test, windows))]
#[test]
fn save_io_stops_at_one_deadline_even_across_files() {
    let io = SaveIo::default();
    let start = Instant::now();
    let now = std::cell::Cell::new(start);
    let mut calls = 0;
    let error = io
        .retry_with(
            || {
                calls += 1;
                assert!(now.get() - start < Duration::from_millis(64));
                assert!(calls <= 64, "retry loop made no progress");
                Err::<(), _>(std::io::Error::from_raw_os_error(32))
            },
            || now.get(),
            |delay| now.set(now.get() + delay),
        )
        .unwrap_err();
    assert!(calls > 1);
    assert_eq!(error.raw_os_error(), Some(32));
    assert_eq!(now.get() - start, Duration::from_millis(64));
    let error = io
        .retry_with(
            || Err::<(), _>(std::io::Error::from_raw_os_error(5)),
            || now.get(),
            |_| panic!("the next file must not start a new wait"),
        )
        .unwrap_err();
    assert_eq!(error.raw_os_error(), Some(5));
    assert_eq!(io.retry(|| Ok(42)).unwrap(), 42);
}

/// The PC goes to sleep while a save waits for a file another program holds.
#[cfg(all(test, windows))]
#[test]
fn a_save_goes_on_after_the_pc_slept() {
    let night = Duration::from_secs(8 * 3600);
    // Refused until some looks after the night; the night falls into the first wait, or into the call.
    let run = |guard: bool, in_the_call: bool| {
        let start = Instant::now();
        let now = std::cell::Cell::new(start);
        let mut calls = 0;
        let done = SaveIo::retry_until(
            &Waited::default(),
            LOCKED_WAIT_SUBMIT,
            guard,
            || {
                calls += 1;
                if in_the_call && calls == 2 {
                    now.set(now.get() + night);
                }
                if calls < 20 { Err(std::io::Error::from_raw_os_error(32)) } else { Ok(()) }
            },
            || now.get(),
            |pause| {
                let slept = !in_the_call && now.get() == start;
                now.set(now.get() + if slept { night } else { pause });
            },
        );
        done.is_ok()
    };
    for in_the_call in [false, true] {
        assert!(run(true, in_the_call), "the save is made after the night");
        assert!(!run(false, in_the_call), "switched off: given up, as before");
    }
}

/// A drive that stands for a minute at each refusal is given up after a few.
#[cfg(all(test, windows))]
#[test]
fn a_save_does_not_wait_for_ever_on_a_drive_that_stands() {
    let now = std::cell::Cell::new(Instant::now());
    let mut calls = 0;
    let error = SaveIo::retry_until(
        &Waited::default(),
        LOCKED_WAIT_SUBMIT,
        true,
        || {
            calls += 1;
            assert!(calls < 10);
            now.set(now.get() + Duration::from_secs(60));
            Err::<(), _>(std::io::Error::from_raw_os_error(5))
        },
        || now.get(),
        |pause| now.set(now.get() + pause),
    )
    .unwrap_err();
    assert_eq!(error.raw_os_error(), Some(5));
}

/// `name` as a file name: letters, digits, `-` and `_` stay, every other
/// byte becomes `%XX`. The result never contains a dot.
fn file_name(name: &str) -> String {
    name.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The name behind a file name from [`file_name`]; `None` for other files.
fn decode(file: &str) -> Option<String> {
    if file.contains('.') {
        return None;
    }
    let mut out = Vec::new();
    let mut bytes = file.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}

/// The container's folder: its name made safe, cut short, then `~` and a
/// hash of the exact name (64-bit FNV-1a, stable across builds).
fn container_dir(root: &Path, name: &str) -> PathBuf {
    let hash = name.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    let mut readable = file_name(name);
    readable.truncate(READABLE); // ASCII only
    root.join(format!("{readable}~{hash:016x}"))
}

/// Documented: the path part (up to the last `/`) letters, digits, `_` and
/// `/`; the file part letters, digits, `_`, `.` and `-`, not empty, not
/// ending in `.`, no `..`; 256 characters at most.
fn valid_container(name: &str) -> bool {
    let (path, file) = name.rsplit_once('/').unwrap_or(("", name));
    name.len() <= 256
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'/')
        && !file.is_empty()
        && !file.ends_with('.')
        && !file.contains("..")
        && file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// A committed version of a container.
struct Version {
    dir: PathBuf,
    number: u64,
    /// Highest committed `v{n}` directory number seen in the container (may
    /// exceed `number` if a newer committed version has an unreadable manifest),
    /// so the next commit writes `v{highest + 1}` without colliding.
    highest: u64,
    name: String,
    display: String,
    /// Names and lengths from validation, in manifest order. Blob `i` is file `i`.
    blobs: Vec<(String, u64)>,
}

impl Version {
    fn blob(&self, i: usize) -> PathBuf {
        self.dir.join(i.to_string())
    }

    fn size(&self) -> u64 {
        self.blobs.iter().map(|(_, size)| size).sum()
    }
}

/// The manifest: length-prefixed strings (u32 LE): container name, display
/// name, then each blob name.
fn manifest(name: &str, display: &str, blobs: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for s in [name, display].into_iter().chain(blobs.iter().copied()) {
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    out
}

fn parse_manifest(bytes: &[u8]) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let (len, tail) = rest.split_first_chunk::<4>()?;
        let len = u32::from_le_bytes(*len) as usize;
        out.push(String::from_utf8(tail.get(..len)?.to_vec()).ok()?);
        rest = &tail[len..];
    }
    (out.len() >= 2).then_some(out)
}

/// Parses a canonical committed version folder name (`v0`, `v1`, `v2`, ...),
/// rejecting non-canonical names such as leading zeros (`v00`, `v09`) or signs (`v+1`).
fn version_number(name: &str) -> Option<u64> {
    let rest = name.strip_prefix('v')?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if rest.len() > 1 && rest.starts_with('0') {
        return None;
    }
    rest.parse::<u64>().ok()
}

/// Highest canonical `v{n}` version number present in `dir`, regardless of
/// whether its manifest or blobs are readable.
fn highest_version(io: &SaveIo, dir: &Path) -> std::io::Result<Option<u64>> {
    let mut highest: Option<u64> = None;
    for entry in io.retry(|| std::fs::read_dir(dir))? {
        let entry = entry?;
        let file = entry.file_name();
        let file = file.to_string_lossy();
        if let Some(n) = version_number(&file) {
            highest = Some(highest.map_or(n, |cur| cur.max(n)));
        }
    }
    Ok(highest)
}

/// True if `dir`'s folder name matches the expected `container_dir` name for
/// `name` (ASCII case-insensitive), preventing pruning or mixing in an unexpected folder.
fn dir_matches_name(dir: &Path, name: &str) -> bool {
    let expected = container_dir(Path::new(""), name);
    match (
        dir.file_name().and_then(|s| s.to_str()),
        expected.file_name().and_then(|s| s.to_str()),
    ) {
        (Some(actual), Some(expected)) => actual.eq_ignore_ascii_case(expected),
        _ => false,
    }
}

/// Appends `.gone` to `dir` without replacing any existing dot-separated extension.
fn gone_path(dir: &Path) -> PathBuf {
    let mut gone = dir.as_os_str().to_os_string();
    gone.push(".gone");
    PathBuf::from(gone)
}

/// The container's newest readable committed version, if any. Removes
/// unfinished `.new` directories and committed versions strictly older than
/// the newest readable version; if a newer version has an unreadable or
/// corrupt manifest or missing blob files, falls back cleanly to the newest
/// readable older version and tracks `highest` so the next write creates
/// `v{highest + 1}`. Leaves all committed directories untouched if none parses.
fn current(io: &SaveIo, dir: &Path) -> std::io::Result<Option<Version>> {
    look(io, dir, true)
}

/// [`current`], which removes nothing without `tidy`.
fn look(io: &SaveIo, dir: &Path, tidy: bool) -> std::io::Result<Option<Version>> {
    let mut committed = Vec::new();
    let mut highest = 0;
    for entry in io.retry(|| std::fs::read_dir(dir))? {
        let entry = entry?;
        let file = entry.file_name();
        let file = file.to_string_lossy();
        if let Some(n) = version_number(&file) {
            highest = highest.max(n);
            if entry.file_type()?.is_dir() {
                committed.push(n);
            }
        } else if tidy && file.strip_suffix(".new").and_then(version_number).is_some() {
            let _ = io.tidy(&entry.path());
        }
    }
    if committed.is_empty() {
        return Ok(None);
    }
    committed.sort_unstable_by(|a, b| b.cmp(a));
    for (i, &number) in committed.iter().enumerate() {
        let path = dir.join(format!("v{number}"));
        let manifest = match io.retry(|| std::fs::read(path.join(MANIFEST))) {
            Ok(bytes) => bytes,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                tracing::warn!(
                    dir = %path.display(),
                    %e,
                    "game save: unreadable manifest, trying older version"
                );
                continue;
            }
            Err(e) => return Err(e),
        };
        let Some(mut names) = parse_manifest(&manifest) else {
            tracing::warn!(
                dir = %path.display(),
                "game save: corrupt manifest, trying older version"
            );
            continue;
        };
        let blob_names = names.split_off(2);
        let Ok([name, display]) = <[String; 2]>::try_from(names) else {
            continue;
        };
        // A manifest cut at a string boundary parses with fewer blob names
        // whose files are here; the count, written before it, tells. None:
        // a version written before the count.
        match io.retry(|| std::fs::read(path.join(BLOB_COUNT))) {
            Ok(count) if count == (blob_names.len() as u32).to_le_bytes() => {}
            Ok(_) => {
                tracing::warn!(
                    dir = %path.display(),
                    manifest_blobs = blob_names.len(),
                    "game save: blob count mismatch, trying older version"
                );
                continue;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if !dir_matches_name(dir, &name) {
            continue;
        }
        let count = blob_names.len();
        let mut blobs = Vec::with_capacity(count);
        // Check every file even if one is missing: an access error still stops recovery.
        for (idx, blob) in blob_names.into_iter().enumerate() {
            match io.retry(|| std::fs::metadata(path.join(idx.to_string()))) {
                Ok(m) if m.is_file() => blobs.push((blob, m.len())),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        if blobs.len() != count {
            tracing::warn!(
                dir = %path.display(),
                expected_blobs = count,
                "game save: missing or invalid blob file, trying older version"
            );
            continue;
        }
        for &old in committed[i + 1..].iter().filter(|_| tidy) {
            let _ = io.tidy(&dir.join(format!("v{old}")));
        }
        return Ok(Some(Version {
            dir: path,
            number,
            highest,
            name,
            display,
            blobs,
        }));
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        "no complete committed save version",
    ))
}

/// The version of container `name` in `dir`; none for a missing container
/// or another name that hashes alike.
fn current_named(io: &SaveIo, dir: &Path, name: &str) -> std::io::Result<Option<Version>> {
    match current(io, dir) {
        Ok(v) => Ok(v.filter(|v| v.name == name)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether the title would find a save in the container folder `dir`: a committed
/// version with its manifest and every blob, under the name the folder stands
/// for. Blobs that are all empty, as a copy that was cut off leaves them, are no
/// save, nor is a version without any. An error is a file nobody may read at the
/// moment, which says nothing about the save. Nothing in the folder is changed.
pub(crate) fn holds_a_save(dir: &Path) -> std::io::Result<bool> {
    match look(&SaveIo::for_submit(), dir, false) {
        Ok(version) => Ok(version.is_some_and(|v| v.blobs.iter().any(|&(_, len)| len > 0))),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// Copies the newest whole version of container `name` in `root` into its
/// folder under `into`, as it lies there, and looks at the copy once more.
/// False: there is no whole save under that name. Reads the saves alone.
pub(crate) fn copy_container(root: &Path, name: &str, into: &Path) -> std::io::Result<bool> {
    use std::io::ErrorKind::{InvalidData, NotFound};
    let _saves = saves_lock();
    let io = SaveIo::for_submit();
    let version = match look(&io, &container_dir(root, name), false) {
        Ok(Some(version)) if version.name == name => version,
        Ok(_) => return Ok(false),
        Err(e) if matches!(e.kind(), NotFound | InvalidData) => return Ok(false),
        Err(e) => return Err(e),
    };
    let copy = container_dir(into, name);
    let to = copy.join(format!("v{}", version.number));
    std::fs::create_dir_all(&to)?;
    let blobs = (0..version.blobs.len()).map(|i| i.to_string());
    for file in blobs.chain([BLOB_COUNT, MANIFEST].map(str::to_owned)) {
        let (from, to) = (version.dir.join(&file), to.join(&file));
        // A version written before the count has none.
        if file == BLOB_COUNT && !io.retry(|| from.try_exists())? {
            continue;
        }
        io.retry(|| copy_writable(&from, &to))?;
        std::fs::OpenOptions::new().write(true).open(&to)?.sync_all()?;
    }
    match look(&io, &copy, false)? {
        Some(made) if made.blobs == version.blobs => Ok(true),
        _ => Err(std::io::Error::new(InvalidData, "the copy of the save is not whole")),
    }
}

/// Writes a save with one blob; its container's folder.
#[cfg(test)]
pub(crate) fn write_for_test(root: &Path, name: &str, data: &[u8]) -> PathBuf {
    let dir = container_dir(root, name);
    commit(&SaveIo::default(), &dir, 1, name, "", &[("Save Game Data", Source::Data(data))]).unwrap();
    dir
}

/// Where a crash test stops the process (test builds only).
fn step() {
    #[cfg(test)]
    crash_tests::crash_point();
}

/// Where a test makes the drive stand or full (test builds only).
fn drive(_file: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    async_tests::drive(_file)?;
    Ok(())
}

/// A blob of a new version: new data, or the previous version's file.
enum Source<'a> {
    Data(&'a [u8]),
    Kept(PathBuf),
}

/// Link unchanged blobs first. Only the ones that could not be linked need
/// room for another copy while the previous version is still committed.
fn stage_kept(
    io: &SaveIo,
    staged: &Path,
    blobs: &[(&str, Source<'_>)],
    manifest_len: usize,
    link: impl Fn(&Path, &Path) -> std::io::Result<()>,
    free: impl FnOnce(&Path) -> Option<u64>,
) -> std::io::Result<()> {
    let mut needed = (manifest_len as u64).saturating_add(size_of::<u32>() as u64);
    let mut copies = Vec::new();
    for (i, (_, source)) in blobs.iter().enumerate() {
        match source {
            Source::Data(data) => needed = needed.saturating_add(data.len() as u64),
            Source::Kept(from) => {
                let to = staged.join(i.to_string());
                if link(from, &to).is_err() {
                    // Disk admission is for the bytes about to be copied, even
                    // if the file changed externally since quota validation.
                    needed = needed.saturating_add(io.retry(|| std::fs::metadata(from))?.len());
                    copies.push((from, to));
                } else {
                    step();
                }
            }
        }
    }
    if !copies.is_empty() && needed > free(staged).unwrap_or(0) {
        return Err(std::io::ErrorKind::StorageFull.into());
    }
    for (from, to) in copies {
        io.retry(|| {
            copy_writable(from, &to)?;
            std::fs::OpenOptions::new().write(true).open(&to)?.sync_all()
        })?;
        step();
    }
    Ok(())
}

/// Writes version `number` of the container in `dir` and commits it.
fn commit(
    io: &SaveIo,
    dir: &Path,
    number: u64,
    name: &str,
    display: &str,
    blobs: &[(&str, Source<'_>)],
) -> std::io::Result<()> {
    let staged = dir.join(format!("v{number}.new"));
    if io.retry(|| staged.try_exists())? {
        io.remove(&staged)?;
    }
    io.retry(|| std::fs::create_dir_all(&staged))?;
    let committed = (|| -> std::io::Result<()> {
        let write = |path: PathBuf, data: &[u8]| -> std::io::Result<()> {
            let mut file = io.retry(|| std::fs::File::create(&path))?;
            drive(&path)?;
            file.write_all(data)?;
            file.sync_all()
        };
        let names: Vec<&str> = blobs.iter().map(|(n, _)| *n).collect();
        let manifest = manifest(name, display, &names);
        stage_kept(
            io, &staged, blobs, manifest.len(),
            |from, to| std::fs::hard_link(from, to), storage::disk_free,
        )?;
        for (i, (_, source)) in blobs.iter().enumerate() {
            if let Source::Data(data) = source {
                write(staged.join(i.to_string()), data)?;
                step();
            }
        }
        write(staged.join(BLOB_COUNT), &(names.len() as u32).to_le_bytes())?;
        write(staged.join(MANIFEST), &manifest)?;
        step();
        io.retry(|| std::fs::rename(&staged, dir.join(format!("v{number}"))))?;
        Ok(())
    })();
    if let Err(err) = committed {
        let _ = io.tidy(&staged);
        return Err(err);
    }
    step();
    Ok(())
}

#[cfg(test)]
#[test]
fn save_copy_fallback_checks_all_unlinked_blobs_before_writing() {
    let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let io = SaveIo::default();
    let root = std::env::temp_dir().join(format!("xiaohu-save-copy-{}-{unique}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let old = root.join("old");
    std::fs::write(&old, b"keep").unwrap();
    let blobs = [
        ("new", Source::Data(b"123")),
        ("first copy", Source::Kept(old.clone())),
        ("linked", Source::Kept(old.clone())),
        ("second copy", Source::Kept(old.clone())),
    ];
    let manifest_len = manifest("slot", "", &["new", "first copy", "linked", "second copy"]).len();
    let link = |_: &Path, to: &Path| {
        if to.ends_with("2") {
            // Stand in for a directory entry that needs no new blob data.
            std::fs::File::create_new(to).map(drop)
        } else {
            Err(std::io::ErrorKind::Unsupported.into())
        }
    };
    // The manifest, four-byte blob count, three new bytes and two copies need room.
    // The successful link costs no additional blob data.
    let needed = manifest_len as u64 + 4 + 3 + 4 + 4;
    let staged = root.join("too-small");
    std::fs::create_dir(&staged).unwrap();
    let error = stage_kept(&io, &staged, &blobs, manifest_len, link, |_| Some(needed - 1)).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::StorageFull);
    assert!(!staged.join("1").exists() && !staged.join("3").exists());
    assert_eq!(std::fs::read(&old).unwrap(), b"keep");

    let staged = root.join("fits");
    std::fs::create_dir(&staged).unwrap();
    stage_kept(&io, &staged, &blobs, manifest_len, link, |_| Some(needed)).unwrap();
    assert_eq!(std::fs::metadata(staged.join("2")).unwrap().len(), 0);
    for i in [1, 3] {
        assert_eq!(std::fs::read(staged.join(i.to_string())).unwrap(), b"keep");
    }

    let staged = root.join("other-volume");
    std::fs::create_dir(&staged).unwrap();
    // Across volumes all three kept blobs need copies. Only the destination is short.
    let error = stage_kept(&io, &staged, &blobs, manifest_len,
        |_, _| Err(std::io::ErrorKind::CrossesDevices.into()),
        |dir| Some(if dir == staged { needed } else { u64::MAX }),
    ).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::StorageFull);
    assert!(std::fs::read_dir(&staged).unwrap().next().is_none());
    let error = stage_kept(&io, &staged, &blobs, manifest_len,
        |_, _| Err(std::io::ErrorKind::CrossesDevices.into()), |_| None,
    ).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::StorageFull);
    assert!(std::fs::read_dir(&staged).unwrap().next().is_none());
    assert_eq!(std::fs::read(&old).unwrap(), b"keep");
    std::fs::remove_dir_all(root).unwrap();
}

/// Keep only what enumeration and quota need once a version has been validated.
#[derive(Debug)]
struct Summary {
    name: String,
    display: String,
    version: PathBuf,
    blob_count: u32,
    total_size: u64,
}

impl From<&Version> for Summary {
    fn from(v: &Version) -> Self {
        Self {
            name: v.name.clone(),
            display: v.display.clone(),
            version: v.dir.clone(),
            blob_count: v.blobs.len() as u32,
            total_size: v.size(),
        }
    }
}

/// In exact name order. Submit has already validated its own container
/// under SAVES and must see the same version when accounting for quota.
fn containers(
    io: &SaveIo,
    root: &Path,
    checked: Option<(&Path, Option<&Version>)>,
) -> std::io::Result<Vec<Summary>> {
    let mut found = std::collections::BTreeMap::new();
    let mut legacy = Vec::new();
    let entries = match io.retry(|| std::fs::read_dir(root)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let metadata = match io.retry(|| std::fs::metadata(&path)) {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if !metadata.is_dir() {
            continue;
        }
        let file = entry.file_name();
        let file = file.to_string_lossy();
        if let Some(base) = file.strip_suffix(".gone") {
            // A suffix alone does not identify our deletion. If the readable
            // part was truncated and we cannot verify its hash, leave it too.
            if let Some((encoded, _)) = base.split_once('~')
                && let Some(name) = decode(encoded)
                && valid_container(&name)
                && container_dir(Path::new(""), &name) == Path::new(base)
            {
                let _ = io.tidy(&path);
            }
        } else if file.contains('~') {
            let summary = match checked {
                Some((dir, version)) if dir == path => version.map(Summary::from),
                _ => match current(io, &path) {
                    Ok(Some(version)) => Some(Summary::from(&version)),
                    Ok(None) => None,
                    // Missing/corrupt versions are not valid saves. Real I/O
                    // errors must never disappear from quota accounting.
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData
                        ) =>
                    {
                        None
                    }
                    Err(e) => return Err(e),
                },
            };
            if let Some(summary) = summary {
                found.insert(path, summary);
            }
        } else if let Some(name) = decode(&file).filter(|name| file_name(name) == file) {
            legacy.push((name, path));
        }
    }
    // A crash after a migration commit can leave both layouts. Finish
    // removing the old one without reopening or counting the new one twice.
    for (name, old) in legacy {
        let dir = container_dir(root, &name);
        if let Some(v) = found.get(&dir) {
            // The container is whole without this folder: one that cannot be
            // read now is left for a later scan. It must not fail this one, and
            // with it every save, nor use up the wait of a save.
            if v.name == name && old_layout(&SaveIo::default(), &old).unwrap_or(false) {
                let _ = io.tidy(&old);
            }
        } else if let Some(v) = migrate(io, &dir, &name, &old)? {
            found.insert(dir, Summary::from(&v));
        }
    }
    let mut out: Vec<_> = found.into_values().collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Looks up a single container without scanning siblings, migrating its legacy
/// folder if no versioned directory exists yet.
fn container_summary(io: &SaveIo, root: &Path, name: &str) -> std::io::Result<Option<Summary>> {
    let dir = container_dir(root, name);
    match current(io, &dir) {
        Ok(Some(version)) => return Ok((version.name == name).then(|| Summary::from(&version))),
        Ok(None) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        // Missing/corrupt versions are not valid saves, matching `containers`.
        // Real I/O errors fail the query.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return Ok(None),
        Err(e) => return Err(e),
    }
    let old = root.join(file_name(name));
    match io.retry(|| std::fs::metadata(&old)) {
        Ok(metadata) if metadata.is_dir() => {
            Ok(migrate(io, &dir, name, &old)?.map(|v| Summary::from(&v)))
        }
        Ok(_) => Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether `old` can be a container of the old layout: a folder of blob files
/// with encoded names and perhaps a `.display` file, nothing else.
///
/// By its name alone any folder of letters and digits could be one, so also a
/// folder `backup` a player makes here to keep copies of the saves in. Moving
/// that one would delete the copies: folders in it are not read as blobs, and
/// the whole folder is removed at the end.
fn old_layout(io: &SaveIo, old: &Path) -> std::io::Result<bool> {
    let mut any = false;
    for entry in io.retry(|| std::fs::read_dir(old))? {
        let entry = entry?;
        let file = entry.file_name();
        let file = file.to_str();
        // Made by Windows in any folder; never a blob, and nobody misses it.
        if file.is_some_and(|f| {
            f.eq_ignore_ascii_case("desktop.ini") || f.eq_ignore_ascii_case("thumbs.db")
        }) {
            continue;
        }
        let ours = entry.file_type()?.is_file()
            && file.is_some_and(|f| {
                f == ".display" || decode(f).is_some_and(|blob| file_name(&blob) == f)
            });
        // A copy of a version folder (`v12`) holds one of our manifests.
        let version = ours
            && file == Some(MANIFEST)
            && parse_manifest(&io.retry(|| std::fs::read(entry.path()))?).is_some();
        if !ours || version {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    dir = %old.display(),
                    "game save: this folder is not one of the title's containers; left alone (said once)"
                );
            });
            return Ok(false);
        }
        any = true;
    }
    Ok(any)
}

/// Moves a container of the old layout (blob files named by encoded name,
/// a `.display` file) into a committed version, then removes it. A folder
/// that is something else ([`old_layout`]) is not touched.
fn migrate(io: &SaveIo, dir: &Path, name: &str, old: &Path) -> std::io::Result<Option<Version>> {
    // A test drive can read committed versions but must not create one.
    if !writes() {
        return Ok(None);
    }
    match old_layout(io, old) {
        Ok(true) => {}
        Ok(false) => return Ok(None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    let version = if let Some(v) = current_named(io, dir, name)? {
        v
    } else {
        // Every blob is read or nothing is moved: a blob left out here would
        // be deleted with the old folder below. I/O failures must reach quota
        // accounting instead of silently making this container disappear.
        let refused = |what: &Path, e: std::io::Error| -> std::io::Error {
            tracing::warn!(
                container = name,
                file = %what.display(),
                %e,
                "game save: not moved to the versioned layout yet"
            );
            e
        };
        let display = match io.retry(|| std::fs::read_to_string(old.join(".display"))) {
            Ok(display) => display,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(refused(&old.join(".display"), e)),
        };
        let mut blobs: Vec<(String, Vec<u8>)> = Vec::new();
        let entries = match io.retry(|| std::fs::read_dir(old)) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(refused(old, e)),
        };
        for entry in entries {
            let entry = entry.map_err(|e| refused(old, e))?;
            let Some(blob) = entry.file_name().to_str().and_then(decode) else {
                continue;
            };
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => continue,
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(refused(&entry.path(), e)),
            }
            match io.retry(|| std::fs::read(entry.path())) {
                Ok(data) => blobs.push((blob, data)),
                Err(e) => return Err(refused(&entry.path(), e)),
            }
        }
        blobs.sort();
        let sources: Vec<_> = blobs
            .iter()
            .map(|(n, d)| (n.as_str(), Source::Data(d)))
            .collect();
        commit(io, dir, 1, name, &display, &sources)?;
        current_named(io, dir, name)?.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "migrated save has no complete committed version",
            )
        })?
    };
    match io.tidy(old) {
        Ok(()) => {
            tracing::debug!(container = name, "game save: moved to the versioned layout");
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            // The versioned save is already committed; the legacy loop retries
            // cleanup on a later scan without double-counting it.
            tracing::warn!(
                container = name,
                dir = %old.display(),
                %e,
                "game save: moved to the versioned layout, but could not remove the old folder yet"
            );
        }
    }
    Ok(Some(version))
}

fn used_bytes(
    io: &SaveIo,
    root: &Path,
    checked: Option<(&Path, Option<&Version>)>,
) -> std::io::Result<u64> {
    Ok(containers(io, root, checked)?
        .iter()
        .map(|v| v.total_size)
        .sum())
}

struct Provider {
    root: PathBuf,
    /// The folder of the containers all playthroughs share, when it is not `root`
    /// (`crate::playthroughs`).
    common: Option<PathBuf>,
}
struct Container {
    name: String,
    dir: PathBuf,
}
#[derive(Clone)]
struct Update {
    name: String,
    dir: PathBuf,
    display: Option<String>,
    /// Blob writes (`Some`) and deletions (`None`), in order.
    changes: Vec<(String, Option<Vec<u8>>)>,
}

/// A handle we gave out.
fn get<'a, T>(handle: *const T) -> Option<&'a T> {
    // SAFETY: handles are boxes we created and the title has not closed.
    unsafe { handle.as_ref() }
}
fn give<T>(value: T) -> *mut T {
    Box::into_raw(Box::new(value))
}
fn take<T>(handle: *mut T) {
    if !handle.is_null() {
        // SAFETY: as in `get`; closing ends the handle.
        drop(unsafe { Box::from_raw(handle) });
    }
}

impl Provider {
    /// The provider for the only user and `config` (the service
    /// configuration id), under `saves`. An empty id names no
    /// configuration, like none: as a folder name it would be the user's
    /// folder itself, where the other configurations' folders are.
    fn open(saves: &Path, config: Option<&str>) -> Result<Provider, HRESULT> {
        let config = config.filter(|c| !c.is_empty()).unwrap_or("default");
        let root = saves
            .join(format!("{:016X}", xuser::XUID))
            .join(file_name(config));
        let io = SaveIo::default();
        if writes() {
            io.retry(|| std::fs::create_dir_all(&root)).map_err(|_| NO_ACCESS)?;
        }
        let _saves = saves_lock();
        crate::fresh_autosave::saves_in(&root);
        if let Err(e) = containers(&io, &root, None) {
            tracing::warn!(root = %root.display(), %e, "game save: some containers could not be scanned during provider open");
        }
        Ok(Provider { root, common: None })
    }

    /// [`Provider::open`] for a playthrough other than the first: `common` has the
    /// first one's saves, and of these only the containers shared by all are used.
    fn open_beside(saves: &Path, common: Option<&Path>, config: Option<&str>) -> Result<Provider, HRESULT> {
        let mut provider = Provider::open(saves, config)?;
        if let Some(common) = common {
            let below = provider.root.strip_prefix(saves).map_err(|_| NO_ACCESS)?;
            let common = common.join(below);
            if writes() {
                let io = SaveIo::default();
                io.retry(|| std::fs::create_dir_all(&common)).map_err(|_| NO_ACCESS)?;
            }
            provider.common = Some(common);
        }
        Ok(provider)
    }

    /// The folder the container `name` is in.
    fn root_of(&self, name: &str) -> &Path {
        match &self.common {
            Some(common) if crate::playthroughs::is_common(name) => common,
            _ => &self.root,
        }
    }

    /// Every container the title may see, in exact name order. The other containers
    /// beside the shared ones are not even looked at: they are another playthrough's.
    fn containers(&self, io: &SaveIo) -> std::io::Result<Vec<Summary>> {
        let mut all = containers(io, &self.root, None)?;
        let Some(common) = &self.common else { return Ok(all) };
        all.retain(|v| !crate::playthroughs::is_common(&v.name));
        let entries = match io.retry(|| std::fs::read_dir(common)) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(all),
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            let file = entry.file_name();
            let file = file.to_string_lossy();
            if !crate::playthroughs::is_common(&file) || !file.contains('~') || file.contains('.') {
                continue;
            }
            match current(io, &entry.path()) {
                Ok(version) => all.extend(version.as_ref().map(Summary::from)),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData
                    ) => {}
                Err(e) => return Err(e),
            }
        }
        all.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(all)
    }

    fn remaining(&self) -> u64 {
        let _saves = saves_lock();
        remaining(&self.root)
    }

    fn container(&self, name: &str) -> Container {
        Container {
            name: name.to_owned(),
            dir: container_dir(self.root_of(name), name),
        }
    }
}

/// Quota left under a provider's root, or less if the host disk is fuller.
fn remaining(root: &Path) -> u64 {
    let used = match used_bytes(&SaveIo::default(), root, None) {
        Ok(used) => used,
        Err(e) => {
            tracing::warn!(root = %root.display(), %e, "game save: quota scan failed; reporting no remaining quota");
            return 0;
        }
    };
    QUOTA
        .saturating_sub(used)
        .min(storage::disk_free(root).unwrap_or(0))
}

/// Why an update writing `written` bytes, `replaced` of them over blobs it
/// replaces, does not fit: past the per-user quota (`used` bytes kept), or
/// past the host disk's `free` bytes, which is not the user's quota (the
/// new version is written before the old one goes, so nothing it replaces
/// counts there).
fn no_room(written: u64, replaced: u64, used: u64, free: u64) -> Option<HRESULT> {
    if written > QUOTA.saturating_sub(used) + replaced {
        Some(QUOTA_EXCEEDED)
    } else if written > free {
        Some(OUT_OF_LOCAL_STORAGE)
    } else {
        None
    }
}

fn io_error(dir: &Path, e: &std::io::Error) -> HRESULT {
    tracing::warn!(dir = %dir.display(), %e, "game save: failed");
    if e.kind() == std::io::ErrorKind::StorageFull {
        OUT_OF_LOCAL_STORAGE
    } else {
        NO_ACCESS
    }
}

impl Update {
    /// Applies the update as one new version of the container.
    #[cfg(test)]
    fn submit(&self) -> HRESULT {
        Commit::asked().map_or(NO_ACCESS, |commit| self.submit_as(commit))
    }

    /// `place`: where the player stood when the title asked ([`crate::saved_place`]).
    fn submit_with(&self, commit: Commit, place: Option<crate::saved_place::Known>) -> HRESULT {
        let hr = self.submit_as(commit);
        if let Some(place) = place.filter(|_| hr >= 0 && writes()) {
            crate::saved_place::written(&self.name, &place, &self.changes);
        }
        hr
    }

    fn submit_as(&self, commit: Commit) -> HRESULT {
        let bytes: usize = self.changes.iter().filter_map(|(_, data)| data.as_ref()).map(Vec::len).sum();
        commit.carry_out("written", &self.name, bytes, || self.write())
    }

    /// Call with [`SAVES`] held.
    fn write(&self) -> HRESULT {
        let io = SaveIo::for_submit();
        let mut corrupt_highest: Option<u64> = None;
        let current = match current(&io, &self.dir) {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                // Every committed version in this slot is corrupt: scan for the
                // highest occupied `v{n}`, start from an empty prior blob map,
                // and commit cleanly to `v{highest + 1}` so the player can
                // overwrite and recover the corrupt slot.
                match highest_version(&io, &self.dir) {
                    Ok(h) => {
                        corrupt_highest = h;
                        tracing::warn!(
                            dir = %self.dir.display(),
                            highest = ?h,
                            %e,
                            "game save: all committed versions corrupt, recovering via fresh version"
                        );
                        None
                    }
                    Err(scan_err) => return io_error(&self.dir, &scan_err),
                }
            }
            Err(e) => return io_error(&self.dir, &e),
        };
        if current.as_ref().is_some_and(|v| v.name != self.name) {
            // Another container's name hashes alike: never mix the two.
            return NO_ACCESS;
        }
        // The blobs after the update: name → new data or the kept file.
        let mut blobs: Vec<(&str, Source<'_>)> = current
            .iter()
            .flat_map(|v| {
                let kept = v.blobs.iter().enumerate();
                kept.map(|(i, (n, _))| (n.as_str(), Source::Kept(v.blob(i))))
            })
            .collect();
        for (name, data) in &self.changes {
            blobs.retain(|(n, _)| n != name);
            if let Some(data) = data {
                blobs.push((name, Source::Data(data)));
            }
        }
        blobs.sort_by(|a, b| a.0.cmp(b.0));
        let written: usize = blobs
            .iter()
            .map(|(_, s)| match s {
                Source::Data(d) => d.len(),
                Source::Kept(_) => 0,
            })
            .sum();
        if written > MAX_UPDATE {
            return UPDATE_TOO_BIG;
        }
        let replaced: u64 = current.as_ref().map_or(0, |v| {
            v.blobs
                .iter()
                .filter(|(n, _)| self.changes.iter().any(|(c, _)| c == n))
                .map(|(_, size)| size)
                .sum()
        });
        let root = self.dir.parent().unwrap_or(&self.dir);
        let free = storage::disk_free(root).unwrap_or(0);
        let used = match used_bytes(&io, root, Some((&self.dir, current.as_ref()))) {
            Ok(used) => used,
            Err(e) => return io_error(root, &e),
        };
        if let Some(hr) = no_room(written as u64, replaced, used, free) {
            return hr;
        }
        let display = self.display.as_deref();
        let display = display.or(current.as_ref().map(|v| v.display.as_str()));
        let prior_highest = current.as_ref().map(|v| v.highest).or(corrupt_highest);
        let number = match prior_highest {
            Some(highest) => match highest.checked_add(1) {
                Some(next) => next,
                None => {
                    tracing::warn!(
                        dir = %self.dir.display(),
                        "game save: version number overflow"
                    );
                    return NO_ACCESS;
                }
            },
            None => 1,
        };
        if let Err(e) = commit(&io, &self.dir, number, &self.name, display.unwrap_or(""), &blobs) {
            return io_error(&self.dir, &e);
        }
        crate::weather::saved(&self.name);
        crate::fresh_autosave::saved(&self.name);
        // The old version is garbage now; a crash here leaves it for later.
        if let Some(old) = &current {
            if old.number < old.highest {
                tracing::info!(
                    dir = %self.dir.display(),
                    recovered = old.number,
                    next = number,
                    "game save: committed new version past unreadable directory"
                );
            }
            let _ = io.tidy(&old.dir);
            step();
        } else if let Some(prev_highest) = corrupt_highest {
            tracing::info!(
                dir = %self.dir.display(),
                corrupt_highest = prev_highest,
                next = number,
                "game save: committed fresh version past corrupt slot"
            );
        }
        S_OK
    }
}

#[cfg(test)]
#[test]
fn a_bad_newer_version_does_not_displace_the_last_complete_save() {
    let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("xiaohu-recover-{}-{unique}", std::process::id()));
    let dir = container_dir(&root, "test");
    commit(&SaveIo::default(), &dir, 1, "test", "", &[("checkpoint", Source::Data(b"last good"))]).unwrap();
    std::fs::create_dir(dir.join("v2")).unwrap();
    std::fs::write(dir.join("v2/manifest"), b"torn").unwrap();
    std::fs::create_dir(dir.join("v3")).unwrap();
    std::fs::write(dir.join("v3/manifest"), manifest("test", "", &["missing"])).unwrap();
    commit(&SaveIo::default(), &dir, 4, "another slot", "", &[("checkpoint", Source::Data(b"wrong slot"))]).unwrap();
    std::fs::create_dir(dir.join("v09")).unwrap();
    let c = Container { dir: dir.clone(), name: "test".into() };
    assert_eq!(read(&c, None).unwrap()[0].1, b"last good");
    let update = Update { dir: dir.clone(), name: "test".into(), display: None,
        changes: vec![("checkpoint".into(), Some(b"next".to_vec()))] };
    assert_eq!(update.submit(), S_OK);
    assert!(dir.join("v5/manifest").is_file());
    assert_eq!(read(&c, None).unwrap()[0].1, b"next");
    assert!(dir.join("v09").is_dir());
    std::fs::remove_dir_all(root).unwrap();
}

/// A newer version whose manifest lost its tail (#5210) does not displace
/// the last complete save. Cut at a string boundary, the manifest still
/// parses, with fewer blob names (or none) whose files the version holds,
/// and before the count it was read as the whole save, pruning the older one.
#[cfg(test)]
#[test]
fn a_newer_version_with_a_torn_manifest_does_not_displace_the_last_complete_save() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let base = std::env::temp_dir().join(format!("xiaohu-torn-{}-{unique}", std::process::id()));
    let full = manifest("slot", "Slot", &["a", "b", "c"]);
    let mut displaced = Vec::new();
    for cut in 0..full.len() {
        let root = base.join(cut.to_string());
        let dir = container_dir(&root, "slot");
        let old = [
            ("a", Source::Data(b"old a")),
            ("b", Source::Data(b"old b")),
            ("c", Source::Data(b"old c")),
        ];
        commit(&SaveIo::default(), &dir, 1, "slot", "Slot", &old).unwrap();
        let new = [
            ("a", Source::Data(b"new a")),
            ("b", Source::Data(b"new b")),
            ("c", Source::Data(b"new c")),
        ];
        commit(&SaveIo::default(), &dir, 2, "slot", "Slot", &new).unwrap();
        std::fs::write(dir.join("v2").join(MANIFEST), &full[..cut]).unwrap();
        let c = Container {
            dir: dir.clone(),
            name: "slot".into(),
        };
        let read = read(&c, None);
        if !dir.join("v1").is_dir()
            || read
                .as_ref()
                .map_or(true, |b| b.len() != 3 || b[0].1 != b"old a")
        {
            displaced.push(cut);
        }
    }
    let _ = std::fs::remove_dir_all(&base);
    assert_eq!(
        displaced,
        [0_usize; 0],
        "cuts of {} bytes that displaced v1",
        full.len()
    );
}

/// The count sits beside the manifest, which keeps its bytes, so a build
/// without the count still reads the saves this one writes. A version from
/// before the count (no `blobs` file) and an empty save still load; a count
/// that does not match, or was itself cut short, is skipped.
#[cfg(test)]
#[test]
fn the_blob_count_keeps_old_and_empty_saves_readable() {
    assert_eq!(
        manifest("s", "", &["ab"]),
        b"\x01\0\0\0s\0\0\0\0\x02\0\0\0ab"
    );
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("xiaohu-count-{}-{unique}", std::process::id()));
    let names = |dir: &Path, name: &str| {
        let c = Container {
            dir: dir.to_owned(),
            name: name.into(),
        };
        read(&c, None)
            .unwrap()
            .into_iter()
            .map(|(n, d)| (n, String::from_utf8(d).unwrap()))
            .collect::<Vec<_>>()
    };

    // Written before the count.
    let dir = container_dir(&root, "old");
    commit(&SaveIo::default(), &dir, 1, "old", "", &[("a", Source::Data(b"kept"))]).unwrap();
    assert_eq!(
        std::fs::read(dir.join("v1").join(BLOB_COUNT)).unwrap(),
        1_u32.to_le_bytes()
    );
    std::fs::remove_file(dir.join("v1").join(BLOB_COUNT)).unwrap();
    assert_eq!(names(&dir, "old"), [("a".to_owned(), "kept".to_owned())]);

    // An empty save is a whole one.
    let dir = container_dir(&root, "empty");
    commit(&SaveIo::default(), &dir, 1, "empty", "", &[("a", Source::Data(b"first"))]).unwrap();
    commit(&SaveIo::default(), &dir, 2, "empty", "", &[]).unwrap();
    assert!(names(&dir, "empty").is_empty());
    assert!(!dir.join("v1").exists());

    // A count that does not match the manifest, or is cut short.
    for count in [&2_u32.to_le_bytes()[..], &[1, 0][..], &[][..]] {
        let dir = container_dir(&root.join(count.len().to_string()), "bad");
        commit(&SaveIo::default(), &dir, 1, "bad", "", &[("a", Source::Data(b"good"))]).unwrap();
        commit(&SaveIo::default(), &dir, 2, "bad", "", &[("a", Source::Data(b"newer"))]).unwrap();
        std::fs::write(dir.join("v2").join(BLOB_COUNT), count).unwrap();
        assert_eq!(
            names(&dir, "bad"),
            [("a".to_owned(), "good".to_owned())],
            "count {count:?}"
        );
        assert!(dir.join("v1").is_dir());
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(all(test, windows))]
#[test]
fn submit_refuses_when_an_existing_container_cannot_be_scanned_for_quota() {
    use std::os::windows::fs::OpenOptionsExt as _;

    let root = crash_tests::scratch("quota-locked-manifest");
    let existing = container_dir(&root, "Existing");
    commit(
        &SaveIo::default(),
        &existing,
        1,
        "Existing",
        "",
        &[("a", Source::Data(b"occupied"))],
    )
    .unwrap();
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(existing.join("v1/manifest"))
        .unwrap();

    let update = Update {
        name: "New".into(),
        dir: container_dir(&root, "New"),
        display: None,
        changes: vec![("a".into(), Some(b"new".to_vec()))],
    };
    assert_eq!(update.submit(), NO_ACCESS);
    assert!(!update.dir.exists());
    assert_eq!(remaining(&root), 0);
    drop(held);
    assert!(remaining(&root) > 0);
    assert_eq!(used_bytes(&SaveIo::default(), &root, None).unwrap(), 8);
    std::fs::remove_dir_all(root).unwrap();
}

/// The test drive flag lasts until process exit. Exercise it in a child.
#[cfg(test)]
#[test]
fn a_test_drive_leaves_save_maintenance_to_normal_play() {
    const CHILD: &str = "XGAMESAVE_TEST_READ_ONLY";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "modules::xgamesave::a_test_drive_leaves_save_maintenance_to_normal_play"])
            .env(CHILD, "1")
            .status().unwrap();
        assert!(status.success());
        return;
    }
    let saves = crash_tests::scratch("drive-maintenance");
    let root = Provider::open(&saves, None).unwrap().root;
    let dir = container_dir(&root, "Slot");
    for n in [1, 2] {
        commit(&SaveIo::default(), &dir, n, "Slot", "", &[("a", Source::Data(b"played"))]).unwrap();
    }
    let old = root.join("Old");
    std::fs::create_dir(&old).unwrap();
    std::fs::write(old.join("a"), b"legacy").unwrap();
    let gone = gone_path(&container_dir(&root, "Gone"));
    std::fs::create_dir(&gone).unwrap();
    std::fs::create_dir(dir.join("v3.new")).unwrap();

    write_no_more();
    assert!(!Provider::open(&saves, Some("unused")).unwrap().root.exists());
    let provider = Provider::open(&saves, None).unwrap();
    let _ = provider.remaining();
    assert_eq!(read(&provider.container("Slot"), None).unwrap()[0].1, b"played");
    assert_eq!(delete(&root, "Slot"), S_OK);
    assert!(dir.join("v1/0").exists() && dir.join("v2/0").exists() && dir.join("v3.new").exists());
    assert!(gone.exists() && !container_dir(&root, "Old").exists());
    assert_eq!(std::fs::read(old.join("a")).unwrap(), b"legacy");
    std::fs::remove_dir_all(saves).unwrap();
}

/// While a test drive is on, the title is told that its saves went well and none is touched.
#[cfg(test)]
#[test]
fn a_test_drive_writes_and_deletes_no_save() {
    let root = crash_tests::scratch("no-more-saves");
    let dir = container_dir(&root, "Slot");
    commit(&SaveIo::default(), &dir, 1, "Slot", "", &[("a", Source::Data(b"played"))]).unwrap();
    let update = Update {
        name: "Slot".into(),
        dir: dir.clone(),
        display: None,
        changes: vec![("a".into(), Some(b"driven".to_vec()))],
    };
    let refused = |what: &str, work: &dyn Fn() -> HRESULT| {
        Commit::asked().unwrap().carry_out_if(false, what, "Slot", 0, work)
    };
    assert_eq!(refused("written", &|| update.write()), S_OK);
    assert_eq!(refused("deleted", &|| remove(&root, "Slot")), S_OK);
    assert_eq!(std::fs::read(dir.join("v1/0")).unwrap(), b"played");
    assert!(!dir.join("v2").exists());
    assert_eq!(update.submit(), S_OK);
    assert_eq!(std::fs::read(dir.join("v2/0")).unwrap(), b"driven");
    std::fs::remove_dir_all(root).unwrap();
}

/// A blob of the old layout that cannot be read now (another program
/// holds it open) stops the move: the old folder stays as it is, and the
/// move is made whole at a later open. Before, the blob was left out of the
/// new version, and the next open deleted the old folder with it.
#[cfg(all(test, windows))]
#[test]
fn a_blob_that_cannot_be_read_is_not_lost_when_the_old_layout_is_moved() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("xiaohu-migrate-{}-{unique}", std::process::id()));
    let old = root.join(file_name("slot"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join(file_name("a")), b"first").unwrap();
    std::fs::write(old.join(file_name("b")), b"second").unwrap();
    std::fs::write(old.join(".display"), b"Slot").unwrap();
    {
        // Open with no sharing, as a scanner or a backup tool may hold it.
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(old.join(file_name("b")));
        let _held = held.unwrap();
        let error = match migrate(&SaveIo::default(), &container_dir(&root, "slot"), "slot", &old) {
            Err(error) => error,
            Ok(_) => panic!("a locked legacy blob must not be migrated"),
        };
        assert_eq!(error.raw_os_error(), Some(32), "expected a sharing violation");
    }
    let found = containers(&SaveIo::default(), &root, None).unwrap();
    let c = Container { dir: container_dir(&root, "slot"), name: "slot".into() };
    let blobs = read(&c, None);
    let _ = std::fs::remove_dir_all(&root);
    let blobs = blobs.expect("the container is there");
    let names: Vec<&str> = blobs.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["a", "b"]);
    assert_eq!(blobs[1].1, b"second");
    assert_eq!(found.len(), 1, "{found:?}");
}

/// A folder a player keeps copies of the saves in, beside the containers, is
/// not a container of the old layout: it stays, with all that is in it, also
/// when it has the name of a container. Before, it became an empty container
/// and the folder was deleted with the copies.
#[cfg(test)]
#[test]
fn a_folder_of_the_players_own_beside_the_containers_is_left_alone() {
    let root = crash_tests::scratch("own-folder");
    let io = SaveIo::default();
    let slot = container_dir(&root, "Slot");
    commit(&io, &slot, 1, "Slot", "", &[("a", Source::Data(b"now"))]).unwrap();
    let copy = |to: &Path| {
        std::fs::create_dir_all(to).unwrap();
        for file in std::fs::read_dir(slot.join("v1")).unwrap() {
            let file = file.unwrap();
            std::fs::copy(file.path(), to.join(file.file_name())).unwrap();
        }
    };
    let in_folders = root.join("backup").join(slot.file_name().unwrap()).join("v1");
    let same_name = root.join("Slot").join(slot.file_name().unwrap()).join("v1");
    let one_version = root.join("old-v1");
    copy(&in_folders);
    copy(&same_name);
    copy(&one_version);
    let zip = root.join("mine");
    std::fs::create_dir(&zip).unwrap();
    std::fs::write(zip.join("save.zip"), b"zip").unwrap();
    std::fs::create_dir(root.join("New")).unwrap();

    let names = || -> Vec<String> {
        containers(&io, &root, None).unwrap().into_iter().map(|v| v.name).collect()
    };
    for _ in 0..2 {
        assert_eq!(names(), ["Slot"]);
        assert!(container_summary(&io, &root, "backup").unwrap().is_none());
    }
    for dir in [&in_folders, &same_name, &one_version] {
        assert_eq!(std::fs::read(dir.join("0")).unwrap(), b"now", "{}", dir.display());
    }
    assert!(zip.join("save.zip").is_file());
    assert!(root.join("New").is_dir());

    // One of the old layout still moves, with the file Windows put in it.
    let old = root.join(file_name("Old.slot"));
    std::fs::create_dir(&old).unwrap();
    std::fs::write(old.join(file_name("b.1")), b"blob").unwrap();
    std::fs::write(old.join("desktop.ini"), b"[x]").unwrap();
    assert_eq!(names(), ["Old.slot", "Slot"]);
    assert!(!old.exists());
    std::fs::remove_dir_all(root).unwrap();
}

/// A folder with the name of a whole container that cannot be read now does
/// not stop the containers from being listed, nor a save.
#[cfg(all(test, windows))]
#[test]
fn an_unreadable_folder_beside_a_whole_container_does_not_stop_saves() {
    use std::os::windows::fs::OpenOptionsExt as _;

    let root = crash_tests::scratch("own-folder-locked");
    let slot = container_dir(&root, "Slot");
    commit(&SaveIo::default(), &slot, 1, "Slot", "", &[("a", Source::Data(b"now"))]).unwrap();
    let own = root.join("Slot");
    std::fs::create_dir(&own).unwrap();
    std::fs::write(own.join(MANIFEST), b"mine").unwrap();
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(own.join(MANIFEST))
        .unwrap();
    let found = containers(&SaveIo::default(), &root, None).map(|found| found.len());
    let update = Update {
        name: "New".into(),
        dir: container_dir(&root, "New"),
        display: None,
        changes: vec![("a".into(), Some(b"new".to_vec()))],
    };
    let hr = update.submit();
    drop(held);
    let kept = std::fs::read(own.join(MANIFEST));
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(found.unwrap(), 1);
    assert_eq!(hr, S_OK);
    assert_eq!(kept.unwrap(), b"mine");
}

/// A program that holds a file for a while (longer than the short wait,
/// shorter than the one of an update) delays the save and does not lose it.
#[cfg(all(test, windows))]
#[test]
fn a_file_held_for_a_while_delays_a_save_and_does_not_lose_it() {
    use std::os::windows::fs::OpenOptionsExt as _;

    let root = crash_tests::scratch("held-a-while");
    let other = container_dir(&root, "Other");
    commit(&SaveIo::default(), &other, 1, "Other", "", &[("a", Source::Data(b"other"))]).unwrap();
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(other.join("v1/manifest"))
        .unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(LOCKED_WAIT * 5);
        drop(held);
    });
    let update = Update {
        name: "New".into(),
        dir: container_dir(&root, "New"),
        display: None,
        changes: vec![("a".into(), Some(b"new".to_vec()))],
    };
    let hr = update.submit();
    release.join().unwrap();
    let saved = update.dir.join("v1/manifest").is_file();
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(hr, S_OK);
    assert!(saved);
}

/// A leftover that stays locked does not use up the wait of what matters.
#[cfg(all(test, windows))]
#[test]
fn removing_leftovers_has_a_wait_of_its_own() {
    use std::os::windows::fs::OpenOptionsExt as _;

    let root = crash_tests::scratch("tidy");
    let held = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(root.join("held"))
        .unwrap();
    let io = SaveIo::default();
    assert!(io.tidy(&root).is_err());
    let mut errors = [32, 5].into_iter();
    let result = io.retry(|| {
        errors
            .next()
            .map_or(Ok(7), |code| Err(std::io::Error::from_raw_os_error(code)))
    });
    drop(held);
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(result.unwrap(), 7);
}

/// A container that cannot be read now is reported as that, not as one
/// without blobs.
#[cfg(all(test, windows))]
#[test]
fn enumerating_the_blobs_of_a_locked_container_is_an_error() {
    use std::os::windows::fs::OpenOptionsExt as _;

    extern "system" fn count(_: *const BlobInfo, context: *mut c_void) -> bool {
        // SAFETY: the test passes its counter.
        unsafe { *context.cast::<u32>() += 1 };
        true
    }
    let root = crash_tests::scratch("enum-blobs-locked");
    let c = Provider { root: root.clone(), common: None }.container("Slot");
    let blobs = || {
        let mut seen = 0u32;
        let hr = enumerate_blobs(
            std::ptr::null(),
            &c,
            std::ptr::null(),
            (&raw mut seen).cast(),
            Some(count),
        );
        (hr, seen)
    };
    assert_eq!(blobs(), (S_OK, 0), "a missing container has none");
    commit(&SaveIo::default(), &c.dir, 1, "Slot", "", &[("a", Source::Data(b"1"))]).unwrap();
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(c.dir.join("v1/manifest"))
        .unwrap();
    let locked = blobs();
    drop(held);
    let after = blobs();
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(locked, (NO_ACCESS, 0));
    assert_eq!(after, (S_OK, 1));
}

/// If a crash happens after `migrate` commits `v1` to the new folder and before
/// it removes the old one, `containers` sees both folders on the next scan and
/// must still report the container once (not double-count it in `used_bytes` or
/// emit duplicate entries during enumeration).
#[cfg(test)]
#[test]
fn crash_after_migration_commit_does_not_duplicate_container() {
    let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("xiaohu-mig-dedup-{}-{unique}", std::process::id()));
    let old = root.join(file_name("slot"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join(file_name("a")), b"data").unwrap();
    let dir = container_dir(&root, "slot");
    commit(&SaveIo::default(), &dir, 1, "slot", "", &[("a", Source::Data(b"data"))]).unwrap();

    let found = containers(&SaveIo::default(), &root, None).unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].name, "slot");
    assert_eq!(found[0].version, dir.join("v1"));
    assert!(!old.exists(), "old folder should be removed during recovery");

    // Re-create the crash-after-commit state to verify `used_bytes` does not double-count.
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join(file_name("a")), b"data").unwrap();
    let used = used_bytes(&SaveIo::default(), &root, None).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(used, 4);
}

#[test]
fn quota_accounting_propagates_root_enumeration_errors() {
    let parent = crash_tests::scratch("quota-enumeration-error");
    let root = parent.join("not-a-directory");
    std::fs::write(&root, b"not a directory").unwrap();
    let error = used_bytes(&SaveIo::default(), &root, None).unwrap_err();
    assert_eq!(remaining(&root), 0);
    std::fs::remove_dir_all(&parent).unwrap();
    assert_eq!(error.kind(), std::io::ErrorKind::NotADirectory);
}

#[test]
fn corrupt_container_does_not_block_quota_accounting_or_submit() {
    let root = crash_tests::scratch("quota-corrupt-container");
    let io = SaveIo::default();
    let existing = container_dir(&root, "Existing");
    commit(&io, &existing, 1, "Existing", "", &[("a", Source::Data(b"occupied"))]).unwrap();
    let corrupt = container_dir(&root, "Corrupt");
    std::fs::create_dir_all(corrupt.join("v1")).unwrap();
    std::fs::write(corrupt.join("v1/manifest"), b"torn").unwrap();

    assert_eq!(used_bytes(&io, &root, None).unwrap(), 8);
    assert!(remaining(&root) > 0);
    let update = Update {
        name: "New".into(),
        dir: container_dir(&root, "New"),
        display: None,
        changes: vec![("a".into(), Some(b"new".to_vec()))],
    };
    assert_eq!(update.submit(), S_OK);
    assert_eq!(used_bytes(&io, &root, None).unwrap(), 11);
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
extern "system" fn collect_container(info: *const ContainerInfo, context: *mut c_void) -> bool {
    if info.is_null() || context.is_null() {
        return false;
    }
    // SAFETY: `report` passes a valid `ContainerInfo` with NUL-terminated C strings
    // and our `&mut Vec<...>` context pointer.
    let (info, out) = unsafe {
        (&*info, &mut *context.cast::<Vec<(String, String, u32, u64)>>())
    };
    let name = if info.name.is_null() {
        String::new()
    } else {
        // SAFETY: `ContainerInfo::name` comes from `CString::as_ptr`.
        unsafe { std::ffi::CStr::from_ptr(info.name) }
            .to_string_lossy()
            .into_owned()
    };
    let display = if info.display_name.is_null() {
        String::new()
    } else {
        // SAFETY: `ContainerInfo::display_name` comes from `CString::as_ptr`.
        unsafe { std::ffi::CStr::from_ptr(info.display_name) }
            .to_string_lossy()
            .into_owned()
    };
    out.push((name, display, info.blob_count, info.total_size));
    true
}

#[cfg(test)]
#[test]
fn enumerate_containers_returns_no_access_on_root_enumeration_error() {
    let parent = crash_tests::scratch("enum-root-error");
    let root = parent.join("not-a-directory");
    std::fs::write(&root, b"not a directory").unwrap();
    let provider = Provider { root, common: None };
    let mut seen: Vec<(String, String, u32, u64)> = Vec::new();
    let hr = enumerate_containers(
        std::ptr::null(),
        &provider,
        (&raw mut seen).cast(),
        Some(collect_container),
    );
    let _ = std::fs::remove_dir_all(&parent);
    assert_eq!(hr, NO_ACCESS);
    assert!(seen.is_empty());
}

#[cfg(all(test, windows))]
#[test]
fn container_info_and_enumeration_handle_locked_container() {
    use std::os::windows::fs::OpenOptionsExt as _;

    let root = crash_tests::scratch("locked-container-info");
    let io = SaveIo::default();
    let locked = container_dir(&root, "Locked");
    commit(
        &io,
        &locked,
        1,
        "Locked",
        "Locked Display",
        &[("a", Source::Data(b"locked"))],
    )
    .unwrap();
    commit(
        &io,
        &container_dir(&root, "Readable"),
        1,
        "Readable",
        "Readable Display",
        &[("x", Source::Data(b"123")), ("y", Source::Data(b"4567"))],
    )
    .unwrap();
    let corrupt = container_dir(&root, "Corrupt");
    std::fs::create_dir_all(corrupt.join("v1")).unwrap();
    std::fs::write(corrupt.join("v1/manifest"), b"torn").unwrap();
    let legacy = root.join(file_name("Legacy"));
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join(file_name("z")), b"old").unwrap();
    std::fs::write(legacy.join(".display"), b"Legacy Display").unwrap();

    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(locked.join("v1/manifest"))
        .unwrap();

    let provider = Provider { root: root.clone(), common: None };
    let enum_while_locked = || {
        let mut seen: Vec<(String, String, u32, u64)> = Vec::new();
        let hr = enumerate_containers(
            std::ptr::null(),
            &provider,
            (&raw mut seen).cast(),
            Some(collect_container),
        );
        (hr, seen)
    };
    let info_for = |name: &std::ffi::CStr| {
        let mut seen: Vec<(String, String, u32, u64)> = Vec::new();
        let hr = container_info(
            std::ptr::null(),
            &provider,
            name.as_ptr(),
            (&raw mut seen).cast(),
            Some(collect_container),
        );
        (hr, seen)
    };

    let (enum_hr, enum_seen) = enum_while_locked();
    let (locked_hr, locked_seen) = info_for(c"Locked");
    let (readable_hr, readable_seen) = info_for(c"Readable");
    let (corrupt_hr, corrupt_seen) = info_for(c"Corrupt");
    let (missing_hr, missing_seen) = info_for(c"Missing");
    let (legacy_hr, legacy_seen) = info_for(c"Legacy");
    let quota_while_locked = remaining(&root);

    drop(held);

    let (unlocked_hr, unlocked_seen) = info_for(c"Locked");
    let (enum_after_hr, enum_after_seen) = enum_while_locked();
    let quota_after_unlock = remaining(&root);
    let _ = std::fs::remove_dir_all(&root);

    assert_eq!(enum_hr, NO_ACCESS);
    assert!(enum_seen.is_empty());
    assert_eq!(locked_hr, NO_ACCESS);
    assert!(locked_seen.is_empty());
    assert_eq!(readable_hr, S_OK);
    assert_eq!(
        readable_seen,
        [("Readable".into(), "Readable Display".into(), 2, 7)]
    );
    assert_eq!(corrupt_hr, S_OK);
    assert!(corrupt_seen.is_empty());
    assert_eq!(missing_hr, S_OK);
    assert!(missing_seen.is_empty());
    assert_eq!(legacy_hr, S_OK);
    assert_eq!(
        legacy_seen,
        [("Legacy".into(), "Legacy Display".into(), 1, 3)]
    );
    assert_eq!(quota_while_locked, 0);

    assert_eq!(unlocked_hr, S_OK);
    assert_eq!(
        unlocked_seen,
        [("Locked".into(), "Locked Display".into(), 1, 6)]
    );
    assert_eq!(enum_after_hr, S_OK);
    assert_eq!(
        enum_after_seen,
        [
            ("Legacy".into(), "Legacy Display".into(), 1, 3),
            ("Locked".into(), "Locked Display".into(), 1, 6),
            ("Readable".into(), "Readable Display".into(), 2, 7),
        ]
    );
    assert!(quota_after_unlock > 0);
}

#[cfg(all(test, windows))]
#[test]
fn migration_commit_succeeds_when_legacy_folder_cleanup_is_blocked() {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    let root = crash_tests::scratch("migrate-cleanup-blocked");
    let old = root.join(file_name("slot"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join(file_name("a")), b"legacy").unwrap();
    std::fs::write(old.join(".display"), b"Slot").unwrap();

    // Allow reads so migration can copy the blob into `v1`, while blocking
    // `remove_dir_all` with a sharing violation after the commit succeeds.
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(old.join(file_name("a")))
        .unwrap();

    let update = Update {
        name: "New".into(),
        dir: container_dir(&root, "New"),
        display: None,
        changes: vec![("b".into(), Some(b"new".to_vec()))],
    };
    let submit_hr = update.submit();
    let old_kept_while_held = old.exists();
    let migrated_manifest = container_dir(&root, "slot").join("v1/manifest").is_file();
    let used_while_held = used_bytes(&SaveIo::default(), &root, None);
    let quota_while_held = remaining(&root);

    drop(held);

    let after = containers(&SaveIo::default(), &root, None);
    let old_after_rescan = old.exists();
    let provider = Provider { root: root.clone(), common: None };
    let migrated_blobs = read(&provider.container("slot"), None);
    let _ = std::fs::remove_dir_all(&root);

    assert_eq!(submit_hr, S_OK);
    assert!(
        old_kept_while_held,
        "held file handle must prevent immediate old-folder deletion"
    );
    assert!(migrated_manifest);
    assert_eq!(used_while_held.unwrap(), 9);
    assert!(quota_while_held > 0);

    let after = after.unwrap();
    assert!(!old_after_rescan);
    let summary: Vec<(&str, &str)> = after
        .iter()
        .map(|v| (v.name.as_str(), v.display.as_str()))
        .collect();
    assert_eq!(summary, [("New", ""), ("slot", "Slot")]);
    assert_eq!(migrated_blobs.unwrap(), [("a".into(), b"legacy".to_vec())]);
}

#[test]
fn autosave_headers_and_quota_follow_the_last_complete_versions() {
    let root = crash_tests::scratch("autosave");
    let io = SaveIo::default();
    let dir = container_dir(&root, "Auto");
    commit(
        &io,
        &dir,
        1,
        "Auto",
        "First",
        &[
            ("a", Source::Data(b"1234")),
            ("b", Source::Data(b"delete")),
            ("c", Source::Data(b"keep")),
        ],
    )
    .unwrap();
    commit(
        &io,
        &container_dir(&root, "auto"),
        1,
        "auto",
        "",
        &[("x", Source::Data(b"abc"))],
    )
    .unwrap();
    commit(&io, &container_dir(&root, "Empty"), 1, "Empty", "", &[]).unwrap();
    std::fs::create_dir(dir.join("v2")).unwrap();
    std::fs::write(dir.join("v2/manifest"), b"torn").unwrap();
    let headers = || {
        containers(&io, &root, None).unwrap()
            .into_iter()
            .map(|v| (v.name, v.blob_count, v.total_size))
            .collect::<Vec<_>>()
    };
    let expected = |size| {
        [
            ("Auto".into(), 3, size),
            ("Empty".into(), 0, 0),
            ("auto".into(), 1, 3),
        ]
    };
    assert_eq!(headers(), expected(14));
    assert_eq!(used_bytes(&io, &root, None).unwrap(), 17);
    let update = Update {
        name: "Auto".into(),
        dir: dir.clone(),
        display: None,
        changes: vec![
            ("a".into(), Some(b"overwritten".to_vec())),
            ("a".into(), Some(b"12".to_vec())),
            ("b".into(), None),
            ("d".into(), Some(Vec::new())),
        ],
    };
    assert_eq!(update.submit(), S_OK);
    assert!(dir.join("v3/manifest").is_file());
    assert_eq!(headers(), expected(6));
    assert_eq!(used_bytes(&io, &root, None).unwrap(), 9);
    let slot = current_named(&io, &dir, "Auto").unwrap().unwrap();
    assert_eq!(slot.display, "First");
    assert_eq!(
        slot.blobs,
        [("a".into(), 2), ("c".into(), 4), ("d".into(), 0)]
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn autosave_at_quota_credits_replaced_bytes_only_once() {
    let root = crash_tests::scratch("full-quota");
    let io = SaveIo::default();
    let dir = container_dir(&root, "Auto");
    let other = container_dir(&root, "Other");
    commit(&io, &dir, 1, "Auto", "", &[("a", Source::Data(b"12"))]).unwrap();
    commit(&io, &other, 1, "Other", "", &[("x", Source::Data(b""))]).unwrap();
    std::fs::File::create(other.join("v1/0"))
        .unwrap()
        .set_len(QUOTA - 2)
        .unwrap();

    let mut update = Update {
        name: "Auto".into(),
        dir: dir.clone(),
        display: None,
        changes: vec![("a".into(), None), ("a".into(), Some(b"123".to_vec()))],
    };
    update.changes.push(("b".into(), Some(vec![0; MAX_UPDATE])));
    assert_eq!(update.submit(), UPDATE_TOO_BIG);
    let _ = update.changes.pop();
    assert_eq!(update.submit(), QUOTA_EXCEEDED);
    assert_eq!(std::fs::read(dir.join("v1/0")).unwrap(), b"12");
    update.changes.push(("a".into(), Some(b"ab".to_vec())));
    assert_eq!(update.submit(), S_OK);
    assert_eq!(std::fs::read(dir.join("v2/0")).unwrap(), b"ab");
    assert_eq!(used_bytes(&io, &root, None).unwrap(), QUOTA);
    std::fs::remove_dir_all(root).unwrap();
}

/// Another playthrough: its own slots and `Player`, the shared settings of the first one,
/// and nothing of the first one's saves seen, changed, tidied or deleted.
#[cfg(test)]
#[test]
fn a_playthrough_of_its_own_shares_only_the_settings() {
    let title = crash_tests::scratch("playthrough");
    let (first, second) = (title.join("saves"), title.join("playthroughs/p1/title/saves"));
    let write = |provider: &Provider, name: &str, text: &str| {
        let Container { name, dir } = provider.container(name);
        let changes = vec![("data".to_owned(), Some(text.as_bytes().to_vec()))];
        assert_eq!(Update { name, dir, display: None, changes }.submit(), S_OK);
    };
    let text = |provider: &Provider, name: &str| {
        read(&provider.container(name), None).map(|blobs| String::from_utf8(blobs[0].1.clone()).unwrap())
    };
    let names = |provider: &Provider| -> Vec<String> {
        provider.containers(&SaveIo::default()).unwrap().into_iter().map(|v| v.name).collect()
    };
    fn tree(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() { found.extend(tree(&path)) } else { found.push((path.clone(), std::fs::read(path).unwrap())) }
        }
        found.sort();
        found
    }
    const SETTINGS: &str = "SettingsProfileSettings";

    let old = Provider::open_beside(&first, None, Some("scid")).unwrap();
    for name in ["Player", "SARC0000", "SARC0015", SETTINGS] {
        write(&old, name, "first");
    }
    let slots = |all: Vec<(PathBuf, Vec<u8>)>| -> Vec<_> {
        all.into_iter().filter(|(path, _)| !path.to_string_lossy().contains(SETTINGS)).collect()
    };
    let before = slots(tree(&first));

    let new = Provider::open_beside(&second, Some(&first), Some("scid")).unwrap();
    assert_eq!(names(&new), [SETTINGS]);
    assert_eq!(text(&new, "SARC0015"), Err(BLOB_NOT_FOUND));
    assert_eq!(text(&new, SETTINGS).unwrap(), "first");
    write(&new, "SARC0015", "second");
    write(&new, "Player", "second");
    write(&new, SETTINGS, "changed");
    assert_eq!(names(&new), ["Player", "SARC0015", SETTINGS]);
    assert_eq!(delete(new.root_of("SARC0000"), "SARC0000"), S_OK);
    assert_eq!(delete(new.root_of("Player"), "Player"), S_OK);
    assert_eq!(slots(tree(&first)), before);
    assert!(tree(&second).iter().all(|(path, _)| !path.to_string_lossy().contains(SETTINGS)));

    let old = Provider::open_beside(&first, None, Some("scid")).unwrap();
    assert_eq!(names(&old), ["Player", "SARC0000", "SARC0015", SETTINGS]);
    assert_eq!(text(&old, "SARC0015").unwrap(), "first");
    assert_eq!(text(&old, SETTINGS).unwrap(), "changed");
    assert_eq!(text(&new, "SARC0015").unwrap(), "second");
    std::fs::remove_dir_all(&title).unwrap();
}

/// Deletes a container: renamed away (one step), then removed.
#[cfg(test)]
fn delete(root: &Path, name: &str) -> HRESULT {
    Commit::asked().map_or(NO_ACCESS, |commit| delete_as(root, name, commit))
}

fn delete_as(root: &Path, name: &str, commit: Commit) -> HRESULT {
    commit.carry_out("deleted", name, 0, || remove(root, name))
}

/// Call with [`SAVES`] held.
fn remove(root: &Path, name: &str) -> HRESULT {
    let dir = container_dir(root, name);
    // As patient as an update: a deletion given up leaves the player with it.
    let io = SaveIo::for_submit();
    match current_named(&io, &dir, name) {
        Ok(Some(_)) => {}
        Ok(None) => return S_OK,
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => return set_damaged_aside(&io, &dir),
        Err(e) => return io_error(&dir, &e),
    }
    let gone = gone_path(&dir);
    let _ = io.tidy(&gone);
    step();
    if let Err(e) = io.retry(|| std::fs::rename(&dir, &gone)) {
        return io_error(&dir, &e);
    }
    step();
    let _ = io.tidy(&gone);
    S_OK
}

/// Deletes a container without a readable version as far as the title can see:
/// its folder gets another name, which no scan takes for a container or a
/// leftover. Nobody can say what was in it, so its files stay on the drive.
fn set_damaged_aside(io: &SaveIo, dir: &Path) -> HRESULT {
    let mut n = 1u32;
    let aside = loop {
        let mut aside = dir.as_os_str().to_os_string();
        aside.push(format!(".damaged-{n}"));
        let aside = PathBuf::from(aside);
        match io.retry(|| aside.try_exists()) {
            Ok(false) => break aside,
            Ok(true) => n += 1,
            Err(e) => return io_error(dir, &e),
        }
    };
    if let Err(e) = io.retry(|| std::fs::rename(dir, &aside)) {
        return io_error(dir, &e);
    }
    tracing::warn!(
        dir = %aside.display(),
        "game save: the deleted save had no readable version; its files are kept here"
    );
    S_OK
}

/// Reads the named blobs (all of them for `None`) of a container.
fn read(c: &Container, names: Option<Vec<String>>) -> Result<Vec<(String, Vec<u8>)>, HRESULT> {
    let _saves = saves_lock();
    let io = SaveIo::default();
    let version = current_named(&io, &c.dir, &c.name)
        .map_err(|e| io_error(&c.dir, &e))?
        .ok_or(BLOB_NOT_FOUND)?;
    let names = names.unwrap_or_else(|| version.blobs.iter().map(|(n, _)| n.clone()).collect());
    names
        .into_iter()
        .map(|name| {
            let i = version.blobs.iter().position(|(b, _)| *b == name).ok_or(BLOB_NOT_FOUND)?;
            let data = read_blob(&io, &c.dir, &version.blob(i), &name)?;
            Ok((name, data))
        })
        .collect()
}

/// Reads one blob file. The API's size field is a `u32`, so a blob past
/// `u32::MAX` is refused from its metadata, before anything is allocated.
fn read_blob(io: &SaveIo, dir: &Path, path: &Path, name: &str) -> Result<Vec<u8>, HRESULT> {
    let mut file = io
        .retry(|| std::fs::File::open(path))
        .map_err(|e| io_error(dir, &e))?;
    // Check this open handle for resizing independently of the quota scan.
    let len = io
        .retry(|| file.metadata())
        .map_err(|e| io_error(dir, &e))?
        .len();
    #[cfg(test)]
    read_tests::resize_after_metadata(path).map_err(|e| io_error(dir, &e))?;
    read_blob_from(&mut file, len, dir, name)
}

fn read_blob_from<R: std::io::Read>(
    mut reader: R,
    expected_len: u64,
    dir: &Path,
    name: &str,
) -> Result<Vec<u8>, HRESULT> {
    use std::io::Read as _;
    use std::sync::Once;

    if reportable_size(expected_len).is_none() {
        static TOO_LARGE: Once = Once::new();
        TOO_LARGE.call_once(|| {
            tracing::warn!(
                dir = %dir.display(),
                blob = name,
                bytes = expected_len,
                "game save: blob too large to read (said once)"
            );
        });
        return Err(NO_ACCESS);
    }

    // Reserve the probe byte too: appending it to a full buffer in
    // read_to_end could otherwise abort on allocation failure.
    let expected = usize::try_from(expected_len).map_err(|_| NO_ACCESS)?;
    let cap = expected.checked_add(1).ok_or(NO_ACCESS)?;
    let mut data = Vec::new();
    data.try_reserve_exact(cap).map_err(|e| {
        static NO_MEMORY: Once = Once::new();
        NO_MEMORY.call_once(|| {
            tracing::warn!(
                dir = %dir.display(),
                blob = name,
                bytes = cap,
                %e,
                "game save: could not reserve the blob buffer (said once)"
            );
        });
        NO_ACCESS
    })?;
    std::io::Read::by_ref(&mut reader)
        .take(expected_len.saturating_add(1))
        .read_to_end(&mut data)
        .map_err(|e| io_error(dir, &e))?;
    if data.len() != expected {
        static RESIZED: Once = Once::new();
        RESIZED.call_once(|| {
            tracing::warn!(
                dir = %dir.display(),
                blob = name,
                expected = expected_len,
                actual = data.len(),
                "game save: blob length in bytes changed during read (said once)"
            );
        });
        return Err(NO_ACCESS);
    }
    Ok(data)
}

/// One blob as the public API lays it out: name, size, data.
const BLOB: usize = 24;

/// Blobs laid out as the title reads them: the blob array, then each name
/// (NUL-terminated) and its data, with pointers `base` plus offset.
/// The size field is checked, never cast: a blob past `u32::MAX` is an
/// error (`read` already refuses those, so this is the final invariant).
fn layout(blobs: &[(String, Vec<u8>)], base: usize) -> Result<Vec<u8>, HRESULT> {
    let mut out = vec![0u8; blobs.len() * BLOB];
    for (i, (name, data)) in blobs.iter().enumerate() {
        let name_at = base + out.len();
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        let data_at = base + out.len();
        out.extend_from_slice(data);
        let size = reportable_size(data.len() as u64).ok_or(NO_ACCESS)?;
        let entry = &mut out[i * BLOB..(i + 1) * BLOB];
        entry[..8].copy_from_slice(&name_at.to_le_bytes());
        entry[8..12].copy_from_slice(&size.to_le_bytes());
        entry[16..].copy_from_slice(&data_at.to_le_bytes());
    }
    Ok(out)
}

/// The names a title passes (`count` strings, or all blobs if null).
fn names(names: *const *const c_char, count: u32) -> Option<Vec<String>> {
    if names.is_null() {
        return None;
    }
    // SAFETY: the title passes `count` strings.
    let names = unsafe { std::slice::from_raw_parts(names, count as usize) };
    Some(names.iter().map(|&n| text(n).unwrap_or_default()).collect())
}

type This = *const Object;
type ContainerCallback = extern "system" fn(*const ContainerInfo, *mut c_void) -> bool;
type BlobCallback = extern "system" fn(*const BlobInfo, *mut c_void) -> bool;

#[repr(C)]
pub struct ContainerInfo {
    pub name: *const c_char,
    pub display_name: *const c_char,
    pub blob_count: u32,
    pub total_size: u64,
    pub last_modified: i64,
    pub needs_sync: bool,
}

#[repr(C)]
pub struct BlobInfo {
    pub name: *const c_char,
    pub size: u32,
}

/// Calls `callback` with the information of each container returned by `load`
/// until it returns false; never under our lock (it may call us).
fn report(
    dir: &Path,
    load: impl FnOnce(&SaveIo) -> std::io::Result<Vec<Summary>>,
    context: *mut c_void,
    callback: ContainerCallback,
) -> HRESULT {
    let infos: Vec<(CString, CString, u32, u64, i64)> = {
        let _saves = saves_lock();
        let io = SaveIo::default();
        let containers = match load(&io) {
            Ok(containers) => containers,
            Err(e) => return io_error(dir, &e),
        };
        containers
            .into_iter()
            .map(|v| {
                let modified = io
                    .retry(|| std::fs::metadata(v.version.join(MANIFEST)))
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs() as i64);
                (
                    cstring(&v.name),
                    cstring(&v.display),
                    v.blob_count,
                    v.total_size,
                    modified,
                )
            })
            .collect()
    };
    for (name, display, blob_count, total_size, last_modified) in &infos {
        let info = ContainerInfo {
            name: name.as_ptr(),
            display_name: display.as_ptr(),
            blob_count: *blob_count,
            total_size: *total_size,
            last_modified: *last_modified,
            needs_sync: false,
        };
        if !callback(&info, context) {
            break;
        }
    }
    S_OK
}

fn cstring(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

static INIT: u8 = 0;
static QUOTA_CALL: u8 = 0;
static DELETE: u8 = 0;
static READ: u8 = 0;
static SUBMIT: u8 = 0;

extern "system" fn initialize_async(
    _: This,
    _user: *const c_void,
    config: *const c_char,
    _sync_on_demand: bool,
    block: *mut AsyncBlock,
) -> HRESULT {
    let title = runtime::title();
    let saves = title.saves();
    let result = if saves.parent().is_none_or(|p| p.as_os_str().is_empty()) {
        Err(NO_ACCESS)
    } else {
        Provider::open_beside(&saves, title.common_saves().as_deref(), text(config).as_deref())
            .map(|p| xasync::bytes(give(p)))
    };
    xasync::finished_with(block, (&raw const INIT).cast(), result)
}
extern "system" fn initialize_result(
    _: This,
    block: *mut AsyncBlock,
    out: *mut *mut Provider,
) -> HRESULT {
    xasync::result(block, (&raw const INIT).cast(), out)
}
extern "system" fn close_provider(_: This, provider: *mut Provider) {
    take(provider);
}

extern "system" fn quota_async(
    _: This,
    provider: *const Provider,
    block: *mut AsyncBlock,
) -> HRESULT {
    let result = get(provider)
        .ok_or(E_INVALIDARG)
        .map(|p| xasync::bytes(p.remaining() as i64));
    xasync::finished_with(block, (&raw const QUOTA_CALL).cast(), result)
}
extern "system" fn quota_result(_: This, block: *mut AsyncBlock, out: *mut i64) -> HRESULT {
    xasync::result(block, (&raw const QUOTA_CALL).cast(), out)
}

extern "system" fn delete_async(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    block: *mut AsyncBlock,
) -> HRESULT {
    let identity = (&raw const DELETE).cast();
    let hr = match (get(provider), text(name)) {
        (Some(p), Some(name)) if valid_container(&name) => {
            let Some(commit) = Commit::asked() else { return NO_ACCESS };
            if on_a_thread_of_its_own() {
                let root = p.root_of(&name).to_path_buf();
                return xasync::pending_surely(block, identity, move || {
                    no_bytes(delete_as(&root, &name, commit))
                });
            }
            delete_as(p.root_of(&name), &name, commit)
        }
        (Some(_), Some(_)) => INVALID_CONTAINER_NAME,
        _ => E_INVALIDARG,
    };
    xasync::finished(block, identity, hr)
}
extern "system" fn delete_result(_: This, block: *mut AsyncBlock) -> HRESULT {
    let none = std::ptr::null_mut();
    xasync::XAsyncGetResult(block, (&raw const DELETE).cast(), 0, none, none.cast())
}

/// Reports the container if it exists; a missing one is no error, the
/// callback just does not run. Reads only the named container so an
/// unreadable sibling does not hide a readable slot.
extern "system" fn container_info(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> HRESULT {
    let (Some(p), Some(name), Some(callback)) = (get(provider), text(name), callback) else {
        return E_INVALIDARG;
    };
    if !valid_container(&name) {
        return INVALID_CONTAINER_NAME;
    }
    let root = p.root_of(&name);
    let dir = container_dir(root, &name);
    report(
        &dir,
        |io| Ok(container_summary(io, root, &name)?.into_iter().collect()),
        context,
        callback,
    )
}

extern "system" fn enumerate_containers(
    _: This,
    provider: *const Provider,
    context: *mut c_void,
    callback: Option<ContainerCallback>,
) -> HRESULT {
    let (Some(p), Some(callback)) = (get(provider), callback) else {
        return E_INVALIDARG;
    };
    report(&p.root, |io| p.containers(io), context, callback)
}

/// The container exists once an update to it is submitted.
extern "system" fn create_container(
    _: This,
    provider: *const Provider,
    name: *const c_char,
    out: *mut *mut Container,
) -> HRESULT {
    let (Some(p), Some(name)) = (get(provider), text(name)) else {
        return E_INVALIDARG;
    };
    if !valid_container(&name) {
        return INVALID_CONTAINER_NAME;
    }
    put(out, give(p.container(&name)))
}
extern "system" fn close_container(_: This, container: *mut Container) {
    take(container);
}

/// The size `enumerate_blobs` may report: the API's field is a `u32`, so a
/// larger blob has no honest size and is left out rather than wrapped.
fn reportable_size(size: u64) -> Option<u32> {
    u32::try_from(size).ok()
}

extern "system" fn enumerate_blobs(
    _: This,
    container: *const Container,
    prefix: *const c_char,
    context: *mut c_void,
    callback: Option<BlobCallback>,
) -> HRESULT {
    let (Some(c), Some(callback)) = (get(container), callback) else {
        return E_INVALIDARG;
    };
    let prefix = text(prefix).unwrap_or_default();
    let blobs = {
        let _saves = saves_lock();
        match current_named(&SaveIo::default(), &c.dir, &c.name) {
            Ok(version) => version.map(|v| v.blobs).unwrap_or_default(),
            // No whole version is no save, as in `containers`.
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Vec::new(),
            // Files that cannot be read now are not a save without blobs: the
            // title could take the slot for an empty one and write over it.
            Err(e) => return io_error(&c.dir, &e),
        }
    };
    for (name, size) in blobs.into_iter().filter(|(n, _)| n.starts_with(&prefix)) {
        let Some(size) = reportable_size(size) else {
            tracing::warn!(
                container = &c.name,
                blob = &name,
                size,
                "game save: blob too large to report, skipped"
            );
            continue;
        };
        let name = cstring(&name);
        let info = BlobInfo {
            name: name.as_ptr(),
            size,
        };
        if !callback(&info, context) {
            break;
        }
    }
    S_OK
}

extern "system" fn read_blobs(
    _: This,
    container: *const Container,
    blob_names: *const *const c_char,
    count: *mut u32,
    size: usize,
    out: *mut u8,
) -> HRESULT {
    let Some(c) = get(container) else {
        return E_INVALIDARG;
    };
    // SAFETY: the title passes its count.
    let wanted = unsafe { count.as_ref() }.copied().unwrap_or(0);
    let blobs = match read(c, names(blob_names, wanted)) {
        Ok(blobs) => blobs,
        Err(hr) => return hr,
    };
    let bytes = match layout(&blobs, out as usize) {
        Ok(bytes) => bytes,
        Err(hr) => return hr,
    };
    if out.is_null() || size < bytes.len() {
        return BUFFER_TOO_SMALL;
    }
    // SAFETY: the buffer holds `size` bytes, checked above.
    unsafe { out.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) };
    crate::saved_place::read(&c.name, &blobs);
    put(count, blobs.len() as u32)
}

/// Read at once; the result holds the layout with pointers relative to the
/// title's buffer, fixed up when the title takes it.
extern "system" fn read_async(
    _: This,
    container: *const Container,
    blob_names: *const *const c_char,
    count: u32,
    block: *mut AsyncBlock,
) -> HRESULT {
    let result = match get(container) {
        Some(c) => read(c, names(blob_names, count))
            .inspect(|blobs| crate::saved_place::read(&c.name, blobs))
            .and_then(|blobs| layout(&blobs, 0)),
        None => Err(E_INVALIDARG),
    };
    xasync::finished_with(block, (&raw const READ).cast(), result)
}
extern "system" fn read_result(
    _: This,
    block: *mut AsyncBlock,
    size: usize,
    out: *mut u8,
    count: *mut u32,
) -> HRESULT {
    let mut used = 0;
    let hr = xasync::XAsyncGetResult(block, (&raw const READ).cast(), size, out.cast(), &mut used);
    // The documented error for a small buffer; the result stays for a
    // retry with a larger one.
    if hr == xasync::E_NOT_SUFFICIENT_BUFFER {
        return BUFFER_TOO_SMALL;
    }
    if hr < 0 {
        return hr;
    }
    // The first name follows the blob array, so its offset gives the count.
    let blobs = if used == 0 {
        0
    } else {
        // SAFETY: the result holds at least one blob entry.
        unsafe { out.cast::<usize>().read_unaligned() / BLOB }
    };
    for i in 0..blobs {
        for field in [0, 16] {
            // SAFETY: within the blob array just written.
            unsafe {
                let p = out.add(i * BLOB + field).cast::<usize>();
                p.write_unaligned(p.read_unaligned() + out as usize);
            }
        }
    }
    put(count, blobs as u32)
}

extern "system" fn create_update(
    _: This,
    container: *const Container,
    display: *const c_char,
    out: *mut *mut Update,
) -> HRESULT {
    let Some(c) = get(container) else {
        return E_INVALIDARG;
    };
    put(
        out,
        give(Update {
            name: c.name.clone(),
            dir: c.dir.clone(),
            display: text(display),
            changes: Vec::new(),
        }),
    )
}
extern "system" fn close_update(_: This, update: *mut Update) {
    take(update);
}

extern "system" fn write_blob(
    _: This,
    update: *mut Update,
    name: *const c_char,
    data: *const u8,
    size: usize,
) -> HRESULT {
    // SAFETY: a handle we gave out; the title does not use it concurrently.
    let (Some(update), Some(name)) = (unsafe { update.as_mut() }, text(name)) else {
        return E_INVALIDARG;
    };
    if name.is_empty() || (data.is_null() && size > 0) {
        return E_INVALIDARG;
    }
    if size > MAX_UPDATE {
        return UPDATE_TOO_BIG;
    }
    let data = if size == 0 {
        Vec::new()
    } else {
        // SAFETY: the title passes `size` bytes.
        unsafe { std::slice::from_raw_parts(data, size) }.to_vec()
    };
    update.changes.push((name, Some(data)));
    S_OK
}

extern "system" fn delete_blob(_: This, update: *mut Update, name: *const c_char) -> HRESULT {
    // SAFETY: as in `write_blob`.
    match (unsafe { update.as_mut() }, text(name)) {
        (Some(update), Some(name)) if !name.is_empty() => {
            update.changes.push((name, None));
            S_OK
        }
        _ => E_INVALIDARG,
    }
}

/// Whether an update or a deletion is written beside the title's thread
/// (`XIAOHU_SAVE_ASYNC=0`: on it, before the call returns).
fn on_a_thread_of_its_own() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_SAVE_ASYNC", "VICTORY_SAVE_ASYNC").unwrap_or(true)
    })
}

/// The result of a call that ends without data.
fn no_bytes(hr: HRESULT) -> Result<Vec<u8>, HRESULT> {
    if hr < 0 { Err(hr) } else { Ok(Vec::new()) }
}

/// The call stays pending until the save is on the drive or has failed. The
/// title may close the update, its container and the provider meanwhile.
extern "system" fn submit_async(_: This, update: *const Update, block: *mut AsyncBlock) -> HRESULT {
    let identity = (&raw const SUBMIT).cast();
    let Some(update) = get(update) else {
        return xasync::finished(block, identity, E_INVALIDARG);
    };
    let Some(commit) = Commit::asked() else { return NO_ACCESS };
    let place = crate::saved_place::taken(&update.name);
    if !on_a_thread_of_its_own() {
        return xasync::finished(block, identity, update.submit_with(commit, place));
    }
    let update = update.clone();
    xasync::pending_surely(block, identity, move || no_bytes(update.submit_with(commit, place)))
}
extern "system" fn submit_result(_: This, block: *mut AsyncBlock) -> HRESULT {
    let none = std::ptr::null_mut();
    xasync::XAsyncGetResult(block, (&raw const SUBMIT).cast(), 0, none, none.cast())
}

static VTABLE: Methods<30> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),         // 0x18 initialize (blocking)
    initialize_async as *const (),     // 0x20
    initialize_result as *const (),    // 0x28
    close_provider as *const (),       // 0x30
    missing::<7> as *const (),         // 0x38 remaining quota (blocking)
    quota_async as *const (),          // 0x40
    quota_result as *const (),         // 0x48
    missing::<10> as *const (),        // 0x50 delete (blocking)
    delete_async as *const (),         // 0x58
    delete_result as *const (),        // 0x60
    container_info as *const (),       // 0x68
    enumerate_containers as *const (), // 0x70
    missing::<15> as *const (),        // 0x78 by name prefix
    create_container as *const (),     // 0x80
    close_container as *const (),      // 0x88
    missing::<18> as *const (),        // 0x90 all blob info
    enumerate_blobs as *const (),      // 0x98 by name prefix
    read_blobs as *const (),           // 0xa0
    read_async as *const (),           // 0xa8
    read_result as *const (),          // 0xb0
    create_update as *const (),        // 0xb8
    close_update as *const (),         // 0xc0
    write_blob as *const (),           // 0xc8
    delete_blob as *const (),          // 0xd0
    missing::<27> as *const (),        // 0xd8 submit (blocking)
    submit_async as *const (),         // 0xe0
    submit_result as *const (),        // 0xe8
]);

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_save_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "xiaohu-xgamesave-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Windows names no free space for a plain path of 260 characters or more: it
    /// counted as a full drive, and every save in such a folder failed.
    #[cfg(windows)]
    #[test]
    fn a_save_in_a_folder_with_a_long_path_is_made() {
        let top = temp_save_dir("long");
        let mut root = top.clone();
        while root.as_os_str().len() < 280 {
            root.push("long".repeat(10));
        }
        std::fs::create_dir_all(&root).unwrap();
        let update = Update {
            name: "slot0".into(),
            dir: container_dir(&root, "slot0"),
            display: None,
            changes: vec![("save".into(), Some(b"deep".to_vec()))],
        };
        assert_eq!(update.submit(), S_OK);
        assert_eq!(update.submit(), S_OK);
        assert!(remaining(&root) > 0);
        assert_eq!(std::fs::read(update.dir.join("v2").join("0")).unwrap(), b"deep");
        std::fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn corrupt_newest_manifest_falls_back_to_valid_older_version() {
        let io = SaveIo::default();
        let root = temp_save_dir("recover");
        let dir = container_dir(&root, "slot0");
        std::fs::create_dir_all(&dir).unwrap();

        // Commit v0 (oldest), v1 (valid fallback), and v2 (newest).
        commit(&io, &dir, 0, "slot0", "Slot 0", &[("save", Source::Data(b"v0"))]).unwrap();
        commit(&io, &dir, 1, "slot0", "Slot 0", &[("save", Source::Data(b"v1-good"))]).unwrap();
        commit(&io, &dir, 2, "slot0", "Slot 0", &[("save", Source::Data(b"v2-partial"))]).unwrap();
        // Corrupt v2/manifest to simulate a crash/power-loss corruption.
        std::fs::write(dir.join("v2").join(MANIFEST), b"\xFF\xFF\xFF").unwrap();

        let recovered = current(&io, &dir)
            .expect("current must recover v1")
            .expect("v1 must exist");
        assert_eq!(recovered.number, 1);
        assert_eq!(recovered.highest, 2);
        assert_eq!(recovered.dir, dir.join("v1"));
        assert_eq!(std::fs::read(recovered.blob(0)).unwrap(), b"v1-good");
        // Strictly older v0 is cleaned up; valid v1 and unreadable v2 are kept.
        assert!(!dir.join("v0").exists());
        assert!(dir.join("v1").is_dir());
        assert!(dir.join("v2").is_dir());

        // Next update commits v3 (highest + 1) cleanly without colliding with v2.
        let update = Update {
            name: "slot0".into(),
            dir: dir.clone(),
            display: Some("Slot 0".into()),
            changes: vec![("save".into(), Some(b"v3-fresh".to_vec()))],
        };
        assert_eq!(update.submit(), S_OK);
        assert!(dir.join("v3").is_dir());

        let latest = current(&io, &dir).unwrap().unwrap();
        assert_eq!(latest.number, 3);
        assert_eq!(latest.highest, 3);
        assert_eq!(std::fs::read(latest.blob(0)).unwrap(), b"v3-fresh");
        assert!(!dir.join("v2").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn all_corrupt_manifests_leave_directories_untouched() {
        let io = SaveIo::default();
        let root = temp_save_dir("all-corrupt");
        let dir = container_dir(&root, "slot1");
        std::fs::create_dir_all(&dir).unwrap();

        commit(&io, &dir, 1, "slot1", "Slot 1", &[("save", Source::Data(b"v1"))]).unwrap();
        commit(&io, &dir, 2, "slot1", "Slot 1", &[("save", Source::Data(b"v2"))]).unwrap();
        std::fs::write(dir.join("v1").join(MANIFEST), b"bad").unwrap();
        std::fs::write(dir.join("v2").join(MANIFEST), b"bad").unwrap();

        assert!(current(&io, &dir).is_err());
        assert!(dir.join("v1").is_dir());
        assert!(dir.join("v2").is_dir());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_blob_file_rejected_and_falls_back_to_older_version() {
        let io = SaveIo::default();
        let root = temp_save_dir("missing-blob");
        let dir = container_dir(&root, "slot-blob");
        std::fs::create_dir_all(&dir).unwrap();

        commit(
            &io,
            &dir,
            1,
            "slot-blob",
            "Slot Blob",
            &[("a", Source::Data(b"v1-a")), ("b", Source::Data(b"v1-b"))],
        )
        .unwrap();
        commit(
            &io,
            &dir,
            2,
            "slot-blob",
            "Slot Blob",
            &[("a", Source::Data(b"v2-a")), ("b", Source::Data(b"v2-b"))],
        )
        .unwrap();
        // Delete blob `1` from v2: v2 must be rejected and v1 chosen instead.
        std::fs::remove_file(dir.join("v2").join("1")).unwrap();

        let recovered = current(&io, &dir)
            .expect("current must fall back to v1")
            .expect("v1 must exist");
        assert_eq!(recovered.number, 1);
        assert_eq!(recovered.highest, 2);
        assert_eq!(std::fs::read(recovered.blob(0)).unwrap(), b"v1-a");
        assert_eq!(std::fs::read(recovered.blob(1)).unwrap(), b"v1-b");

        // Replacing blob `0` in v1 with a directory (non-file) rejects v1 too.
        std::fs::remove_file(dir.join("v1").join("0")).unwrap();
        std::fs::create_dir(dir.join("v1").join("0")).unwrap();
        match current(&io, &dir) {
            Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::InvalidData),
            Ok(_) => panic!("expected InvalidData when every version has missing/non-file blobs"),
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn all_corrupt_slot_cleanly_overwritten_via_submit() {
        let io = SaveIo::default();
        let root = temp_save_dir("submit-recover");
        let dir = container_dir(&root, "slot-broken");
        std::fs::create_dir_all(&dir).unwrap();

        commit(&io, &dir, 1, "slot-broken", "Broken", &[("save", Source::Data(b"v1"))]).unwrap();
        commit(&io, &dir, 2, "slot-broken", "Broken", &[("save", Source::Data(b"v2"))]).unwrap();
        std::fs::write(dir.join("v1").join(MANIFEST), b"corrupt").unwrap();
        std::fs::remove_file(dir.join("v2").join(MANIFEST)).unwrap();

        match current(&io, &dir) {
            Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::InvalidData),
            Ok(_) => panic!("expected InvalidData for all-corrupt slot"),
        }

        let update = Update {
            name: "slot-broken".into(),
            dir: dir.clone(),
            display: Some("Recovered".into()),
            changes: vec![("save".into(), Some(b"v3-recovered".to_vec()))],
        };
        assert_eq!(update.submit(), S_OK);
        assert!(dir.join("v3").is_dir());

        let latest = current(&io, &dir).unwrap().unwrap();
        assert_eq!(latest.number, 3);
        assert_eq!(latest.highest, 3);
        assert_eq!(latest.display, "Recovered");
        assert_eq!(std::fs::read(latest.blob(0)).unwrap(), b"v3-recovered");
        assert!(!dir.join("v1").exists());
        assert!(!dir.join("v2").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    /// The title may delete a slot none of whose versions can be read. Its files
    /// are not removed, by the deletion or by any later scan.
    #[test]
    fn a_corrupt_slot_can_be_deleted_and_its_files_stay() {
        let io = SaveIo::default();
        let root = temp_save_dir("delete-corrupt");
        let (dir, other) = (container_dir(&root, "slot"), container_dir(&root, "other"));
        commit(&io, &other, 1, "other", "", &[("save", Source::Data(b"mine"))]).unwrap();
        let aside = |n: u32| PathBuf::from(format!("{}.damaged-{n}", dir.display()));
        for n in [1, 2] {
            let data = format!("data {n}");
            commit(&io, &dir, 1, "slot", "", &[("save", Source::Data(data.as_bytes()))]).unwrap();
            std::fs::write(dir.join("v1").join(MANIFEST), b"torn").unwrap();
            assert_eq!(delete(&root, "slot"), S_OK);
            assert!(!dir.exists());
            assert_eq!(delete(&root, "slot"), S_OK, "there is none any more");
        }
        let names: Vec<_> = containers(&io, &root, None).unwrap().into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["other"]);
        // A new save under the name has nothing to do with them.
        let update = Update {
            name: "slot".into(),
            dir: dir.clone(),
            display: None,
            changes: vec![("save".into(), Some(b"new".to_vec()))],
        };
        assert_eq!(update.submit(), S_OK);
        assert_eq!(delete(&root, "slot"), S_OK);
        for n in [1, 2] {
            assert_eq!(std::fs::read(aside(n).join("v1/0")).unwrap(), format!("data {n}").as_bytes());
        }
        assert_eq!(std::fs::read(other.join("v1/0")).unwrap(), b"mine");
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Another program holds a file of the slot for longer than a question of
    /// the title's waits.
    #[cfg(windows)]
    #[test]
    fn a_deletion_waits_for_a_held_file_as_long_as_a_save_does() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let root = temp_save_dir("delete-held");
        let dir = container_dir(&root, "slot");
        commit(&SaveIo::default(), &dir, 1, "slot", "", &[("save", Source::Data(b"x"))]).unwrap();
        let manifest = dir.join("v1").join(MANIFEST);
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(manifest).unwrap();
        let scanner = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            drop(held);
        });
        assert_eq!(delete(&root, "slot"), S_OK);
        scanner.join().unwrap();
        assert!(!dir.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn non_canonical_leading_zero_version_names_ignored() {
        let io = SaveIo::default();
        assert_eq!(version_number("v0"), Some(0));
        assert_eq!(version_number("v1"), Some(1));
        assert_eq!(version_number("v10"), Some(10));
        assert_eq!(version_number("v00"), None);
        assert_eq!(version_number("v09"), None);
        assert_eq!(version_number("v+1"), None);
        assert_eq!(version_number("v"), None);
        assert_eq!(version_number("V1"), None);

        let root = temp_save_dir("leading-zero");
        let dir = container_dir(&root, "slot-lz");
        std::fs::create_dir_all(&dir).unwrap();

        commit(&io, &dir, 1, "slot-lz", "Slot LZ", &[("save", Source::Data(b"v1-good"))]).unwrap();
        // Plant a non-canonical `v09` folder with a valid manifest and blob.
        let rogue = dir.join("v09");
        std::fs::create_dir_all(&rogue).unwrap();
        std::fs::write(rogue.join("0"), b"v09-rogue").unwrap();
        std::fs::write(rogue.join(MANIFEST), manifest("slot-lz", "Rogue", &["save"])).unwrap();

        let latest = current(&io, &dir).unwrap().unwrap();
        assert_eq!(latest.number, 1);
        assert_eq!(latest.highest, 1);
        assert_eq!(std::fs::read(latest.blob(0)).unwrap(), b"v1-good");
        assert!(rogue.is_dir());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn provider_and_quota_only_tidy_verified_deletions() {
        let saves = temp_save_dir("gone");
        let root = Provider::open(&saves, None).unwrap().root;
        let gone = gone_path(&container_dir(&root, "Slot.bak"));
        let backup = root.join("backup.gone");
        let other = root.join("Slot~0000000000000000.gone");
        for dir in [&backup, &other] {
            std::fs::create_dir(dir).unwrap();
            std::fs::write(dir.join("keep"), b"mine").unwrap();
        }
        for open in [true, false] {
            std::fs::create_dir(&gone).unwrap();
            if open {
                Provider::open(&saves, None).unwrap();
            } else {
                remaining(&root);
            }
            assert!(!gone.exists());
            for dir in [&backup, &other] {
                assert_eq!(std::fs::read(dir.join("keep")).unwrap(), b"mine");
            }
        }
        std::fs::remove_dir_all(saves).unwrap();
    }

    #[test]
    fn gone_path_preserves_dots_in_container_path() {
        let dotted = PathBuf::from("saves").join("slot.bak~0123456789abcdef");
        assert_eq!(
            gone_path(&dotted),
            PathBuf::from("saves").join("slot.bak~0123456789abcdef.gone")
        );
        let multi = PathBuf::from("saves").join("a.b.c");
        assert_eq!(gone_path(&multi), PathBuf::from("saves").join("a.b.c.gone"));
    }

    #[test]
    fn mismatched_folder_name_does_not_prune_older_versions() {
        let io = SaveIo::default();
        let root = temp_save_dir("mismatch-folder");
        let dir = root.join("unexpected-folder");
        std::fs::create_dir_all(&dir).unwrap();

        commit(&io, &dir, 1, "slot0", "Slot 0", &[("save", Source::Data(b"v1"))]).unwrap();
        commit(&io, &dir, 2, "slot0", "Slot 0", &[("save", Source::Data(b"v2"))]).unwrap();

        assert!(current(&io, &dir).is_err());
        // Must not prune `v1` when `dir`'s folder name does not match `container_dir("", "slot0")`.
        assert!(dir.join("v1").is_dir());
        assert!(dir.join("v2").is_dir());

        let _ = std::fs::remove_dir_all(&root);
    }
}

/// A process killed in the middle of a save leaves the old container or
/// the new one, whole. The test runs the save in a child process (this test
/// binary, `crash_child`) that stops for good at the n-th step ([`step`]),
/// for every n until the save finishes, and reads what is left.
#[cfg(test)]
mod crash_tests {
    use std::io::BufRead as _;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    static STEPS: AtomicU32 = AtomicU32::new(0);

    /// In a child process of the crash test, stops for good at the step
    /// `XGAMESAVE_TEST_STOP` names and says so.
    pub(super) fn crash_point() {
        let Ok(stop) = std::env::var("XGAMESAVE_TEST_STOP") else {
            return;
        };
        if stop.parse() == Ok(STEPS.fetch_add(1, Ordering::SeqCst) + 1) {
            println!("STOPPED");
            let _ = std::io::stdout().flush();
            loop {
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
        }
    }

    /// A folder of its own under the temp folder.
    pub(super) fn scratch(name: &str) -> PathBuf {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("xiaohu-save-{name}-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn update(root: &Path, display: &str, changes: &[(&str, Option<&str>)]) -> HRESULT {
        Update {
            name: "Slot".into(),
            dir: container_dir(root, "Slot"),
            display: Some(display.into()),
            changes: changes
                .iter()
                .map(|(n, d)| (n.to_string(), d.map(|d| d.as_bytes().to_vec())))
                .collect(),
        }
        .submit()
    }

    /// The container `Slot`: display name and blobs.
    fn state(root: &Path) -> Option<(String, Vec<(String, String)>)> {
        let c = Provider { root: root.into(), common: None }.container("Slot");
        let display = current_named(&SaveIo::default(), &c.dir, "Slot").unwrap()?.display;
        let blobs = read(&c, None).unwrap();
        let text = |(n, d): (String, Vec<u8>)| (n, String::from_utf8(d).unwrap());
        Some((display, blobs.into_iter().map(text).collect()))
    }

    fn old_state() -> Option<(String, Vec<(String, String)>)> {
        Some(("one".into(), vec![
            ("a".into(), "old a".into()), ("b".into(), "old b".into()), ("d".into(), "kept".into()),
        ]))
    }

    /// The same operations as the title asks for them, on a thread of their own:
    /// waits until the call ends and says so.
    fn as_the_title(root: &Path, op: &str) -> HRESULT {
        let provider = Provider { root: root.into(), common: None };
        let mut block = async_tests::block();
        let hr = if op == "delete-async" {
            delete_async(std::ptr::null(), &provider, c"Slot".as_ptr(), &mut *block)
        } else {
            let update = Update {
                name: "Slot".into(),
                dir: container_dir(root, "Slot"),
                display: Some("two".into()),
                changes: vec![
                    ("a".into(), Some(b"new a".to_vec())),
                    ("b".into(), None),
                    ("c".into(), Some(b"new c".to_vec())),
                ],
            };
            submit_async(std::ptr::null(), &update, &mut *block)
        };
        assert_eq!(hr, S_OK);
        let hr = xasync::XAsyncGetStatus(&mut *block, true);
        println!("TOLD");
        hr
    }

    /// Run by the crash test in a child process; does nothing otherwise.
    #[test]
    fn crash_child() {
        let (Ok(root), Ok(op)) = (std::env::var("XGAMESAVE_TEST_CHILD"), std::env::var("XGAMESAVE_TEST_OP")) else {
            return;
        };
        let root = PathBuf::from(root);
        let hr = if op.ends_with("-async") {
            as_the_title(&root, &op)
        } else if op == "update" {
            update(&root, "two", &[("a", Some("new a")), ("b", None), ("c", Some("new c"))])
        } else {
            delete(&root, "Slot")
        };
        assert_eq!(hr, S_OK);
        println!("FINISHED");
    }

    /// Kills a process in the middle of an update (and of a deletion) at
    /// every step: what is left is the whole old container or the whole
    /// new one, and the title was not told of an end before that.
    #[test]
    fn a_kill_at_any_step_leaves_old_or_new() {
        let new = Some(("two".into(), vec![
            ("a".into(), "new a".into()), ("c".into(), "new c".into()), ("d".into(), "kept".into()),
        ]));
        let ops = [
            ("update", new.clone()),
            ("delete", None),
            ("update-async", new),
            ("delete-async", None),
        ];
        for (op, after) in ops {
            let mut seen = (0, 0);
            for stop in 1.. {
                assert!(stop < 100, "{op}: never finished");
                let root = scratch("crash");
                let initial = [("a", Some("old a")), ("b", Some("old b")), ("d", Some("kept"))];
                assert_eq!(update(&root, "one", &initial), S_OK);
                let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "modules::xgamesave::crash_tests::crash_child", "--nocapture"])
                    .args(["--test-threads=1"])
                    .env("XGAMESAVE_TEST_CHILD", &root)
                    .env("XGAMESAVE_TEST_OP", op)
                    .env("XGAMESAVE_TEST_STOP", stop.to_string())
                    .stdout(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                let out = std::io::BufReader::new(child.stdout.take().unwrap());
                let (mut finished, mut told) = (false, false);
                for line in out.lines() {
                    let line = line.unwrap();
                    told |= line.contains("TOLD");
                    if line.contains("STOPPED") {
                        break;
                    }
                    finished |= line.contains("FINISHED");
                }
                assert!(finished || !told, "{op}: told of its end at step {stop}");
                let _ = child.kill();
                child.wait().unwrap();
                let left = state(&root);
                let _ = std::fs::remove_dir_all(&root);
                if left == old_state() {
                    seen.0 += 1;
                } else {
                    assert_eq!(left, after, "{op}, killed at step {stop}");
                    seen.1 += 1;
                }
                if finished {
                    break;
                }
            }
            assert!(seen.0 > 0 && seen.1 > 1, "{op}: {seen:?}");
        }
    }

    /// A kept blob that cannot be hard-linked (NTFS allows 1024 links to a
    /// file) is copied into the new version with its exact bytes.
    #[cfg(windows)]
    #[test]
    fn a_kept_blob_past_the_link_limit_is_copied() {
        a_kept_blob_without_a_link(false);
    }

    /// The same for one marked read-only, as a save copied from such a medium is:
    /// its copy was marked too, could not be flushed, and no save was made any more.
    #[cfg(windows)]
    #[test]
    fn a_read_only_blob_that_cannot_be_linked_does_not_stop_saves() {
        a_kept_blob_without_a_link(true);
    }

    #[cfg(windows)]
    fn a_kept_blob_without_a_link(read_only: bool) {
        let root = scratch("links-root");
        let links = scratch("links");
        assert_eq!(update(&root, "one", &[("a", Some("old a")), ("b", Some("old b"))]), S_OK);
        const NTFS: &str = "the temp folder must be on NTFS, which allows 1024 links to a file";
        let old_b = container_dir(&root, "Slot").join("v1").join("1");
        for i in 0..1023 {
            std::fs::hard_link(&old_b, links.join(i.to_string())).expect(NTFS);
        }
        // Under Wine the temp folder is on a Linux file system, which allows far
        // more links to a file. The blob never runs out of links there, so the
        // copy cannot be reached.
        let Err(full) = std::fs::hard_link(&old_b, links.join("full")) else {
            let _ = std::fs::remove_dir_all(&root);
            let _ = std::fs::remove_dir_all(&links);
            eprintln!("skipped: the temp folder allows more than 1024 links to a file");
            return;
        };
        assert_eq!(full.kind(), std::io::ErrorKind::TooManyLinks, "{NTFS}");
        let mut permissions = std::fs::metadata(&old_b).unwrap().permissions();
        permissions.set_readonly(read_only);
        std::fs::set_permissions(&old_b, permissions).unwrap();

        assert_eq!(update(&root, "two", &[("a", Some("new a"))]), S_OK);
        // And the one after it, which has the copy to keep.
        assert_eq!(update(&root, "two", &[("a", Some("new a"))]), S_OK);

        let new = ("two".into(), vec![("a".into(), "new a".into()), ("b".into(), "old b".into())]);
        let left = state(&root);
        let old_gone = !old_b.exists();
        let kept = std::fs::read(links.join("0")).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&links);
        assert_eq!(left, Some(new));
        assert!(old_gone);
        assert_eq!(kept, b"old b");
    }
}

/// Updates and deletions as the title asks for them: written beside its thread
/// ([`submit_async`], [`delete_async`]), while a test holds the drive.
#[cfg(test)]
mod async_tests {
    use std::ptr::null;
    use std::sync::mpsc;

    use super::*;

    #[derive(Clone, Copy, PartialEq)]
    enum Drive {
        Stands,
        Blocked,
        Full,
    }

    static DRIVES: Mutex<Vec<(PathBuf, Drive)>> = Mutex::new(Vec::new());
    static CHANGED: Condvar = Condvar::new();

    /// Every file of a new version comes here once it is made and before it has its data.
    pub(super) fn drive(file: &Path) -> std::io::Result<()> {
        let mut drives = DRIVES.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match drives.iter_mut().find(|(root, _)| file.starts_with(root)) {
                None => return Ok(()),
                Some((_, Drive::Full)) => return Err(std::io::ErrorKind::StorageFull.into()),
                Some((_, Drive::Blocked)) => {}
                Some((_, state)) => {
                    *state = Drive::Blocked;
                    CHANGED.notify_all();
                }
            }
            let (guard, late) = CHANGED
                .wait_timeout(drives, Duration::from_secs(60))
                .unwrap_or_else(|e| e.into_inner());
            if late.timed_out() {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            drives = guard;
        }
    }

    /// The drive under `root` stands or is full until this is dropped.
    struct Holds(PathBuf);

    impl Holds {
        fn new(root: &Path, how: Drive) -> Self {
            DRIVES.lock().unwrap_or_else(|e| e.into_inner()).push((root.into(), how));
            Self(root.into())
        }

        fn wait_for_writer(&self) {
            let drives = DRIVES.lock().unwrap_or_else(|e| e.into_inner());
            let (_drives, timeout) = CHANGED
                .wait_timeout_while(drives, LONG, |drives| {
                    !drives.iter().any(|(dir, state)| dir == &self.0 && *state == Drive::Blocked)
                })
                .unwrap_or_else(|e| e.into_inner());
            assert!(!timeout.timed_out(), "the inline writer did not reach this drive");
        }
    }

    impl Drop for Holds {
        fn drop(&mut self) {
            DRIVES.lock().unwrap_or_else(|e| e.into_inner()).retain(|(root, _)| *root != self.0);
            CHANGED.notify_all();
        }
    }

    pub(super) fn block() -> Box<AsyncBlock> {
        Box::new(AsyncBlock {
            queue: null(),
            context: std::ptr::null_mut(),
            callback: None,
            internal: [0; 4],
        })
    }

    fn status(block: &mut AsyncBlock) -> HRESULT {
        xasync::XAsyncGetStatus(block, false)
    }

    fn end(block: &mut AsyncBlock) -> HRESULT {
        xasync::XAsyncGetStatus(block, true)
    }

    /// Submits `data` as blob `blob` of `Slot` and closes the update at once.
    fn submit(root: &Path, blob: &str, data: &[u8], block: *mut AsyncBlock) -> HRESULT {
        let update = Box::new(Update {
            name: "Slot".into(),
            dir: container_dir(root, "Slot"),
            display: None,
            changes: vec![(blob.into(), Some(data.to_vec()))],
        });
        let hr = submit_async(null(), &*update, block);
        close_update(null(), Box::into_raw(update));
        hr
    }

    fn slot(root: &Path) -> Result<Vec<(String, Vec<u8>)>, HRESULT> {
        read(&Provider { root: root.into(), common: None }.container("Slot"), None)
    }

    fn one(blob: &str, data: &[u8]) -> Result<Vec<(String, Vec<u8>)>, HRESULT> {
        Ok(vec![(blob.into(), data.to_vec())])
    }

    /// Runs `question` on another thread. While the drive stands it must not be answered.
    fn asked<T: Send + 'static>(question: impl FnOnce() -> T + Send + 'static) -> mpsc::Receiver<T> {
        let (answer, answered) = mpsc::channel();
        let (begun, begins) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = begun.send(());
            let _ = answer.send(question());
        });
        begins.recv().unwrap();
        assert!(answered.recv_timeout(Duration::from_millis(100)).is_err());
        answered
    }

    const LONG: Duration = Duration::from_secs(60);

    #[test]
    fn submit_returns_while_the_drive_stands_and_ends_only_with_the_save_on_it() {
        let root = crash_tests::scratch("async-submit");
        let mut block = block();
        let held = Holds::new(&root, Drive::Stands);
        // On this thread the save would stand here until the drive's time is up, and fail.
        assert_eq!(submit(&root, "a", b"one", &mut *block), S_OK);
        assert_eq!(status(&mut block), xasync::E_PENDING);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(status(&mut block), xasync::E_PENDING);
        assert_eq!(submit_result(null(), &mut *block), xasync::E_PENDING);
        assert!(!container_dir(&root, "Slot").join("v1").exists());
        drop(held);
        assert_eq!(end(&mut block), S_OK);
        assert!(container_dir(&root, "Slot").join("v1").join(MANIFEST).is_file());
        assert_eq!(submit_result(null(), &mut *block), S_OK);
        assert_eq!(slot(&root), one("a", b"one"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn two_saves_close_together_are_both_written_in_their_order() {
        let root = crash_tests::scratch("async-two");
        let (mut first, mut second) = (block(), block());
        let held = Holds::new(&root, Drive::Stands);
        assert_eq!(submit(&root, "a", b"one", &mut *first), S_OK);
        assert_eq!(submit(&root, "a", b"two", &mut *second), S_OK);
        drop(held);
        assert_eq!(end(&mut second), S_OK);
        assert_eq!(end(&mut first), S_OK);
        assert!(container_dir(&root, "Slot").join("v2").is_dir());
        assert_eq!(slot(&root), one("a", b"two"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_delete_after_a_save_deletes_it_and_a_save_after_a_delete_stays() {
        let root = crash_tests::scratch("async-delete");
        let provider = Provider { root: root.clone(), common: None };
        let delete = |block: &mut AsyncBlock| delete_async(null(), &provider, c"Slot".as_ptr(), block);
        let (mut saved, mut deleted) = (block(), block());
        let held = Holds::new(&root, Drive::Stands);
        assert_eq!(submit(&root, "a", b"one", &mut *saved), S_OK);
        assert_eq!(delete(&mut deleted), S_OK);
        assert_eq!(status(&mut deleted), xasync::E_PENDING);
        drop(held);
        assert_eq!((end(&mut saved), end(&mut deleted)), (S_OK, S_OK));
        assert_eq!(slot(&root), Err(BLOB_NOT_FOUND));

        let (mut saved, mut deleted, mut again) = (block(), block(), block());
        let held = Holds::new(&root, Drive::Stands);
        assert_eq!(submit(&root, "a", b"one", &mut *saved), S_OK);
        assert_eq!(delete(&mut deleted), S_OK);
        assert_eq!(submit(&root, "b", b"new", &mut *again), S_OK);
        drop(held);
        assert_eq!((end(&mut saved), end(&mut deleted), end(&mut again)), (S_OK, S_OK, S_OK));
        assert_eq!(slot(&root), one("b", b"new"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_read_and_the_quota_question_see_the_save_submitted_before_them() {
        let root = crash_tests::scratch("async-read");
        let mut block = block();
        let data = vec![7; 4096];
        let held = Holds::new(&root, Drive::Stands);
        assert_eq!(submit(&root, "a", &data, &mut *block), S_OK);
        let at = root.clone();
        let read = asked(move || slot(&at));
        let at = root.clone();
        let used = asked(move || {
            let _saves = saves_lock();
            used_bytes(&SaveIo::default(), &at, None).unwrap()
        });
        let at = root.clone();
        let left = asked(move || Provider { root: at, common: None }.remaining());
        drop(held);
        assert_eq!(read.recv_timeout(LONG).unwrap(), one("a", &data));
        assert_eq!(used.recv_timeout(LONG).unwrap(), 4096);
        assert!(left.recv_timeout(LONG).unwrap() <= QUOTA - 4096);
        assert_eq!(end(&mut block), S_OK);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_full_drive_is_told_and_leaves_the_save_before_it() {
        let root = crash_tests::scratch("async-full");
        let mut first = block();
        assert_eq!(submit(&root, "a", b"one", &mut *first), S_OK);
        assert_eq!(end(&mut first), S_OK);
        let held = Holds::new(&root, Drive::Full);
        let mut second = block();
        assert_eq!(submit(&root, "a", b"two", &mut *second), S_OK);
        assert_eq!(end(&mut second), OUT_OF_LOCAL_STORAGE);
        assert_eq!(submit_result(null(), &mut *second), OUT_OF_LOCAL_STORAGE);
        assert_eq!(slot(&root), one("a", b"one"));
        assert!(!container_dir(&root, "Slot").join("v2.new").exists());
        drop(held);
        let mut third = block();
        assert_eq!(submit(&root, "a", b"three", &mut *third), S_OK);
        assert_eq!(end(&mut third), S_OK);
        assert_eq!(slot(&root), one("a", b"three"));

        // The title's own limit comes back the same way.
        let update = Update {
            name: "Slot".into(),
            dir: container_dir(&root, "Slot"),
            display: None,
            changes: vec![("a".into(), Some(vec![0; MAX_UPDATE + 1]))],
        };
        let mut large = block();
        assert_eq!(submit_async(null(), &update, &mut *large), S_OK);
        assert_eq!(end(&mut large), UPDATE_TOO_BIG);
        assert_eq!(slot(&root), one("a", b"three"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_exit_waits_for_a_save_that_was_only_asked_for() {
        let root = crash_tests::scratch("async-exit");
        let mut block = block();
        let held = Holds::new(&root, Drive::Stands);
        assert_eq!(submit(&root, "a", b"one", &mut *block), S_OK);
        assert!(in_flight_saves() > 0);
        assert!(try_lock_saves_for_exit().is_err());
        assert!(!finish_in_flight_saves(Duration::from_millis(20)));
        let manifest = container_dir(&root, "Slot").join("v1").join(MANIFEST);
        let at = manifest.clone();
        let exit = asked(move || {
            wait_for_in_flight_saves();
            at.is_file()
        });
        drop(held);
        assert!(exit.recv_timeout(LONG).unwrap(), "the exit went on before the save was there");
        assert_eq!(end(&mut block), S_OK);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_cancel_does_not_end_a_save_that_is_being_written() {
        let root = crash_tests::scratch("async-cancel");
        let mut block = block();
        let held = Holds::new(&root, Drive::Stands);
        assert_eq!(submit(&root, "a", b"one", &mut *block), S_OK);
        xasync::XAsyncCancel(&mut *block);
        assert_eq!(status(&mut block), xasync::E_PENDING);
        drop(held);
        assert_eq!(end(&mut block), S_OK);
        assert_eq!(slot(&root), one("a", b"one"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn without_a_thread_or_a_call_the_save_is_written_on_the_spot() {
        let root = crash_tests::scratch("async-no-thread");
        let mut first = block();
        xasync::NO_THREAD.set(true);
        let hr = submit(&root, "a", b"one", &mut *first);
        xasync::NO_THREAD.set(false);
        assert_eq!((hr, status(&mut first)), (S_OK, S_OK));
        assert_eq!(slot(&root), one("a", b"one"));
        // A block the runtime refuses: the title is told so, and the save is made all the same.
        assert_eq!(submit(&root, "a", b"two", std::ptr::null_mut()), E_INVALIDARG);
        assert_eq!(slot(&root), one("a", b"two"));
        assert_eq!(submit_async(null(), null(), &mut *block()), S_OK);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn teardown_drains_the_last_save_then_accepts_no_more_updates_or_deletes() {
        // Sealing is permanent. Exercise both calling modes in isolated processes.
        const CHILD: &str = "XIAOHU_TEST_SAVE_TEARDOWN_CHILD";
        if std::env::var_os(CHILD).is_none() {
            for mode in ["1", "0"] {
                let out = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "modules::xgamesave::async_tests::teardown_drains_the_last_save_then_accepts_no_more_updates_or_deletes",
                        "--nocapture",
                    ])
                    .env(CHILD, "1")
                    .env("XIAOHU_SAVE_ASYNC", mode)
                    .output()
                    .unwrap();
                assert!(
                    out.status.success() && String::from_utf8_lossy(&out.stdout).contains("saved before teardown"),
                    "mode {mode}: {out:?}"
                );
            }
            return;
        }
        let root = crash_tests::scratch("save-teardown");
        let held = Holds::new(&root, Drive::Stands);
        let dir = root.clone();
        let writer = std::thread::spawn(move || {
            let mut b = block();
            assert_eq!(submit(&dir, "a", b"last", &mut *b), S_OK);
            assert_eq!(end(&mut b), S_OK);
        });
        held.wait_for_writer();
        let dir = root.clone();
        let exit = asked(move || {
            crate::modules::lifecycle::seal_saves_before_exit();
            container_dir(&dir, "Slot").join("v1").join(MANIFEST).is_file()
        });
        drop(held);
        assert!(exit.recv_timeout(LONG).unwrap());
        writer.join().unwrap();
        let provider = Provider { root: root.clone(), common: None };
        assert_eq!(submit(&root, "a", b"late", &mut *block()), NO_ACCESS);
        assert_eq!(delete_async(null(), &provider, c"Slot".as_ptr(), &mut *block()), NO_ACCESS);
        assert_eq!(slot(&root), one("a", b"last"));
        std::fs::remove_dir_all(root).unwrap();
        println!("saved before teardown");
    }

    #[test]
    fn the_exit_waits_for_an_inline_fallback_save_in_flight() {
        let root = crash_tests::scratch("inline-exit");
        let held = Holds::new(&root, Drive::Stands);
        let dir = root.clone();
        let inline = std::thread::spawn(move || {
            let mut b = block();
            xasync::NO_THREAD.set(true);
            let hr = submit(&dir, "a", b"inline", &mut *b);
            xasync::NO_THREAD.set(false);
            (hr, status(&mut b))
        });
        // An unrelated test can have a commit in flight before this thread starts.
        held.wait_for_writer();
        assert!(in_flight_saves() > 0);
        assert!(try_lock_saves_for_exit().is_err());
        assert!(!finish_in_flight_saves(Duration::from_millis(20)));
        let manifest = container_dir(&root, "Slot").join("v1").join(MANIFEST);
        let at = manifest.clone();
        let exit = asked(move || {
            wait_for_in_flight_saves();
            at.is_file()
        });
        drop(held);
        assert!(exit.recv_timeout(LONG).unwrap(), "the exit went on before the inline save finished");
        assert_eq!(inline.join().unwrap(), (S_OK, S_OK));
        assert_eq!(slot(&root), one("a", b"inline"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_place_given_up_does_not_stop_the_ones_after_it() {
        let order: &'static Order = Box::leak(Box::new(Order::new()));
        let (first, second, third) = (order.place(), order.place(), order.place());
        first.wait();
        drop(second);
        let waits = asked(move || third.wait());
        drop(first);
        waits.recv_timeout(LONG).unwrap();
        order.place().wait();
    }
}

#[cfg(test)]
mod read_tests {
    use std::io::Read;
    use std::ptr::{null, null_mut};

    use super::*;

    struct Counted<'a> {
        bytes: &'a [u8],
        consumed: usize,
    }

    impl Read for Counted<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.bytes.read(buf)?;
            self.consumed += n;
            Ok(n)
        }
    }

    #[test]
    fn exact_lengths_including_empty_succeed() {
        let dir = Path::new(".");
        assert_eq!(read_blob_from(&b""[..], 0, dir, "a"), Ok(vec![]));
        assert_eq!(read_blob_from(&b"abc"[..], 3, dir, "a"), Ok(b"abc".to_vec()));
    }

    #[test]
    fn truncated_blob_fails() {
        assert_eq!(read_blob_from(&b"ab"[..], 3, Path::new("."), "a"), Err(NO_ACCESS));
    }

    #[test]
    fn grown_blob_fails() {
        assert_eq!(read_blob_from(&b"a"[..], 0, Path::new("."), "a"), Err(NO_ACCESS));
        assert_eq!(read_blob_from(&b"abcd"[..], 3, Path::new("."), "a"), Err(NO_ACCESS));
    }

    #[test]
    fn growth_reads_only_one_extra_byte() {
        let mut reader = Counted { bytes: &[7; 3 + 4096], consumed: 0 };
        let result = read_blob_from(&mut reader, 3, Path::new("."), "a");
        assert_eq!(reader.consumed, 4);
        assert_eq!(result, Err(NO_ACCESS));
    }

    #[test]
    fn unreportable_size_fails_before_reading() {
        let mut reader = Counted { bytes: b"abc", consumed: 0 };
        let result = read_blob_from(&mut reader, u64::from(u32::MAX) + 1, Path::new("."), "a");
        assert_eq!(result, Err(NO_ACCESS));
        assert_eq!(reader.consumed, 0);
    }

    // Change the open file through a second handle at a deterministic point.
    // Both entry points perform the read on the calling thread.
    thread_local! {
        static RESIZE: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    }

    pub(super) fn resize_after_metadata(path: &Path) -> std::io::Result<()> {
        if let Some(len) = RESIZE.take() {
            std::fs::OpenOptions::new().write(true).open(path)?.set_len(len)?;
        }
        Ok(())
    }

    fn check_reads(case: &str, read: impl Fn(&Container, &mut u32, &mut [u8]) -> HRESULT) {
        let root = crash_tests::scratch(case);
        let c = Provider { root: root.clone(), common: None }.container("Slot");
        commit(&SaveIo::default(), &c.dir, 1, "Slot", "", &[("a", Source::Data(b"abc"))]).unwrap();
        let path = c.dir.join("v1/0");
        let mut count = 0;
        let mut out = [0; 64];
        assert_eq!(read(&c, &mut count, &mut out), S_OK);
        assert_eq!(count, 1);
        assert_eq!(&out[BLOB..BLOB + 5], b"a\0abc");

        for len in [2, 4] {
            std::fs::write(&path, b"abc").unwrap();
            RESIZE.set(Some(len));
            count = u32::MAX;
            out.fill(0xcc);
            let hr = read(&c, &mut count, &mut out);
            assert_eq!(std::fs::metadata(&path).unwrap().len(), len);
            assert_eq!(hr, NO_ACCESS, "file resized to {len} bytes");
            assert_eq!(count, u32::MAX);
            assert_eq!(out, [0xcc; 64]);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sync_read_rejects_resized_file() {
        check_reads("sync-read", |c, count, out| {
            read_blobs(null(), c, null(), count, out.len(), out.as_mut_ptr())
        });
    }

    #[test]
    fn async_result_rejects_resized_file() {
        check_reads("async-read", |c, count, out| {
            let mut block = AsyncBlock {
                queue: null(),
                context: null_mut(),
                callback: None,
                internal: [0; 4],
            };
            let name = c"a".as_ptr();
            assert_eq!(read_async(null(), c, &name, 1, &mut block), S_OK);
            read_result(null(), &mut block, out.len(), out.as_mut_ptr(), count)
        });
    }
}

/// A blob past `u32::MAX` has no honest size for the API's `u32` field:
/// it must be refused, not reported as a wrapped value. Before the fix the
/// inline `size as u32` reported 1 for 4 GiB plus 1 byte.
#[cfg(test)]
#[test]
fn oversized_blob_is_refused_not_wrapped() {
    assert_eq!(reportable_size(4_294_967_297), None);
    // The pre-fix `size as u32` reported this wrapped value.
    assert_eq!(4_294_967_297_u64 as u32, 1);
    assert_eq!(reportable_size(u32::MAX as u64), Some(u32::MAX));
    assert_eq!(reportable_size(16 * 1024 * 1024), Some(16 * 1024 * 1024));
}

/// The by-name read path (`read_blobs` and `read_async` both go through
/// `read_blob` then `layout`) refuses a blob past `u32::MAX` from its
/// metadata, before allocating. `set_len` extends the file without writing
/// any data, and the check fails before any byte is read. Before the fix the
/// file was read whole and `layout` wrote `len as u32`, which is 1 here.
#[cfg(test)]
#[test]
#[ignore = "sets a 4 GiB file length in the temp folder (that much free space is allocated); run with --ignored"]
fn oversized_blob_read_is_refused_before_allocating() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("xiaohu-bigblob-{}-{unique}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let big = dir.join("0");
    let f = std::fs::File::create(&big).unwrap();
    f.set_len(u64::from(u32::MAX) + 2).unwrap();
    drop(f);
    let small = dir.join("1");
    std::fs::write(&small, b"abc").unwrap();

    let refused = read_blob(&SaveIo::default(), &dir, &big, "big");
    let kept = read_blob(&SaveIo::default(), &dir, &small, "small");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(refused, Err(NO_ACCESS));
    assert_eq!(kept, Ok(b"abc".to_vec()));
}

/// `layout` writes the exact size for a blob that fits, and the checked
/// conversion it uses refuses what the old `as u32` cast wrapped.
#[cfg(test)]
#[test]
fn layout_writes_checked_size() {
    let out = layout(&[("a".to_string(), vec![7; 5])], 0).unwrap();
    assert_eq!(&out[8..12], &5u32.to_le_bytes());
    assert_eq!(reportable_size(u64::from(u32::MAX) + 2), None);
}

#[cfg(test)]
static IN_FLIGHT_TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
#[test]
fn a_final_wait_excludes_new_commits_and_a_failed_termination_reopens_admission() {
    let active = AtomicUsize::new(0);
    let closed = Mutex::new(false);
    let done = Condvar::new();
    let idle = || hold_idle_in(&active, &closed, &done, Duration::ZERO);
    assert!(begin_commit(&active, &closed));
    assert_eq!(idle().unwrap_err(), 1);
    active.store(0, Ordering::SeqCst);
    let held = idle().unwrap();
    assert!(closed.try_lock().is_err());
    drop(held);
    assert!(begin_commit(&active, &closed));
    active.store(0, Ordering::SeqCst);
    *idle().unwrap() = true;
    assert!(!begin_commit(&active, &closed));
    assert_eq!(active.load(Ordering::SeqCst), 0);
    assert!(*idle().unwrap());
}

#[cfg(test)]
#[test]
fn wait_for_in_flight_saves_blocks_until_commit_guard_drops() {
    let _serial = IN_FLIGHT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let guard = SaveCommitGuard::enter().unwrap();
    assert!(in_flight_saves() >= 1);
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let waiter = std::thread::spawn(move || {
        wait_for_in_flight_saves();
        let _ = done_tx.send(());
    });
    assert!(
        done_rx.recv_timeout(std::time::Duration::from_millis(60)).is_err(),
        "wait_for_in_flight_saves must not return while a save commit is active"
    );
    drop(guard);
    done_rx
        // Tests beside this one save for up to `LOCKED_WAIT_SUBMIT` each.
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("wait_for_in_flight_saves must unblock once the save commit finishes");
    let _ = waiter.join();
}

#[cfg(test)]
#[test]
fn exit_save_lock_rejects_in_flight_commits_and_holds_saves_mutex_when_idle() {
    let _serial = IN_FLIGHT_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Global wiring: active SaveCommitGuard always prevents exit lock acquisition.
    let commit = SaveCommitGuard::enter().unwrap();
    assert!(try_lock_saves_for_exit().is_err());
    drop(commit);

    // Isolated primitives verify exact mutex-held / released invariants without
    // racing concurrent xgamesave tests that use the global SAVES mutex.
    let state = std::sync::Arc::new((
        AtomicUsize::new(1),
        Mutex::new(false),
        Condvar::new(),
        Mutex::new(()),
    ));
    assert_eq!(try_lock_saves_for_exit_in(&state.0, &state.3).unwrap_err(), 1);
    assert!(
        state.3.try_lock().is_ok(),
        "saves mutex must not remain locked when try_lock_saves_for_exit returns Err"
    );

    let (locked_tx, locked_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let state_bg = state.clone();
    let waiter = std::thread::spawn(move || {
        let _exit_guard = lock_saves_for_exit_in(&state_bg.0, &state_bg.1, &state_bg.2, &state_bg.3);
        let _ = locked_tx.send(());
        let _ = release_rx.recv_timeout(std::time::Duration::from_secs(2));
    });
    assert!(
        locked_rx.recv_timeout(std::time::Duration::from_millis(60)).is_err(),
        "lock_saves_for_exit must wait while a save commit is active"
    );
    state.0.fetch_sub(1, Ordering::SeqCst);
    {
        let _g = state.1.lock().unwrap();
        state.2.notify_all();
    }
    locked_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("lock_saves_for_exit must succeed once commit finishes");
    // While the exit guard is held, saves mutex stays locked so no new commit can write.
    assert!(
        state.3.try_lock().is_err(),
        "saves mutex must stay locked while exit guard is held"
    );
    let _ = release_tx.send(());
    let _ = waiter.join();
    assert!(try_lock_saves_for_exit_in(&state.0, &state.3).is_ok());
}
