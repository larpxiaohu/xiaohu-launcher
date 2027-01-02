//! The end of the game (docs/PC_SYSTEM.md, "The end").
//!
//! The player closes the window, the game ends itself or begins anew, or something in it breaks. In each case what it wants kept has to be on
//! disk and what the gamepads do has to stop; then the process goes at once, with all of its threads as they are: nothing of theirs is
//! taken down, for they run until the last moment.
use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Condvar, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId, GetProcessId, TerminateProcess, WaitForSingleObject};

use super::imports::Ours;
use super::tasks::lock;
use super::{saves, text};

/// How long the engine may take to put itself aside.
const ASIDE: Duration = Duration::from_secs(1);
/// How long the saves may take where the game does not end in good order. (They wait for others: [`super::patience`].)
const SAVES: Duration = Duration::from_secs(10);
/// The same where it does. (A save that takes longer than this is on a drive that does not answer: nobody can write it, and the version before it is whole.)
const LONGEST: Duration = Duration::from_secs(60);
/// Whoever closes the game once more so long after the first time does not want to wait any longer.
const AGAIN: Duration = Duration::from_secs(15);
/// How long the rest may take: whatever hangs or breaks there must not keep the process.
const REST: Duration = Duration::from_secs(5);
/// When Windows ends the session or the console it gives a program 5 seconds: so long the save is waited for before the rest is done, and so long that may
/// take. Then the save has all the time Windows gives.
const SESSION: [Duration; 2] = [Duration::from_secs(3), Duration::from_millis(1200)];

pub(super) fn imports() -> Vec<Ours> {
    const NOTICES: [&str; 2] = ["api-ms-win-core-psm-appnotify-l1-1-0.dll", "api-ms-win-core-psm-appnotify-l1-1-1.dll"];
    const RUNTIME: &str = "api-ms-win-crt-runtime-l1-1-0.dll";
    const DEBUG: &str = "api-ms-win-core-debug-l1-1-0.dll";
    vec![
        (NOTICES[0], "RegisterAppStateChangeNotification", when_put_aside as *const () as usize),
        (NOTICES[0], "UnregisterAppStateChangeNotification", no_longer as *const () as usize),
        (NOTICES[1], "RegisterAppConstrainedChangeNotification", when_constrained as *const () as usize),
        (NOTICES[1], "UnregisterAppConstrainedChangeNotification", no_longer as *const () as usize),
        (RUNTIME, "exit", leave as *const () as usize),
        (RUNTIME, "abort", given_up as *const () as usize),
        (RUNTIME, "terminate", given_up as *const () as usize),
        ("api-ms-win-core-processthreads-l1-1-0.dll", "TerminateProcess", terminate as *const () as usize),
        ("api-ms-win-core-errorhandling-l1-1-0.dll", "SetUnhandledExceptionFilter", filter as *const () as usize),
        (DEBUG, "OutputDebugStringA", said as *const () as usize),
    ]
}

/// Where the engine writes to address nought on purpose, to end itself: when it has made no progress for half a minute ([`super::window`]). The first
/// is a routine that the thread with the clock calls before it would do so itself, at the other two. (It has always been the first.)
const STOOD_STILL: [usize; 3] = [0x23C_F683, 0x221_5C35, 0x221_5DA9];

/// Where the engine stops the game itself (int3), and why, as far as that is known. The launcher says the same if it was at the start.
const KNOWN_ENDS: [(usize, &str); 4] = [
    (0x247_3E88, "the picture needs more room at one time than there is; a lower DLSS mode or lower quality options need less"),
    (0x3_1F50, "a frame ran out of memory; try a lower resolution or lower graphics settings"),
    (0x1CE_6E13, "a game file is damaged or modified; restore the original game files and try again"),
    (0x4DA_6315, "a game file could not be unpacked and may be damaged; restore the original game files and try again"),
];

/// What the log says of an end at `at`: why, if that is known, and where.
fn ends_here(at: usize, base: usize) -> String {
    let place = at.wrapping_sub(base);
    match KNOWN_ENDS.iter().find(|stop| stop.0 == place) {
        Some((_, why)) => format!("the game ends here: {why} (it stops itself at +{place:x})"),
        None => format!("the game ends here: a crash at {}", xiaohu_native_loader::locate(at)),
    }
}

/// Ours has its say when the game ends without being asked.
pub(super) fn install() {
    #[cfg(xiaohu_native_profile_train)]
    super::training::begin();
    xiaohu_native_loader::at_once_in_a_crash(looks_beside);
    xiaohu_native_loader::before_a_crash_ends_it(crashed);
    xiaohu_native_core::broken::ends_by(broken);
    // SAFETY: a function of ours that is there for good.
    unsafe { SetConsoleCtrlHandler(Some(console_ends), 1) };
    watches_panics();
    if let Err(why) = std::thread::Builder::new().name("pc-end".into()).spawn(helps) {
        tracing::warn!("no thread waits for a crash: {why}");
    }
}

/// A panic that comes to the edge of a function the engine calls ends the process there, past every handler of crashes and the C library's own: its
/// message is the last of ours that runs.
fn watches_panics() {
    let says = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        says(panic);
        let what = panic.payload();
        if what.downcast_ref::<&str>().copied().or_else(|| what.downcast_ref::<String>().map(String::as_str)).is_some_and(is_the_last) {
            broken("something of ours failed in a call of the engine's (what it was stands above)");
        }
    }));
}

/// Whether a panic's message is that of one nobody can take.
fn is_the_last(message: &str) -> bool {
    message.starts_with("panic in a function that cannot unwind") || message.starts_with("panic in a destructor during cleanup")
}

