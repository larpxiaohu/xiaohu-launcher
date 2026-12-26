//! Presented frames written to PNG files, to see what reaches the screen:
//! with `XIAOHU_CAPTURE=<folder>`, every frame whose number is a power of
//! two (the frames the log reports) is saved as `frame-<n>.png`, at half
//! size (`XIAOHU_CAPTURE_FULL=1`: at full size). Diagnostics builds also log
//! operations for listed frames and dump targets, cells and bytes on demand
//! ([`key`], F7; or a file named `now` in the folder). `XIAOHU_DUMP_TARGETS=1`
//! extends dumps to all listed frames; `0` keeps just the pictures.

use std::path::PathBuf;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// The folder frames go to, if capturing.
pub(crate) fn folder() -> Option<&'static PathBuf> {
    static FOLDER: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    FOLDER
        .get_or_init(|| std::env::var_os("XIAOHU_CAPTURE").map(PathBuf::from))
        .as_ref()
}

/// Whether frames are captured (`XIAOHU_CAPTURE` names a folder): without
/// it the capture key has nothing to do, so input leaves the key alone.
pub fn on() -> bool {
    folder().is_some()
}

/// The frame asked for on demand ([`listed`]), `u64::MAX` for none.
static NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

/// Whether `frame` is one asked for on demand: the frame of [`NOW`] and,
/// with `XIAOHU_CAPTURE_FRAMES=<n>`, the `n - 1` after it. For an event
/// no key press can be timed to (the first frames after a screen closes):
/// the key is pressed ahead of it and the event falls inside the run of
/// frames.
fn on_demand(frame: u64) -> bool {
    static FRAMES: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let frames = *FRAMES.get_or_init(|| {
        parse_capture_frames(std::env::var("XIAOHU_CAPTURE_FRAMES").ok().as_deref())
    });
    let now = NOW.load(std::sync::atomic::Ordering::Relaxed);
    now != u64::MAX && frame >= now && frame - now < frames
}

/// `XIAOHU_CAPTURE_FRAMES` as the run of frames asked for on demand ([`on_demand`]),
/// 1 when unset, not a number or 0. Trimmed like the other env numbers:
/// `set XIAOHU_CAPTURE_FRAMES=8 ` in cmd keeps the space, and a padded number
/// must still be read.
fn parse_capture_frames(value: Option<&str>) -> u64 {
    value.and_then(|v| v.trim().parse::<u64>().ok()).filter(|&n| n != 0).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::parse_capture_frames;

    #[test]
    fn generated_pictures_have_names_of_their_own_and_room_for_a_burst() {
        use super::{async_in_flight_limit, generated_name};
        assert_eq!(generated_name(7156, 0), "frame-7156-g0");
        assert_eq!(generated_name(7156, 1), "frame-7156-g1");
        // A player's Photo Mode keeps what it had.
        assert_eq!(async_in_flight_limit(false, false), 4);
        assert_eq!(async_in_flight_limit(false, true), 4);
        // Eight frames in a row; with two generated pictures each.
        assert!(async_in_flight_limit(true, false) >= 8);
        assert!(async_in_flight_limit(true, true) >= 8 * 3);
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn target_dumps_follow_demand_only_when_unset() {
        use super::dump_requested;
        assert!(!dump_requested(None, false));
        assert!(dump_requested(None, true));
        assert!(!dump_requested(Some(false), false));
        assert!(!dump_requested(Some(false), true));
        assert!(dump_requested(Some(true), false));
        assert!(dump_requested(Some(true), true));
    }

    #[test]
    fn parse_capture_frames_reads_a_padded_number_and_defaults_to_1() {
        assert_eq!(parse_capture_frames(None), 1);
        assert_eq!(parse_capture_frames(Some("8")), 8);
        assert_eq!(parse_capture_frames(Some(" 8 ")), 8);
        assert_eq!(parse_capture_frames(Some("8 ")), 8);
        assert_eq!(parse_capture_frames(Some("0")), 1);
        assert_eq!(parse_capture_frames(Some("0 ")), 1);
        assert_eq!(parse_capture_frames(Some("soon")), 1);
        assert_eq!(parse_capture_frames(Some("-1")), 1);
    }
}

/// The capture key was pressed (`xiaohu_hle`'s input: F7, in builds with
/// diagnostics): capture the picture and, unless explicitly disabled,
/// its operations and every target it writes ([`dump_targets`]).
///
/// The capture is of two presents' stretches, dumped at the second
/// ([`recorded`]): the title records a frame's lists up to a whole present
/// ahead of the one that shows them (of the 142 lists a world frame sent
/// between two presents, 93 were recorded before the first), so one
/// stretch holds from a tenth of a frame's operations to nearly all. The
/// stretch in hand is not taken: part of it is over.
pub fn key() {
    if folder().is_none() {
        tracing::warn!("capture key: no capture folder (XIAOHU_CAPTURE; CAPTURE=1 at the launch); nothing captured");
        return;
    }
    let frame = crate::queue::presented() + 3;
    NOW.store(frame, std::sync::atomic::Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    if dump_setting() == Some(false) {
        tracing::debug!(frame, "capture key: picture only");
        return;
    }
    tracing::debug!(frame, "capture key: this frame is captured with its targets");
}

/// The capture that what is recorded now belongs to, `window` being the
/// frame the next present shows: that frame if it is captured
/// ([`listed`]), or the one after it when that one was asked for on demand
/// ([`key`]: its capture begins a present early).
#[cfg(feature = "diagnostics")]
fn recorded(window: u64) -> Option<u64> {
    if listed(window) {
        Some(window)
    } else {
        (NOW.load(std::sync::atomic::Ordering::Relaxed) == window + 1).then_some(window + 1)
    }
}

/// Event-driven watcher for the on-demand `now` trigger file inside
/// `XIAOHU_CAPTURE` (`XIAOHU_CAPTURE_NOW_WATCH`). Replaces per-present
/// `std::fs::remove_file(f.join("now"))` (`DeleteFileW` / `NtOpenFile`) with
/// a single relaxed/acquire atomic load on the hot path while keeping
/// identical detection semantics when a `now` file appears.
struct NowWatcher {
    found: std::sync::Arc<std::sync::atomic::AtomicBool>,
    active: bool,
    now_path: PathBuf,
    #[cfg_attr(not(test), allow(dead_code))]
    stop_event: usize,
}

impl NowWatcher {
    fn start(folder: &std::path::Path) -> Self {
        use std::os::windows::ffi::OsStrExt;
        use std::sync::atomic::{AtomicBool, Ordering};
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_NOTIFY_CHANGE_FILE_NAME, FindCloseChangeNotification, FindFirstChangeNotificationW,
            FindNextChangeNotification,
        };
        use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, WaitForMultipleObjects};

        let now_path = folder.join("now");
        let found = std::sync::Arc::new(AtomicBool::new(false));
        let wide: Vec<u16> = folder.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is null-terminated UTF-16.
        let change_handle = unsafe { FindFirstChangeNotificationW(wide.as_ptr(), 0, FILE_NOTIFY_CHANGE_FILE_NAME) };
        if change_handle.is_null() || change_handle == INVALID_HANDLE_VALUE {
            return Self { found, active: false, now_path, stop_event: 0 };
        }
        // SAFETY: manual-reset unnamed event for optional clean shutdown in tests.
        let stop_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if stop_event.is_null() {
            // SAFETY: valid change notification handle returned above.
            unsafe { FindCloseChangeNotification(change_handle) };
            return Self { found, active: false, now_path, stop_event: 0 };
        }
        // Check once synchronously AFTER arming `FindFirstChangeNotificationW` so
        // any `now` file present before startup is caught without a race window.
        if std::fs::remove_file(&now_path).is_ok() {
            found.store(true, Ordering::Release);
        }
        let bg_found = std::sync::Arc::clone(&found);
        let bg_path = now_path.clone();
        let ch = change_handle as usize;
        let ev = stop_event as usize;
        let spawned = std::thread::Builder::new()
            .name("xiaohu-capture-watch".into())
            .spawn(move || {
                let handles = [ch as windows_sys::Win32::Foundation::HANDLE, ev as windows_sys::Win32::Foundation::HANDLE];
                loop {
                    // SAFETY: both handles remain valid for the duration of this thread.
                    let r = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                    if r != WAIT_OBJECT_0 {
                        break;
                    }
                    // Re-arm BEFORE unlinking so any `now` file created during
                    // `remove_file` wakes the next wait without missing an event.
                    // SAFETY: valid change notification handle.
                    let rearmed = unsafe { FindNextChangeNotification(handles[0]) } != 0;
                    if std::fs::remove_file(&bg_path).is_ok() {
                        bg_found.store(true, Ordering::Release);
                    }
                    if !rearmed {
                        break;
                    }
                }
                // SAFETY: owned handles.
                unsafe {
                    FindCloseChangeNotification(handles[0]);
                    CloseHandle(handles[1]);
                }
            });
        if spawned.is_err() {
            // SAFETY: thread did not start; close both handles here.
            unsafe {
                FindCloseChangeNotification(change_handle);
                CloseHandle(stop_event);
            }
            return Self { found, active: false, now_path, stop_event: 0 };
        }
        Self { found, active: true, now_path, stop_event: ev }
    }

    #[inline]
    fn take(&self) -> bool {
        use std::sync::atomic::Ordering;
        if self.active {
            self.found.load(Ordering::Acquire) && self.found.swap(false, Ordering::AcqRel)
        } else {
            std::fs::remove_file(&self.now_path).is_ok()
        }
    }

    #[cfg(test)]
    fn stop(&self) {
        if self.stop_event != 0 {
            // SAFETY: valid event handle while watcher is alive.
            unsafe {
                windows_sys::Win32::System::Threading::SetEvent(
                    self.stop_event as windows_sys::Win32::Foundation::HANDLE,
                );
            }
        }
    }
}

/// Frames listed in `XIAOHU_CAPTURE_FRAMES` (comma-separated): saved
/// too, and their draws traced at debug level.
pub(crate) fn listed(n: u64) -> bool {
    static LIST: std::sync::OnceLock<Vec<u64>> = std::sync::OnceLock::new();
    let named = LIST
        .get_or_init(|| {
            let list = std::env::var("XIAOHU_CAPTURE_FRAMES").unwrap_or_default();
            list.split(',')
                .filter_map(|f| f.trim().parse().ok())
                .collect()
        })
        .contains(&n);
    // `XIAOHU_CAPTURE_WORLD`: also the 2nd and the 6th frame after the first
    // one that ran 500 draws or more (a title's first 3D frames: their
    // numbers depend on how long the menus were shown), and the 30th and
    // the 80th (the title opens with a cutscene made in the
    // engine: later shots of it, in case the first is dark by design).
    // A file named `now` in the capture folder: a frame is captured (and
    // the file removed), as at the capture key ([`key`]).
    static CHECKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
    use std::sync::atomic::Ordering::Relaxed;
    if CHECKED.swap(n, Relaxed) != n
        && let Some(f) = folder()
    {
        let triggered = if crate::perf_flags::capture_now_watch() {
            static WATCHER: std::sync::OnceLock<NowWatcher> = std::sync::OnceLock::new();
            WATCHER.get_or_init(|| NowWatcher::start(f)).take()
        } else {
            std::fs::remove_file(f.join("now")).is_ok()
        };
        if triggered {
            #[cfg(feature = "diagnostics")]
            crate::framerec::arm();
            NOW.store(n + 2, Relaxed);
        }
    }
    let on_demand = on_demand(n);
    let first = WORLD.load(std::sync::atomic::Ordering::Relaxed);
    let after = n.wrapping_sub(first);
    named || on_demand || first != u64::MAX && [2, 6, 30, 80].contains(&after)
}

/// With a capture folder, for the frames [`listed`]: `what` is added to
/// the frame's `frame-<n>-ops.txt`, one line per draw, dispatch, copy,
/// clear or drop in the order recorded (the title records on several threads, so
/// lines of different lists interleave; each names its list). The file
/// says which pass writes which target, to find the pass whose output
/// stays empty.
#[cfg(feature = "diagnostics")]
pub(crate) fn op(list: usize, what: impl FnOnce() -> String) {
    if crate::framerec::on() {
        let what = what();
        crate::framerec::title(list, &what);
        op_listed(list, || what);
        return;
    }
    op_listed(list, what);
}

/// [`op`]'s line in the frame's own file.
#[cfg(feature = "diagnostics")]
fn op_listed(list: usize, what: impl FnOnce() -> String) {
    use std::io::Write;
    if dump_setting() == Some(false) {
        return;
    }
    let window = crate::queue::presented() + 1;
    let Some(frame) = recorded(window) else {
        let frame = window;
        // Before the world: the last lines are kept, and written out when
        // it starts (`before-world-ops.txt`): what the title drew just
        // before (the title shows a title card there, whose text
        // did not show).
        if world_on() && WORLD.load(std::sync::atomic::Ordering::Relaxed) == u64::MAX {
            // At most 300 lines of a frame: the world's first frame alone
            // (thousands of operations, recorded before it is known to be
            // the world's) pushed everything before it out.
            static IN_FRAME: std::sync::Mutex<(u64, u32)> = std::sync::Mutex::new((0, 0));
            {
                let mut in_frame = IN_FRAME.lock().unwrap_or_else(|e| e.into_inner());
                if in_frame.0 != frame {
                    *in_frame = (frame, 0);
                }
                in_frame.1 += 1;
                if in_frame.1 > 300 {
                    return;
                }
            }
            let what = what();
            let mut ring = RING.lock().unwrap_or_else(|e| e.into_inner());
            if ring.len() >= RING_LINES {
                ring.pop_front();
            }
            ring.push_back(format!("frame {frame} list {list:#x} {what}"));
        }
        return;
    };
    let Some(folder) = folder() else {
        return;
    };
    // The newest frames' files, each with its count of lines. More than one
    // stays open: the title records on several threads, and one that took
    // its frame before a present adds its line after another has begun the
    // next frame's file. With one file, made anew whenever the frame
    // changed, that late line emptied the file of the frame before: of
    // frames captured in a row, every one but the first and the last kept
    // a dozen lines.
    static FILES: std::sync::Mutex<Vec<(u64, u64, std::fs::File)>> = std::sync::Mutex::new(Vec::new());
    const OPEN: usize = 3;
    let what = what();
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let at = match files.iter().position(|f| f.0 == frame) {
        Some(at) => at,
        // A frame older than every open one: its file is closed and is not made anew.
        None if files.iter().any(|f| f.0 > frame) => return,
        None => {
            let Ok(made) = std::fs::File::create(folder.join(format!("frame-{frame}-ops.txt"))) else {
                return;
            };
            if files.len() == OPEN {
                files.remove(0);
            }
            files.push((frame, 0, made));
            files.len() - 1
        }
    };
    let (_, n, f) = &mut files[at];
    *n += 1;
    let _ = writeln!(f, "{n} list {list:#x} {what}");
    LAST_OP.with(|l| l.set(*n));
}

#[cfg(feature = "diagnostics")]
thread_local! {
    /// The number of the last line this thread added with [`op`].
    static LAST_OP: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The number, in the frame's `frame-<n>-ops.txt`, of the last line this
/// thread added.
#[cfg(feature = "diagnostics")]
pub(crate) fn last_op() -> u64 {
    LAST_OP.with(std::cell::Cell::get)
}

/// Runs `f`, whose lines [`last_op`] does not name: the number stays the
/// line before them (a wait recorded for a draw already noted).
#[cfg(feature = "diagnostics")]
pub(crate) fn keep_last_op<R>(f: impl FnOnce() -> R) -> R {
    let last = last_op();
    let r = f();
    LAST_OP.with(|l| l.set(last));
    r
}

/// The last lines of [`op`] before the world.
#[cfg(feature = "diagnostics")]
static RING: std::sync::Mutex<std::collections::VecDeque<String>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
#[cfg(feature = "diagnostics")]
const RING_LINES: usize = 6000;

/// Whether `XIAOHU_CAPTURE_WORLD` is on.
fn world_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on("XIAOHU_CAPTURE_WORLD"))
}

/// The first frame that ran 500 draws or more (`XIAOHU_CAPTURE_WORLD`).
static WORLD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

/// At the present of `frame`: the draws run on the host so far.
pub(crate) fn frame_drew(frame: u64, drawn: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let before = LAST.swap(drawn, Relaxed);
    if world_on()
        && drawn.saturating_sub(before) >= 500
        && WORLD.compare_exchange(u64::MAX, frame, Relaxed, Relaxed).is_ok()
    {
        tracing::debug!(frame, "capture: the first frame of 500 draws or more; frames {} and {} are captured", frame + 2, frame + 6);
        #[cfg(feature = "diagnostics")]
        if dump_setting() != Some(false) && let Some(folder) = folder() {
            let lines: Vec<String> = std::mem::take(&mut *RING.lock().unwrap_or_else(|e| e.into_inner())).into();
            let _ = std::fs::write(folder.join("before-world-ops.txt"), lines.join("
"));
        }
    }
}

/// One-shot Photo Mode screenshot request with a lock-free idle fast path.
struct PendingScreenshot {
    pending: std::sync::atomic::AtomicBool,
    path: std::sync::Mutex<Option<PathBuf>>,
}

impl PendingScreenshot {
    const fn new() -> Self {
        Self {
            pending: std::sync::atomic::AtomicBool::new(false),
            path: std::sync::Mutex::new(None),
        }
    }

    fn request(&self, path: PathBuf) {
        let mut slot = self.path.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(path);
        self.pending
            .store(true, std::sync::atomic::Ordering::Release);
    }

    #[inline]
    fn take(&self) -> Option<PathBuf> {
        if !self.pending.load(std::sync::atomic::Ordering::Acquire) {
            return None;
        }
        let mut slot = self.path.lock().unwrap_or_else(|e| e.into_inner());
        let path = slot.take();
        self.pending
            .store(false, std::sync::atomic::Ordering::Release);
        path
    }
}

static PENDING_SCREENSHOT: PendingScreenshot = PendingScreenshot::new();

/// Schedules the next presented 8-bit SDR frame to be saved as a full-size PNG
/// at `path`, excluding our own overlay. Returns immediately so the caller
/// (which may be the presenting thread) never blocks.
pub fn request_screenshot(path: PathBuf) {
    PENDING_SCREENSHOT.request(path);
}

/// Whether a Photo Mode screenshot is asked for and not taken yet. Leaves it
/// where it is.
pub(crate) fn screenshot_pending() -> bool {
    PENDING_SCREENSHOT.pending.load(std::sync::atomic::Ordering::Acquire)
}

/// Consumes any queued Photo Mode screenshot path. Costs a single atomic load
/// when no screenshot is pending.
#[inline]
pub(crate) fn take_pending_screenshot() -> Option<PathBuf> {
    PENDING_SCREENSHOT.take()
}

/// Whether frame `n` is saved.
pub(crate) fn wanted(n: u64) -> bool {
    // Before the world, with `XIAOHU_CAPTURE_WORLD`: every 16th frame too
    // (small pictures of menus, loading screens and title cards).
    let before_world = world_on() && n.is_multiple_of(16) && WORLD.load(std::sync::atomic::Ordering::Relaxed) == u64::MAX;
    // In the world: every 8th frame's picture, a timeline of the opening
    // cutscene (its shots do not fall on the same frame numbers from run to
    // run, so single frames cannot be compared between runs).
    // `XIAOHU_CAPTURE_WORLD_EVERY=<n>`: every nth instead (a fault that
    // shows for a few frames).
    static EVERY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let every = *EVERY.get_or_init(|| {
        let n = std::env::var("XIAOHU_CAPTURE_WORLD_EVERY").ok().and_then(|v| v.trim().parse().ok());
        n.filter(|&n| n != 0).unwrap_or(8)
    });
    let first = WORLD.load(std::sync::atomic::Ordering::Relaxed);
    let in_world = world_on() && first != u64::MAX && n > first && (n - first).is_multiple_of(every);
    folder().is_some() && (n.is_power_of_two() || listed(n) || before_world || in_world)
}

/// Whether `XIAOHU_CAPTURE_OVERLAY` is on: read captured frames back from the
/// swap-chain back buffer after `crate::overlay::record` draws over it (at
/// full resolution), so screenshots include the settings menu or perf panel.
/// Off by default.
pub(crate) fn with_overlay() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on("XIAOHU_CAPTURE_OVERLAY"))
}

/// Saves 8-bit RGBA or BGRA rows (`pitch` bytes apart) as frame `n`.
pub(crate) fn save(n: u64, width: u32, height: u32, pitch: usize, bgra: bool, rows: &[u8]) {
    save_as(&format!("frame-{n}"), width, height, pitch, bgra, rows);
}

/// Maximum raw PNG scanline bytes (`(w * 3 + 1) * h`) allowed for a single
/// full-size capture before falling back to half size (~23.7 MiB at 4K).
const MAX_FULL_RAW_BYTES: usize = 32 * 1024 * 1024;
/// Maximum concurrent background PNG compression/write threads spawned by [`save_as`].
const MAX_IN_FLIGHT_CAPTURES: usize = 8;
/// Maximum combined raw scanline bytes held across in-flight capture writer threads.
const MAX_IN_FLIGHT_RAW_BYTES: usize = 64 * 1024 * 1024;

#[derive(Default)]
struct BudgetState {
    jobs: usize,
    raw_bytes: usize,
}

/// Bounds concurrent background PNG writers and their queued raw-scanline bytes
/// so burst captures cannot pile up unbounded threads and memory.
struct WriterBudget {
    max_jobs: usize,
    max_bytes: usize,
    state: std::sync::Mutex<BudgetState>,
}

impl WriterBudget {
    const fn new(max_jobs: usize, max_bytes: usize) -> Self {
        Self {
            max_jobs,
            max_bytes,
            state: std::sync::Mutex::new(BudgetState {
                jobs: 0,
                raw_bytes: 0,
            }),
        }
    }

    fn try_reserve(&self, raw_bytes: usize) -> Option<WriterPermit<'_>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let next_bytes = state.raw_bytes.checked_add(raw_bytes)?;
        if state.jobs >= self.max_jobs || next_bytes > self.max_bytes {
            return None;
        }
        state.jobs += 1;
        state.raw_bytes = next_bytes;
        Some(WriterPermit {
            budget: self,
            raw_bytes,
        })
    }

    #[cfg(test)]
    fn snapshot(&self) -> (usize, usize) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (state.jobs, state.raw_bytes)
    }
}

struct WriterPermit<'a> {
    budget: &'a WriterBudget,
    raw_bytes: usize,
}

impl Drop for WriterPermit<'_> {
    fn drop(&mut self) {
        let mut state = self.budget.state.lock().unwrap_or_else(|e| e.into_inner());
        state.jobs = state.jobs.saturating_sub(1);
        state.raw_bytes = state.raw_bytes.saturating_sub(self.raw_bytes);
    }
}

#[cfg(not(feature = "diagnostics"))]
static WRITER_BUDGET: WriterBudget =
    WriterBudget::new(MAX_IN_FLIGHT_CAPTURES, MAX_IN_FLIGHT_RAW_BYTES);
/// Diagnostics: eight listed frames in a row at full size, none left out.
#[cfg(feature = "diagnostics")]
static WRITER_BUDGET: WriterBudget =
    WriterBudget::new(2 * MAX_IN_FLIGHT_CAPTURES, 4 * MAX_IN_FLIGHT_RAW_BYTES);

/// Whether `XIAOHU_CAPTURE_FULL` (alias `VICTORY_CAPTURE_FULL`) is on:
/// pictures at full size. Half size keeps every other pixel of every other
/// row, so a fault on one row in two or one pixel wide (a sawtooth, a
/// checkerboard) does not show.
fn full_size() -> bool {
    crate::perf_flags::capture_full()
}

/// The size a `width` x `height` picture is saved at and the step between
/// the pixels and rows kept: every one at full size, every other at half.
/// Returns `None` when either dimension is zero so callers never clamp `0` to
/// `1` or underflow `width - 1` / `height - 1`.
fn saved_size(width: u32, height: u32, full: bool) -> Option<(u32, u32, usize)> {
    if width == 0 || height == 0 {
        return None;
    }
    Some(match full {
        true => (width, height, 1),
        false => ((width / 2).max(1), (height / 2).max(1), 2),
    })
}

/// Checked raw PNG scanline byte count `(width * 3 + 1) * height`, bounded to
/// `isize::MAX` so `Vec::with_capacity` cannot overflow.
fn raw_byte_len(width: u32, height: u32) -> Option<usize> {
    let row_bytes = usize::try_from(width)
        .ok()?
        .checked_mul(3)?
        .checked_add(1)?;
    let total = row_bytes.checked_mul(usize::try_from(height).ok()?)?;
    isize::try_from(total).ok()?;
    Some(total)
}

/// Returns `true` on the first call for `said` and `false` thereafter, so a
/// repeating capture warning logs once per process.
fn take_warn_once(said: &std::sync::atomic::AtomicBool) -> bool {
    !said.swap(true, std::sync::atomic::Ordering::Relaxed)
}

macro_rules! warn_once {
    ($($arg:tt)*) => {{
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if take_warn_once(&SAID) {
            tracing::warn!($($arg)*);
        }
    }};
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CapturePlan {
    width: u32,
    height: u32,
    step: usize,
    raw_bytes: usize,
    full: bool,
}

fn resolve_capture_plan(
    width: u32,
    height: u32,
    requested_full: bool,
    max_full_raw_bytes: usize,
    max_budget_bytes: usize,
) -> Option<CapturePlan> {
    let (w, h, step) = saved_size(width, height, requested_full)?;
    let (w, h, step, raw_bytes, effective_full) = match raw_byte_len(w, h) {
        Some(bytes) if !requested_full || bytes <= max_full_raw_bytes => {
            (w, h, step, bytes, requested_full)
        }
        over => {
            warn_once!(
                width,
                height,
                raw_bytes = over,
                max_full_raw_bytes,
                "capture: full-size picture exceeds byte cap; falling back to half size (said once)"
            );
            let (hw, hh, hstep) = saved_size(width, height, false)?;
            let hbytes = raw_byte_len(hw, hh)?;
            (hw, hh, hstep, hbytes, false)
        }
    };
    if raw_bytes > max_budget_bytes {
        warn_once!(
            width,
            height,
            saved_width = w,
            saved_height = h,
            raw_bytes,
            max_budget_bytes,
            "capture: picture exceeds in-flight byte budget; skipping capture (said once)"
        );
        return None;
    }
    Some(CapturePlan {
        width: w,
        height: h,
        step,
        raw_bytes,
        full: effective_full,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PixelEncoding {
    Rgba8,
    Bgra8,
    Rgb10A2Pq,
    Rgb10A2Sdr,
    Rgba16F,
}

impl PixelEncoding {
    // DXGI_FORMAT_R10G10B10A2_UNORM is also used for SDR; the format alone
    // does not say whether the swap chain is presenting PQ or G22.
    fn from_dxgi(format: DXGI_FORMAT, hdr10_active: bool) -> Option<Self> {
        match format {
            DXGI_FORMAT_R8G8B8A8_UNORM
            | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
            | DXGI_FORMAT_R8G8B8A8_TYPELESS => Some(Self::Rgba8),
            DXGI_FORMAT_B8G8R8A8_UNORM
            | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
            | DXGI_FORMAT_B8G8R8A8_TYPELESS => Some(Self::Bgra8),
            DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R10G10B10A2_TYPELESS if hdr10_active => {
                Some(Self::Rgb10A2Pq)
            }
            DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R10G10B10A2_TYPELESS => {
                Some(Self::Rgb10A2Sdr)
            }
            DXGI_FORMAT_R16G16B16A16_FLOAT => Some(Self::Rgba16F),
            _ => None,
        }
    }

    fn from_bgra(bgra: bool) -> Self {
        if bgra { Self::Bgra8 } else { Self::Rgba8 }
    }

    fn bpp(self) -> usize {
        match self {
            Self::Rgba8 | Self::Bgra8 | Self::Rgb10A2Pq | Self::Rgb10A2Sdr => 4,
            Self::Rgba16F => 8,
        }
    }
}

fn rows_cover_capture_pixels(
    width: u32,
    height: u32,
    pitch: usize,
    saved_w: u32,
    saved_h: u32,
    step: usize,
    pixel_read_bytes: usize,
    rows_len: usize,
) -> bool {
    rows_cover_capture_stride(width, height, pitch, saved_w, saved_h, step, 4, pixel_read_bytes, rows_len)
}

fn rows_cover_capture_stride(
    width: u32,
    height: u32,
    pitch: usize,
    saved_w: u32,
    saved_h: u32,
    step: usize,
    bpp: usize,
    pixel_read_bytes: usize,
    rows_len: usize,
) -> bool {
    if width == 0 || height == 0 || saved_w == 0 || saved_h == 0 || bpp == 0 {
        return false;
    }
    let max_y = step.saturating_mul(saved_h as usize - 1).min(height as usize - 1);
    let max_x = step.saturating_mul(saved_w as usize - 1).min(width as usize - 1);
    let Some(needed) = max_y
        .checked_mul(pitch)
        .and_then(|row_off| max_x.checked_mul(bpp)?.checked_add(pixel_read_bytes)?.checked_add(row_off))
    else {
        return false;
    };
    rows_len >= needed
}

fn rows_cover_capture_bpp(
    width: u32,
    height: u32,
    pitch: usize,
    saved_w: u32,
    saved_h: u32,
    step: usize,
    bpp: usize,
    rows_len: usize,
) -> bool {
    rows_cover_capture_stride(width, height, pitch, saved_w, saved_h, step, bpp, bpp, rows_len)
}

fn rows_cover_capture(
    width: u32,
    height: u32,
    pitch: usize,
    saved_w: u32,
    saved_h: u32,
    step: usize,
    rows_len: usize,
) -> bool {
    rows_cover_capture_pixels(width, height, pitch, saved_w, saved_h, step, 3, rows_len)
}

/// The PNG scanlines of a read-back picture `width`x`height` whose rows
/// start every `pitch` bytes in `rows` (4 bytes a pixel, BGRA or RGBA): a
/// filter byte 0 per row, then the RGB of every `step`th pixel of every
/// `step`th row ([`saved_size`]). Returns `None` on zero dimensions, size
/// overflow, or a truncated `rows` buffer.
fn png_rows(
    width: u32,
    height: u32,
    pitch: usize,
    bgra: bool,
    rows: &[u8],
    full: bool,
) -> Option<(u32, u32, Vec<u8>)> {
    png_rows_encoded(width, height, pitch, PixelEncoding::from_bgra(bgra), rows, full)
}

fn png_rows_encoded(
    width: u32,
    height: u32,
    pitch: usize,
    encoding: PixelEncoding,
    rows: &[u8],
    full: bool,
) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h, step) = saved_size(width, height, full)?;
    let raw_len = raw_byte_len(w, h)?;
    let bpp = encoding.bpp();
    let covered = match encoding {
        PixelEncoding::Rgba8 | PixelEncoding::Bgra8 => {
            rows_cover_capture(width, height, pitch, w, h, step, rows.len())
        }
        _ => rows_cover_capture_bpp(width, height, pitch, w, h, step, bpp, rows.len()),
    };
    if !covered {
        return None;
    }
    let mut raw = Vec::with_capacity(raw_len);
    for y in 0..h as usize {
        raw.push(0);
        let row = &rows[step.saturating_mul(y).min(height as usize - 1) * pitch..];
        for x in 0..w as usize {
            let off = step.saturating_mul(x).min(width as usize - 1) * bpp;
            match encoding {
                PixelEncoding::Rgba8 => raw.extend_from_slice(&row[off..off + 3]),
                PixelEncoding::Bgra8 => raw.extend([row[off + 2], row[off + 1], row[off]]),
                PixelEncoding::Rgb10A2Pq => {
                    let word = u32::from_le_bytes([row[off], row[off + 1], row[off + 2], row[off + 3]]);
                    raw.extend(hdr10_pq_to_srgb(word));
                }
                PixelEncoding::Rgb10A2Sdr => {
                    let word =
                        u32::from_le_bytes([row[off], row[off + 1], row[off + 2], row[off + 3]]);
                    raw.extend(rgb10a2_g22_to_srgb(word));
                }
                PixelEncoding::Rgba16F => {
                    let ch = |i: usize| {
                        let bits = u16::from_le_bytes([row[off + i * 2], row[off + i * 2 + 1]]);
                        f16_to_f32(bits)
                    };
                    raw.extend(linear_to_srgb([ch(0), ch(1), ch(2)]));
                }
            }
        }
    }
    Some((w, h, raw))
}

fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x1f);
    let mant = u32::from(bits & 0x03ff);
    let out = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e = 127 - 14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x03ff) << 13)
        }
    } else if exp == 0x1f {
        sign | 0x7f80_0000 | (mant << 13)
    } else {
        sign | ((exp + (127 - 15)) << 23) | (mant << 13)
    };
    f32::from_bits(out)
}

fn hdr10_pq_to_srgb(word: u32) -> [u8; 3] {
    const M1: f32 = 2610.0 / 16384.0;
    const M2: f32 = 2523.0 / 32.0;
    const C1: f32 = 3424.0 / 4096.0;
    const C2: f32 = 2413.0 / 128.0;
    const C3: f32 = 2392.0 / 128.0;
    const SDR_WHITE_NITS: f32 = 203.0;

    let pq_to_sdr = |code: u32| -> f32 {
        let pq = (code as f32 / 1023.0).clamp(0.0, 1.0);
        let p = pq.powf(1.0 / M2);
        let num = (p - C1).max(0.0);
        let den = (C2 - C3 * p).max(1e-6);
        (num / den).powf(1.0 / M1) * (10000.0 / SDR_WHITE_NITS)
    };
    let r20 = pq_to_sdr(word & 0x3ff);
    let g20 = pq_to_sdr((word >> 10) & 0x3ff);
    let b20 = pq_to_sdr((word >> 20) & 0x3ff);

    // BT.2020 -> Rec.709 linear matrix
    let r709 = 1.6605 * r20 - 0.5876 * g20 - 0.0728 * b20;
    let g709 = -0.1246 * r20 + 1.1329 * g20 - 0.0083 * b20;
    let b709 = -0.0182 * r20 - 0.1006 * g20 + 1.1187 * b20;
    linear_to_srgb([r709, g709, b709])
}

fn rgb10a2_g22_to_srgb(word: u32) -> [u8; 3] {
    let channel = |shift: u32| {
        let encoded = ((word >> shift) & 0x3ff) as f32 / 1023.0;
        let linear = encoded.powf(2.2);
        let srgb = if linear <= 0.0031308 {
            12.92 * linear
        } else {
            1.055 * linear.powf(1.0 / 2.4) - 0.055
        };
        (srgb * 255.0).round().clamp(0.0, 255.0) as u8
    };
    [channel(0), channel(10), channel(20)]
}

fn linear_to_srgb(rgb: [f32; 3]) -> [u8; 3] {
    rgb.map(|c| {
        let x = if c.is_finite() { c.max(0.0) } else { 0.0 };
        let mapped = ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0.0, 1.0);
        let srgb = if mapped <= 0.0031308 {
            12.92 * mapped
        } else {
            1.055 * mapped.powf(1.0 / 2.4) - 0.055
        };
        (srgb * 255.0).round().clamp(0.0, 255.0) as u8
    })
}

struct CaptureFrame<'a> {
    width: u32,
    height: u32,
    pitch: usize,
    bgra: bool,
    rows: &'a [u8],
}

struct CapturePolicy<'a> {
    full: bool,
    max_full_raw_bytes: usize,
    budget: &'a WriterBudget,
}

/// Saves 8-bit RGBA or BGRA rows as `<name>.png`, at half size (or full size
/// with [`full_size`] or when `XIAOHU_CAPTURE_OVERLAY` is on so UI text stays
/// sharp). Enforces the in-flight thread and memory caps before constructing
/// scanline rows; compression and disk I/O run on a thread of their own (on
/// the submitting thread that was 18% of its time with every 8th frame saved:
/// a run's profile).
fn save_as(name: &str, width: u32, height: u32, pitch: usize, bgra: bool, rows: &[u8]) {
    let Some(folder) = folder() else { return };
    save_as_with(
        folder,
        name,
        CaptureFrame {
            width,
            height,
            pitch,
            bgra,
            rows,
        },
        CapturePolicy {
            full: full_size() || with_overlay(),
            max_full_raw_bytes: MAX_FULL_RAW_BYTES,
            budget: &WRITER_BUDGET,
        },
        png_rows,
        |write| {
            std::thread::Builder::new()
                .name("capture".into())
                .spawn(write)
                .map(|_| ())
        },
    );
}

fn save_as_with<'a>(
    folder: &std::path::Path,
    name: &str,
    frame: CaptureFrame<'_>,
    policy: CapturePolicy<'a>,
    build_rows: impl FnOnce(u32, u32, usize, bool, &[u8], bool) -> Option<(u32, u32, Vec<u8>)>,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send + 'a>) -> std::io::Result<()>,
) -> bool {
    save_as_with_bpp(folder, name, frame, 4, policy, build_rows, spawn)
}

fn save_as_with_bpp<'a>(
    folder: &std::path::Path,
    name: &str,
    frame: CaptureFrame<'_>,
    bpp: usize,
    policy: CapturePolicy<'a>,
    build_rows: impl FnOnce(u32, u32, usize, bool, &[u8], bool) -> Option<(u32, u32, Vec<u8>)>,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send + 'a>) -> std::io::Result<()>,
) -> bool {
    let Some(plan) = resolve_capture_plan(
        frame.width,
        frame.height,
        policy.full,
        policy.max_full_raw_bytes,
        policy.budget.max_bytes,
    ) else {
        return false;
    };
    let covered = if bpp == 4 {
        rows_cover_capture(
            frame.width,
            frame.height,
            frame.pitch,
            plan.width,
            plan.height,
            plan.step,
            frame.rows.len(),
        )
    } else {
        rows_cover_capture_bpp(
            frame.width,
            frame.height,
            frame.pitch,
            plan.width,
            plan.height,
            plan.step,
            bpp,
            frame.rows.len(),
        )
    };
    if !covered {
        warn_once!(
            name,
            width = frame.width,
            height = frame.height,
            pitch = frame.pitch,
            rows_len = frame.rows.len(),
            "capture: picture rows truncated; skipping capture (said once)"
        );
        return false;
    }
    let Some(permit) = policy.budget.try_reserve(plan.raw_bytes) else {
        warn_once!(
            name,
            width = plan.width,
            height = plan.height,
            raw_bytes = plan.raw_bytes,
            "capture: writer saturated; skipping capture (said once)"
        );
        return false;
    };
    let Some((w, h, raw)) = build_rows(
        frame.width,
        frame.height,
        frame.pitch,
        frame.bgra,
        frame.rows,
        plan.full,
    ) else {
        return false;
    };
    let path = folder.join(format!("{name}.png"));
    let write = Box::new(move || {
        let _permit = permit;
        write_png(&path, w, h, 8, None, &raw);
    });
    if let Err(e) = spawn(write) {
        tracing::warn!(error = %e, "capture: picture not saved; no thread for it");
        return false;
    }
    true
}

/// The colour code points of an HDR10 picture (PNG `cICP`: BT.2020
/// primaries, PQ transfer, RGB, full range), for viewers that show HDR.
const CICP_HDR10: [u8; 4] = [9, 16, 0, 1];

/// Writes RGB rows `raw` (a 0 filter byte before each row) as a PNG of
/// `depth` bits per sample (8, or 16 with big-endian samples). The 8-bit
/// SDR file is byte for byte what it was before HDR captures existed.
fn png_bytes(w: u32, h: u32, depth: u8, cicp: Option<[u8; 4]>, raw: &[u8]) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend(w.to_be_bytes());
    header.extend(h.to_be_bytes());
    header.extend([depth, 2, 0, 0, 0]); // RGB
    chunk(&mut png, b"IHDR", &header);
    if let Some(cicp) = cicp {
        chunk(&mut png, b"cICP", &cicp);
    }
    let mut compressed = vec![0u8; zlib_rs::compress_bound(raw.len())];
    let (idat, rc) = zlib_rs::compress_slice(&mut compressed, raw, zlib_rs::DeflateConfig::new(3));
    debug_assert_eq!(rc, zlib_rs::ReturnCode::Ok);
    chunk(&mut png, b"IDAT", idat);
    chunk(&mut png, b"IEND", &[]);
    png
}

fn write_png(path: &std::path::Path, w: u32, h: u32, depth: u8, cicp: Option<[u8; 4]>, raw: &[u8]) {
    match std::fs::write(path, png_bytes(w, h, depth, cicp, raw)) {
        Ok(()) => tracing::trace!(path = %path.display(), "capture: picture saved"),
        Err(e) => tracing::warn!(error = %e, path = %path.display(), "capture: picture not saved"),
    }
}

/// Whether `XIAOHU_CAPTURE_HDR_RAW` is on: an HDR10 frame is also saved as
/// it is, as `<name>-hdr.png` (16-bit PQ BT.2020, tagged `cICP`). Off by
/// default.
fn hdr_raw_wanted() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on("XIAOHU_CAPTURE_HDR_RAW"))
}

/// `R10G10B10A2` rows of one picture as PNG rows: tone-mapped from PQ
/// BT.2020 to sRGB with `tonemap` (HDR10 output), else the codes' top 8
/// bits (a 10-bit SDR picture). `words` holds `w` pixels a row.
fn rows_1010102(words: &[u32], w: usize, tonemap: Option<&crate::hdrshot::Tonemap>) -> Vec<u8> {
    let mut raw = Vec::with_capacity((w * 3 + 1) * (words.len() / w.max(1)));
    for line in words.chunks_exact(w.max(1)) {
        raw.push(0);
        for &word in line {
            let codes = crate::hdrshot::unpack_1010102(word);
            match tonemap {
                Some(t) => raw.extend(t.pixel(codes)),
                None => raw.extend(codes.map(|v| (v >> 2) as u8)),
            }
        }
    }
    raw
}

/// The 16-bit PNG rows of an HDR10 picture's untouched codes.
fn rows_1010102_deep(words: &[u32], w: usize) -> Vec<u8> {
    let mut deep = Vec::with_capacity((w * 6 + 1) * (words.len() / w.max(1)));
    for line in words.chunks_exact(w.max(1)) {
        deep.push(0);
        for &word in line {
            for v in crate::hdrshot::unpack_1010102(word) {
                deep.extend(crate::hdrshot::widen_10_to_16(v).to_be_bytes());
            }
        }
    }
    deep
}

/// Saves `R10G10B10A2` rows (`pitch` bytes apart) as `<name>.png`, sized as
/// [`save_as`] sizes. With HDR10 output active (`hdr`) the codes are PQ
/// BT.2020 and are tone-mapped to sRGB around the UI's paper white
/// ([`crate::hdrshot`]); with `XIAOHU_CAPTURE_HDR_RAW` the untouched codes
/// go to `<name>-hdr.png` too. Otherwise they are SDR codes and their top 8
/// bits are kept. The pixels are picked here; the conversion and the
/// writing run on a capture thread.
fn save_1010102_as(name: &str, width: u32, height: u32, pitch: usize, hdr: bool, rows: &[u8]) {
    let Some(folder) = folder() else { return };
    let Some(plan) = resolve_capture_plan(
        width,
        height,
        full_size() || with_overlay(),
        MAX_FULL_RAW_BYTES,
        WRITER_BUDGET.max_bytes,
    ) else {
        return;
    };
    if !rows_cover_capture_pixels(
        width,
        height,
        pitch,
        plan.width,
        plan.height,
        plan.step,
        4,
        rows.len(),
    ) {
        warn_once!(
            name,
            width,
            height,
            pitch,
            rows_len = rows.len(),
            "capture: picture rows truncated; skipping capture (said once)"
        );
        return;
    }
    let Some(permit) = WRITER_BUDGET.try_reserve(plan.raw_bytes) else {
        warn_once!(
            name,
            width = plan.width,
            height = plan.height,
            raw_bytes = plan.raw_bytes,
            "capture: writer saturated; skipping capture (said once)"
        );
        return;
    };
    let (w, h, step) = (plan.width, plan.height, plan.step);
    let Some(pixel_count) = usize::try_from(w)
        .ok()
        .and_then(|w| usize::try_from(h).ok()?.checked_mul(w))
    else {
        return;
    };
    let mut words = Vec::with_capacity(pixel_count);
    for y in 0..h as usize {
        let row = &rows[step.saturating_mul(y).min(height as usize - 1) * pitch..];
        for x in 0..w as usize {
            let p = &row[step.saturating_mul(x).min(width as usize - 1) * 4..][..4];
            words.push(u32::from_le_bytes([p[0], p[1], p[2], p[3]]));
        }
    }
    let path = folder.join(format!("{name}.png"));
    let raw_path = (hdr && hdr_raw_wanted()).then(|| folder.join(format!("{name}-hdr.png")));
    let paper_white = crate::hdr::paper_white();
    let write = move || {
        let _permit = permit;
        let tonemap = hdr.then(|| crate::hdrshot::Tonemap::new(paper_white));
        write_png(&path, w, h, 8, None, &rows_1010102(&words, w as usize, tonemap.as_ref()));
        if let Some(raw_path) = raw_path {
            write_png(&raw_path, w, h, 16, Some(CICP_HDR10), &rows_1010102_deep(&words, w as usize));
        }
    };
    if let Err(e) = std::thread::Builder::new().name("capture".into()).spawn(write) {
        tracing::warn!(error = %e, "capture: picture not saved; no thread for it");
    }
}

fn chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    png.extend((data.len() as u32).to_be_bytes());
    let start = png.len();
    png.extend(kind);
    png.extend(data);
    let crc = crc32(&png[start..]);
    png.extend(crc.to_be_bytes());
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

/// Records a copy of `texture` (in the copy-source state) into a
/// readback buffer.
pub(crate) fn read_back(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
) -> Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
    read_back_of(device, list, texture, 0)
}

/// As [`read_back`], of subresource `sub` (the stencil plane of a
/// one-level, one-slice depth-stencil texture is subresource 1).
fn read_back_of(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    sub: u32,
) -> Option<(ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)> {
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut total = 0;
    // SAFETY: a live texture; outputs for one subresource.
    unsafe {
        let desc = texture.GetDesc();
        device.GetCopyableFootprints(
            &desc,
            sub,
            1,
            0,
            Some(&mut footprint),
            None,
            None,
            Some(&mut total),
        );
    }
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: total,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut buffer: Option<ID3D12Resource> = None;
    // SAFETY: plain creation; an open list; locations naming live resources.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
            .ok()?;
        let buffer = buffer?;
        crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, &buffer);
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: footprint,
            },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: sub,
            },
        };
        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        Some((buffer, footprint))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScreenshotSkip {
    UnsupportedFormat(i32),
}