/// Whether `place` ([`xiaohu_native_loader::locate`]) is in the card's driver or in Direct3D.
fn is_the_cards(place: &str) -> bool {
    const THEIRS: [&str; 8] = ["nvwgf2um", "nvgpucomp", "nvrtum", "amdx", "atidx", "igd12", "igc", "d3d12"];
    let place = place.to_ascii_lowercase();
    THEIRS.iter().any(|name| place.starts_with(name))
}

/// Where other threads were in the card's driver and in Direct3D as the game crashed there.
static BESIDE: Mutex<Option<String>> = Mutex::new(None);

/// What breaks inside the card's driver may be another thread's doing, which takes away what this one is about to use, and is somewhere else a moment
/// later. So that is looked at before the crash is written down. (By another thread, and not waited for long: whoever crashed may hold any lock.)
fn looks_beside(at: usize) {
    if is_the_cards(&xiaohu_native_loader::locate(at)) {
        // SAFETY: a plain query.
        let who = unsafe { GetCurrentThreadId() };
        within(Duration::from_millis(500), move || *lock(&BESIDE) = beside(who));
    }
}

/// The threads that are there now, but for `who`: a line for each.
fn beside(who: u32) -> Option<String> {
    const LINES: usize = 24;
    const PLACES: usize = 16;
    let threads: Vec<_> = xiaohu_native_loader::Thread::others().into_iter().filter(|thread| thread.id() != who).collect();
    // (All stacks first: to find the names of the places takes longer than anybody stays there.)
    let mut stacks = vec![Vec::new(); threads.len()];
    threads.iter().zip(&mut stacks).for_each(|(thread, stack)| thread.stack(stack));
    let line = |(thread, stack): (&xiaohu_native_loader::Thread, &Vec<u64>)| {
        let places: Vec<String> = stack.iter().take(PLACES).map(|&at| xiaohu_native_loader::locate(at as usize)).collect();
        told_of(&thread.name(), thread.id(), &places)
    };
    let lines: Vec<String> = threads.iter().zip(&stacks).filter_map(line).take(LINES).collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// A thread's line, if it is there: where it is, and who called, the innermost first.
fn told_of(name: &str, id: u32, places: &[String]) -> Option<String> {
    places.iter().any(|place| is_the_cards(place)).then(|| format!("  {name} ({id}): {}", places.join(" < ")))
}

/// The process is about to end, for the code at `at` crashed. What was handed in to be saved still goes to disk, and nothing goes on shaking.
fn crashed(at: usize) {
    // (Before all else, and the saves alone: what is said of the crash takes locks and time, and may crash itself. So may the rest that is to be done at the
    // end, which comes behind the log.)
    saves_are_written(&saves::LINE);
    // (The thread that ends the game only looks at the clock. What the others wait for is what one wants to know.)
    if STOOD_STILL.contains(&at.wrapping_sub(super::base())) {
        within(Duration::from_secs(4), stood_still);
    } else {
        within(Duration::from_secs(4), move || {
            tracing::error!("{}", ends_here(at, super::base()));
            // (A mod's own code, or an end the game itself gives a reason for: the title's compute beside its draws is not why, and stays as it was chosen.)
            if KNOWN_ENDS.iter().any(|stop| stop.0 == at.wrapping_sub(super::base())) || crate::mods::is_in_one(&xiaohu_native_loader::locate(at)) {
                crate::engine::threads_async::has_no_part_in_it();
            }
            // (Nor is what the player has just chosen, where the code is a mod's. A picture that needs too much room may well be.)
            if crate::mods::is_in_one(&xiaohu_native_loader::locate(at)) {
                crate::settings::tries::not_to_blame();
            }
            // (Whole, for a player may send this log alone, or an empty `crashes.log` with it.)
            if let Some(report) = xiaohu_native_loader::last_report() {
                if let Some(why) = &report.unwritten {
                    tracing::error!("crashes.log could not be written: {why}");
                }
                tracing::error!("what was reported of it:\n{}", report.text.trim_end());
            }
            if let Some(beside) = lock(&BESIDE).take() {
                tracing::error!("where other threads were in the card's driver and in Direct3D at that moment:\n{beside}");
            }
            match KNOWN_ENDS.iter().find(|stop| stop.0 == at.wrapping_sub(super::base())) {
                Some((_, why)) => crate::render::record_ends_here(why),
                None => crate::render::record_crash(&xiaohu_native_loader::locate(at)),
            }
        });
    }
    // (And what is said from here on is written at once.)
    within(Duration::from_secs(4), xiaohu_native_core::logging::write_at_once);
    within(REST, cleans_up);
    // (Unless another thread was at it for longer than one waits.)
    within(Duration::from_secs(4), xiaohu_native_core::logging::written);
}

/// Who waits for whom, and whether it is the card.
fn stood_still() {
    tracing::error!("the game has stood still for half a minute and ends itself; {}; this is where its threads are:", crate::render::how_far());
    crate::render::record_ends_here("the game stood still for half a minute");
    xiaohu_native_loader::dump_stacks();
}

/// Has another thread do it, and waits so long for that at the most: whoever crashed may hold what it needs. Whether it was done.
fn within(time: Duration, f: impl FnOnce() + Send + 'static) -> bool {
    let (done, ready) = mpsc::channel();
    let work = Work { f: Box::new(f), done };
    if WAITS.swap(false, AcqRel) {
        *lock(&DESK.0) = Some(work);
        DESK.1.notify_one();
    } else if std::thread::Builder::new().name("pc-end".into()).spawn(move || work.is_done(|| ())).is_err() {
        return false;
    }
    ready.recv_timeout(time).is_ok()
}

/// What somebody waits for in [`within`].
struct Work {
    f: Box<dyn FnOnce() + Send>,
    done: mpsc::Sender<()>,
}

impl Work {
    /// Does it, then `free`, and then says that it is done. (If it breaks nobody says so, and whoever waits hears that nobody will.)
    fn is_done(self, free: impl FnOnce()) {
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(self.f)).is_ok();
        free();
        if done {
            let _ = self.done.send(());
        }
    }
}