fn classify_screenshot_format(
    format: DXGI_FORMAT,
    hdr_active: bool,
) -> Result<PixelEncoding, ScreenshotSkip> {
    PixelEncoding::from_dxgi(format, hdr_active)
        .ok_or(ScreenshotSkip::UnsupportedFormat(format.0))
}

pub(crate) fn check_screenshot_supported(
    format: DXGI_FORMAT,
    hdr_active: bool,
) -> Result<(), ScreenshotSkip> {
    classify_screenshot_format(format, hdr_active).map(|_| ())
}

pub(crate) fn log_screenshot_skip(path: &std::path::Path, skip: ScreenshotSkip) {
    match skip {
        ScreenshotSkip::UnsupportedFormat(format) => {
            tracing::warn!(
                format,
                path = %path.display(),
                "screenshot: not saved; unsupported colour format"
            );
        }
    }
}

fn screenshot_copy_len(width: u32, height: u32, pitch: usize, bpp: usize) -> Option<usize> {
    if width == 0 || height == 0 || bpp == 0 {
        return None;
    }
    let last_row = usize::try_from(height - 1).ok()?.checked_mul(pitch)?;
    let last_px = usize::try_from(width - 1)
        .ok()?
        .checked_mul(bpp)?
        .checked_add(bpp)?;
    let total = last_row.checked_add(last_px)?;
    isize::try_from(total).ok()?;
    Some(total)
}

/// Copies the mapped rows (8-bit SDR, 10-bit SDR/HDR10 PQ, or scRGB f16) and
/// dispatches scanline packing / tonemapping, PNG encoding, and disk I/O onto
/// `spawn` (off the render thread). Refuses unsupported formats with a warning
/// and writes nothing.
#[allow(clippy::too_many_arguments)]
fn save_screenshot_with<'a>(
    path: PathBuf,
    format: DXGI_FORMAT,
    hdr_active: bool,
    width: u32,
    height: u32,
    pitch: usize,
    rows: &[u8],
    budget: &'a WriterBudget,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send + 'a>) -> std::io::Result<()>,
) -> bool {
    let encoding = match classify_screenshot_format(format, hdr_active) {
        Ok(encoding) => encoding,
        Err(skip) => {
            log_screenshot_skip(&path, skip);
            return false;
        }
    };
    let bpp = encoding.bpp();
    if saved_size(width, height, true).is_none() || raw_byte_len(width, height).is_none() {
        tracing::warn!(
            width,
            height,
            path = %path.display(),
            "screenshot: not saved; invalid frame dimensions"
        );
        return false;
    }
    let Some(copy_len) = screenshot_copy_len(width, height, pitch, bpp) else {
        tracing::warn!(
            width,
            height,
            pitch,
            path = %path.display(),
            "screenshot: not saved; frame size overflow"
        );
        return false;
    };
    if !rows_cover_capture_bpp(width, height, pitch, width, height, 1, bpp, rows.len())
        || rows.len() < copy_len
    {
        tracing::warn!(
            width,
            height,
            pitch,
            rows_len = rows.len(),
            path = %path.display(),
            "screenshot: not saved; frame rows truncated"
        );
        return false;
    }
    let Some(permit) = budget.try_reserve(copy_len) else {
        tracing::warn!(
            width,
            height,
            copy_len,
            path = %path.display(),
            "screenshot: not saved; background writer budget saturated"
        );
        return false;
    };
    let pixels = rows[..copy_len].to_vec();
    let write = Box::new(move || {
        let _permit = permit;
        let Some((w, h, raw)) = png_rows_encoded(width, height, pitch, encoding, &pixels, true)
        else {
            tracing::warn!(
                path = %path.display(),
                "screenshot: not saved; could not pack PNG scanlines"
            );
            return;
        };
        drop(pixels);
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            tracing::warn!(
                error = %e,
                path = %path.display(),
                "screenshot: not saved; could not create folder"
            );
            return;
        }
        match std::fs::write(&path, png_bytes(w, h, 8, None, &raw)) {
            Ok(()) => tracing::info!(
                path = %path.display(),
                width = w,
                height = h,
                "screenshot: saved"
            ),
            Err(e) => tracing::warn!(
                error = %e,
                path = %path.display(),
                "screenshot: not saved"
            ),
        }
    });
    if let Err(e) = spawn(write) {
        tracing::warn!(
            error = %e,
            "screenshot: not saved; could not start writer thread"
        );
        return false;
    }
    true
}

/// Saves a Photo Mode screenshot read back by [`read_back`] as a full-size
/// 8-bit sRGB PNG on a background thread, tonemapping HDR10 PQ and scRGB f16.
pub(crate) fn save_screenshot_read_back(
    path: PathBuf,
    buffer: &ID3D12Resource,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) {
    let f = footprint.Footprint;
    let hdr_active = crate::hdr::hdr_active();
    if let Err(skip) = classify_screenshot_format(f.Format, hdr_active) {
        log_screenshot_skip(&path, skip);
        return;
    }
    let mut data = std::ptr::null_mut();
    // SAFETY: the copy finished (the submission was waited for); the mapping
    // spans the footprint's rows.
    unsafe {
        if buffer.Map(0, None, Some(&mut data)).is_err() {
            tracing::warn!(
                path = %path.display(),
                "screenshot: not saved; could not map readback buffer"
            );
            return;
        }
        let len = (f.RowPitch as usize).saturating_mul(f.Height as usize);
        let rows = std::slice::from_raw_parts(data.cast::<u8>(), len);
        save_screenshot_with(
            path,
            f.Format,
            hdr_active,
            f.Width,
            f.Height,
            f.RowPitch as usize,
            rows,
            &WRITER_BUDGET,
            |write| {
                std::thread::Builder::new()
                    .name("photo-screenshot".into())
                    .spawn(write)
                    .map(|_| ())
            },
        );
        buffer.Unmap(0, None);
    }
}

/// Saves a frame read back by [`read_back`] as an 8-bit sRGB PNG, converting
/// 8-bit SDR, 10-bit SDR/HDR10 PQ (with `XIAOHU_CAPTURE_HDR_RAW`), and scRGB f16.
pub(crate) fn save_read_back(
    frame: u64,
    buffer: &ID3D12Resource,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) {
    let f = footprint.Footprint;
    let hdr_active = crate::hdr::hdr_active();
    let Some(encoding) = PixelEncoding::from_dxgi(f.Format, hdr_active) else {
        tracing::warn!(format = f.Format.0, "capture: picture not saved; unsupported colour format");
        return;
    };
    let mut data = std::ptr::null_mut();
    // SAFETY: the copy finished (every submission is waited for); the
    // mapping spans the footprint's rows.
    unsafe {
        if buffer.Map(0, None, Some(&mut data)).is_err() {
            return;
        }
        let len = f.RowPitch as usize * f.Height as usize;
        let rows = std::slice::from_raw_parts(data.cast::<u8>(), len);
        match encoding {
            PixelEncoding::Rgb10A2Pq | PixelEncoding::Rgb10A2Sdr => {
                let name = format!("frame-{frame}");
                save_1010102_as(&name, f.Width, f.Height, f.RowPitch as usize, hdr_active, rows);
            }
            PixelEncoding::Rgba8 => save(frame, f.Width, f.Height, f.RowPitch as usize, false, rows),
            PixelEncoding::Bgra8 => save(frame, f.Width, f.Height, f.RowPitch as usize, true, rows),
            PixelEncoding::Rgba16F => {
                if let Some(folder) = folder() {
                    save_as_with_bpp(
                        folder,
                        &format!("frame-{frame}"),
                        CaptureFrame {
                            width: f.Width,
                            height: f.Height,
                            pitch: f.RowPitch as usize,
                            bgra: false,
                            rows,
                        },
                        encoding.bpp(),
                        CapturePolicy {
                            full: full_size() || with_overlay(),
                            max_full_raw_bytes: MAX_FULL_RAW_BYTES,
                            budget: &WRITER_BUDGET,
                        },
                        |w, h, p, _, r, full| png_rows_encoded(w, h, p, encoding, r, full),
                        |write| {
                            std::thread::Builder::new()
                                .name("capture".into())
                                .spawn(write)
                                .map(|_| ())
                        },
                    );
                }
            }
        }
        buffer.Unmap(0, None);
    }
}

/// Whether asynchronous presented-frame and Photo Mode screenshot readback is
/// enabled (`XIAOHU_CAPTURE_ASYNC`, on by default; `0` uses the synchronous path).
/// [`generated_too`] needs it, so it turns it on as well: a frame read back at
/// once is shown without generated ones.
#[inline]
pub(crate) fn async_enabled() -> bool {
    crate::perf_flags::capture_async() || generated_too()
}

/// `XIAOHU_CAPTURE_FG_ALL` (alias `VICTORY_CAPTURE_FG_ALL`, default off): with
/// a capture folder, a saved frame's generated pictures are saved too, as
/// they are shown, before the layer's own panel ([`generated_name`]).
pub(crate) fn generated_too() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        folder().is_some() && xiaohu_core::switch::on_either("XIAOHU_CAPTURE_FG_ALL", "VICTORY_CAPTURE_FG_ALL")
    })
}

/// The file name (without its ending) of the `i`-th generated picture of
/// `frame`, from 0: shown between the title's pictures `frame - 1` and
/// `frame`, the latter being `frame-<n>`.
fn generated_name(frame: u64, i: usize) -> String {
    format!("frame-{frame}-g{i}")
}

/// Maximum number of asynchronous GPU readback + PNG encode captures kept in
/// flight simultaneously (also caps the pooled readback buffers). Extra
/// capture requests beyond this bound are dropped with a warning log so the
/// present/relay thread never blocks or accumulates unbounded memory.
const MAX_ASYNC_IN_FLIGHT: usize = 4;
/// The same with a capture folder: a burst of eight frames in a row is saved
/// whole. A picture of 1920x1080 is 8 MB here and 6 MB more while it is packed.
const MAX_ASYNC_IN_FLIGHT_FOLDER: usize = 12;
/// And where the generated pictures are saved too: eight frames at 3x.
const MAX_ASYNC_IN_FLIGHT_GENERATED: usize = 24;

fn async_in_flight_limit(folder: bool, generated: bool) -> usize {
    match (folder, generated) {
        (true, true) => MAX_ASYNC_IN_FLIGHT_GENERATED,
        (true, false) => MAX_ASYNC_IN_FLIGHT_FOLDER,
        (false, _) => MAX_ASYNC_IN_FLIGHT,
    }
}

/// Safety timeout per fence wait on the background capture worker thread so a
/// hung/TDR GPU cannot strand the worker permanently.
const ASYNC_FENCE_WAIT_TIMEOUT_MS: u32 = 10_000;

/// What outputs an asynchronous readback of one presented frame writes.
#[derive(Clone, Debug)]
pub(crate) struct AsyncCaptureTargets {
    /// Photo Mode screenshot destination path (full resolution, pre-overlay).
    pub(crate) screenshot: Option<PathBuf>,
    /// Bench / auto frame capture number (`frame-<n>.png` in `XIAOHU_CAPTURE`).
    pub(crate) frame: Option<u64>,
}

impl AsyncCaptureTargets {
    fn is_empty(&self) -> bool {
        self.screenshot.is_none() && self.frame.is_none()
    }
}

/// Pending capture request handed from `Host::present` into `dlssfg::present`
/// so frame generation can record the readback on `Shown::Kept` without
/// stepping aside or resetting history.
#[derive(Clone, Debug)]
pub(crate) struct PendingFgCapture {
    pub(crate) shot: Option<PathBuf>,
    pub(crate) frame: Option<u64>,
    pub(crate) after_overlay: bool,
}

#[derive(Clone, Debug)]
struct CaptureSnapshot {
    hdr_active: bool,
    paper_white: f32,
    full_size: bool,
    hdr_raw: bool,
    folder: Option<PathBuf>,
}

impl CaptureSnapshot {
    fn live() -> Self {
        Self {
            hdr_active: crate::hdr::hdr_active(),
            paper_white: crate::hdr::paper_white(),
            full_size: full_size() || with_overlay(),
            hdr_raw: hdr_raw_wanted(),
            folder: folder().cloned(),
        }
    }
}

struct PreparedScreenshot {
    path: PathBuf,
    width: u32,
    height: u32,
    raw: Vec<u8>,
}

fn prepare_screenshot_png(
    path: PathBuf,
    format: DXGI_FORMAT,
    hdr_active: bool,
    width: u32,
    height: u32,
    pitch: usize,
    rows: &[u8],
) -> Option<PreparedScreenshot> {
    let encoding = match classify_screenshot_format(format, hdr_active) {
        Ok(encoding) => encoding,
        Err(skip) => {
            log_screenshot_skip(&path, skip);
            return None;
        }
    };
    let bpp = encoding.bpp();
    if saved_size(width, height, true).is_none() || raw_byte_len(width, height).is_none() {
        tracing::warn!(
            width,
            height,
            path = %path.display(),
            "screenshot: not saved; invalid frame dimensions"
        );
        return None;
    }
    let Some(copy_len) = screenshot_copy_len(width, height, pitch, bpp) else {
        tracing::warn!(
            width,
            height,
            pitch,
            path = %path.display(),
            "screenshot: not saved; frame size overflow"
        );
        return None;
    };
    if !rows_cover_capture_bpp(width, height, pitch, width, height, 1, bpp, rows.len())
        || rows.len() < copy_len
    {
        tracing::warn!(
            width,
            height,
            pitch,
            rows_len = rows.len(),
            path = %path.display(),
            "screenshot: not saved; frame rows truncated"
        );
        return None;
    }
    let Some((w, h, raw)) =
        png_rows_encoded(width, height, pitch, encoding, &rows[..copy_len], true)
    else {
        tracing::warn!(
            path = %path.display(),
            "screenshot: not saved; could not pack PNG scanlines"
        );
        return None;
    };
    Some(PreparedScreenshot {
        path,
        width: w,
        height: h,
        raw,
    })
}

fn write_screenshot_png(prepared: PreparedScreenshot) {
    let PreparedScreenshot {
        path,
        width,
        height,
        raw,
    } = prepared;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        tracing::warn!(
            error = %e,
            path = %path.display(),
            "screenshot: not saved; could not create folder"
        );
        return;
    }
    match std::fs::write(&path, png_bytes(width, height, 8, None, &raw)) {
        Ok(()) => tracing::info!(
            path = %path.display(),
            width,
            height,
            "screenshot: saved"
        ),
        Err(e) => tracing::warn!(
            error = %e,
            path = %path.display(),
            "screenshot: not saved"
        ),
    }
}

enum PreparedFrame {
    Sdr {
        path: PathBuf,
        width: u32,
        height: u32,
        raw: Vec<u8>,
    },
    Hdr10 {
        path: PathBuf,
        raw_path: Option<PathBuf>,
        width: u32,
        height: u32,
        hdr: bool,
        paper_white: f32,
        words: Vec<u32>,
    },
}

#[allow(clippy::too_many_arguments)]
fn prepare_frame_pngs(
    folder: &std::path::Path,
    name: String,
    format: DXGI_FORMAT,
    width: u32,
    height: u32,
    pitch: usize,
    rows: &[u8],
    snapshot: &CaptureSnapshot,
) -> Option<PreparedFrame> {
    let Some(encoding) = PixelEncoding::from_dxgi(format, snapshot.hdr_active) else {
        tracing::warn!(
            format = format.0,
            "capture: picture not saved; unsupported colour format"
        );
        return None;
    };
    let plan = resolve_capture_plan(
        width,
        height,
        snapshot.full_size,
        MAX_FULL_RAW_BYTES,
        WRITER_BUDGET.max_bytes,
    )?;
    let covered = match encoding {
        PixelEncoding::Rgba8 | PixelEncoding::Bgra8 => rows_cover_capture(
            width,
            height,
            pitch,
            plan.width,
            plan.height,
            plan.step,
            rows.len(),
        ),
        PixelEncoding::Rgb10A2Pq | PixelEncoding::Rgb10A2Sdr => rows_cover_capture_pixels(
            width,
            height,
            pitch,
            plan.width,
            plan.height,
            plan.step,
            4,
            rows.len(),
        ),
        PixelEncoding::Rgba16F => rows_cover_capture_bpp(
            width,
            height,
            pitch,
            plan.width,
            plan.height,
            plan.step,
            encoding.bpp(),
            rows.len(),
        ),
    };
    if !covered {
        warn_once!(
            name,
            width,
            height,
            pitch,
            rows_len = rows.len(),
            "capture: picture rows truncated; skipping capture (said once)"
        );
        return None;
    }
    let path = folder.join(format!("{name}.png"));
    match encoding {
        PixelEncoding::Rgb10A2Pq | PixelEncoding::Rgb10A2Sdr => {
            let (w, h, step) = (plan.width, plan.height, plan.step);
            let pixel_count = usize::try_from(w)
                .ok()
                .and_then(|w| usize::try_from(h).ok()?.checked_mul(w))?;
            let mut words = Vec::with_capacity(pixel_count);
            for y in 0..h as usize {
                let row = &rows[step.saturating_mul(y).min(height as usize - 1) * pitch..];
                for x in 0..w as usize {
                    let p = &row[step.saturating_mul(x).min(width as usize - 1) * 4..][..4];
                    words.push(u32::from_le_bytes([p[0], p[1], p[2], p[3]]));
                }
            }
            let raw_path = (snapshot.hdr_active && snapshot.hdr_raw)
                .then(|| folder.join(format!("{name}-hdr.png")));
            Some(PreparedFrame::Hdr10 {
                path,
                raw_path,
                width: w,
                height: h,
                hdr: snapshot.hdr_active,
                paper_white: snapshot.paper_white,
                words,
            })
        }
        PixelEncoding::Rgba8 | PixelEncoding::Bgra8 | PixelEncoding::Rgba16F => {
            let (w, h, raw) = png_rows_encoded(width, height, pitch, encoding, rows, plan.full)?;
            Some(PreparedFrame::Sdr {
                path,
                width: w,
                height: h,
                raw,
            })
        }
    }
}

fn write_frame_pngs(prepared: PreparedFrame) {
    match prepared {
        PreparedFrame::Sdr {
            path,
            width,
            height,
            raw,
        } => {
            write_png(&path, width, height, 8, None, &raw);
        }
        PreparedFrame::Hdr10 {
            path,
            raw_path,
            width,
            height,
            hdr,
            paper_white,
            words,
        } => {
            let tonemap = hdr.then(|| crate::hdrshot::Tonemap::new(paper_white));
            write_png(
                &path,
                width,
                height,
                8,
                None,
                &rows_1010102(&words, width as usize, tonemap.as_ref()),
            );
            if let Some(raw_path) = raw_path {
                write_png(
                    &raw_path,
                    width,
                    height,
                    16,
                    Some(CICP_HDR10),
                    &rows_1010102_deep(&words, width as usize),
                );
            }
        }
    }
}

struct PooledReadback {
    device_raw: usize,
    size: u64,
    buffer: ID3D12Resource,
}

// SAFETY: D3D12 committed readback resources are free-threaded COM objects.
unsafe impl Send for PooledReadback {}

/// Bounded pool of reusable `D3D12_HEAP_TYPE_READBACK` buffers so steady-state
/// captures avoid repeated `CreateCommittedResource` calls on the present
/// thread.
struct ReadbackPool {
    max_cached: usize,
    buffers: std::sync::Mutex<Vec<PooledReadback>>,
}

impl ReadbackPool {
    fn new(max_cached: usize) -> Self {
        Self {
            max_cached,
            buffers: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn acquire(&self, device: &ID3D12Device, needed: u64) -> Option<(ID3D12Resource, u64)> {
        use windows::core::Interface;
        if needed == 0 {
            return None;
        }
        let device_raw = device.as_raw() as usize;
        let max_acceptable = needed.saturating_mul(2);
        {
            let mut pool = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((idx, _)) = pool
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    e.device_raw == device_raw && e.size >= needed && e.size <= max_acceptable
                })
                .min_by_key(|(_, e)| e.size)
            {
                let entry = pool.swap_remove(idx);
                return Some((entry.buffer, entry.size));
            }
        }
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: needed,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain readback buffer creation on a live device.
        unsafe {
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut buffer,
                )
                .ok()?;
            let buffer = buffer?;
            crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, &buffer);
            Some((buffer, needed))
        }
    }

    fn release(&self, device_raw: usize, buffer: ID3D12Resource, size: u64) {
        if self.max_cached == 0 {
            return;
        }
        let mut pool = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
        if pool.len() < self.max_cached {
            pool.push(PooledReadback {
                device_raw,
                size,
                buffer,
            });
        } else if let Some(stale) = pool
            .iter_mut()
            .find(|e| e.device_raw != device_raw || e.size != size)
        {
            *stale = PooledReadback {
                device_raw,
                size,
                buffer,
            };
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.buffers.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

struct AsyncInFlight {
    max: usize,
    count: std::sync::Mutex<usize>,
    idle: std::sync::Condvar,
}

impl AsyncInFlight {
    fn new(max: usize) -> Self {
        Self {
            max,
            count: std::sync::Mutex::new(0),
            idle: std::sync::Condvar::new(),
        }
    }

    fn try_reserve(self: &std::sync::Arc<Self>) -> Result<AsyncPermit, usize> {
        let mut count = self.count.lock().unwrap_or_else(|e| e.into_inner());
        if *count >= self.max {
            return Err(*count);
        }
        *count += 1;
        Ok(AsyncPermit {
            tracker: std::sync::Arc::clone(self),
        })
    }

    fn wait_idle(&self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let mut count = self.count.lock().unwrap_or_else(|e| e.into_inner());
        while *count > 0 {
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let (guard, _) = self
                .idle
                .wait_timeout(count, deadline.saturating_duration_since(now))
                .unwrap_or_else(|e| e.into_inner());
            count = guard;
        }
        true
    }

    #[cfg(test)]
    fn count(&self) -> usize {
        *self.count.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct AsyncPermit {
    tracker: std::sync::Arc<AsyncInFlight>,
}

impl Drop for AsyncPermit {
    fn drop(&mut self) {
        let mut count = self.tracker.count.lock().unwrap_or_else(|e| e.into_inner());
        *count = count.saturating_sub(1);
        if *count == 0 {
            self.tracker.idle.notify_all();
        }
    }
}

struct AsyncCaptureJob {
    _permit: AsyncPermit,
    device_raw: usize,
    buffer: ID3D12Resource,
    buffer_size: u64,
    copy_total: u64,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    targets: AsyncCaptureTargets,
    generated: Option<usize>,
    snapshot: CaptureSnapshot,
    pool: std::sync::Arc<ReadbackPool>,
    fence: ID3D12Fence,
    fence_value: u64,
}

// SAFETY: ID3D12Resource and ID3D12Fence are free-threaded D3D12 COM objects.
unsafe impl Send for AsyncCaptureJob {}

struct AsyncCaptureQueue {
    in_flight: std::sync::Arc<AsyncInFlight>,
    pool: std::sync::Arc<ReadbackPool>,
    worker: std::sync::OnceLock<Option<std::sync::mpsc::Sender<AsyncCaptureJob>>>,
}

impl AsyncCaptureQueue {
    fn new(max_in_flight: usize) -> Self {
        Self {
            in_flight: std::sync::Arc::new(AsyncInFlight::new(max_in_flight)),
            pool: std::sync::Arc::new(ReadbackPool::new(max_in_flight)),
            worker: std::sync::OnceLock::new(),
        }
    }

    fn sender(&self) -> Option<&std::sync::mpsc::Sender<AsyncCaptureJob>> {
        self.worker
            .get_or_init(|| {
                let (tx, rx) = std::sync::mpsc::channel::<AsyncCaptureJob>();
                match std::thread::Builder::new()
                    .name("xiaohu-capture-async".into())
                    .spawn(move || async_capture_worker(rx))
                {
                    Ok(_) => Some(tx),
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "capture: could not start async capture worker thread"
                        );
                        None
                    }
                }
            })
            .as_ref()
    }

    fn try_reserve(
        &self,
        targets: AsyncCaptureTargets,
        snapshot: CaptureSnapshot,
    ) -> Option<AsyncCaptureReservation<'_>> {
        if targets.is_empty() {
            return None;
        }
        match self.in_flight.try_reserve() {
            Ok(permit) => Some(AsyncCaptureReservation {
                queue: self,
                permit,
                targets,
                generated: None,
                snapshot,
            }),
            Err(in_flight) => {
                tracing::warn!(
                    in_flight,
                    limit = self.in_flight.max,
                    frame = targets.frame,
                    screenshot = ?targets.screenshot.as_ref().map(|p| p.display().to_string()),
                    "capture: async queue full; dropping capture request"
                );
                None
            }
        }
    }

    fn wait_idle(&self, timeout: std::time::Duration) -> bool {
        self.in_flight.wait_idle(timeout)
    }
}

/// Reserved slot in the bounded async capture queue. Drop without calling
/// [`record`] to release the slot cleanly.
pub(crate) struct AsyncCaptureReservation<'a> {
    queue: &'a AsyncCaptureQueue,
    permit: AsyncPermit,
    targets: AsyncCaptureTargets,
    /// Which generated picture of the frame it is; none: the title's own.
    generated: Option<usize>,
    snapshot: CaptureSnapshot,
}

impl<'a> AsyncCaptureReservation<'a> {
    /// Acquires a pooled (or new) readback buffer and records `CopyTextureRegion`
    /// from `texture` (which must be in `COPY_SOURCE`) onto `list`.
    pub(crate) fn record(
        self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        texture: &ID3D12Resource,
    ) -> Option<AsyncReadback<'a>> {
        use windows::core::Interface;
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        // SAFETY: live texture; outputs for subresource 0.
        unsafe {
            let desc = texture.GetDesc();
            device.GetCopyableFootprints(
                &desc,
                0,
                1,
                0,
                Some(&mut footprint),
                None,
                None,
                Some(&mut total),
            );
        }
        let (buffer, buffer_size) = self.queue.pool.acquire(device, total)?;
        // SAFETY: open command list; live resources; readback buffer stays in COPY_DEST.
        unsafe {
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: footprint,
                },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        }
        Some(AsyncReadback {
            queue: self.queue,
            permit: self.permit,
            device_raw: device.as_raw() as usize,
            buffer,
            buffer_size,
            copy_total: total,
            footprint,
            targets: self.targets,
            generated: self.generated,
            snapshot: self.snapshot,
        })
    }
}

/// Recorded asynchronous GPU readback waiting for its command list to be
/// submitted and paired with `(fence, fence_value)`. Dropping without calling
/// [`submit`] releases the in-flight permit cleanly.
pub(crate) struct AsyncReadback<'a> {
    queue: &'a AsyncCaptureQueue,
    permit: AsyncPermit,
    device_raw: usize,
    buffer: ID3D12Resource,
    buffer_size: u64,
    copy_total: u64,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    targets: AsyncCaptureTargets,
    generated: Option<usize>,
    snapshot: CaptureSnapshot,
}

impl AsyncReadback<'_> {
    /// Hands this recorded readback to the background capture worker to wait on
    /// `fence >= fence_value`, map, convert/tonemap, encode, and write to disk.
    /// Never blocks the caller.
    pub(crate) fn submit(self, fence: &ID3D12Fence, fence_value: u64) {
        let Some(tx) = self.queue.sender() else {
            return;
        };
        let job = AsyncCaptureJob {
            _permit: self.permit,
            device_raw: self.device_raw,
            buffer: self.buffer,
            buffer_size: self.buffer_size,
            copy_total: self.copy_total,
            footprint: self.footprint,
            targets: self.targets,
            generated: self.generated,
            snapshot: self.snapshot,
            pool: std::sync::Arc::clone(&self.queue.pool),
            fence: fence.clone(),
            fence_value,
        };
        if tx.send(job).is_err() {
            tracing::warn!("capture: async capture worker unavailable; dropping capture");
        }
    }
}

fn wait_for_capture_fence(
    fence: &ID3D12Fence,
    target: u64,
    event: windows::Win32::Foundation::HANDLE,
    timeout_ms: u32,
) -> bool {
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::{ResetEvent, WaitForSingleObject};

    // SAFETY: live D3D12 fence and worker-owned manual-reset Win32 event.
    unsafe {
        let completed = fence.GetCompletedValue();
        if completed == u64::MAX {
            tracing::warn!(
                target,
                "capture: async readback skipped; GPU device removed"
            );
            return false;
        }
        if completed >= target {
            return true;
        }
        if ResetEvent(event).is_err() {
            tracing::warn!(target, "capture: async readback could not reset fence event");
            return false;
        }
        if let Err(e) = fence.SetEventOnCompletion(target, event) {
            tracing::warn!(
                error = %e,
                target,
                "capture: async readback could not register fence completion event"
            );
            return false;
        }
        let waited = WaitForSingleObject(event, timeout_ms);
        let after = fence.GetCompletedValue();
        if after == u64::MAX {
            tracing::warn!(
                target,
                "capture: async readback skipped; GPU device removed during wait"
            );
            return false;
        }
        if waited != WAIT_OBJECT_0 || after < target {
            tracing::warn!(
                target,
                completed = after,
                wait_status = waited.0,
                "capture: async readback timed out waiting for GPU fence"
            );
            return false;
        }
        true
    }
}

fn async_capture_worker(rx: std::sync::mpsc::Receiver<AsyncCaptureJob>) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::CreateEventW;

    // SAFETY: unnamed manual-reset Win32 event owned exclusively by this worker.
    let event = match unsafe { CreateEventW(None, true, false, None) } {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!(
                error = %e,
                "capture: async worker could not create fence event; exiting"
            );
            return;
        }
    };

    for job in rx {
        if !wait_for_capture_fence(&job.fence, job.fence_value, event, ASYNC_FENCE_WAIT_TIMEOUT_MS)
        {
            // Do not recycle `job.buffer` when the fence wait failed or timed
            // out: the GPU may still be accessing it or the device was removed.
            continue;
        }
        let AsyncCaptureJob {
            _permit,
            device_raw,
            buffer,
            buffer_size,
            copy_total,
            footprint,
            targets,
            generated,
            snapshot,
            pool,
            ..
        } = job;

        let f = footprint.Footprint;
        let offset = footprint.Offset as usize;
        let mapped_limit = (copy_total as usize).min(buffer_size as usize);
        if offset > mapped_limit {
            tracing::warn!(
                offset,
                mapped_limit,
                "capture: async readback footprint offset out of bounds"
            );
            pool.release(device_raw, buffer, buffer_size);
            continue;
        }

        let mut data = std::ptr::null_mut();
        // SAFETY: `wait_for_capture_fence` verified the GPU finished writing
        // `buffer`; `mapped_limit - offset` lies within the committed buffer.
        let (prepared_shot, prepared_frame) = unsafe {
            if buffer.Map(0, None, Some(&mut data)).is_err() {
                tracing::warn!(
                    frame = targets.frame,
                    screenshot = ?targets.screenshot.as_ref().map(|p| p.display().to_string()),
                    "capture: async readback could not map buffer"
                );
                continue;
            }
            let rows = std::slice::from_raw_parts(
                data.cast::<u8>().add(offset),
                mapped_limit - offset,
            );
            let shot = targets.screenshot.and_then(|path| {
                prepare_screenshot_png(
                    path,
                    f.Format,
                    snapshot.hdr_active,
                    f.Width,
                    f.Height,
                    f.RowPitch as usize,
                    rows,
                )
            });
            let frame_png = targets.frame.and_then(|frame| {
                let folder = snapshot.folder.as_deref()?;
                prepare_frame_pngs(
                    folder,
                    generated.map_or_else(|| format!("frame-{frame}"), |i| generated_name(frame, i)),
                    f.Format,
                    f.Width,
                    f.Height,
                    f.RowPitch as usize,
                    rows,
                    &snapshot,
                )
            });
            // Written range is empty: readback was read-only.
            let empty = D3D12_RANGE { Begin: 0, End: 0 };
            buffer.Unmap(0, Some(&empty));
            (shot, frame_png)
        };

        // Recycle the readback buffer immediately before PNG deflate and disk
        // I/O so the next capture can reuse it without allocating.
        pool.release(device_raw, buffer, buffer_size);

        if let Some(shot) = prepared_shot {
            write_screenshot_png(shot);
        }
        if let Some(frame_png) = prepared_frame {
            write_frame_pngs(frame_png);
        }
    }

    // SAFETY: worker owns `event`.
    unsafe {
        let _ = CloseHandle(event);
    }
}

static ASYNC_CAPTURE_QUEUE: std::sync::OnceLock<AsyncCaptureQueue> = std::sync::OnceLock::new();

fn global_async_queue() -> &'static AsyncCaptureQueue {
    ASYNC_CAPTURE_QUEUE
        .get_or_init(|| AsyncCaptureQueue::new(async_in_flight_limit(folder().is_some(), generated_too())))
}

/// Reserves a slot in the bounded asynchronous capture pipeline before any
/// command-list barrier or copy is recorded. Returns `None` (with a warning
/// log) if as many as [`async_in_flight_limit`] allows are already in flight.
pub(crate) fn try_reserve_async(
    targets: AsyncCaptureTargets,
) -> Option<AsyncCaptureReservation<'static>> {
    global_async_queue().try_reserve(targets, CaptureSnapshot::live())
}

/// The same for the `i`-th generated picture of `frame` ([`generated_too`]).
pub(crate) fn try_reserve_generated(frame: u64, i: usize) -> Option<AsyncCaptureReservation<'static>> {
    let mut reservation = try_reserve_async(AsyncCaptureTargets { screenshot: None, frame: Some(frame) })?;
    reservation.generated = Some(i);
    Some(reservation)
}

/// Waits up to `timeout` for any in-flight asynchronous captures to finish
/// writing to disk (called on orderly shutdown). Returns `true` if all
/// in-flight captures drained before `timeout`.
pub fn flush_async(timeout: std::time::Duration) -> bool {
    match ASYNC_CAPTURE_QUEUE.get() {
        Some(queue) => queue.wait_idle(timeout),
        None => true,
    }
}

#[cfg(feature = "diagnostics")]
/// Title textures a dumped frame ([`dumped`]) renders to or writes, in
/// first-use order, saved
/// at that frame's present as `frame-<n>-<i>-<resource>-<w>x<h>-f<format>.png`
/// (what each holds at the end of the frame; formats normalized to show
/// structure: floats scaled by their largest value, depth by its range).
/// The host copies are held: the title may release a target before the
/// frame is presented.
static TARGETS: std::sync::Mutex<Vec<(usize, std::sync::Arc<crate::resource::HostTexture>)>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(feature = "diagnostics")]
fn dump_setting() -> Option<bool> {
    static SETTING: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *SETTING.get_or_init(|| xiaohu_core::switch::asked("XIAOHU_DUMP_TARGETS"))
}

#[cfg(feature = "diagnostics")]
fn dump_requested(setting: Option<bool>, on_demand: bool) -> bool {
    setting.unwrap_or(on_demand)
}

/// Whether to dump targets, cells and bytes for the current recording window.
#[cfg(feature = "diagnostics")]
fn dumped(window: u64) -> bool {
    let setting = dump_setting();
    // Keep polling for the 'now' file via listed() even for picture-only captures.
    recorded(window).is_some_and(|frame| folder().is_some() && dump_requested(setting, on_demand(frame)))
}

#[cfg(feature = "diagnostics")]
/// Notes a title texture the frame being built renders to or writes.
pub(crate) fn note_target(resource: crate::object::This) {
    if resource.is_null() || !dumped(crate::queue::presented() + 1) {
        return;
    }
    let mut targets = TARGETS.lock().unwrap_or_else(|e| e.into_inner());
    if !targets.iter().any(|&(r, _)| r == resource as usize)
        && let Some(copy) = crate::resource::host_copy(resource)
    {
        targets.push((resource as usize, copy));
    }
}

#[cfg(feature = "diagnostics")]
/// At the present of frame `frame`: saves the noted targets.
pub(crate) fn dump_targets(frame: u64) {
    if dump_setting() == Some(false) {
        return;
    }
    let targets = std::mem::take(&mut *TARGETS.lock().unwrap_or_else(|e| e.into_inner()));
    let Some(host) = crate::host::host() else { return };
    for (i, (resource, copy)) in targets.iter().enumerate() {
        let texture = &copy.texture;
        // SAFETY: a live resource.
        let d = unsafe { texture.GetDesc() };
        if d.SampleDesc.Count > 1 || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D {
            continue;
        }
        dump_one(host, copy, frame, i, *resource as crate::object::This, &d);
    }
    #[cfg(feature = "diagnostics")]
    dump_cells(frame);
    #[cfg(feature = "diagnostics")]
    dump_bytes(frame);
}

/// One entry of `XIAOHU_DUMP_DRAW_BYTES`: a shader hash (a prefix of it)
/// and the views to read at an offset another view's word gives.
#[cfg(feature = "diagnostics")]
pub(crate) struct BytesWanted {
    pub(crate) hash: String,
    pub(crate) follows: Vec<Follow>,
}

/// `target@source.word[>>shift][&mask][*scale][#len][^count/stride]`: `len`
/// bytes (64 unless given) of view `target` from byte `((value >> shift) &
/// mask) * scale`, `value` being the 32-bit word number `word` of view
/// `source` in title memory when the draw is recorded. Views are named as
/// in the op record (`s1+8`, `root3`, `u8`). With `^count/stride`, the same
/// for each of `count` elements of `source`, `stride` bytes apart (element
/// `e`'s word at byte `e * stride + word * 4`).
///
/// Target `slot` (`slot@source.word...`, `#len` unused): instead of bytes,
/// what the view heap's slot at that index holds on the host
/// (`HostHeap::describe_pick`), each distinct index once with the elements
/// that name it.
///
/// With `pick`, written `heap@u<index>&<slot mask>>><shift>&<element
/// mask>*scale#len`: the buffer view at the view heap's slot `value & slot
/// mask`, `value` being user data `index`, from byte `((value >> shift) &
/// element mask) * scale` (a list a program picks from the heap by a
/// packed word).
#[cfg(feature = "diagnostics")]
pub(crate) struct Follow {
    pub(crate) target: String,
    pub(crate) source: String,
    pub(crate) word: u64,
    pub(crate) shift: u32,
    pub(crate) mask: u64,
    pub(crate) scale: u64,
    pub(crate) len: u64,
    /// Elements of `source` and the bytes between them (1, 0 unless given).
    pub(crate) count: u64,
    pub(crate) stride: u64,
    pub(crate) pick: Option<Pick>,
}

/// The most elements one follow repeats over.
#[cfg(feature = "diagnostics")]
pub(crate) const FOLLOW_ELEMENTS: u64 = 1 << 16;

/// The heap pick of a [`Follow`]: the user data's index, the mask that
/// gives the heap slot, and the shift and mask that give the element.
#[cfg(feature = "diagnostics")]
pub(crate) struct Pick {
    pub(crate) user: u32,
    pub(crate) slot_mask: u64,
    pub(crate) shift: u32,
    pub(crate) element_mask: u64,
}

/// The most bytes one follow reads, over all its elements (a ring of
/// records: the sea's patch records are 361,200 bytes, its 496-byte
/// entries at s1+32 719,200).
#[cfg(feature = "diagnostics")]
pub(crate) const FOLLOW_MOST: u64 = 1 << 20;

/// `XIAOHU_DUMP_DRAW_BYTES=<hash>[:<follow>...][,...]`, parsed once.
#[cfg(feature = "diagnostics")]
fn bytes_switch() -> &'static [BytesWanted] {
    static WANTED: std::sync::OnceLock<Vec<BytesWanted>> = std::sync::OnceLock::new();
    WANTED.get_or_init(|| {
        let text = std::env::var("XIAOHU_DUMP_DRAW_BYTES").unwrap_or_default();
        let view = |v: &str| {
            let number = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
            v.strip_prefix("root").is_some_and(number)
                || v.strip_prefix('u').is_some_and(number)
                || v.strip_prefix('s').and_then(|r| r.split_once('+')).is_some_and(|(a, b)| number(a) && number(b))
        };
        let follow = |f: &str| -> Option<Follow> {
            let (f, count, stride) = match f.split_once('^') {
                Some((f, repeat)) => {
                    let (count, stride) = repeat.split_once('/')?;
                    let count = count.parse::<u64>().ok().filter(|&c| c != 0)?.min(FOLLOW_ELEMENTS);
                    (f, count, stride.parse::<u64>().ok()?)
                }
                None => (f, 1, 0),
            };
            let (f, len) = match f.split_once('#') {
                Some((f, len)) => (f, len.parse::<u64>().ok().filter(|&l| l != 0)?.min(FOLLOW_MOST)),
                None => (f, 64),
            };
            let (target, rest) = f.split_once('@')?;
            if target == "heap" {
                let (rest, scale) = rest.split_once('*').unwrap_or((rest, "1"));
                let (user, rest) = rest.strip_prefix('u')?.split_once('&')?;
                let (slot_mask, rest) = rest.split_once(">>")?;
                let (shift, element_mask) = rest.split_once('&')?;
                if count != 1 {
                    return None;
                }
                return Some(Follow {
                    target: target.to_owned(),
                    source: format!("u{user}"),
                    word: 0,
                    shift: 0,
                    mask: u64::from(u32::MAX),
                    scale: scale.parse().ok()?,
                    len,
                    count,
                    stride,
                    pick: Some(Pick {
                        user: user.parse().ok()?,
                        slot_mask: slot_mask.parse().ok()?,
                        shift: shift.parse().ok().filter(|&s| s < 32)?,
                        element_mask: element_mask.parse().ok()?,
                    }),
                });
            }
            let (source, rest) = rest.rsplit_once('.')?;
            let (rest, scale) = rest.split_once('*').unwrap_or((rest, "1"));
            let (rest, mask) = match rest.split_once('&') {
                Some((rest, mask)) => (rest, mask.parse().ok()?),
                None => (rest, u64::from(u32::MAX)),
            };
            let (word, shift) = match rest.split_once(">>") {
                Some((word, shift)) => (word, shift.parse().ok().filter(|&s| s < 32)?),
                None => (rest, 0),
            };
            let follow = Follow {
                target: target.to_owned(),
                source: source.to_owned(),
                word: word.parse().ok()?,
                shift,
                mask,
                scale: scale.parse().ok()?,
                len,
                count,
                stride,
                pick: None,
            };
            ((target == "slot" || view(target)) && view(source)).then_some(follow)
        };
        let mut out = Vec::new();
        for entry in text.split(',').map(str::trim).filter(|e| !e.is_empty()) {
            let mut parts = entry.split(':');
            let hash = parts.next().unwrap_or_default().to_ascii_lowercase();
            let mut follows = Vec::new();
            for f in parts {
                match follow(f) {
                    Some(f) => follows.push(f),
                    None => tracing::warn!(
                        entry,
                        follow = f,
                        "XIAOHU_DUMP_DRAW_BYTES: a follow is \
                         <view or slot>@<view>.<word>[>><shift>][&<mask>][*<scale>][#<bytes>][^<count>/<stride>], \
                         views s<slot>+<dword>, root<slot> or u<index>, or \
                         heap@u<index>&<slot mask>>><shift>&<element mask>[*<scale>][#<bytes>] (numbers decimal); \
                         this one is left out"
                    ),
                }
            }
            out.push(BytesWanted { hash, follows });
        }
        if !out.is_empty() {
            tracing::debug!(
                programs = out.len(),
                "XIAOHU_DUMP_DRAW_BYTES: in dumped frames, the draws of these programs get the first bytes of each \
                 buffer they read, host copy and title memory, in frame-<n>-bytes.txt"
            );
        }
        out
    })
}

/// The entries of `XIAOHU_DUMP_DRAW_BYTES`, in a frame whose targets are
/// dumped; `None` otherwise (and always with the switch unset).
#[cfg(feature = "diagnostics")]
pub(crate) fn bytes_wanted() -> Option<&'static [BytesWanted]> {
    let wanted = bytes_switch();
    (!wanted.is_empty() && dumped(crate::queue::presented() + 1)).then_some(wanted)
}

/// Bytes read of a view, at most: a pass's whole block of constants (the
/// exposure programs' is 1392 bytes, its switches from byte 0x3f0 on).
#[cfg(feature = "diagnostics")]
pub(crate) const BYTES_SLOT: u64 = 2048;
/// Slots of the readback buffer of [`draw_bytes`] (8 MiB).
#[cfg(feature = "diagnostics")]
const BYTES_SLOTS: u64 = 1 << 12;

/// A view [`draw_bytes`] is to read: its name and kind (`s1+8 srv`), the
/// title address and the bytes to read there (at most [`BYTES_SLOT`]),
/// what else to say of it, and where the host holds the bytes (buffer,
/// offset, what the buffer is, the bytes of the view's memory it holds
/// from there) or why that is not read.
#[cfg(feature = "diagnostics")]
pub(crate) struct ByteView {
    pub(crate) label: String,
    pub(crate) address: u64,
    pub(crate) len: u64,
    pub(crate) note: String,
    pub(crate) host: Result<(ID3D12Resource, u64, String, u64), String>,
}

/// A view as read: the title's bytes (none: unreadable), and the host's
/// slot and bytes copied there with what the buffer is, or why not.
#[cfg(feature = "diagnostics")]
struct ByteRead {
    label: String,
    address: u64,
    len: u64,
    note: String,
    title: Option<Vec<u8>>,
    host: Result<(u64, u64, String), String>,
}

/// The draws of the named programs in the dumped frames.
#[cfg(feature = "diagnostics")]
struct Bytes {
    buffer: ID3D12Resource,
    /// Slots handed out.
    next: u64,
    /// Per draw: frame, its line in the frame's operations, the stage,
    /// lines that are not views, its views.
    draws: Vec<(u64, u64, String, Vec<String>, Vec<ByteRead>)>,
    /// Views whose host bytes were not read for want of slots.
    full: u64,
}

#[cfg(feature = "diagnostics")]
static BYTE_READS: std::sync::Mutex<Option<Bytes>> = std::sync::Mutex::new(None);