/// The thread that is there from the start on for this: a new one comes to nothing while somebody has the lock of Windows' loader, and that may be who
/// crashed. What it is given, and whether it waits for something. (While it is at one thing that takes too long, new ones have to do.)
static DESK: (Mutex<Option<Work>>, Condvar) = (Mutex::new(None), Condvar::new());
static WAITS: AtomicBool = AtomicBool::new(false);

fn helps() {
    WAITS.store(true, Release);
    loop {
        let mut desk = lock(&DESK.0);
        let work = loop {
            match desk.take() {
                Some(work) => break work,
                None => desk = DESK.1.wait(desk).unwrap_or_else(|e| e.into_inner()),
            }
        };
        drop(desk);
        // (Free before whoever waited goes on: the next thing may come at once.)
        work.is_done(|| WAITS.store(true, Release));
    }
}

/// What else is to stop at the end: gamepads that shake.
static STOPS: OnceLock<fn()> = OnceLock::new();
pub(super) fn stops(stop: fn()) {
    let _ = STOPS.set(stop);
}

// ---- The engine's side -------------------------------------------------------------------------------------------------------------------

/// The engine's routine for the console's notice that a game is put aside (1) or goes on (0), or that it has less of the machine from now on.
type Routine = extern "system" fn(aside: u8, context: usize);
type Routines = Mutex<Vec<(u64, Routine, usize)>>;
static ROUTINES: Routines = Mutex::new(Vec::new());
/// (A PC takes nothing away from a game that is not in front: these hear of it at the end alone, before the others, as on the console.)
static CONSTRAINED: Routines = Mutex::new(Vec::new());
static NUMBER: AtomicU64 = AtomicU64::new(1);

extern "system" fn when_put_aside(routine: Option<Routine>, context: usize, out: *mut u64) -> u32 {
    kept(&ROUTINES, routine, context, out)
}

extern "system" fn when_constrained(routine: Option<Routine>, context: usize, out: *mut u64) -> u32 {
    kept(&CONSTRAINED, routine, context, out)
}

fn kept(all: &Routines, routine: Option<Routine>, context: usize, out: *mut u64) -> u32 {
    const REFUSED: u32 = 87;
    let (Some(routine), false) = (routine, out.is_null()) else { return REFUSED };
    let number = NUMBER.fetch_add(1, Relaxed);
    lock(all).push((number, routine, context));
    // SAFETY: the engine's place for it.
    unsafe { out.write(number) };
    0
}

extern "system" fn no_longer(number: u64) {
    for all in [&CONSTRAINED, &ROUTINES] {
        lock(all).retain(|routine| routine.0 != number);
    }
}

/// The game is put aside. (One routine may take back another: each is looked up when it is its turn.)
fn puts_aside(constrained: &Routines, routines: &Routines) {
    for all in [constrained, routines] {
        let numbers: Vec<u64> = lock(all).iter().map(|routine| routine.0).collect();
        for number in numbers {
            let found = lock(all).iter().find(|routine| routine.0 == number).copied();
            if let Some((_, routine, context)) = found {
                routine(1, context);
            }
        }
    }
}

// ---- The end -----------------------------------------------------------------------------------------------------------------------------

/// Since when somebody ends the game in good order.
static ENDS: Mutex<Option<Instant>> = Mutex::new(None);
/// Fast lock-free indicator that the session is shutting down.
static IS_ENDING: AtomicBool = AtomicBool::new(false);

/// Whether the game/session is ending.
pub(crate) fn is_ending() -> bool {
    IS_ENDING.load(Acquire)
}

/// The first who ends the game does the rest as well: whether that is the one who asks.
fn begins_to_end() -> bool {
    IS_ENDING.store(true, Release);
    let mut ends = lock(&ENDS);
    let first = ends.is_none();
    ends.get_or_insert_with(Instant::now);
    first
}

/// Whether the player has waited long enough for a game that ends since then.
fn asked_again(since: Option<Instant>, now: Instant) -> bool {
    since.is_some_and(|since| now.saturating_duration_since(since) >= AGAIN)
}

/// Ends the game: it is told, its saves go to disk, and the process ends. Returns at once. A second wish changes nothing at first; after [`AGAIN`] it ends
/// the process, whatever is still being written.
pub fn end(why: &str) {
    let since = *lock(&ENDS);
    if asked_again(since, Instant::now()) {
        tracing::warn!("the game ends now: {why} once more, and a save is still being written; the version before it is whole");
        over(0);
    }
    end_then(why, || {});
}

/// Ends the game on the thread that calls this: it is told, its saves go to disk, and the process ends. For a thread of our own that is there already
/// when a new one might not start (a stuck library holding the loader's lock).
pub(crate) fn end_here(why: &str) {
    if !begins_to_end() {
        // (Another end is under way already; if a stuck library holds its thread, do not leave the process there for ever.)
        std::thread::sleep(ASIDE + LONGEST + REST);
        tracing::warn!("the game ends now: {why}, and the end before it did not finish in time");
        // (That one may not have come to the saves at all, and the game ran on: none may be cut in half.)
        gone(0);
    }
    // (In the words the launcher looks for: the message may have been behind the game, and then it says why.)
    tracing::error!("the game ends here: {why}");
    crate::render::record_ends(why);
    crate::render::streamline::ended_in_good_order();
    finish(|| {});
}