/// With `XIAOHU_DUMP_DRAW_BYTES`, before a draw (line `op` of the frame's
/// operations) of `stage`: reads each of `views` in title memory now, and
/// records on `list` copies of the host's bytes into the readback buffer,
/// for `frame-<n>-bytes.txt` ([`dump_bytes`]). `notes`: lines to print
/// with the draw.
#[cfg(feature = "diagnostics")]
pub(crate) fn draw_bytes(
    list: &crate::host::HostList,
    op: u64,
    stage: String,
    notes: Vec<String>,
    views: Vec<ByteView>,
) {
    let window = crate::queue::presented() + 1;
    let frame = recorded(window).unwrap_or(window);
    let mut guard = BYTE_READS.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: BYTES_SLOT * BYTES_SLOTS,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let mut buffer: Option<ID3D12Resource> = None;
        let Some(host) = crate::host::host() else { return };
        // SAFETY: plain creation.
        let made = unsafe {
            host.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
        };
        let Some(buffer) = buffer.filter(|_| made.is_ok()) else {
            tracing::warn!("XIAOHU_DUMP_DRAW_BYTES: the readback buffer could not be made");
            return;
        };
        crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, &buffer);
        *guard = Some(Bytes { buffer, next: 0, draws: Vec::new(), full: 0 });
    }
    let Some(bytes) = guard.as_mut() else { return };
    let mut barrier = false;
    let mut reads = Vec::with_capacity(views.len());
    for v in views {
        let len = v.len.min(BYTES_SLOT);
        let mut title = vec![0u8; len as usize];
        let title = (v.address != 0 && crate::host::read_title(v.address as *const u8, &mut title)).then_some(title);
        let host = v.host.and_then(|(buffer, offset, what, held)| {
            // SAFETY: a live resource.
            let width = unsafe { buffer.GetDesc() }.Width;
            // No further than the buffer, nor than what it holds of the
            // view's memory (past that are another copy's bytes).
            let n = len.min(width.saturating_sub(offset)).min(held);
            if n == 0 {
                return Err(format!("{what}: offset {offset:#x} past its end ({width:#x}), or nothing held there"));
            }
            if bytes.next >= BYTES_SLOTS {
                bytes.full += 1;
                return Err(format!("{what}: no room left in the readback buffer"));
            }
            let slot = bytes.next;
            bytes.next += 1;
            // What shaders of the list wrote before, first.
            if !barrier {
                crate::barriers::wait(list, crate::barriers::Wait::Dump);
                barrier = true;
            }
            // SAFETY: an open list; both buffers live, the ranges inside
            // them (cut above).
            crate::barriers::drop_covered::work(list);
            crate::barriers::dirty_stages::mark_copy(list);
            unsafe { list.list.CopyBufferRegion(&bytes.buffer, slot * BYTES_SLOT, &buffer, offset, n) };
            Ok((slot, n, format!("{what}+{offset:#x}")))
        });
        reads.push(ByteRead { label: v.label, address: v.address, len, note: v.note, title, host });
    }
    bytes.draws.push((frame, op, stage, notes, reads));
}

/// At the present of frame `frame`, every submission having run: writes
/// `frame-<n>-bytes.txt`, per draw [`draw_bytes`] noted (by its line in
/// `frame-<n>-ops.txt`) each view's bytes in title memory and in the host's
/// copy, marked where the two differ, and logs the counts.
#[cfg(feature = "diagnostics")]
fn dump_bytes(frame: u64) {
    use std::fmt::Write as _;
    use std::io::Write as _;
    let mut guard = BYTE_READS.lock().unwrap_or_else(|e| e.into_inner());
    let (Some(bytes), Some(folder)) = (guard.as_mut(), folder()) else { return };
    let (mut mine, later): (Vec<_>, Vec<_>) = bytes.draws.drain(..).partition(|d| d.0 <= frame);
    bytes.draws = later;
    let full = std::mem::take(&mut bytes.full);
    let used = bytes.next;
    if bytes.draws.is_empty() {
        bytes.next = 0;
    }
    if mine.is_empty() {
        return;
    }
    mine.sort_by_key(|d| d.1);
    let mut data = std::ptr::null_mut();
    // SAFETY: the copies finished; the mapping spans the slots handed out.
    let host: &[u8] = unsafe {
        if bytes.buffer.Map(0, None, Some(&mut data)).is_err() {
            tracing::warn!(frame, "XIAOHU_DUMP_DRAW_BYTES: the readback buffer could not be mapped");
            return;
        }
        std::slice::from_raw_parts(data.cast::<u8>(), (BYTES_SLOT * used) as usize)
    };
    let words = |b: &[u8]| {
        let mut s = String::new();
        for w in b.chunks(4) {
            match <[u8; 4]>::try_from(w) {
                Ok(w) => {
                    let _ = write!(s, " {:08x}", u32::from_le_bytes(w));
                }
                Err(_) => {
                    s.push(' ');
                    for byte in w {
                        let _ = write!(s, "{byte:02x}");
                    }
                }
            }
        }
        s
    };
    let (mut views, mut unread, mut untitled, mut differ) = (0u64, 0u64, 0u64, 0u64);
    let mut text = String::new();
    for (_, op, stage, notes, reads) in &mine {
        let _ = writeln!(text, "op {op} stage {stage}");
        for n in notes {
            let _ = writeln!(text, "  {n}");
        }
        for r in reads {
            views += 1;
            let ours = r.host.as_ref().ok().map(|&(slot, n, _)| {
                let at = (slot * BYTES_SLOT) as usize;
                &host[at..at + n as usize]
            });
            let _ = write!(text, "  {} {:#x} {} bytes", r.label, r.address, r.len);
            if !r.note.is_empty() {
                let _ = write!(text, " ({})", r.note);
            }
            match (&r.title, ours, &r.host) {
                (Some(title), Some(ours), Ok((_, _, what))) => {
                    let common = title.len().min(ours.len());
                    let different = (0..common).filter(|&i| title[i] != ours[i]).count();
                    if different == 0 {
                        let cut = if ours.len() < title.len() { " (host cut at the end of what it holds)" } else { "" };
                        let _ = writeln!(text, " host {what}: same{cut}\n    both {}", words(title));
                    } else {
                        differ += 1;
                        let _ = writeln!(
                            text,
                            " host {what}: DIFFERS ({different} of {common} bytes)\n    title{}\n    host {}",
                            words(title),
                            words(ours)
                        );
                    }
                }
                (title, ours, host) => {
                    let host_what = match host {
                        Ok((_, _, what)) => format!("host {what}"),
                        Err(why) => {
                            unread += 1;
                            format!("host not read: {why}")
                        }
                    };
                    if title.is_none() {
                        untitled += 1;
                    }
                    let _ = writeln!(text, " {host_what}; title {}", if title.is_some() { "read" } else { "unreadable" });
                    if let Some(title) = title {
                        let _ = writeln!(text, "    title{}", words(title));
                    }
                    if let Some(ours) = ours {
                        let _ = writeln!(text, "    host {}", words(ours));
                    }
                }
            }
        }
    }
    // SAFETY: mapped above.
    unsafe { bytes.buffer.Unmap(0, None) };
    let draws = mine.len();
    tracing::debug!(
        frame,
        draws,
        views,
        host_not_read = unread,
        title_unreadable = untitled,
        differ,
        no_room = full,
        "draw bytes (XIAOHU_DUMP_DRAW_BYTES): draws and views recorded, views whose host bytes could not be read, \
         whose title bytes could not, and whose two copies differ"
    );
    let Ok(mut file) = std::fs::File::create(folder.join(format!("frame-{frame}-bytes.txt"))) else { return };
    let _ = writeln!(
        file,
        "draw bytes (XIAOHU_DUMP_DRAW_BYTES): per draw (its line in frame-{frame}-ops.txt), the first bytes of each \
         buffer its program reads: title memory when the draw was recorded, the host copy read back on the draw's \
         list before it; words are 32-bit little-endian. The host copy is the one the layer's lookup gives now: a \
         host slot made earlier from another copy, or left null, is not seen here. A `slot@` line says what the host's \
         view heap slot at an index the title's words give holds when the draw is recorded (NULL: no resource, reads \
         zeros); slots waiting for a texture's host copy are made later, at submission\n{draws} draws, {views} views, {unread} host not read, \
         {untitled} title unreadable, {differ} differ, {full} not read for want of room"
    );
    let _ = file.write_all(text.as_bytes());
}

/// The grid [`probe_cells`] reads: cells across and down. Cell `i` is the
/// pixel at ((2 (i mod 8) + 1) width / 16, (2 (i / 8) + 1) height / 12).
#[cfg(feature = "diagnostics")]
const CELLS: (u32, u32) = (8, 6);
/// Pixels the readback buffer of [`probe_cells`] holds (512 bytes each).
#[cfg(feature = "diagnostics")]
const CELL_SLOTS: u64 = 1 << 20;

/// What the draws of the dumped frames did to a grid of pixels of their
/// first target.
#[cfg(feature = "diagnostics")]
struct Cells {
    buffer: ID3D12Resource,
    /// Slots handed out.
    next: u64,
    /// Per draw: frame, its line in the frame's operations, the target,
    /// the grid's first slot before the draw and after it.
    draws: Vec<(u64, u64, usize, u64, u64)>,
    /// Draws not read for want of slots.
    full: u64,
}

#[cfg(feature = "diagnostics")]
static CELL_READS: std::sync::Mutex<Option<Cells>> = std::sync::Mutex::new(None);

/// With `XIAOHU_DUMP_TARGETS`, in a listed frame: records copies of a grid
/// of pixels of `texture` (a bound render target of 8-bit colour, level 0)
/// into the readback buffer, and gives the grid's first slot. Called before
/// and after a draw, the two say which of the grid's pixels the draw
/// changed ([`cells_of_draw`]): the draw that put something where nothing
/// should be is then named in `frame-<n>-cells.txt`.
#[cfg(feature = "diagnostics")]
pub(crate) fn probe_cells(list: &ID3D12GraphicsCommandList, texture: &ID3D12Resource) -> Option<u64> {
    if !dumped(crate::queue::presented() + 1) {
        return None;
    }
    // SAFETY: a live resource.
    let d = unsafe { texture.GetDesc() };
    if !matches!(d.Format.0, 27..=29 | 87 | 90 | 91)
        || d.SampleDesc.Count != 1
        || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || d.Width < 64
        || d.Height < 64
    {
        return None;
    }
    let n = u64::from(CELLS.0 * CELLS.1);
    let (buffer, base) = {
        let mut cells = CELL_READS.lock().unwrap_or_else(|e| e.into_inner());
        if cells.is_none() {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: SLOT * CELL_SLOTS,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            let mut buffer: Option<ID3D12Resource> = None;
            // SAFETY: plain creation.
            unsafe {
                crate::host::host()?
                    .device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut buffer,
                    )
                    .ok()?;
            }
            crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, buffer.as_ref()?);
            *cells = Some(Cells { buffer: buffer?, next: 0, draws: Vec::new(), full: 0 });
        }
        let cells = cells.as_mut()?;
        if cells.next + n > CELL_SLOTS {
            cells.full += 1;
            return None;
        }
        cells.next += n;
        (cells.buffer.clone(), cells.next - n)
    };
    const RENDER_TARGET: u32 = 0x4;
    // The target is bound, so in the render target layout.
    let [read, back] = crate::barriers::read_first(texture, RENDER_TARGET, false)?;
    // SAFETY: an open list; locations naming live resources.
    unsafe {
        crate::barriers::record_textures(list, &[read]);
        for i in 0..CELLS.0 * CELLS.1 {
            let (x, y) = (
                (2 * (i % CELLS.0) + 1) * d.Width as u32 / (2 * CELLS.0),
                (2 * (i / CELLS.0) + 1) * d.Height / (2 * CELLS.1),
            );
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: SLOT * (base + u64::from(i)),
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: d.Format,
                            Width: 1,
                            Height: 1,
                            Depth: 1,
                            RowPitch: 256,
                        },
                    },
                },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let pixel = D3D12_BOX { left: x, top: y, front: 0, right: x + 1, bottom: y + 1, back: 1 };
            list.CopyTextureRegion(&to, 0, 0, 0, &from, Some(&pixel));
        }
        crate::barriers::record_textures(list, &[back]);
    }
    Some(base)
}

/// Notes a draw (line `op` of the frame's operations) into `target` whose
/// grid was read into the slots from `before` and, after it, from `after`.
#[cfg(feature = "diagnostics")]
pub(crate) fn cells_of_draw(op: u64, target: usize, before: u64, after: u64) {
    let window = crate::queue::presented() + 1;
    let frame = recorded(window).unwrap_or(window);
    if let Some(cells) = CELL_READS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        cells.draws.push((frame, op, target, before, after));
    }
}

/// At the present of frame `frame`, every submission having run: writes
/// `frame-<n>-cells.txt`, one line per draw that changed a pixel of the
/// grid (its line in `frame-<n>-ops.txt`, the target, each changed cell as
/// `cell:before>after`, bytes in memory order).
#[cfg(feature = "diagnostics")]
fn dump_cells(frame: u64) {
    use std::io::Write;
    let mut guard = CELL_READS.lock().unwrap_or_else(|e| e.into_inner());
    let (Some(cells), Some(folder)) = (guard.as_mut(), folder()) else { return };
    let (mine, later): (Vec<_>, Vec<_>) = cells.draws.drain(..).partition(|d| d.0 <= frame);
    cells.draws = later;
    let full = std::mem::take(&mut cells.full);
    let used = cells.next;
    if cells.draws.is_empty() {
        cells.next = 0;
    }
    if mine.is_empty() {
        return;
    }
    let Ok(mut file) = std::fs::File::create(folder.join(format!("frame-{frame}-cells.txt"))) else { return };
    let mut data = std::ptr::null_mut();
    // SAFETY: the copies finished; the mapping spans the slots handed out.
    unsafe {
        if cells.buffer.Map(0, None, Some(&mut data)).is_err() {
            return;
        }
        let bytes = std::slice::from_raw_parts(data.cast::<u8>(), (SLOT * used) as usize);
        let at = |slot: u64| {
            let o = (SLOT * slot) as usize;
            u32::from_be_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
        };
        let _ = writeln!(
            file,
            "grid {}x{} of each draw's first target; {} draws read, {} not for want of slots",
            CELLS.0,
            CELLS.1,
            mine.len(),
            full
        );
        for &(_, op, target, before, after) in &mine {
            let changed: Vec<String> = (0..u64::from(CELLS.0 * CELLS.1))
                .filter(|&i| at(before + i) != at(after + i))
                .map(|i| format!("{i}:{:08x}>{:08x}", at(before + i), at(after + i)))
                .collect();
            if !changed.is_empty() {
                let _ = writeln!(file, "{op} {target:#x} {}", changed.join(" "));
            }
        }
        cells.buffer.Unmap(0, None);
    }
}

#[cfg(feature = "diagnostics")]
fn dump_one(
    host: &crate::host::Host,
    copy: &crate::resource::HostTexture,
    frame: u64,
    i: usize,
    resource: crate::object::This,
    d: &D3D12_RESOURCE_DESC,
) {
    let Ok(list) = host.new_list() else { return };
    let texture = &copy.texture;
    // Every submission has run: the texture is in the layouts they left,
    // and the dump's list takes it to where a copy reads it and back.
    let (there, back) = crate::barriers::bracket(copy, crate::barriers::ACCESS_COPY_SOURCE);
    let read = {
        crate::barriers::record_textures(&list.list, &there);
        let read = read_back(&host.device, &list.list, texture);
        // The stencil plane of a depth-stencil target, which the title's
        // lighting reads (material class in the low bits; 0x08 "inside a
        // room", which the lamps of a room are multiplied by): the plane
        // after the depth plane of a one-level, one-slice texture.
        let stencil = (matches!(d.Format.0, 19..=22 | 44..=47)
            && d.MipLevels == 1
            && d.DepthOrArraySize == 1)
            .then(|| read_back_of(&host.device, &list.list, texture, 1))
            .flatten();
        crate::barriers::record_textures(&list.list, &back);
        (read, stencil)
    };
    let (read, stencil) = read;
    list.close();
    host.execute(&[&list]);
    if let Some((buffer, footprint)) = stencil {
        stencil_values(&buffer, &footprint, frame, resource);
    }
    let Some((buffer, footprint)) = read else { return };
    let f = footprint.Footprint;
    let mut data = std::ptr::null_mut();
    // SAFETY: the copy finished; the mapping spans the footprint's rows.
    unsafe {
        if buffer.Map(0, None, Some(&mut data)).is_err() {
            return;
        }
        let pitch = f.RowPitch as usize;
        let rows = std::slice::from_raw_parts(data.cast::<u8>(), pitch * f.Height as usize);
        // A 24-bit depth plane comes back as 32-bit words: which depth values
        // (low 24 bits) and which top bytes it holds, the most common first.
        if matches!(d.Format.0, 44..=47) {
            let mut depths = std::collections::HashMap::<u32, u32>::new();
            let mut tops = std::collections::HashMap::<u32, u32>::new();
            for y in 0..f.Height as usize {
                for x in 0..f.Width as usize {
                    let at = y * pitch + x * 4;
                    let w = u32::from_le_bytes(rows[at..at + 4].try_into().unwrap_or([0; 4]));
                    *depths.entry(w & 0xff_ffff).or_default() += 1;
                    *tops.entry(w >> 24).or_default() += 1;
                }
            }
            let most = |m: std::collections::HashMap<u32, u32>| {
                let mut v: Vec<(u32, u32)> = m.into_iter().collect();
                v.sort_by_key(|e| std::cmp::Reverse(e.1));
                (v.len(), v.into_iter().take(12).collect::<Vec<_>>())
            };
            tracing::debug!(?resource, depths = ?most(depths), top_bytes = ?most(tops), "capture: a 24-bit depth plane's values (value, texels)");
        }
        if let Some(rgba) = to_rgba(f.Format.0 as u32, f.Width as usize, f.Height as usize, pitch, rows) {
            let name = format!(
                "frame-{frame}-{i:02}-{resource:?}-{}x{}-f{}",
                d.Width, d.Height, d.Format.0
            );
            save_as(&name, f.Width, f.Height, f.Width as usize * 4, false, &rgba);
        } else {
            tracing::debug!(format = f.Format.0, ?resource, "capture: a target not dumped, for its format");
        }
        buffer.Unmap(0, None);
    }
}

#[cfg(feature = "diagnostics")]
/// Logs which values a stencil plane read back by [`read_back_of`] holds
/// (the most common first), how many texels have each of its bits, and the
/// box of the texels with bit 3 (0x08).
fn stencil_values(
    buffer: &ID3D12Resource,
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    frame: u64,
    resource: crate::object::This,
) {
    let f = footprint.Footprint;
    let (w, h, pitch) = (f.Width as usize, f.Height as usize, f.RowPitch as usize);
    let mut data = std::ptr::null_mut();
    // SAFETY: the copy finished; the mapping spans the footprint's rows of
    // one byte a texel, the last row without its padding.
    unsafe {
        if h == 0 || w == 0 || buffer.Map(0, None, Some(&mut data)).is_err() {
            return;
        }
        let rows = std::slice::from_raw_parts(data.cast::<u8>(), pitch * (h - 1) + w);
        let mut values = [0u32; 256];
        let mut bits = [0u32; 8];
        // Left, top, right, bottom of the texels with bit 3.
        let mut inside = [u32::MAX, u32::MAX, 0, 0];
        for y in 0..h {
            for (x, &v) in rows[y * pitch..y * pitch + w].iter().enumerate() {
                values[usize::from(v)] += 1;
                for (bit, count) in bits.iter_mut().enumerate() {
                    *count += u32::from(v >> bit & 1);
                }
                if v & 8 != 0 {
                    inside = [
                        inside[0].min(x as u32),
                        inside[1].min(y as u32),
                        inside[2].max(x as u32),
                        inside[3].max(y as u32),
                    ];
                }
            }
        }
        let mut most: Vec<(usize, u32)> = values
            .iter()
            .copied()
            .enumerate()
            .filter(|v| v.1 != 0)
            .collect();
        most.sort_by_key(|v| std::cmp::Reverse(v.1));
        most.truncate(16);
        tracing::debug!(
            frame,
            ?resource,
            width = w,
            height = h,
            values = ?most,
            texels_with_bit = ?bits,
            bit3_box = ?inside,
            "capture: a stencil plane's values (value, texels)"
        );
        buffer.Unmap(0, None);
    }
}

#[cfg(feature = "diagnostics")]
fn half(h: u16) -> f32 {
    let (sign, exp, man) = ((h >> 15) as u32, ((h >> 10) & 0x1f) as i32, (h & 0x3ff) as f32);
    let v = match exp {
        0 => man * 2f32.powi(-24),
        31 if man == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        e => (1.0 + man / 1024.0) * 2f32.powi(e - 15),
    };
    if sign == 1 { -v } else { v }
}

#[cfg(feature = "diagnostics")]
/// A float packed in `bits` with a 5-bit exponent and `man` mantissa bits
/// (the 11- and 10-bit floats of R11G11B10).
fn small_float(bits: u32, man: u32) -> f32 {
    let (exp, m) = ((bits >> man) & 0x1f, (bits & ((1 << man) - 1)) as f32);
    match exp {
        0 => m / (1 << man) as f32 * 2f32.powi(-14),
        31 if m == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        e => (1.0 + m / (1 << man) as f32) * 2f32.powi(e as i32 - 15),
    }
}

#[cfg(feature = "diagnostics")]
/// Rows of a host format as 8-bit RGBA: 8-bit color as is, everything else
/// as channel values scaled so the largest finite one is white (single
/// channels: lowest black, highest white, as grey). `None` for formats not
/// handled.
fn to_rgba(format: u32, w: usize, h: usize, pitch: usize, rows: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(w * h * 4);
    let px = |x: usize, y: usize, n: usize| &rows[y * pitch + x * n..][..n];
    let u16_at = |b: &[u8], i: usize| u16::from_le_bytes([b[2 * i], b[2 * i + 1]]);
    let u32_at = |b: &[u8], i: usize| u32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap_or([0; 4]));
    // Channel values as floats, then scaled.
    type Decode = Box<dyn Fn(&[u8]) -> [f32; 3]>;
    let (n, decode): (usize, Decode) = match format {
        27..=32 => {
            for y in 0..h {
                for x in 0..w {
                    let p = px(x, y, 4);
                    out.extend([p[0], p[1], p[2], 255]);
                }
            }
            return Some(out);
        }
        // B8G8R8A8 and B8G8R8X8 (89 is R10G10B10_XR_BIAS_A2, below).
        87 | 88 | 90..=93 => {
            for y in 0..h {
                for x in 0..w {
                    let p = px(x, y, 4);
                    out.extend([p[2], p[1], p[0], 255]);
                }
            }
            return Some(out);
        }
        // B5G6R5, B5G5R5A1 and B4G4R4A4 store blue in the low bits.
        85 | 86 | 115 => {
            let (rb_bits, green_bits) = match format {
                85 => (5, 6),
                86 => (5, 5),
                _ => (4, 4),
            };
            let unorm8 = |value: u16, bits: u32| {
                let max = (1u16 << bits) - 1;
                (((value & max) * 255 + max / 2) / max) as u8
            };
            for y in 0..h {
                for x in 0..w {
                    let word = u16_at(px(x, y, 2), 0);
                    out.extend([
                        unorm8(word >> (rb_bits + green_bits), rb_bits),
                        unorm8(word >> rb_bits, green_bits),
                        unorm8(word, rb_bits),
                        255,
                    ]);
                }
            }
            return Some(out);
        }
        23..=25 | 89 => (4, Box::new(move |b| {
            let v = u32_at(b, 0);
            [(v & 0x3ff) as f32, (v >> 10 & 0x3ff) as f32, (v >> 20 & 0x3ff) as f32]
        })),
        26 => (4, Box::new(move |b| {
            let v = u32_at(b, 0);
            [small_float(v & 0x7ff, 6), small_float(v >> 11 & 0x7ff, 6), small_float(v >> 22, 5)]
        })),
        9..=10 => (8, Box::new(move |b| [half(u16_at(b, 0)), half(u16_at(b, 1)), half(u16_at(b, 2))])),
        11..=14 => (8, Box::new(move |b| [0, 1, 2].map(|i| f32::from(u16_at(b, i))))),
        33..=34 => (4, Box::new(move |b| [half(u16_at(b, 0)), half(u16_at(b, 1)), 0.0])),
        1..=2 => (16, Box::new(move |b| {
            [0, 1, 2].map(|i| f32::from_bits(u32_at(b, i)))
        })),
        15..=16 => (8, Box::new(move |b| [f32::from_bits(u32_at(b, 0)), f32::from_bits(u32_at(b, 1)), 0.0])),
        35..=38 => (4, Box::new(move |b| [f32::from(u16_at(b, 0)), f32::from(u16_at(b, 1)), 0.0])),
        48..=52 => (2, Box::new(move |b| [f32::from(b[0]), f32::from(b[1]), 0.0])),
        // Single channels (and depth planes): shown as grey.
        39..=43 => (4, Box::new(move |b| [f32::from_bits(u32_at(b, 0)); 3])),
        19..=22 => (8, Box::new(move |b| [f32::from_bits(u32_at(b, 0)); 3])),
        44..=47 => (4, Box::new(move |b| [(u32_at(b, 0) & 0xff_ffff) as f32; 3])),
        53..=54 => (2, Box::new(move |b| [half(u16_at(b, 0)); 3])),
        55..=59 => (2, Box::new(move |b| [f32::from(u16_at(b, 0)); 3])),
        60..=65 => (1, Box::new(move |b| [f32::from(b[0]); 3])),
        _ => return None,
    };
    let values: Vec<[f32; 3]> = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .map(|(x, y)| decode(px(x, y, n)))
        .collect();
    let grey = matches!(format, 19..=22 | 39..=47 | 53..=65);
    let finite = values.iter().flatten().copied().filter(|v| v.is_finite());
    let (low, high) = if grey {
        finite.fold((f32::MAX, f32::MIN), |(l, h), v| (l.min(v), h.max(v)))
    } else {
        (0.0, finite.fold(0.0f32, f32::max))
    };
    let range = (high - low).max(1e-20);
    // How much of the target holds anything: a lit scene and one bright
    // lamp on black have the same highest value.
    let above = values.iter().filter(|v| v.iter().any(|c| c.is_finite() && *c > low)).count();
    let nonzero_percent = above as f32 * 100.0 / values.len().max(1) as f32;
    // Texels with a channel that is no number, and with an infinite one:
    // the range and the share above leave them out, and the picture shows
    // them white.
    let share = |of: fn(&f32) -> bool| {
        values.iter().filter(|v| v.iter().any(of)).count() as f32 * 100.0 / values.len().max(1) as f32
    };
    let (nan_percent, infinite_percent) = (share(|c| c.is_nan()), share(|c| c.is_infinite()));
    tracing::debug!(format, low, high, nonzero_percent, nan_percent, infinite_percent, "capture: a target's values");
    // Small float colour targets (the 1x1 luminance and exposure targets):
    // every texel's four channels as numbers. The picture has no alpha and
    // eight bits a channel.
    if matches!(format, 1..=2 | 9..=10) && w * h <= 16 {
        for y in 0..h {
            for x in 0..w {
                let b = px(x, y, n);
                let texel: [f32; 4] = if n == 16 {
                    [0, 1, 2, 3].map(|i| f32::from_bits(u32_at(b, i)))
                } else {
                    [0, 1, 2, 3].map(|i| half(u16_at(b, i)))
                };
                tracing::debug!(format, x, y, ?texel, "capture: a target's texel");
            }
        }
    }
    // R32_UINT targets hold packed light (the title reads them back as
    // R9G9B9E5): as floats their low, high and share above the lowest say
    // nothing. How many texels hold any bit, and the highest channel value
    // of the packed reading.
    if format == 42 {
        let (mut set, mut packed_high) = (0usize, 0f32);
        for y in 0..h {
            for x in 0..w {
                let v = u32_at(px(x, y, 4), 0);
                set += usize::from(v != 0);
                let scale = 2f32.powi((v >> 27) as i32 - 24);
                for k in 0..3 {
                    packed_high = packed_high.max((v >> (9 * k) & 0x1ff) as f32 * scale);
                }
            }
        }
        let nonzero_bits_percent = set as f32 * 100.0 / (w * h).max(1) as f32;
        tracing::debug!(format, nonzero_bits_percent, packed_high, "capture: a target's values as packed light");
        // The same words as plain numbers, by class. Tables of indices and
        // masks say nothing as floats or as packed light: in the title's
        // shadow-mask table 0 is a block in full shadow, a word up to 255
        // one value for the block, above that a block of the atlas, and all
        // ones a texel never written.
        let mut classes = [0usize; 6];
        let mut highest_below_ones = 0u32;
        for y in 0..h {
            for x in 0..w {
                let v = u32_at(px(x, y, 4), 0);
                classes[match v {
                    0 => 0,
                    1..=15 => 1,
                    16..=255 => 2,
                    256..=0x00ff_ffff => 3,
                    u32::MAX => 5,
                    _ => 4,
                }] += 1;
                if v != u32::MAX {
                    highest_below_ones = highest_below_ones.max(v);
                }
            }
        }
        tracing::debug!(
            format,
            width = w,
            height = h,
            zero = classes[0],
            one_to_15 = classes[1],
            to_255 = classes[2],
            to_24_bits = classes[3],
            larger = classes[4],
            all_ones = classes[5],
            highest_below_ones,
            "capture: a target's values as words"
        );
    }
    // Float colours (scene light) go through a cube root: scaled linearly,
    // a night scene under one lamp of 50 units came out all black.
    let curved = matches!(format, 1..=2 | 9..=10 | 26);
    for v in values {
        // What is no number is shown in a colour no scaled value takes
        // beside its neighbours: magenta for a texel with a NaN, cyan for
        // one with an infinity.
        if v.iter().any(|c| c.is_nan()) {
            out.extend([255, 0, 255, 255]);
            continue;
        }
        if v.iter().any(|c| c.is_infinite()) {
            out.extend([0, 255, 255, 255]);
            continue;
        }
        let c = v.map(|c| {
            let t = ((c - low) / range).clamp(0.0, 1.0);
            ((if curved { t.cbrt() } else { t }) * 255.0) as u8
        });
        out.extend([c[0], c[1], c[2], 255]);
    }
    Some(out)
}

#[cfg(feature = "diagnostics")]
/// Pixels per side of the grid [`probe`] reads.
const GRID: u32 = 4;
#[cfg(feature = "diagnostics")]
/// Bytes between the grid's pixels in the readback buffer (placement
/// alignment).
const SLOT: u64 = 512;

#[cfg(feature = "diagnostics")]
/// Whether [`probe`] may copy from a resource: a single-sampled,
/// non-degenerate TEXTURE2D of one of the 8-bit colour formats the grid's
/// 256-byte footprints name. The guards [`probe_cells`] applies before it
/// copies a pixel box: a multisampled, 3D or volume resource, or one under
/// 64 pixels on a side, is a validation error (device removal on strict
/// drivers) at `CopyTextureRegion`.
fn probeable(format: i32, samples: u32, dimension: i32, width: u64, height: u64) -> bool {
    matches!(format, 27..=29 | 87 | 90 | 91)
        && samples == 1
        && dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D.0
        && width >= 64
        && height >= 64
}

#[cfg(feature = "diagnostics")]
/// Records copies of a grid of pixels of `texture` (8-bit color, in the
/// copy-source state) into a readback buffer, to tell black frames.
pub(crate) fn probe(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
) -> Option<ID3D12Resource> {
    // SAFETY: a live resource.
    let d = unsafe { texture.GetDesc() };
    if !probeable(d.Format.0, d.SampleDesc.Count, d.Dimension.0, d.Width, d.Height as u64) {
        return None;
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: SLOT * u64::from(GRID * GRID),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let mut buffer: Option<ID3D12Resource> = None;
    // SAFETY: plain creation; an open list; locations naming live resources.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
            .ok()?;
        let buffer = buffer?;
        crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, &buffer);
        for i in 0..GRID * GRID {
            let (x, y) = (
                (2 * (i % GRID) + 1) * d.Width as u32 / (2 * GRID),
                (2 * (i / GRID) + 1) * d.Height / (2 * GRID),
            );
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: SLOT * u64::from(i),
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: d.Format,
                            Width: 1,
                            Height: 1,
                            Depth: 1,
                            RowPitch: 256,
                        },
                    },
                },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            };
            let pixel = D3D12_BOX {
                left: x,
                top: y,
                front: 0,
                right: x + 1,
                bottom: y + 1,
                back: 1,
            };
            list.CopyTextureRegion(&to, 0, 0, 0, &from, Some(&pixel));
        }
        Some(buffer)
    }
}

#[cfg(feature = "diagnostics")]
/// Whether every pixel [`probe`] read is (near) black.
pub(crate) fn black(buffer: &ID3D12Resource) -> bool {
    let mut data = std::ptr::null_mut();
    // SAFETY: the copies finished (every submission is waited for).
    unsafe {
        if buffer.Map(0, None, Some(&mut data)).is_err() {
            return false;
        }
        let bytes =
            std::slice::from_raw_parts(data.cast::<u8>(), (SLOT * u64::from(GRID * GRID)) as usize);
        let level = bytes
            .chunks(SLOT as usize)
            .flat_map(|pixel| pixel[..3].iter().copied())
            .max()
            .unwrap_or(0);
        buffer.Unmap(0, None);
        let mut levels = LEVELS.lock().unwrap_or_else(|e| e.into_inner());
        if levels.len() == 12 {
            levels.pop_front();
        }
        levels.push_back(level);
        level < 8
    }
}

#[cfg(feature = "diagnostics")]
/// The brightest probed channel of the last frames, oldest first: a fade
/// darkens over several, a glitch drops at once.
static LEVELS: std::sync::Mutex<std::collections::VecDeque<u8>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

#[cfg(feature = "diagnostics")]
pub(crate) fn recent_levels() -> Vec<u8> {
    let levels = LEVELS.lock().unwrap_or_else(|e| e.into_inner());
    levels.iter().copied().collect()
}

#[cfg(all(test, feature = "diagnostics"))]
mod probe_shape_tests {
    use super::probeable;

    const TEXTURE2D: i32 = 3;
    const TEXTURE1D: i32 = 2;
    const TEXTURE3D: i32 = 4;

    #[test]
    fn probe_rejects_shapes_copy_texture_region_cannot_read() {
        // Multisampled (SampleDesc.Count > 1).
        assert!(!probeable(27, 2, TEXTURE2D, 1920, 1080), "2x MSAA target");
        assert!(!probeable(27, 4, TEXTURE2D, 1920, 1080), "4x MSAA target");
        // Non-TEXTURE2D.
        assert!(!probeable(27, 1, TEXTURE1D, 1920, 1080), "1D texture");
        assert!(!probeable(27, 1, TEXTURE3D, 1920, 1080), "3D texture");
        assert!(!probeable(27, 1, 0, 1920, 1080), "buffer");
        // Degenerate extents (the pixel box would fall outside).
        assert!(!probeable(27, 1, TEXTURE2D, 63, 1080), "width 63");
        assert!(!probeable(27, 1, TEXTURE2D, 1920, 0), "height 0");
        assert!(!probeable(27, 1, TEXTURE2D, 0, 0), "zero-sized");
        // Formats outside the 8-bit colour set the footprints name.
        assert!(!probeable(0, 1, TEXTURE2D, 1920, 1080), "R32G32B32A32_FLOAT");
    }

    #[test]
    fn probe_still_accepts_single_sampled_texture2d_targets() {
        // The formats the pre-fix check accepted, single-sampled and at
        // least 64 on a side: still probed.
        for format in [27i32, 28, 29, 87, 90, 91] {
            assert!(probeable(format, 1, TEXTURE2D, 1920, 1080), "format {format}");
            assert!(probeable(format, 1, TEXTURE2D, 64, 64), "format {format} at 64x64");
        }
    }
}

#[cfg(test)]
mod cpui_capture_tests {
    #[test]
    fn cpui_capture_now_watcher_detects_preexisting_and_runtime_files_and_microbench() {
        use std::hint::black_box;
        use std::time::{Duration, Instant};

        let dir = std::env::temp_dir().join(format!("xiaohu-cap-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp capture dir");

        // 1. Pre-existing `now` file is caught and unlinked at start.
        let now_file = dir.join("now");
        std::fs::write(&now_file, b"1").expect("write preexisting now");
        let watcher = super::NowWatcher::start(&dir);
        assert!(watcher.active, "watcher should arm on existing dir");
        assert!(watcher.take(), "preexisting now must trigger once");
        assert!(!watcher.take(), "second take must be false");
        assert!(!now_file.exists(), "now file must be removed");

        // 2. Unrelated file creation does not trigger.
        let other = dir.join("frame-1.png");
        std::fs::write(&other, b"png").expect("write sibling");
        std::thread::sleep(Duration::from_millis(20));
        assert!(!watcher.take(), "unrelated file must not trigger");

        // 3. Runtime `now` creation triggers asynchronously and removes file.
        std::fs::write(&now_file, b"2").expect("write runtime now");
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut saw = false;
        while Instant::now() < deadline {
            if watcher.take() {
                saw = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(saw, "runtime now file must trigger watcher");
        assert!(!now_file.exists(), "runtime now file must be removed");
        assert!(!watcher.take(), "must not double-trigger");

        // 4. Microbenchmark: legacy remove_file(dir.join("now")) vs watcher.take()
        let legacy_iters = 500u64;
        let t0 = Instant::now();
        let mut legacy_hits = 0u64;
        for _ in 0..legacy_iters {
            if std::fs::remove_file(black_box(&dir).join("now")).is_ok() {
                legacy_hits += 1;
            }
        }
        let legacy_ns = t0.elapsed().as_nanos() as f64 / legacy_iters as f64;
        black_box(legacy_hits);

        let fast_iters = 200_000u64;
        let t1 = Instant::now();
        let mut fast_hits = 0u64;
        for _ in 0..fast_iters {
            if black_box(&watcher).take() {
                fast_hits += 1;
            }
        }
        let fast_ns = t1.elapsed().as_nanos() as f64 / fast_iters as f64;
        black_box(fast_hits);
        eprintln!(
            "CPUI_BENCH capture_now_watch: legacy={legacy_ns:.1} ns/call fast={fast_ns:.2} ns/call ({:.1}x)",
            legacy_ns / fast_ns.max(0.01)
        );

        watcher.stop();
        std::thread::sleep(Duration::from_millis(10));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, feature = "diagnostics"))]
mod packed_bgr_tests {
    #[test]
    fn packed_bgr_targets_preserve_color_and_skip_row_padding() {
        // Each 2x2 target has red, green, blue and a mixed color. The first
        // row has a padding word, and alpha bits do not affect the RGB dump.
        for (format, words, mixed) in [
            (85, [0xf800u16, 0x07e0, 0x001f, 0x8408], [132, 130, 66, 255]),
            (86, [0x7c00, 0x03e0, 0x801f, 0xc208], [132, 132, 66, 255]),
            (115, [0x0f00, 0x00f0, 0xf00f, 0xf841], [136, 68, 17, 255]),
        ] {
            let [red, green, blue, blend] = words;
            let rows = [red, green, 0xcafe, blue, blend]
                .map(u16::to_le_bytes)
                .concat();
            let expected = [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255], mixed].concat();
            assert_eq!(
                super::to_rgba(format, 2, 2, 6, &rows),
                Some(expected),
                "format {format}"
            );
        }
    }
}

#[cfg(test)]
mod hdr_capture_tests {
    use super::{CICP_HDR10, png_bytes, rows_1010102, rows_1010102_deep};
    use crate::hdrshot::{Tonemap, nits_to_pq};

    fn word(r: u32, g: u32, b: u32) -> u32 {
        r | (g << 10) | (b << 20) | (0b11 << 30)
    }

    #[test]
    fn sdr_png_layout_is_unchanged() {
        // 8-bit RGB, no cICP: IHDR straight after the signature, then IDAT.
        let raw = [0u8, 10, 20, 30];
        let png = png_bytes(1, 1, 8, None, &raw);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(&png[16..29], &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]);
        assert_eq!(&png[37..41], b"IDAT");
        assert!(!png.windows(4).any(|w| w == b"cICP"));
    }

    #[test]
    fn hdr_raw_png_is_16_bit_and_tagged() {
        let png = png_bytes(1, 1, 16, Some(CICP_HDR10), &rows_1010102_deep(&[word(0x3ff, 0, 0x200)], 1));
        assert_eq!(&png[24..26], &[16, 2]);
        assert_eq!(&png[37..41], b"cICP");
        assert_eq!(&png[41..45], &[9, 16, 0, 1]);
        assert_eq!(rows_1010102_deep(&[word(0x3ff, 0, 0x200)], 1), vec![0, 0xff, 0xff, 0, 0, 0x80, 0x20]);
    }

    #[test]
    fn hdr_rows_are_tone_mapped_and_sdr_rows_kept() {
        let pw = (nits_to_pq(150.0) * 1023.0).round() as u32;
        let words = [word(0, 0, 0), word(pw, pw, pw), word(0x3ff, 0x3ff, 0x3ff), word(0x200, 0x100, 0x004)];
        let t = Tonemap::new(150.0);
        let hdr = rows_1010102(&words, 2, Some(&t));
        assert_eq!(hdr.len(), 2 * (1 + 2 * 3));
        assert_eq!(hdr[0], 0);
        assert_eq!(&hdr[1..4], &[0, 0, 0]);
        assert!((241..=245).contains(&hdr[4]), "paper white -> {}", hdr[4]);
        assert!(hdr[8] >= 253);
        // The same codes as SDR: the top 8 bits.
        let sdr = rows_1010102(&words, 2, None);
        assert_eq!(&sdr[7..14], &[0, 0xff, 0xff, 0xff, 0x80, 0x40, 0x01]);
    }
}

#[cfg(test)]
mod png_tests {
    use super::{
        CaptureFrame, CapturePlan, CapturePolicy, MAX_FULL_RAW_BYTES, MAX_IN_FLIGHT_RAW_BYTES,
        WriterBudget, full_size, png_rows, raw_byte_len, resolve_capture_plan, save_as_with,
        saved_size, take_warn_once,
    };
    use std::path::Path;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    /// A picture `width`x`height` read back with `pitch`-byte rows (the
    /// padding 0xee): pixel (x, y) is B = 10y + x, G = 100 + 10y + x,
    /// R = 200 + 10y + x, A = 255.
    fn picture(width: usize, height: usize, pitch: usize) -> Vec<u8> {
        let mut rows = vec![0xee; pitch * height];
        for y in 0..height {
            for x in 0..width {
                let v = (10 * y + x) as u8;
                rows[y * pitch + x * 4..][..4].copy_from_slice(&[v, 100 + v, 200 + v, 255]);
            }
        }
        rows
    }