/// The same, and `then` right before the process is gone.
fn end_then(why: &str, then: impl FnOnce() + Send + 'static) {
    if !begins_to_end() {
        return;
    }
    tracing::info!("the game ends: {why}");
    crate::render::record_ends(why);
    crate::render::streamline::ended_in_good_order();
    // (Not on the thread that asks: the engine may wait for that one while it puts itself aside.)
    if std::thread::Builder::new().name("pc-end".into()).spawn(move || finish(then)).is_err() {
        gone(1);
    }
}

/// The engine puts itself aside, what it handed in is saved, and the process ends.
fn finish(then: impl FnOnce()) {
    let (done, ready) = mpsc::channel();
    let told = move || {
        puts_aside(&CONSTRAINED, &ROUTINES);
        let _ = done.send(());
    };
    if std::thread::Builder::new().name("pc-aside".into()).spawn(told).is_ok() && ready.recv_timeout(ASIDE).is_err() {
        tracing::info!("the engine did not put itself aside in time");
    }
    ends_once_saved(&saves::LINE, LONGEST, || _ = within(REST, cleans_up), || {
        then();
        over(0)
    });
}

/// The way to an end that loses no save: what the game handed in is written, then the rest is done; and what the game handed in meanwhile is written as
/// well. From then on nobody comes to the saves any more, and `end` ends the process. All of that takes `at_most` (and a second for the last look): behind
/// that is a drive that does not answer.
fn ends_once_saved(line: &saves::Line, at_most: Duration, cleans_up: impl FnOnce(), end: impl FnOnce()) {
    let began = Instant::now();
    // (Nobody is kept from saving during the rest.)
    line.settle(at_most);
    cleans_up();
    if !line.close(at_most.saturating_sub(began.elapsed()).max(Duration::from_secs(1))) {
        tracing::error!("saves: one is still being written after {} s: its drive does not answer. The game ends; the version before it is whole", began.elapsed().as_secs());
    }
    end();
}

/// Windows ends the session (it shuts down, restarts, the player signs out), and the process once its windows have answered. Everything is done before that
/// answer. (A program with a window hears of it only so.)
pub(super) fn session_ends() {
    tracing::info!("Windows ends the session");
    crate::render::record_ends_here("Windows ends the session");
    ends_soon(0);
}

/// Ctrl+C, or the console's window is closed. Windows has a thread of its own call this, and ends the process when it comes back.
unsafe extern "system" fn console_ends(_what: u32) -> i32 {
    const BY_THE_CONSOLE: u32 = 0xC000_013A;
    let _ = std::panic::catch_unwind(|| {
        crate::render::record_ends_here("the console ends it");
        ends_soon(BY_THE_CONSOLE)
    });
    0
}

/// Ends the process as soon as its saves are written, and does not come back before: Windows takes that for "all is done" and ends it at once. As long as
/// nobody answers, the save has all the time Windows gives (after some seconds it asks the player; Ctrl+C has no end).
fn ends_soon(code: u32) {
    let [_, rest] = SESSION;
    ends_soon_with(&saves::LINE, begins_to_end(), || _ = within(rest, cleans_up), || over(code));
}

fn ends_soon_with(line: &saves::Line, ours: bool, cleans_up: impl FnOnce(), end: impl FnOnce()) {
    let [save, rest] = SESSION;
    if ours {
        line.settle(save);
        cleans_up();
    }
    if !line.close(LONGEST) {
        tracing::error!("saves: one is still being written, and its drive does not answer. The game ends; the version before it is whole");
    }
    if !ours {
        // (Whoever ends the game already does the rest, and may be at it.)
        std::thread::sleep(rest);
    }
    end();
}

/// What else has to be done before the process is gone.
fn cleans_up() {
    super::access_keys::ends();
    // (What was won in the last seconds.)
    crate::achievements::settle(Duration::from_secs(1));
    #[cfg(xiaohu_native_profile_train)]
    super::training::write();
    if let Some(stop) = STOPS.get() {
        stop();
    }
    // (What the next start makes first. Written behind the threads that draw, and the process lets go of nothing.)
    crate::render::note_drawn_lately();
    crate::render::drawn_is_written(Duration::from_millis(1500), false);
    crate::render::flush_broken();
    crate::render::commit_driver_learnt(Duration::from_millis(2000));
    // (Last, for nobody misses it.)
    super::reads::ends(Duration::from_millis(1500));
    super::asked_archives::ends(Duration::from_millis(500));
    super::archives::ends(Duration::from_millis(500));
}

/// The process ends at once. (In good order the drivers in it would clean up first: that takes seconds, is of no use to anybody, and may fail.)
pub(crate) fn gone(code: u32) -> ! {
    // (A save the game has begun since the last look at them.)
    saves::LINE.close(SAVES);
    over(code)
}

/// The process ends, whatever is being written.
fn over(code: u32) -> ! {
    super::access_keys::ends();
    // (Whoever closes the game, its window or the console, signs out, or has a card that stopped: no pipeline is to blame for that.)
    if code != ABORTED {
        crate::render::nothing_in_hand();
    }
    crate::mods::ended(code);
    crate::safe_start::ended(code);
    crate::settings::tries::ended(code);
    crate::engine::threads_async::ended(code);
    // (The game may have drawn on while its saves were waited for.)
    crate::render::drawn_is_written(Duration::from_millis(800), true);
    crate::render::record_flush();
    xiaohu_native_core::logging::written();
    // SAFETY: this process; nothing runs on after it.
    unsafe { TerminateProcess(GetCurrentProcess(), code) };
    unreachable!("the process has ended")
}