    fn run_isolated_test(exact_test: &str, envs: &[(&str, Option<&str>)], label: &str) {
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        const CHILD_TIMEOUT: Duration = Duration::from_secs(20);
        const POLL_INTERVAL: Duration = Duration::from_millis(10);

        fn drain_pipe(mut pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                if let Err(err) = pipe.read_to_end(&mut buf) {
                    let _ = writeln!(buf, "<pipe read error: {err}>");
                }
                buf
            })
        }

        let mut command = Command::new(std::env::current_exe().expect("this test binary"));
        command
            .args(["--exact", exact_test, "--test-threads=1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for &(key, value) in envs {
            match value {
                Some(v) => {
                    command.env(key, v);
                }
                None => {
                    command.env_remove(key);
                }
            }
        }
        let mut child = command.spawn().expect("test binary started");
        let stdout_handle = drain_pipe(child.stdout.take().expect("piped child stdout"));
        let stderr_handle = drain_pipe(child.stderr.take().expect("piped child stderr"));

        let deadline = Instant::now() + CHILD_TIMEOUT;
        let status = loop {
            match child.try_wait().expect("poll isolated test child") {
                Some(status) => break Some(status),
                None if Instant::now() >= deadline => break None,
                None => std::thread::sleep(POLL_INTERVAL),
            }
        };

        let timeout_reap = if status.is_none() {
            let kill_res = child.kill();
            let wait_res = child.wait();
            Some((kill_res, wait_res))
        } else {
            None
        };

        let stdout = stdout_handle.join().unwrap_or_default();
        let stderr = stderr_handle.join().unwrap_or_default();
        let stdout_text = String::from_utf8_lossy(&stdout);
        let stderr_text = String::from_utf8_lossy(&stderr);
        let said = if stderr_text.is_empty() {
            stdout_text.into_owned()
        } else if stdout_text.is_empty() {
            stderr_text.into_owned()
        } else {
            format!("{stdout_text}\nstderr:\n{stderr_text}")
        };

        match status {
            Some(status) => assert!(
                status.success() && said.contains("1 passed;"),
                "{label} (status={status}):\n{said}"
            ),
            None => {
                let kind = format!("timed out after {CHILD_TIMEOUT:?} (reap={timeout_reap:?})");
                panic!("{label} {kind}:\n{said}");
            }
        }
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn picture_only_keeps_now_and_skips_operation_text() {
        const CHILD: &str = "TEST_XIAOHU_PICTURE_ONLY";
        if let Ok(mode) = std::env::var(CHILD) {
            // Frame 1 is listed. Its poll consumes 'now' and requests frame 3.
            assert!(super::listed(1));
            assert!(super::wanted(3));
            assert_eq!(super::dumped(1), mode == "all");
            assert_eq!(super::dumped(3), mode != "off");
            let mut formatted = false;
            super::op(0, || {
                formatted = true;
                "draw".to_owned()
            });
            assert_eq!(formatted, mode != "off");
            return;
        }
        let dir = std::env::temp_dir().join(format!("xiaohu-picture-only-{}", std::process::id()));
        std::fs::create_dir(&dir).expect("fresh capture folder");
        for (value, mode) in [
            (None, "default"),
            (Some("0"), "off"),
            (Some("off"), "off"),
            (Some("false"), "off"),
            (Some("1"), "all"),
        ] {
            std::fs::write(dir.join("now"), []).expect("request capture");
            run_isolated_test(
                "capture::png_tests::picture_only_keeps_now_and_skips_operation_text",
                &[
                    (CHILD, Some(mode)),
                    ("XIAOHU_CAPTURE", Some(dir.to_str().expect("capture path"))),
                    ("XIAOHU_CAPTURE_FRAMES", Some("1")),
                    ("XIAOHU_DUMP_TARGETS", value),
                ],
                mode,
            );
            assert!(!dir.join("now").exists());
            let ops = dir.join("frame-1-ops.txt");
            assert_eq!(ops.exists(), mode != "off");
            if ops.exists() {
                std::fs::remove_file(ops).expect("remove test operations");
            }
        }
        std::fs::remove_dir(dir).expect("empty capture folder");
    }

    fn run_switch_child(primary: Option<&str>, alias: Option<&str>, expected: bool) {
        const EXPECT_VAR: &str = "TEST_CAPTURE_FULL_EXPECT";
        let expect = if expected { "on" } else { "off" };
        run_isolated_test(
            "capture::png_tests::capture_full_switch_follows_on_words",
            &[
                (EXPECT_VAR, Some(expect)),
                ("XIAOHU_CAPTURE_FULL", primary),
                ("VICTORY_CAPTURE_FULL", alias),
            ],
            &format!("XIAOHU_CAPTURE_FULL={primary:?} VICTORY_CAPTURE_FULL={alias:?} expected {expected}"),
        );
    }

    #[test]
    fn capture_full_switch_follows_on_words() {
        const EXPECT_VAR: &str = "TEST_CAPTURE_FULL_EXPECT";
        if let Ok(expect) = std::env::var(EXPECT_VAR) {
            let want = match expect.as_str() {
                "on" => true,
                "off" => false,
                other => panic!("unexpected {EXPECT_VAR}={other:?}"),
            };
            crate::perf_flags::init_capture_full();
            assert_eq!(full_size(), want);
            return;
        }
        run_switch_child(None, None, false);
        for off in ["0", "off", "false"] {
            run_switch_child(Some(off), None, false);
        }
        for on in ["1", "on", "true"] {
            run_switch_child(Some(on), None, true);
        }
        run_switch_child(None, Some("1"), true);
        run_switch_child(None, Some("0"), false);
        run_switch_child(Some("0"), Some("1"), false);
    }

    #[test]
    fn full_size_saves_every_source_pixel_in_place() {
        // Non-square, rows padded past the pixels: no resampling, no flip,
        // no row cut short, and the padding never read as a pixel.
        let (w, h, raw) = png_rows(3, 2, 16, true, &picture(3, 2, 16), true)
            .expect("valid 3x2 full capture");
        assert_eq!((w, h), (3, 2));
        #[rustfmt::skip]
        assert_eq!(raw, [
            0, 200, 100, 0, 201, 101, 1, 202, 102, 2,
            0, 210, 110, 10, 211, 111, 11, 212, 112, 12,
        ]);
        // RGBA rows are taken as they are.
        let (_, _, raw) = png_rows(3, 2, 16, false, &picture(3, 2, 16), true)
            .expect("valid 3x2 RGBA capture");
        assert_eq!(&raw[..4], &[0, 0, 100, 200]);
    }

    #[test]
    fn half_size_saves_the_even_pixels_of_the_even_rows() {
        let (w, h, raw) = png_rows(4, 4, 20, true, &picture(4, 4, 20), false)
            .expect("valid 4x4 half capture");
        assert_eq!((w, h), (2, 2));
        #[rustfmt::skip]
        assert_eq!(raw, [
            0, 200, 100, 0, 202, 102, 2,
            0, 220, 120, 20, 222, 122, 22,
        ]);
    }

    #[test]
    fn half_size_keeps_every_other_row_and_full_size_every_row() {
        assert_eq!(saved_size(2560, 1440, false), Some((1280, 720, 2)));
        assert_eq!(saved_size(2560, 1440, true), Some((2560, 1440, 1)));
        // An odd size and a one-pixel picture never save as zero.
        assert_eq!(saved_size(1, 1, false), Some((1, 1, 2)));
        assert_eq!(saved_size(2561, 1441, false), Some((1280, 720, 2)));
    }

    #[test]
    fn zero_dimensions_are_rejected_without_clamping_or_underflow() {
        assert_eq!(saved_size(0, 1440, false), None);
        assert_eq!(saved_size(0, 1440, true), None);
        assert_eq!(saved_size(2560, 0, false), None);
        assert_eq!(saved_size(2560, 0, true), None);
        assert_eq!(saved_size(0, 0, false), None);
        assert_eq!(saved_size(0, 0, true), None);

        assert_eq!(png_rows(0, 4, 16, true, &[], false), None);
        assert_eq!(png_rows(0, 4, 16, true, &[], true), None);
        assert_eq!(png_rows(4, 0, 16, true, &[], false), None);
        assert_eq!(png_rows(4, 0, 16, true, &[], true), None);
        assert_eq!(png_rows(0, 0, 0, false, &[], true), None);
    }

    #[test]
    fn raw_byte_capacity_and_png_rows_reject_overflow_and_short_buffers() {
        assert_eq!(raw_byte_len(1920, 1080), Some((1920 * 3 + 1) * 1080));
        assert_eq!(raw_byte_len(u32::MAX, u32::MAX), None);
        assert_eq!(raw_byte_len(1 << 31, 1 << 31), None);

        assert_eq!(png_rows(u32::MAX, u32::MAX, 4, true, &[], true), None);
        assert_eq!(png_rows(u32::MAX, 1, 4, true, &[], true), None);
        assert_eq!(png_rows(4, 4, 16, true, &[0u8; 4], true), None);
    }

    #[test]
    fn oversized_full_capture_falls_back_to_half_size_and_respects_budget() {
        let qhd = resolve_capture_plan(
            2560,
            1440,
            true,
            MAX_FULL_RAW_BYTES,
            MAX_IN_FLIGHT_RAW_BYTES,
        );
        assert_eq!(
            qhd,
            Some(CapturePlan {
                width: 2560,
                height: 1440,
                step: 1,
                raw_bytes: (2560 * 3 + 1) * 1440,
                full: true,
            })
        );

        // 5K full exceeds 32 MiB raw cap, so it falls back to half size (2560x1440).
        let five_k = resolve_capture_plan(
            5120,
            2880,
            true,
            MAX_FULL_RAW_BYTES,
            MAX_IN_FLIGHT_RAW_BYTES,
        );
        assert_eq!(
            five_k,
            Some(CapturePlan {
                width: 2560,
                height: 1440,
                step: 2,
                raw_bytes: (2560 * 3 + 1) * 1440,
                full: false,
            })
        );

        // Even half-size 8192x8192 (~192 MiB raw) exceeds the 64 MiB capture budget.
        let huge = resolve_capture_plan(
            16384,
            16384,
            true,
            MAX_FULL_RAW_BYTES,
            MAX_IN_FLIGHT_RAW_BYTES,
        );
        assert_eq!(huge, None);
    }

    fn full_policy(budget: &WriterBudget) -> CapturePolicy<'_> {
        CapturePolicy {
            full: true,
            max_full_raw_bytes: MAX_FULL_RAW_BYTES,
            budget,
        }
    }

    fn hold_capture_job<'a>(
        name: &str,
        frame: CaptureFrame<'_>,
        budget: &'a WriterBudget,
        built: &AtomicUsize,
    ) -> Box<dyn FnOnce() + Send + 'a> {
        let mut held_job = None;
        let dispatched = save_as_with(
            Path::new("."),
            name,
            frame,
            full_policy(budget),
            |width, height, pitch, bgra, rows, full| {
                built.fetch_add(1, Ordering::Relaxed);
                png_rows(width, height, pitch, bgra, rows, full)
            },
            |job| {
                held_job = Some(job);
                Ok(())
            },
        );
        assert!(
            dispatched,
            "{name}: first capture should reserve budget and dispatch"
        );
        held_job.expect("spawn closure must receive job")
    }

    #[test]
    fn saturated_writer_rejects_second_capture_before_building_rows() {
        // 4x4 full-size capture uses (4 * 3 + 1) * 4 = 52 raw bytes.
        let pixels = picture(4, 4, 16);
        let row_bytes = raw_byte_len(4, 4).expect("4x4 raw bytes");
        assert_eq!(row_bytes, 52);

        let frame = CaptureFrame {
            width: 4,
            height: 4,
            pitch: 16,
            bgra: true,
            rows: &pixels,
        };

        // Hold each submitted job directly instead of blocking a scoped worker
        // thread so any assertion failure unwinds and drops the permit cleanly.
        let byte_budget = WriterBudget::new(4, 100);
        let thread_budget = WriterBudget::new(1, 4096);
        for (label, budget) in [
            ("byte-budget", &byte_budget),
            ("thread-count", &thread_budget),
        ] {
            let built = AtomicUsize::new(0);
            let held_job = hold_capture_job(label, CaptureFrame { ..frame }, budget, &built);
            assert_eq!(built.load(Ordering::Relaxed), 1);
            assert_eq!(budget.snapshot(), (1, 52));

            let rejected = save_as_with(
                Path::new("."),
                "second",
                CaptureFrame { ..frame },
                full_policy(budget),
                |_, _, _, _, _, _| {
                    panic!("{label}: rows must not be built when writer is saturated")
                },
                |_| panic!("{label}: spawn must not run when writer is saturated"),
            );
            assert!(
                !rejected,
                "{label}: second capture must be rejected while first job is held"
            );
            assert_eq!(built.load(Ordering::Relaxed), 1);
            assert_eq!(budget.snapshot(), (1, 52));

            drop(held_job);
            assert_eq!(budget.snapshot(), (0, 0));
        }

        // Spawn failure must also return the reserved permit cleanly.
        assert!(!save_as_with(
            Path::new("."),
            "spawn-fail",
            frame,
            full_policy(&thread_budget),
            png_rows,
            |_| Err(std::io::Error::other("simulated thread spawn failure")),
        ));
        assert_eq!(thread_budget.snapshot(), (0, 0));
    }

    #[test]
    fn saturation_guard_failure_unwinds_and_releases_budget_promptly() {
        let pixels = picture(4, 4, 16);
        let frame = CaptureFrame {
            width: 4,
            height: 4,
            pitch: 16,
            bgra: true,
            rows: &pixels,
        };
        let byte_budget = WriterBudget::new(4, 100);
        let thread_budget = WriterBudget::new(1, 4096);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let built = AtomicUsize::new(0);
            let _held_jobs = [
                hold_capture_job("byte-panic", CaptureFrame { ..frame }, &byte_budget, &built),
                hold_capture_job(
                    "thread-panic",
                    CaptureFrame { ..frame },
                    &thread_budget,
                    &built,
                ),
            ];
            assert_eq!(built.load(Ordering::Relaxed), 2);
            assert_eq!(byte_budget.snapshot(), (1, 52));
            assert_eq!(thread_budget.snapshot(), (1, 52));

            panic!("simulated saturation assertion failure before release");
        }));

        assert!(result.is_err());
        assert_eq!(byte_budget.snapshot(), (0, 0));
        assert_eq!(thread_budget.snapshot(), (0, 0));
    }

    #[test]
    fn repeating_capture_warnings_emit_once_per_kind() {
        const CHILD_VAR: &str = "TEST_CAPTURE_WARN_ONCE_CHILD";
        if std::env::var_os(CHILD_VAR).is_none() {
            run_isolated_test(
                "capture::png_tests::repeating_capture_warnings_emit_once_per_kind",
                &[(CHILD_VAR, Some("1"))],
                "capture warn-once child",
            );
            return;
        }

        struct WarnMessages(Arc<std::sync::Mutex<Vec<String>>>);

        impl tracing::Subscriber for WarnMessages {
            fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
                *metadata.level() <= tracing::Level::WARN
            }

            fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
                tracing::span::Id::from_u64(1)
            }

            fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

            fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

            fn event(&self, event: &tracing::Event<'_>) {
                if event.metadata().level() != &tracing::Level::WARN {
                    return;
                }
                struct Text(String);
                impl tracing::field::Visit for Text {
                    fn record_debug(
                        &mut self,
                        field: &tracing::field::Field,
                        value: &dyn std::fmt::Debug,
                    ) {
                        if field.name() == "message" {
                            self.0 = format!("{value:?}");
                        }
                    }
                }
                let mut text = Text(String::new());
                event.record(&mut text);
                self.0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(text.0);
            }

            fn enter(&self, _: &tracing::span::Id) {}

            fn exit(&self, _: &tracing::span::Id) {}
        }

        let messages = Arc::new(std::sync::Mutex::new(Vec::new()));
        let pixels = picture(4, 4, 16);
        let ready_budget = WriterBudget::new(4, 4096);
        let saturated_budget = WriterBudget::new(0, 4096);

        tracing::subscriber::with_default(WarnMessages(messages.clone()), || {
            for _ in 0..2 {
                assert!(resolve_capture_plan(
                    5120,
                    2880,
                    true,
                    MAX_FULL_RAW_BYTES,
                    MAX_IN_FLIGHT_RAW_BYTES,
                )
                .is_some());
                assert_eq!(
                    resolve_capture_plan(
                        16384,
                        16384,
                        false,
                        MAX_FULL_RAW_BYTES,
                        MAX_IN_FLIGHT_RAW_BYTES,
                    ),
                    None
                );
                assert!(!save_as_with(
                    Path::new("."),
                    "truncated",
                    CaptureFrame {
                        width: 4,
                        height: 4,
                        pitch: 16,
                        bgra: true,
                        rows: &[0u8; 4],
                    },
                    CapturePolicy {
                        full: true,
                        max_full_raw_bytes: MAX_FULL_RAW_BYTES,
                        budget: &ready_budget,
                    },
                    |_, _, _, _, _, _| panic!("rows must not be built when truncated"),
                    |_| panic!("spawn must not run when truncated"),
                ));
                assert!(!save_as_with(
                    Path::new("."),
                    "saturated",
                    CaptureFrame {
                        width: 4,
                        height: 4,
                        pitch: 16,
                        bgra: true,
                        rows: &pixels,
                    },
                    CapturePolicy {
                        full: true,
                        max_full_raw_bytes: MAX_FULL_RAW_BYTES,
                        budget: &saturated_budget,
                    },
                    |_, _, _, _, _, _| panic!("rows must not be built when saturated"),
                    |_| panic!("spawn must not run when saturated"),
                ));
            }
        });

        let seen = messages.lock().unwrap_or_else(|e| e.into_inner());
        let expected = [
            "capture: full-size picture exceeds byte cap; falling back to half size (said once)",
            "capture: picture exceeds in-flight byte budget; skipping capture (said once)",
            "capture: picture rows truncated; skipping capture (said once)",
            "capture: writer saturated; skipping capture (said once)",
        ];
        assert_eq!(seen.len(), expected.len(), "expected one warning per kind, got {seen:?}");
        for msg in expected {
            assert_eq!(
                seen.iter().filter(|line| line.as_str() == msg).count(),
                1,
                "expected {msg:?} once in {seen:?}"
            );
        }
    }

    #[test]
    fn take_warn_once_only_fires_first_caller() {
        let said = AtomicBool::new(false);
        assert!(take_warn_once(&said));
        assert!(!take_warn_once(&said));
        assert!(!take_warn_once(&said));
        assert!(said.load(Ordering::Relaxed));
    }
}

#[cfg(test)]
mod photo_screenshot_tests {
    use super::*;
    use std::sync::Arc;

    struct WarnCollector(Arc<std::sync::Mutex<Vec<String>>>);

    impl tracing::Subscriber for WarnCollector {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::WARN
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            if event.metadata().level() != &tracing::Level::WARN {
                return;
            }
            struct Msg(String);
            impl tracing::field::Visit for Msg {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    if field.name() == "message" {
                        self.0 = format!("{value:?}");
                    }
                }
            }
            let mut msg = Msg(String::new());
            event.record(&mut msg);
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(msg.0);
        }

        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    fn sample_bgra(width: u32, height: u32, pitch: usize) -> Vec<u8> {
        let mut buf = vec![0xEEu8; pitch * height as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let off = y * pitch + x * 4;
                buf[off] = (x * 17) as u8;
                buf[off + 1] = (y * 31) as u8;
                buf[off + 2] = 0x90;
                buf[off + 3] = 0xFF;
            }
        }
        buf
    }

    #[test]
    fn pending_screenshot_is_none_when_idle_and_consumes_once() {
        let slot = PendingScreenshot::new();
        assert_eq!(slot.take(), None);
        let p = PathBuf::from(r"E:\vt\tmp\neon-photo\shot.png");
        slot.request(p.clone());
        assert_eq!(slot.take(), Some(p));
        assert_eq!(slot.take(), None);
    }

    #[test]
    fn classify_screenshot_format_accepts_sdr_hdr10_and_scrgb() {
        for fmt in [
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            DXGI_FORMAT_R8G8B8A8_TYPELESS,
        ] {
            assert_eq!(classify_screenshot_format(fmt, false), Ok(PixelEncoding::Rgba8));
            assert_eq!(classify_screenshot_format(fmt, true), Ok(PixelEncoding::Rgba8));
        }
        for fmt in [
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
            DXGI_FORMAT_B8G8R8A8_TYPELESS,
        ] {
            assert_eq!(classify_screenshot_format(fmt, false), Ok(PixelEncoding::Bgra8));
            assert_eq!(classify_screenshot_format(fmt, true), Ok(PixelEncoding::Bgra8));
        }
        for fmt in [DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R10G10B10A2_TYPELESS] {
            assert_eq!(classify_screenshot_format(fmt, false), Ok(PixelEncoding::Rgb10A2Sdr));
            assert_eq!(classify_screenshot_format(fmt, true), Ok(PixelEncoding::Rgb10A2Pq));
        }
        assert_eq!(
            classify_screenshot_format(DXGI_FORMAT_R16G16B16A16_FLOAT, false),
            Ok(PixelEncoding::Rgba16F)
        );
        assert_eq!(
            classify_screenshot_format(DXGI_FORMAT_R16G16B16A16_FLOAT, true),
            Ok(PixelEncoding::Rgba16F)
        );
        assert_eq!(
            classify_screenshot_format(DXGI_FORMAT_R32G32B32A32_FLOAT, false),
            Err(ScreenshotSkip::UnsupportedFormat(DXGI_FORMAT_R32G32B32A32_FLOAT.0))
        );
    }

    #[test]
    fn unsupported_format_logs_warning_and_writes_no_file() {
        let dir = std::env::temp_dir().join(format!(
            "xiaohu-photo-unsupported-format-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let bad_path = dir.join("bad.png");
        let pixels = sample_bgra(4, 3, 20);
        let budget = WriterBudget::new(2, 1024 * 1024);
        let warnings = Arc::new(std::sync::Mutex::new(Vec::new()));

        tracing::subscriber::with_default(WarnCollector(Arc::clone(&warnings)), || {
            let ok = save_screenshot_with(
                bad_path.clone(),
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                false,
                4,
                3,
                20,
                &pixels,
                &budget,
                |_| panic!("unsupported format screenshot must not spawn a writer"),
            );
            assert!(!ok);
        });

        assert!(!bad_path.exists());
        assert!(!dir.exists());
        assert_eq!(budget.snapshot(), (0, 0));

        let logged = warnings.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(logged.len(), 1, "expected 1 warning, got {logged:?}");
        assert!(
            logged[0].contains("unsupported"),
            "unexpected format warning: {:?}",
            logged[0]
        );
    }

    #[test]
    fn hdr10_and_scrgb_photo_mode_screenshots_write_tonemapped_png_off_thread() {
        let dir = std::env::temp_dir().join(format!(
            "xiaohu-photo-hdr-save-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let budget = WriterBudget::new(2, 1024 * 1024);

        // HDR10 PQ 4x2 (pitch 20)
        let hdr_path = dir.join("hdr10.png");
        let pq_word: u32 = 370 | (370 << 10) | (370 << 20) | (3 << 30);
        let mut hdr_rows = vec![0u8; 20 * 2];
        for y in 0..2 {
            for x in 0..4 {
                hdr_rows[y * 20 + x * 4..y * 20 + x * 4 + 4].copy_from_slice(&pq_word.to_le_bytes());
            }
        }
        let mut job = None;
        assert!(save_screenshot_with(
            hdr_path.clone(),
            DXGI_FORMAT_R10G10B10A2_UNORM,
            true,
            4,
            2,
            20,
            &hdr_rows,
            &budget,
            |j| {
                job = Some(j);
                Ok(())
            },
        ));
        job.take().expect("hdr10 writer job")();
        let hdr_bytes = std::fs::read(&hdr_path).expect("hdr10 PNG written");
        assert_eq!(&hdr_bytes[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(u32::from_be_bytes(hdr_bytes[16..20].try_into().unwrap()), 4);
        assert_eq!(u32::from_be_bytes(hdr_bytes[20..24].try_into().unwrap()), 2);

        // scRGB f16 3x2 (bpp 8, pitch 32)
        let f16_path = dir.join("scrgb.png");
        let one_f16: [u8; 2] = 0x3c00u16.to_le_bytes();
        let mut f16_rows = vec![0u8; 32 * 2];
        for y in 0..2 {
            for x in 0..3 {
                let off = y * 32 + x * 8;
                f16_rows[off..off + 2].copy_from_slice(&one_f16);
                f16_rows[off + 2..off + 4].copy_from_slice(&one_f16);
                f16_rows[off + 4..off + 6].copy_from_slice(&one_f16);
                f16_rows[off + 6..off + 8].copy_from_slice(&one_f16);
            }
        }
        assert!(save_screenshot_with(
            f16_path.clone(),
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            true,
            3,
            2,
            32,
            &f16_rows,
            &budget,
            |j| {
                job = Some(j);
                Ok(())
            },
        ));
        job.take().expect("scrgb writer job")();
        let f16_bytes = std::fs::read(&f16_path).expect("scrgb PNG written");
        assert_eq!(&f16_bytes[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(u32::from_be_bytes(f16_bytes[16..20].try_into().unwrap()), 3);
        assert_eq!(u32::from_be_bytes(f16_bytes[20..24].try_into().unwrap()), 2);
        assert_eq!(budget.snapshot(), (0, 0));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sdr_8bit_screenshot_writes_full_resolution_png_off_thread() {
        let dir = std::env::temp_dir().join(format!(
            "xiaohu-photo-sdr-save-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let out_path = dir.join("Grand Theft Auto VI").join("2026-12-18_12-34-56.png");
        let pixels = sample_bgra(5, 3, 32);
        let budget = WriterBudget::new(2, 1024 * 1024);

        let mut queued_job = None;
        let dispatched = save_screenshot_with(
            out_path.clone(),
            DXGI_FORMAT_B8G8R8A8_UNORM,
            false,
            5,
            3,
            32,
            &pixels,
            &budget,
            |job| {
                queued_job = Some(job);
                Ok(())
            },
        );
        assert!(dispatched);
        // Before the background job runs, nothing has been written yet and
        // the budget holds the reserved permit.
        assert!(!out_path.exists());
        assert_eq!(budget.snapshot().0, 1);

        queued_job.expect("writer job queued")();
        assert_eq!(budget.snapshot(), (0, 0));

        let bytes = std::fs::read(&out_path).expect("PNG written to disk");
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        // IHDR starts at byte 8: 4-byte length (13), "IHDR", 4-byte width, 4-byte height, bit depth, color type.
        assert_eq!(&bytes[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes(bytes[16..20].try_into().unwrap()), 5);
        assert_eq!(u32::from_be_bytes(bytes[20..24].try_into().unwrap()), 3);
        assert_eq!(bytes[24], 8);
        assert_eq!(bytes[25], 2);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod hdr_tests {
    use super::*;

    fn pack_pq10(r: u32, g: u32, b: u32) -> [u8; 4] {
        ((r & 0x3ff) | ((g & 0x3ff) << 10) | ((b & 0x3ff) << 20) | (3 << 30)).to_le_bytes()
    }

    #[test]
    fn ten_bit_sdr_readback_uses_g22_instead_of_the_hdr10_pq_transfer() {
        let encoding = PixelEncoding::from_dxgi(DXGI_FORMAT_R10G10B10A2_UNORM, false).unwrap();
        let px = pack_pq10(512, 512, 512);
        let rows = [px, px, px, px].concat();
        let (_, _, raw) = png_rows_encoded(2, 2, 8, encoding, &rows, false).unwrap();
        assert_eq!(raw, [0, 129, 129, 129]);
        assert_ne!(
            rgb10a2_g22_to_srgb(u32::from_le_bytes(px)),
            hdr10_pq_to_srgb(u32::from_le_bytes(px)),
            "10-bit SDR must not be interpreted as PQ",
        );
    }

    #[test]
    fn hdr10_pq_and_scrgb_formats_are_accepted_and_tonemapped_to_srgb() {
        assert_eq!(
            PixelEncoding::from_dxgi(DXGI_FORMAT_R10G10B10A2_UNORM, true),
            Some(PixelEncoding::Rgb10A2Pq)
        );
        assert_eq!(
            PixelEncoding::from_dxgi(DXGI_FORMAT_R10G10B10A2_UNORM, false),
            Some(PixelEncoding::Rgb10A2Sdr)
        );
        assert_eq!(
            PixelEncoding::from_dxgi(DXGI_FORMAT_R16G16B16A16_FLOAT, false),
            Some(PixelEncoding::Rgba16F)
        );

        // 0 nits -> black; ~20 nits (18% grey, PQ ~370/1023) -> mid-tone sRGB; 10000 nits -> near white
        let black = hdr10_pq_to_srgb(u32::from_le_bytes(pack_pq10(0, 0, 0)));
        let mid = hdr10_pq_to_srgb(u32::from_le_bytes(pack_pq10(370, 370, 370)));
        let peak = hdr10_pq_to_srgb(u32::from_le_bytes(pack_pq10(1023, 1023, 1023)));
        assert_eq!(black, [0, 0, 0]);
        assert!(mid[0] > 70 && mid[0] < 160, "mid-grey PQ should tonemap to mid sRGB, got {mid:?}");
        assert!(peak[0] >= 250, "peak HDR10 white should tonemap near 255, got {peak:?}");

        let px = pack_pq10(370, 370, 370);
        let rows = [px, px, px, px].concat();
        let (_, _, raw) = png_rows_encoded(2, 2, 8, PixelEncoding::Rgb10A2Pq, &rows, false).unwrap();
        assert_eq!(raw, [0, mid[0], mid[1], mid[2]]);

        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert!((f16_to_f32(0x3c00) - 1.0).abs() < 1e-6);
        let sdr_white = linear_to_srgb([f16_to_f32(0x3c00); 3]);
        assert!(sdr_white[0] > 180 && sdr_white[0] <= 240, "1.0 linear should ACES-tonemap cleanly, got {sdr_white:?}");
        assert_eq!(linear_to_srgb([f16_to_f32(0x7e00), f16_to_f32(0xbc00), 0.0]), [0, 0, 0]);
    }
}

#[cfg(test)]
mod async_capture_tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    struct WarnCollector(Arc<std::sync::Mutex<Vec<String>>>);

    impl tracing::Subscriber for WarnCollector {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::WARN
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            if event.metadata().level() != &tracing::Level::WARN {
                return;
            }
            struct Msg(String);
            impl tracing::field::Visit for Msg {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    if field.name() == "message" {
                        self.0 = format!("{value:?}");
                    }
                }
            }
            let mut msg = Msg(String::new());
            event.record(&mut msg);
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(msg.0);
        }

        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    fn sample_rgba_or_bgra(width: u32, height: u32, pitch: usize) -> Vec<u8> {
        let mut buf = vec![0xCDu8; pitch * height as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let off = y * pitch + x * 4;
                buf[off] = ((x * 29 + y * 13) & 0xff) as u8;
                buf[off + 1] = ((x * 7 + y * 41) & 0xff) as u8;
                buf[off + 2] = ((x * 53 + y * 19) & 0xff) as u8;
                buf[off + 3] = 0xFF;
            }
        }
        buf
    }

    fn sample_1010102(width: u32, height: u32, pitch: usize) -> Vec<u8> {
        let mut buf = vec![0xABu8; pitch * height as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let r = ((x * 137 + y * 61) & 0x3ff) as u32;
                let g = ((x * 89 + y * 173) & 0x3ff) as u32;
                let b = ((x * 43 + y * 211) & 0x3ff) as u32;
                let word = r | (g << 10) | (b << 20) | (3 << 30);
                let off = y * pitch + x * 4;
                buf[off..off + 4].copy_from_slice(&word.to_le_bytes());
            }
        }
        buf
    }

    fn sample_rgba16f(width: u32, height: u32, pitch: usize) -> Vec<u8> {
        let mut buf = vec![0x5Au8; pitch * height as usize];
        let vals: [u16; 4] = [0x3800, 0x3c00, 0x4000, 0x3c00]; // 0.5, 1.0, 2.0, 1.0
        for y in 0..height as usize {
            for x in 0..width as usize {
                let off = y * pitch + x * 8;
                for c in 0..4 {
                    let bits = vals[(x + y + c) % vals.len()];
                    buf[off + c * 2..off + c * 2 + 2].copy_from_slice(&bits.to_le_bytes());
                }
            }
        }
        buf
    }

    #[test]
    fn async_prepare_matches_sync_png_bytes_for_all_formats() {
        let dir = std::env::temp_dir().join(format!(
            "xiaohu-async-parity-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");

        let budget = WriterBudget::new(4, 16 * 1024 * 1024);

        // 1. Photo Mode screenshot parity across all 5 pixel encodings.
        let cases: [(&str, DXGI_FORMAT, bool, u32, u32, usize, Vec<u8>); 5] = [
            ("rgba8", DXGI_FORMAT_R8G8B8A8_UNORM, false, 6, 4, 256, sample_rgba_or_bgra(6, 4, 256)),
            ("bgra8", DXGI_FORMAT_B8G8R8A8_UNORM, false, 6, 4, 256, sample_rgba_or_bgra(6, 4, 256)),
            ("10bit_sdr", DXGI_FORMAT_R10G10B10A2_UNORM, false, 6, 4, 256, sample_1010102(6, 4, 256)),
            ("10bit_hdr", DXGI_FORMAT_R10G10B10A2_UNORM, true, 6, 4, 256, sample_1010102(6, 4, 256)),
            ("scrgb_f16", DXGI_FORMAT_R16G16B16A16_FLOAT, true, 6, 4, 256, sample_rgba16f(6, 4, 256)),
        ];

        for (label, format, hdr_active, w, h, pitch, rows) in &cases {
            let sync_path = dir.join(format!("sync-{label}.png"));
            let async_path = dir.join(format!("async-{label}.png"));
            let mut sync_job = None;
            assert!(
                save_screenshot_with(
                    sync_path.clone(),
                    *format,
                    *hdr_active,
                    *w,
                    *h,
                    *pitch,
                    rows,
                    &budget,
                    |j| {
                        sync_job = Some(j);
                        Ok(())
                    },
                ),
                "{label}: sync screenshot should dispatch"
            );
            sync_job.expect("sync job")();

            let prepared =
                prepare_screenshot_png(async_path.clone(), *format, *hdr_active, *w, *h, *pitch, rows)
                    .unwrap_or_else(|| panic!("{label}: async screenshot should prepare"));
            write_screenshot_png(prepared);

            let sync_bytes = std::fs::read(&sync_path).expect("read sync png");
            let async_bytes = std::fs::read(&async_path).expect("read async png");
            assert_eq!(sync_bytes, async_bytes, "{label}: Photo Mode PNG bytes must match identically");
        }

        // 2. Bench / auto frame capture parity (both half-size and full-size, plus HDR10 -hdr.png).
        for full in [false, true] {
            for (idx, (label, format, hdr_active, w, h, pitch, rows)) in cases.iter().enumerate() {
                let frame = 100 + idx as u64 + if full { 50 } else { 0 };
                let sync_dir = dir.join(format!("frame-sync-{label}-{full}"));
                let async_dir = dir.join(format!("frame-async-{label}-{full}"));
                std::fs::create_dir_all(&sync_dir).expect("sync frame dir");
                std::fs::create_dir_all(&async_dir).expect("async frame dir");

                let paper_white = 200.0f32;
                let snapshot = CaptureSnapshot {
                    hdr_active: *hdr_active,
                    paper_white,
                    full_size: full,
                    hdr_raw: *hdr_active,
                    folder: Some(async_dir.clone()),
                };
                let prepared = prepare_frame_pngs(
                    &async_dir,
                    format!("frame-{frame}"),
                    *format,
                    *w,
                    *h,
                    *pitch,
                    rows,
                    &snapshot,
                )
                .unwrap_or_else(|| panic!("{label} full={full}: async frame should prepare"));
                write_frame_pngs(prepared);

                let encoding = PixelEncoding::from_dxgi(*format, *hdr_active).unwrap();
                match encoding {
                    PixelEncoding::Rgba8 | PixelEncoding::Bgra8 => {
                        let mut sync_job = None;
                        assert!(save_as_with(
                            &sync_dir,
                            &format!("frame-{frame}"),
                            CaptureFrame {
                                width: *w,
                                height: *h,
                                pitch: *pitch,
                                bgra: encoding == PixelEncoding::Bgra8,
                                rows,
                            },
                            CapturePolicy {
                                full,
                                max_full_raw_bytes: MAX_FULL_RAW_BYTES,
                                budget: &budget,
                            },
                            png_rows,
                            |j| {
                                sync_job = Some(j);
                                Ok(())
                            },
                        ));
                        sync_job.expect("sync frame job")();
                    }
                    PixelEncoding::Rgba16F => {
                        let mut sync_job = None;
                        assert!(save_as_with_bpp(
                            &sync_dir,
                            &format!("frame-{frame}"),
                            CaptureFrame {
                                width: *w,
                                height: *h,
                                pitch: *pitch,
                                bgra: false,
                                rows,
                            },
                            encoding.bpp(),
                            CapturePolicy {
                                full,
                                max_full_raw_bytes: MAX_FULL_RAW_BYTES,
                                budget: &budget,
                            },
                            |w, h, p, _, r, f| png_rows_encoded(w, h, p, encoding, r, f),
                            |j| {
                                sync_job = Some(j);
                                Ok(())
                            },
                        ));
                        sync_job.expect("sync f16 frame job")();
                    }
                    PixelEncoding::Rgb10A2Pq | PixelEncoding::Rgb10A2Sdr => {
                        let plan = resolve_capture_plan(
                            *w,
                            *h,
                            full,
                            MAX_FULL_RAW_BYTES,
                            WRITER_BUDGET.max_bytes,
                        )
                        .unwrap();
                        let mut words = Vec::with_capacity((plan.width * plan.height) as usize);
                        for y in 0..plan.height as usize {
                            let row =
                                &rows[plan.step.saturating_mul(y).min(*h as usize - 1) * *pitch..];
                            for x in 0..plan.width as usize {
                                let p =
                                    &row[plan.step.saturating_mul(x).min(*w as usize - 1) * 4..][..4];
                                words.push(u32::from_le_bytes([p[0], p[1], p[2], p[3]]));
                            }
                        }
                        let tonemap = hdr_active.then(|| crate::hdrshot::Tonemap::new(paper_white));
                        write_png(
                            &sync_dir.join(format!("frame-{frame}.png")),
                            plan.width,
                            plan.height,
                            8,
                            None,
                            &rows_1010102(&words, plan.width as usize, tonemap.as_ref()),
                        );
                        if *hdr_active {
                            write_png(
                                &sync_dir.join(format!("frame-{frame}-hdr.png")),
                                plan.width,
                                plan.height,
                                16,
                                Some(CICP_HDR10),
                                &rows_1010102_deep(&words, plan.width as usize),
                            );
                        }
                    }
                }

                let sync_png =
                    std::fs::read(sync_dir.join(format!("frame-{frame}.png"))).expect("sync frame");
                let async_png =
                    std::fs::read(async_dir.join(format!("frame-{frame}.png"))).expect("async frame");
                assert_eq!(
                    sync_png, async_png,
                    "{label} full={full}: frame-{frame}.png must match sync identically"
                );
                if matches!(encoding, PixelEncoding::Rgb10A2Pq) {
                    let sync_hdr = std::fs::read(sync_dir.join(format!("frame-{frame}-hdr.png")))
                        .expect("sync hdr frame");
                    let async_hdr = std::fs::read(async_dir.join(format!("frame-{frame}-hdr.png")))
                        .expect("async hdr frame");
                    assert_eq!(
                        sync_hdr, async_hdr,
                        "{label} full={full}: frame-{frame}-hdr.png must match sync identically"
                    );
                }
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn warp_device() -> Option<ID3D12Device> {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4,
        };
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain WARP D3D12 device creation for unit tests.
        unsafe {
            let factory: IDXGIFactory4 =
                CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
            let adapter: IDXGIAdapter1 = factory.EnumWarpAdapter().ok()?;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
        }
        device
    }

    #[test]
    fn async_capture_warp_gpu_non_blocking_bounded_and_pixel_exact() {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        use windows::core::Interface;

        // Declared first so all WARP COM objects drop before releasing the crate-wide WARP lock.
        let _warp_lock = crate::warp_test_lock();
        let Some(device) = warp_device() else {
            return;
        };

        let dir = std::env::temp_dir().join(format!(
            "xiaohu-async-warp-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let bench_dir = dir.join("shots");
        let photo_dir = dir.join("Pictures").join("Grand Theft Auto VI");
        std::fs::create_dir_all(&bench_dir).expect("create bench dir");

        let (width, height) = (16u32, 8u32);
        let format = DXGI_FORMAT_B8G8R8A8_UNORM;
        let tex_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(width),
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        };
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0u64;
        // SAFETY: valid device and texture desc.
        unsafe {
            device.GetCopyableFootprints(
                &tex_desc,
                0,
                1,
                0,
                Some(&mut footprint),
                None,
                None,
                Some(&mut total),
            );
        }
        let pitch = footprint.Footprint.RowPitch as usize;
        let expected_pixels = sample_rgba_or_bgra(width, height, pitch);

        let make_res = |heap_type, desc: D3D12_RESOURCE_DESC, state| -> ID3D12Resource {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: heap_type,
                ..Default::default()
            };
            let mut out = None;
            unsafe {
                device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut out)
                    .expect("CreateCommittedResource");
            }
            out.expect("resource")
        };

        let texture = make_res(D3D12_HEAP_TYPE_DEFAULT, tex_desc, D3D12_RESOURCE_STATE_COPY_DEST);
        let upload_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: total,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let upload = make_res(
            D3D12_HEAP_TYPE_UPLOAD,
            upload_desc,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        );
        unsafe {
            let mut ptr = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut ptr)).expect("map upload");
            let copy_n = (total as usize).min(expected_pixels.len());
            std::ptr::copy_nonoverlapping(expected_pixels.as_ptr(), ptr.cast::<u8>(), copy_n);
            upload.Unmap(0, None);
        }

        let queue_desc = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        };
        let cmd_queue: ID3D12CommandQueue =
            unsafe { device.CreateCommandQueue(&queue_desc) }.expect("CreateCommandQueue");
        let alloc: ID3D12CommandAllocator =
            unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }
                .expect("CreateCommandAllocator");
        let list: ID3D12GraphicsCommandList = unsafe {
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
        }
        .expect("CreateCommandList");

        // Upload pixels into `texture` and transition it to COPY_SOURCE.
        unsafe {
            let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&upload),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: footprint,
                },
            };
            list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
            list.ResourceBarrier(&[crate::host::transition(
                &texture,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
        }

        // Bounded queue with capacity 2.
        let async_queue = AsyncCaptureQueue::new(2);
        let snap_full = CaptureSnapshot {
            hdr_active: false,
            paper_white: 200.0,
            full_size: true,
            hdr_raw: false,
            folder: Some(bench_dir.clone()),
        };

        let photo_path = photo_dir.join("2026-12-18_14-00-00.png");
        let res1 = async_queue
            .try_reserve(
                AsyncCaptureTargets {
                    screenshot: Some(photo_path.clone()),
                    frame: None,
                },
                snap_full.clone(),
            )
            .expect("slot 1");
        let rb1 = res1.record(&device, &list, &texture).expect("record 1");

        let res2 = async_queue
            .try_reserve(
                AsyncCaptureTargets {
                    screenshot: None,
                    frame: Some(1024),
                },
                snap_full.clone(),
            )
            .expect("slot 2");
        let rb2 = res2.record(&device, &list, &texture).expect("record 2");

        // Also record a sync readback on the same list for pixel-exact reference.
        let (sync_buf, sync_fp) = read_back(&device, &list, &texture).expect("sync read_back");

        // 3rd request while 2 are reserved must drop immediately and emit a warning.
        let warnings = Arc::new(std::sync::Mutex::new(Vec::new()));
        tracing::subscriber::with_default(WarnCollector(Arc::clone(&warnings)), || {
            let dropped = async_queue.try_reserve(
                AsyncCaptureTargets {
                    screenshot: None,
                    frame: Some(2048),
                },
                snap_full.clone(),
            );
            assert!(dropped.is_none(), "3rd concurrent capture must be dropped");
        });
        {
            let logged = warnings.lock().unwrap_or_else(|e| e.into_inner());
            assert!(
                logged.iter().any(|m| m.contains("async queue full")),
                "expected queue-full warning, got {logged:?}"
            );
        }

        // Execute the GPU copies and wait on an internal fence so the GPU data
        // is ready, while gating the async worker on a separate unsignalled fence.
        unsafe {
            list.Close().expect("Close");
            cmd_queue.ExecuteCommandLists(&[Some(list.cast().expect("ID3D12CommandList"))]);
        }
        let copy_done: ID3D12Fence =
            unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("copy_done fence");
        let gate_fence: ID3D12Fence =
            unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.expect("gate_fence");
        unsafe {
            cmd_queue.Signal(&copy_done, 1).expect("Signal copy_done");
            let ev = CreateEventW(None, false, false, None).expect("CreateEventW");
            copy_done.SetEventOnCompletion(1, ev).expect("SetEventOnCompletion");
            assert_eq!(WaitForSingleObject(ev, 5_000), WAIT_OBJECT_0);
            let _ = CloseHandle(ev);
        }

        // Submit both async readbacks behind `gate_fence == 1` (still at 0).
        // Caller must return immediately without blocking, and neither PNG exists yet.
        let t0 = std::time::Instant::now();
        rb1.submit(&gate_fence, 1);
        rb2.submit(&gate_fence, 1);
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "submit must never block waiting on the GPU fence"
        );
        assert_eq!(async_queue.in_flight.count(), 2);
        std::thread::sleep(Duration::from_millis(25));
        assert!(!photo_path.exists(), "worker must wait for fence before writing screenshot");
        assert!(
            !bench_dir.join("frame-1024.png").exists(),
            "worker must wait for fence before writing frame PNG"
        );

        // Release the fence; worker finishes both jobs and recycles the buffers.
        unsafe {
            gate_fence.Signal(1).expect("Signal gate_fence");
        }
        assert!(
            async_queue.wait_idle(Duration::from_secs(5)),
            "async worker should drain within 5s after fence signal"
        );
        assert_eq!(async_queue.in_flight.count(), 0);
        assert_eq!(async_queue.pool.len(), 2, "both readback buffers should return to pool");

        // Build exact sync reference PNGs from `sync_buf` and compare byte-for-byte.
        let sync_shot_path = dir.join("sync-shot.png");
        let sync_bench_dir = dir.join("sync-shots");
        std::fs::create_dir_all(&sync_bench_dir).expect("sync shots dir");
        let budget = WriterBudget::new(4, 16 * 1024 * 1024);
        unsafe {
            let mut ptr = std::ptr::null_mut();
            sync_buf.Map(0, None, Some(&mut ptr)).expect("map sync_buf");
            let rows = std::slice::from_raw_parts(ptr.cast::<u8>(), total as usize);
            let mut j1 = None;
            assert!(save_screenshot_with(
                sync_shot_path.clone(),
                sync_fp.Footprint.Format,
                false,
                sync_fp.Footprint.Width,
                sync_fp.Footprint.Height,
                sync_fp.Footprint.RowPitch as usize,
                rows,
                &budget,
                |j| {
                    j1 = Some(j);
                    Ok(())
                },
            ));
            j1.expect("sync shot job")();
            let mut j2 = None;
            assert!(save_as_with(
                &sync_bench_dir,
                "frame-1024",
                CaptureFrame {
                    width: sync_fp.Footprint.Width,
                    height: sync_fp.Footprint.Height,
                    pitch: sync_fp.Footprint.RowPitch as usize,
                    bgra: true,
                    rows,
                },
                CapturePolicy {
                    full: true,
                    max_full_raw_bytes: MAX_FULL_RAW_BYTES,
                    budget: &budget,
                },
                png_rows,
                |j| {
                    j2 = Some(j);
                    Ok(())
                },
            ));
            j2.expect("sync bench job")();
            sync_buf.Unmap(0, None);
        }

        assert_eq!(
            std::fs::read(&photo_path).expect("async photo png"),
            std::fs::read(&sync_shot_path).expect("sync photo png"),
            "GPU async Photo Mode screenshot must match sync byte-for-byte"
        );
        assert_eq!(
            std::fs::read(bench_dir.join("frame-1024.png")).expect("async bench png"),
            std::fs::read(sync_bench_dir.join("frame-1024.png")).expect("sync bench png"),
            "GPU async bench capture must match sync byte-for-byte"
        );

        // Reuse check + dual-target single copy + aborted drop permit release.
        unsafe {
            alloc.Reset().expect("Reset alloc");
            list.Reset(&alloc, None).expect("Reset list");
        }
        let dual_photo = photo_dir.join("dual.png");
        let snap_half = CaptureSnapshot {
            hdr_active: false,
            paper_white: 200.0,
            full_size: false,
            hdr_raw: false,
            folder: Some(bench_dir.clone()),
        };
        let res_dual = async_queue
            .try_reserve(
                AsyncCaptureTargets {
                    screenshot: Some(dual_photo.clone()),
                    frame: Some(4096),
                },
                snap_half,
            )
            .expect("dual slot");
        let rb_dual = res_dual.record(&device, &list, &texture).expect("record dual");
        assert_eq!(async_queue.pool.len(), 1, "pooled buffer should be reused without allocating");

        unsafe {
            list.Close().expect("Close dual list");
            cmd_queue.ExecuteCommandLists(&[Some(list.cast().expect("ID3D12CommandList"))]);
            cmd_queue.Signal(&gate_fence, 2).expect("Signal gate_fence 2");
        }
        rb_dual.submit(&gate_fence, 2);
        assert!(async_queue.wait_idle(Duration::from_secs(5)));
        assert_eq!(async_queue.in_flight.count(), 0);
        assert!(dual_photo.exists(), "dual screenshot written");
        assert!(bench_dir.join("frame-4096.png").exists(), "dual bench frame written");
        assert_eq!(
            std::fs::read(&dual_photo).unwrap(),
            std::fs::read(&sync_shot_path).unwrap(),
            "dual Photo Mode output matches full-res sync PNG"
        );
        let half_png = std::fs::read(bench_dir.join("frame-4096.png")).unwrap();
        assert_eq!(u32::from_be_bytes(half_png[16..20].try_into().unwrap()), width / 2);
        assert_eq!(u32::from_be_bytes(half_png[20..24].try_into().unwrap()), height / 2);

        // Aborted reservation and unsubmitted readback (on a list never executed)
        // must both release their permits cleanly.
        {
            let _res_only = async_queue
                .try_reserve(
                    AsyncCaptureTargets {
                        screenshot: None,
                        frame: Some(9998),
                    },
                    snap_full.clone(),
                )
                .expect("abort reservation");
            assert_eq!(async_queue.in_flight.count(), 1);
        }
        assert_eq!(async_queue.in_flight.count(), 0, "dropped reservation must release permit");
        unsafe {
            alloc.Reset().expect("Reset alloc for abort");
            list.Reset(&alloc, None).expect("Reset list for abort");
        }
        {
            let res_abort = async_queue
                .try_reserve(
                    AsyncCaptureTargets {
                        screenshot: None,
                        frame: Some(9999),
                    },
                    snap_full,
                )
                .expect("abort slot");
            let _rb_abort = res_abort.record(&device, &list, &texture).expect("record abort");
            assert_eq!(async_queue.in_flight.count(), 1);
        }
        assert_eq!(async_queue.in_flight.count(), 0, "dropped unsubmitted readback must release permit");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