/// The game ends itself.
extern "system" fn leave(code: i32) -> ! {
    tracing::info!("the game ends itself ({code}), asked at {}", from());
    crate::render::record_ends_itself(code as u32);
    begins_to_end();
    ends_once_saved(&saves::LINE, LONGEST, || _ = within(REST, cleans_up), || over(code as u32));
    gone(code as u32)
}

extern "system" fn terminate(process: HANDLE, code: u32) -> i32 {
    // SAFETY: plain questions about a handle of the game's.
    let own = unsafe { GetProcessId(process) } == std::process::id();
    if own {
        leave(code as i32);
    }
    // SAFETY: as the game wants it.
    unsafe { TerminateProcess(process, code) }
}

/// The code the C library ends a process with that gives up.
const ABORTED: u32 = 3;

/// The game or a library of it cannot go on.
extern "system" fn given_up() -> ! {
    crate::render::record_ends_here("the game or a library of it gave up");
    xiaohu_native_loader::log_crash(&format!("the game gave up, at {}", from()));
    ends_with(ABORTED)
}

/// Something of ours cannot go on, and without it the game cannot. (Never `std::process::abort`: that is the end at once, with a save half handed in.)
pub(crate) fn broken(why: &str) -> ! {
    tracing::error!("the game ends here: {why}");
    crate::render::record_ends_here("something of ours cannot go on; the log says what");
    xiaohu_native_loader::log_crash(&format!("xiaohu-native: the game cannot go on: {why}"));
    ends_with(ABORTED)
}

/// What is to be done before the C library ends the process.
pub(crate) fn before_an_abort() {
    within(Duration::from_secs(4), xiaohu_native_core::logging::write_at_once);
    seen_to(&saves::LINE, cleans_up);
    within(Duration::from_secs(4), xiaohu_native_core::logging::written);
}

/// What an end that is not in good order does first: the saves handed in are written, as long as that takes on a slow drive, and nobody comes to them any
/// more, whoever ends the process behind this; then the rest. (By other threads: this one may hold what they wait for.)
fn seen_to(line: &'static saves::Line, cleans_up: fn()) {
    saves_are_written(line);
    within(REST, cleans_up);
}

fn saves_are_written(line: &'static saves::Line) {
    let writes = move || {
        if !line.close(SAVES) {
            tracing::warn!("saves: not everything handed in is on disk yet, and the game ends");
        }
    };
    within(SAVES + Duration::from_secs(1), writes);
}

/// The last things, and the end. The first who comes here sees to it; whoever comes after waits for it.
fn ends_with(code: u32) -> ! {
    static SEEN_TO: AtomicBool = AtomicBool::new(false);
    if SEEN_TO.swap(true, AcqRel) {
        loop {
            std::thread::park();
        }
    }
    within(Duration::from_secs(4), xiaohu_native_core::logging::write_at_once);
    seen_to(&saves::LINE, cleans_up);
    gone(code)
}

/// The card stopped answering: what is known of that is written down, and the game ends.
pub(crate) fn lost(what: &str) -> ! {
    const REMOVED: u32 = 0x887A_0005;
    tracing::error!("{}: {what}", crate::session::LOST);
    xiaohu_native_loader::log_crash(&format!("xiaohu-native: host GPU failure: {what}"));
    ends_with(REMOVED)
}

/// Who called whoever calls this, in the log's words.
fn from() -> String {
    let mut up = [std::ptr::null_mut::<c_void>(); 4];
    // SAFETY: room for as many as asked for.
    let n = unsafe { windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(2, 4, up.as_mut_ptr(), std::ptr::null_mut()) };
    up[..usize::from(n)].iter().map(|&at| xiaohu_native_loader::locate(at as usize)).collect::<Vec<_>>().join(" < ")
}

/// The game's own reporter of crashes would send them somewhere: it is kept, and never called. (Ours writes them down.)
extern "system" fn filter(theirs: usize) -> usize {
    static THEIRS: AtomicUsize = AtomicUsize::new(0);
    THEIRS.swap(theirs, AcqRel)
}

/// What the game tells a debugger is kept for the report of a crash.
extern "system" fn said(line: *const c_char) {
    if let Some(line) = text(line) {
        xiaohu_native_loader::note_title_output(&line);
    }
}

// ---- Anew --------------------------------------------------------------------------------------------------------------------------------

/// For the new process: a handle of the one before it, which has to be gone first.
const AFTER: &str = "XIAOHU_NATIVE_AFTER";

/// The first name after this one's that no log has: `x.log`, `x-again2.log`, `x-again3.log`.
fn next_log(log: &std::path::Path) -> Option<std::path::PathBuf> {
    let stem = log.file_stem()?.to_str()?;
    let first = stem.rsplit_once("-again").filter(|(_, n)| n.parse::<u32>().is_ok()).map_or(stem, |(first, _)| first);
    (2..1000).map(|n| log.with_file_name(format!("{first}-again{n}.log"))).find(|next| !next.exists())
}

/// A name no log has yet, for a process that works for this one beside it: `x-pipelines.log`, `x-pipelines2.log`. (Every process begins its log anew:
/// with this one's name it would take away what this one has said by then.)
pub(crate) fn log_beside(what: &str) -> Option<std::path::PathBuf> {
    free_name(std::path::Path::new(&std::env::var_os("XIAOHU_NATIVE_LOG_FILE")?), what)
}

fn free_name(log: &std::path::Path, what: &str) -> Option<std::path::PathBuf> {
    let stem = log.file_stem()?.to_str()?;
    let name = |n: u32| if n == 1 { format!("{stem}-{what}.log") } else { format!("{stem}-{what}{n}.log") };
    (1..100).map(|n| log.with_file_name(name(n))).find(|free| !free.exists())
}

/// `new` begins once this process is gone: the two must not have the same files.
pub(crate) fn waits_for_us(new: &mut std::process::Command) {
    let mut this: HANDLE = std::ptr::null_mut();
    // SAFETY: a handle of this process that the new one inherits.
    let handed = unsafe {
        let own = GetCurrentProcess();
        DuplicateHandle(own, own, own, &mut this, 0, 1, DUPLICATE_SAME_ACCESS) != 0
    };
    // (Its log would be written over this one's, which may be the one that matters.)
    if let Some(log) = std::env::var_os("XIAOHU_NATIVE_LOG_FILE").and_then(|log| next_log(std::path::Path::new(&log))) {
        new.env("XIAOHU_NATIVE_LOG_FILE", log);
    }
    if handed {
        // (Xiaohu Native has another name for it, and would hand ours on to a process that has no such handle.)
        let own = std::env::current_exe().is_ok_and(|own| own == std::path::Path::new(new.get_program()));
        new.env_remove(AFTER).env(if own { AFTER } else { "XIAOHU_NATIVE_RESTARTED_FROM" }, (this as usize).to_string());
    }
}

/// The game ends and begins anew with other arguments. (The program is the one that runs, whatever the console's name for it.)
pub(super) fn anew(_program: &str, arguments: &str) {
    use std::os::windows::process::CommandExt;
    let arguments = arguments.to_owned();
    begin_anew("it begins anew", move |new| {
        new.raw_arg(&arguments);
    });
}

/// The player wants the game to begin again, as it was started, but with these variables and without those.
pub(crate) fn again(with: Vec<(&'static str, String)>, without: Vec<String>) {
    begin_anew("the player has it begin again", move |new| {
        new.args(std::env::args_os().skip(1));
        without.iter().for_each(|name| {
            new.env_remove(name);
        });
        new.envs(with);
    });
}

fn begin_anew(why: &str, with: impl FnOnce(&mut std::process::Command) + Send + 'static) {
    // (Now, while the window stands, and once more for the new one alone.)
    super::window::hands_on_the_front(None);
    end_then(why, move || {
        let begun = std::env::current_exe().and_then(|exe| {
            let mut new = std::process::Command::new(exe);
            // (What the menu's rows set is read from its file again; left there, it would count as the player's own.)
            crate::panels::set_by_rows().into_iter().for_each(|name| _ = new.env_remove(name));
            crate::safe_start::gives_back(&mut new);
            with(&mut new);
            waits_for_us(&mut new);
            new.spawn()
        });
        match begun {
            Ok(new) => super::window::hands_on_the_front(Some(new.id())),
            Err(e) => tracing::error!("the game could not begin anew: {e}"),
        }
    });
}

/// In a game begun anew: waits until the one before is gone, for the two must not have the same files.
pub fn after_the_one_before() {
    // (As long as the one before may wait for its saves, and a little more.)
    const AT_MOST: u32 = LONGEST.as_millis() as u32 + 15_000;
    let Some(before) = std::env::var(AFTER).ok().and_then(|handle| handle.parse::<usize>().ok()) else { return };
    // SAFETY: the process has one thread yet; the handle was inherited for this.
    unsafe {
        std::env::remove_var(AFTER);
        WaitForSingleObject(before as HANDLE, AT_MOST);
        CloseHandle(before as HANDLE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a thread that is in the card's driver or in Direct3D is told of.
    #[test]
    fn who_else_was_in_the_driver_is_told() {
        for place in ["nvwgf2umx.dll+0x460b97", "D3D12Core.dll+0x10", "amdxc64.dll+0x2", "igd12umd64.dll+0x3"] {
            assert!(is_the_cards(place), "{place}");
        }
        for place in ["xiaohu_native.dll+0x10", "ntdll.dll+0x20", "0x1234", ""] {
            assert!(!is_the_cards(place), "{place}");
        }
        let places = ["ntdll.dll+0x20", "nvwgf2umx.dll+0x4f5cec", "xiaohu_native.dll+0x10"].map(str::to_owned);
        let line = "  pc-pipelines (7): ntdll.dll+0x20 < nvwgf2umx.dll+0x4f5cec < xiaohu_native.dll+0x10";
        assert_eq!(told_of("pc-pipelines", 7, &places).as_deref(), Some(line));
        assert_eq!(told_of("pc-pipelines", 7, &places[..1]), None);
        // (To look at the threads of this program comes to an end, whatever they are at.)
        let _ = beside(0);
    }

    /// A made-up drive that takes its time: half of a save, a pause, the rest, and then its name.
    fn slow_save(folder: &std::path::Path, name: &str, pause: Duration) {
        let new = folder.join(format!("{name}.new"));
        std::fs::write(&new, "half").unwrap();
        std::thread::sleep(pause);
        std::fs::write(&new, "half and half").unwrap();
        std::fs::rename(&new, folder.join(name)).unwrap();
    }

    /// The window is closed while a save is being written, and the game hands in another one while it is taken down.
    #[test]
    fn no_save_is_lost_when_the_game_ends() {
        let folder = std::env::temp_dir().join(format!("xiaohu-native-ending-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let line: &'static saves::Line = Box::leak(Box::new(saves::Line::new()));
        let (over, too_late): (&'static AtomicBool, &'static AtomicBool) = (Box::leak(Box::default()), Box::leak(Box::default()));
        {
            let folder = &folder;
            let whole = move |name: &str| std::fs::read_to_string(folder.join(name)).is_ok_and(|text| text == "half and half");
            std::thread::scope(|s| {
                let save = move |name: &'static str| {
                    let ticket = line.ticket();
                    s.spawn(move || {
                        let _turn = ticket.come();
                        slow_save(folder, name, Duration::from_millis(400));
                    });
                };
                save("first");
                let cleans_up = move || {
                    assert!(whole("first"), "the first one was not waited for");
                    save("second");
                };
                let end = move || {
                    assert!(whole("first") && whole("second"), "the end came in the middle of a save");
                    // One that comes now has to wait, and the process would be gone. (Here it waits for good.)
                    std::thread::spawn(move || {
                        let _turn = line.ticket().come();
                        too_late.store(true, Release);
                    });
                    std::thread::sleep(Duration::from_millis(100));
                    over.store(true, Release);
                };
                ends_once_saved(line, Duration::from_secs(20), cleans_up, end);
            });
        }
        assert!(over.load(Acquire) && !too_late.load(Acquire));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Windows shuts down, or somebody presses Ctrl+C: as soon as this comes back the process is gone.
    #[test]
    fn windows_has_no_answer_while_a_save_is_written() {
        for ours in [true, false] {
            let line: &'static saves::Line = Box::leak(Box::new(saves::Line::new()));
            let written: &'static AtomicBool = Box::leak(Box::default());
            let ticket = line.ticket();
            std::thread::spawn(move || {
                let _turn = ticket.come();
                // (Longer than is waited for before the rest.)
                std::thread::sleep(SESSION[0] + Duration::from_millis(1500));
                written.store(true, Release);
            });
            let (cleaned, ended) = (AtomicBool::new(false), AtomicBool::new(false));
            let end = || {
                assert!(written.load(Acquire), "the answer came in the middle of a save");
                ended.store(true, Release);
            };
            ends_soon_with(line, ours, || cleaned.store(true, Release), end);
            assert!(ended.load(Acquire) && cleaned.load(Acquire) == ours);
        }
    }

    /// The drive with the saves was pulled out: the game ends all the same, after a while, or when the player closes it once more.
    #[test]
    fn a_drive_that_hangs_does_not_keep_the_game() {
        let line: &'static saves::Line = Box::leak(Box::new(saves::Line::new()));
        let _hangs = line.ticket().come();
        let ended = AtomicBool::new(false);
        let began = Instant::now();
        ends_once_saved(line, Duration::from_millis(50), || {}, || ended.store(true, Release));
        assert!(ended.load(Acquire) && began.elapsed() < Duration::from_secs(10));
        let now = Instant::now();
        assert!(!asked_again(None, now) && !asked_again(Some(now), now) && !asked_again(Some(now), now + AGAIN / 2));
        assert!(asked_again(Some(now), now + AGAIN));
        assert!(AGAIN < LONGEST);
    }

    /// After a crash or an abort others end the process: a save that is being written has its time, and none begins any more.
    #[test]
    fn a_crash_closes_the_saves_before_the_rest() {
        let line: &'static saves::Line = Box::leak(Box::new(saves::Line::new()));
        let (written, came): (&'static AtomicBool, &'static AtomicBool) = (Box::leak(Box::default()), Box::leak(Box::default()));
        let ticket = line.ticket();
        std::thread::spawn(move || {
            let _turn = ticket.come();
            // (The game hands in another one meanwhile: it does not get its turn any more.)
            std::thread::sleep(Duration::from_millis(200));
            std::thread::spawn(move || {
                let _turn = line.ticket().come();
                came.store(true, Release);
            });
            std::thread::sleep(Duration::from_millis(900));
            written.store(true, Release);
        });
        static CLEANED: AtomicBool = AtomicBool::new(false);
        seen_to(line, || CLEANED.store(true, Release));
        assert!(written.load(Acquire) && CLEANED.load(Acquire) && line.close(Duration::ZERO));
        std::thread::sleep(Duration::from_millis(100));
        assert!(!came.load(Acquire));
    }

    #[test]
    fn the_engine_hears_of_less_before_it_is_put_aside() {
        static SAID: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        static ALL: Routines = Mutex::new(Vec::new());
        extern "system" fn says(aside: u8, context: usize) {
            lock(&SAID).push(context + usize::from(aside));
        }
        extern "system" fn takes_back(_: u8, number: usize) {
            lock(&ALL).retain(|routine| routine.0 != number as u64);
        }
        let of = |number: u64, routine: Routine, context: usize| (number, routine, context);
        let constrained: Routines = Mutex::new(vec![of(1, says, 10), of(2, takes_back, 4)]);
        *lock(&ALL) = vec![of(3, says, 20), of(4, says, 30), of(5, says, 40)];
        puts_aside(&constrained, &ALL);
        assert_eq!(*lock(&SAID), [11, 21, 41]);
    }

    /// What breaks while the game is taken down does not keep the process, nor the saves.
    #[test]
    fn a_rest_that_breaks_or_hangs_ends_all_the_same() {
        assert!(!within(Duration::from_secs(20), || panic!("the test's own: the rest broke")));
        let line = saves::Line::new();
        let ended = AtomicBool::new(false);
        let hangs = || _ = within(Duration::from_millis(30), || std::thread::sleep(Duration::from_secs(1)));
        ends_once_saved(&line, Duration::from_secs(20), hangs, || ended.store(true, Release));
        assert!(ended.load(Acquire));
    }

    /// What crashed may never let go of a lock.
    #[test]
    fn the_end_waits_for_a_while_only() {
        let held = std::sync::Arc::new(Mutex::new(false));
        let mine = held.lock().unwrap();
        let theirs = held.clone();
        let began = std::time::Instant::now();
        assert!(!within(Duration::from_millis(60), move || *theirs.lock().unwrap() = true));
        assert!(began.elapsed() < Duration::from_secs(5) && !*mine);
        drop(mine);
        assert!(within(Duration::from_secs(20), || ()));
    }

    /// A crash has the address of the code that wrote, not of who called that.
    #[test]
    #[ignore = "needs the game's program (XIAOHU_NATIVE_TEST_PROGRAM)"]
    fn the_game_ends_itself_where_it_is_looked_for() {
        const WRITES_TO_NOUGHT: [u8; 7] = [0xC7, 0x04, 0x25, 0, 0, 0, 0];
        let file = std::fs::read(std::env::var("XIAOHU_NATIVE_TEST_PROGRAM").unwrap()).unwrap();
        let info = xiaohu_native_pe::ImageInfo::parse(&file).unwrap();
        for place in STOOD_STILL {
            let at = info.rva_to_file_offset(place as u32).unwrap() as usize;
            assert_eq!(file[at..at + 7], WRITES_TO_NOUGHT, "+{place:#x}");
        }
        for (place, why) in KNOWN_ENDS {
            assert_eq!(file[info.rva_to_file_offset(place as u32).unwrap() as usize], 0xCC, "+{place:#x}: {why}");
        }
    }

    #[test]
    fn an_end_says_where_and_why() {
        assert!(ends_here(0x1_4247_3E88, 0x1_4000_0000).ends_with("lower quality options need less (it stops itself at +2473e88)"));
        // Elsewhere, the library and the place in it.
        let ours = ends_here as *const () as usize;
        let said = ends_here(ours, 0x1_4000_0000);
        assert!(said.starts_with("the game ends here: a crash at ") && said.contains("+0x"), "{said}");
    }

    #[test]
    fn a_process_beside_this_one_has_a_log_of_its_own() {
        let folder = std::env::temp_dir().join(format!("xiaohu-native-log-beside-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let log = folder.join("play-native.log");
        let names: Vec<_> = (0..3)
            .map(|_| {
                let free = free_name(&log, "pipelines").unwrap();
                std::fs::write(&free, "said").unwrap();
                free.file_name().unwrap().to_str().unwrap().to_owned()
            })
            .collect();
        assert_eq!(names, ["play-native-pipelines.log", "play-native-pipelines2.log", "play-native-pipelines3.log"]);
        assert_eq!(free_name(std::path::Path::new(""), "pipelines"), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_engines_routines_are_kept_until_it_takes_them_back() {
        extern "system" fn routine(_: u8, _: usize) {}
        let mut number = 0;
        assert_eq!(when_put_aside(None, 0, &mut number), 87);
        assert_eq!(when_put_aside(Some(routine), 7, std::ptr::null_mut()), 87);
        assert_eq!(when_put_aside(Some(routine), 7, &mut number), 0);
        assert!(number != 0 && lock(&ROUTINES).iter().any(|r| r.0 == number && r.2 == 7));
        no_longer(number);
        assert!(!lock(&ROUTINES).iter().any(|r| r.0 == number));
        let mut other = 0;
        assert_eq!(when_constrained(Some(routine), 8, &mut other), 0);
        assert!(lock(&CONSTRAINED).iter().any(|r| r.0 == other && r.2 == 8));
        no_longer(other);
        assert!(!lock(&CONSTRAINED).iter().any(|r| r.0 == other));
        assert!(other > number);
    }

    #[test]
    fn the_games_reporter_is_kept_and_given_back() {
        assert_eq!(filter(5), 0);
        assert_eq!(filter(6), 5);
        assert_eq!(filter(0), 6);
    }

    #[test]
    fn who_asked_can_be_said() {
        assert!(!from().is_empty());
    }

    /// One thing after the other goes to the thread that is there, also behind one that broke; beside one that takes too long a new thread does it.
    #[test]
    fn what_a_crash_needs_done_is_done_by_the_thread_that_waits_for_it() {
        const LONG: Duration = Duration::from_secs(20);
        std::thread::Builder::new().name("pc-end-that-waits".into()).spawn(helps).unwrap();
        // (Other tests give it work, too, and this one asks again then.)
        let by = || {
            let (says, who) = mpsc::channel();
            assert!(within(LONG, move || says.send(std::thread::current().name().unwrap().to_owned()).unwrap()));
            who.recv().unwrap()
        };
        let by_it = || (0..10_000).any(|_| by() == "pc-end-that-waits" || { std::thread::sleep(Duration::from_millis(1)); false });
        assert!(by_it() && by_it());
        assert!(!within(LONG, || panic!("the test's own: a thing that breaks")));
        assert!(by_it());
        let (go_on, waits) = mpsc::channel::<()>();
        assert!(!within(Duration::from_millis(1), move || _ = waits.recv()));
        assert!(within(LONG, || ()));
        drop(go_on);
        assert!(by_it());
    }

    /// In a process of its own, which it ends.
    #[test]
    fn a_panic_nobody_can_take_ends_the_game_with_its_last_things_done() {
        const CHILD: &str = "XIAOHU_NATIVE_TEST_PANICS";
        extern "system" fn called_by_the_engine() {
            panic!("a test's failure");
        }
        if std::env::var_os(CHILD).is_none() {
            let name = std::thread::current().name().unwrap().to_owned();
            let ended = std::process::Command::new(std::env::current_exe().unwrap()).args([&name, "--exact", "--nocapture"]).env(CHILD, "1").output().unwrap();
            let said = String::from_utf8_lossy(&ended.stdout);
            assert!(said.contains("the first: goes on") && said.contains("the last things") && !said.contains("the second: goes on"), "{said}");
            assert_eq!(ended.status.code(), Some(3), "{said}");
            return;
        }
        watches_panics();
        stops(|| println!("the last things"));
        assert!(std::panic::catch_unwind::<_, ()>(|| panic!("one that is taken")).is_err());
        println!("the first: goes on");
        called_by_the_engine();
        println!("the second: goes on");
    }
}
