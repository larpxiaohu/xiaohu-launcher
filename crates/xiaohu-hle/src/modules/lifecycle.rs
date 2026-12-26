//! The title's life cycle. A console title is never told it is closing:
//! quitting it or launching a new game first suspends it (its suspend
//! routines run, and it has a second to save) and then ends the process.
//! Closing the title's window does the same here; a new launch then starts
//! `xiaohu` again, which waits for this process to be gone.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, LazyLock, Mutex};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, RECT, SetLastError, WPARAM,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows_sys::Win32::UI::WindowsAndMessaging::{self as wm, HMENU};
use windows_sys::core::{PCSTR, PCWSTR};

use crate::{HleModule, hle_export};

pub(crate) mod hand_over;

/// At the game process's start: what is in front is remembered for the game window's start
/// (`XIAOHU_FRONT_AT_START`, [`hand_over`]).
pub fn remember_front() {
    hand_over::remember();
}

type Routine = extern "system" fn(quiesced: u8, context: *mut c_void);

// Port of VIctory's constrained-before-quiesced delivery. A desktop host
// does not deliver the constrained notification on a title window close.
type Registration = (usize, Routine, usize);
struct Subscribers {
    entries: Vec<Registration>,
    running: Vec<(usize, ThreadId)>,
}
struct Notifications {
    subscribers: Mutex<Subscribers>,
    done: Condvar,
}
impl Notifications {
    const fn new() -> Self {
        Self { subscribers: Mutex::new(Subscribers { entries: Vec::new(), running: Vec::new() }), done: Condvar::new() }
    }

    fn register(&self, routine: Option<Routine>, context: *mut c_void, out: *mut usize) -> u32 {
        let Some(routine) = routine else { return ERROR_INVALID_PARAMETER };
        if out.is_null() { return ERROR_INVALID_PARAMETER; }
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut state = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the title provides room for its token; publish it before the callback can run.
        unsafe { out.write(id) };
        state.entries.push((id, routine, context as usize));
        0
    }

    fn unregister(&self, id: usize) {
        let me = std::thread::current().id();
        let mut state = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        state.entries.retain(|entry| entry.0 != id);
        while state.running.iter().any(|t| t.0 == id && t.1 != me) {
            state = self.done.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn notify(&self) {
        let ids: Vec<_> = self.subscribers.lock().unwrap_or_else(|e| e.into_inner()).entries.iter().map(|e| e.0).collect();
        let me = std::thread::current().id();
        for id in ids {
            let mut state = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
            let Some((_, routine, context)) = state.entries.iter().find(|e| e.0 == id).copied() else { continue };
            state.running.push((id, me));
            drop(state);
            routine(1, context as *mut c_void);
            let mut state = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(i) = state.running.iter().rposition(|v| *v == (id, me)) { state.running.swap_remove(i); }
            drop(state);
            self.done.notify_all();
        }
    }
}

static CONSTRAINED: Notifications = Notifications::new();
static ROUTINES: Notifications = Notifications::new();

fn constrain_then_suspend(constrained: &Notifications, suspend: &Notifications) {
    constrained.notify();
    suspend.notify();
}

#[cfg(test)]
mod suspend_tests {
    use super::*;

    #[test]
    fn constrain_precedes_quiesce_and_can_cancel_a_later_callback() {
        struct State { suspend: Notifications, cancel: usize, calls: Mutex<Vec<u8>> }
        extern "system" fn prepare(flag: u8, ctx: *mut c_void) {
            // SAFETY: these callbacks run on this test's thread while the state lives.
            let s = unsafe { &*ctx.cast::<State>() };
            s.calls.lock().unwrap().push(flag);
            s.suspend.unregister(s.cancel);
        }
        extern "system" fn save(flag: u8, ctx: *mut c_void) {
            // SAFETY: same caller-owned test context as `prepare`.
            unsafe { &*ctx.cast::<State>() }.calls.lock().unwrap().push(1 + flag);
        }
        let mut s = State { suspend: Notifications::new(), cancel: 0, calls: Default::default() };
        let ctx = std::ptr::from_mut(&mut s).cast();
        let constrained = Notifications::new();
        let mut id = 0;
        assert_eq!(constrained.register(Some(prepare), ctx, &mut id), 0);
        assert_eq!(s.suspend.register(Some(save), ctx, &mut s.cancel), 0);
        assert_eq!(s.suspend.register(Some(save), ctx, &mut id), 0);
        constrain_then_suspend(&constrained, &s.suspend);
        assert_eq!(*s.calls.lock().unwrap(), [1, 2]);
    }
}

/// How long the console lets suspend routines run before it ends the title.
const SUSPEND_DEADLINE: Duration = Duration::from_secs(1);

const ERROR_INVALID_PARAMETER: u32 = 87;

pub extern "system" fn RegisterAppStateChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    ROUTINES.register(routine, context, registration)
}

pub extern "system" fn UnregisterAppStateChangeNotification(registration: usize) {
    ROUTINES.unregister(registration);
}

pub extern "system" fn RegisterAppConstrainedChangeNotification(
    routine: Option<Routine>, context: *mut c_void, registration: *mut usize,
) -> u32 {
    CONSTRAINED.register(routine, context, registration)
}

pub extern "system" fn UnregisterAppConstrainedChangeNotification(registration: usize) {
    CONSTRAINED.unregister(registration);
}

/// The window procedure each subclassed title window had before ours, keyed by
/// `hwnd as usize`. Kept in process-local storage rather than a Win32 window
/// property (`SetPropW`), because `SetPropW` allocates a global atom and fails
/// with `ERROR_NOT_ENOUGH_MEMORY` when the session's global atom table is
/// exhausted (#2155).
static TITLE_PROCS: LazyLock<Mutex<HashMap<usize, isize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

thread_local! {
    /// Last original WndProc used on this window thread. Win32 dispatches a
    /// window's procedure on its owning thread; `hook` runs on the creator
    /// thread and WM_NCDESTROY clears the entry there too. Most messages target
    /// the same HWND, so this avoids the process-wide map lock on the hot path.
    static LAST_TITLE_PROC: Cell<Option<(usize, isize)>> = const { Cell::new(None) };
}

fn remember_title_proc(hwnd: HWND, proc: isize) {
    let key = hwnd as usize;
    TITLE_PROCS.lock().unwrap_or_else(|e| e.into_inner()).insert(key, proc);
    LAST_TITLE_PROC.with(|last| last.set(Some((key, proc))));
}

fn forget_title_proc(hwnd: HWND) -> Option<isize> {
    let key = hwnd as usize;
    let removed = TITLE_PROCS.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
    LAST_TITLE_PROC.with(|last| {
        if last.get().is_some_and(|(cached_hwnd, _)| cached_hwnd == key) {
            last.set(None);
        }
    });
    removed
}

fn title_proc(hwnd: HWND) -> Option<isize> {
    let key = hwnd as usize;
    LAST_TITLE_PROC.with(|last| {
        if let Some((cached_hwnd, proc)) = last.get() {
            if cached_hwnd == key {
                return Some(proc);
            }
        }
        let proc = TITLE_PROCS.lock().unwrap_or_else(|e| e.into_inner()).get(&key).copied();
        if let Some(proc) = proc {
            last.set(Some((key, proc)));
        }
        proc
    })
}

pub extern "system" fn CreateWindowExW(
    ex_style: u32,
    class: PCWSTR,
    name: PCWSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let (x, y, width, height) = fit(parent, x, y, width, height);
    // SAFETY: the title's own arguments, forwarded (the size fitted).
    let hwnd = unsafe {
        wm::CreateWindowExW(
            ex_style, class, name, style, x, y, width, height, parent, menu, instance, param,
        )
    };
    hook(hwnd);
    hwnd
}

/// See [`CreateWindowExW`].
pub extern "system" fn CreateWindowExA(
    ex_style: u32,
    class: PCSTR,
    name: PCSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let (x, y, width, height) = fit(parent, x, y, width, height);
    // SAFETY: the title's own arguments, forwarded (the size fitted).
    let hwnd = unsafe {
        wm::CreateWindowExA(
            ex_style, class, name, style, x, y, width, height, parent, menu, instance, param,
        )
    };
    hook(hwnd);
    hwnd
}

/// A console title sizes its window to its render target (
/// the title: 3840x2160 on a Series X), which can exceed the host's screen.
/// A top-level window larger than the work area is shrunk to fit, keeping
/// its proportions, and centred; what it shows is scaled to it (the swap
/// chain stretches).
fn fit(parent: HWND, x: i32, y: i32, width: i32, height: i32) -> (i32, i32, i32, i32) {
    let mut area = RECT::default();
    // SAFETY: `area` receives the primary monitor's work area.
    let known =
        unsafe { wm::SystemParametersInfoW(wm::SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0) };
    let fitted = fit_into(&area, width, height);
    if !parent.is_null() || known == 0 || fitted == (width, height) {
        return (x, y, width, height);
    }
    tracing::debug!(width, height, to = ?fitted, "title window: fitted to the screen");
    let (w, h) = fitted;
    let left = area.left + (area.right - area.left - w) / 2;
    let top = area.top + (area.bottom - area.top - h) / 2;
    (left, top, w, h)
}

/// `width` x `height` scaled down to fit `area`, or unchanged if it fits
/// (or is `CW_USEDEFAULT`).
fn fit_into(area: &RECT, width: i32, height: i32) -> (i32, i32) {
    let (aw, ah) = (area.right - area.left, area.bottom - area.top);
    if width <= 0 || height <= 0 || aw <= 0 || ah <= 0 || (width <= aw && height <= ah) {
        return (width, height);
    }
    let scale = f64::min(
        f64::from(aw) / f64::from(width),
        f64::from(ah) / f64::from(height),
    );
    (
        (f64::from(width) * scale) as i32,
        (f64::from(height) * scale) as i32,
    )
}

/// Puts our procedure in front of the title's.
fn hook(hwnd: HWND) {
    #[cfg(windows)]
    {
        xiaohu_gpu::on_presenter_message(Some(super::gameinput::mouse::handle_presenter_message));
    }
    if hwnd.is_null() {
        return;
    }
    let ours = window_proc as *const () as isize;
    // SAFETY: a window this thread just created. The title's procedure is
    // recorded before installing `window_proc`, so every forwarded message
    // reaches it without relying on Win32 window properties (`SetPropW`).
    unsafe {
        let previous = wm::GetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC);
        if previous == 0 || previous == ours {
            return;
        }
        remember_title_proc(hwnd, previous);
        SetLastError(0);
        let replaced = wm::SetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC, ours);
        if replaced == 0 && GetLastError() != 0 {
            forget_title_proc(hwnd);
            tracing::warn!(
                hwnd = hwnd as usize,
                error = %std::io::Error::last_os_error(),
                "title window: failed to install window procedure; leaving original intact"
            );
            return;
        }
        if replaced != 0 && replaced != previous && replaced != ours {
            remember_title_proc(hwnd, replaced);
        }
        if wm::GetParent(hwnd).is_null() {
            super::gameinput::mouse::on_window_created(hwnd);
            xiaohu_gpu::apply_window_icon(hwnd);
        }
        let brush = wm::GetClassLongPtrW(hwnd, wm::GCLP_HBRBACKGROUND);
        tracing::debug!(
            brush = format_args!("{brush:#x}"),
            "title window: its class's background brush (erased black instead)"
        );
    }
    no_ghost();
    xiaohu_gpu::note_title_window(hwnd);
    super::theme::apply(hwnd);
    detach_ime(hwnd);
    super::front::made(hwnd);
    // Last: coming to the front sends the window its first messages through all of the above.
    // SAFETY: plain parent check on a window this thread just created.
    if unsafe { wm::GetParent(hwnd) }.is_null() {
        hand_over::window_start(hwnd);
    }
}

/// The title empties its window's messages only inside its present, so while it
/// loads without one (seconds, on a busy PC over ten) Windows takes the window
/// for hung and may lay a pale copy of it over the picture, "Not Responding",
/// whose cross ends the game. Windows is told not to
/// (`XIAOHU_WINDOW_GHOST=1`: left to Windows). Holds for the whole process.
fn no_ghost() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if xiaohu_core::switch::asked_either("XIAOHU_WINDOW_GHOST", "VICTORY_WINDOW_GHOST")
            .unwrap_or(false)
        {
            return;
        }
        // SAFETY: no arguments; sets a flag of this process.
        unsafe { wm::DisableProcessWindowsGhosting() };
        tracing::info!(
            "title window: no \"Not Responding\" copy while the title loads (XIAOHU_WINDOW_GHOST=1: left to Windows)"
        );
    });
}

/// Whether Windows may answer the message with a loop of its own that ends
/// only when the player lets go or chooses: the window moved or sized, its
/// menu open. The title's thread stands in it.
fn may_stand(message: u32, wparam: WPARAM) -> bool {
    /// Not in `windows-sys`: the window menu asked for from the taskbar.
    const WM_POPUPSYSTEMMENU: u32 = 0x0313;
    match message {
        wm::WM_NCLBUTTONDOWN
        | wm::WM_NCRBUTTONDOWN
        | wm::WM_NCRBUTTONUP
        | wm::WM_CONTEXTMENU
        | WM_POPUPSYSTEMMENU => true,
        wm::WM_SYSCOMMAND => matches!(
            (wparam & 0xFFF0) as u32,
            wm::SC_MOVE | wm::SC_SIZE | wm::SC_MOUSEMENU | wm::SC_KEYMENU
        ),
        _ => false,
    }
}

/// While it lives the title's watchdog is fed: it ends the title after 30 s
/// without a frame, also when the player only holds the title bar or left the
/// window's menu open (`XIAOHU_WINDOW_HOLD_FEED=0`: not fed).
struct Stands;

impl Stands {
    fn on(message: u32, wparam: WPARAM) -> Option<Self> {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let on = may_stand(message, wparam)
            && *ON.get_or_init(|| {
                xiaohu_core::switch::asked_either("XIAOHU_WINDOW_HOLD_FEED", "VICTORY_WINDOW_HOLD_FEED")
                    .unwrap_or(true)
            });
        on.then(|| {
            xiaohu_gpu::pipeline::window_holds_title(true);
            Self
        })
    }
}

impl Drop for Stands {
    fn drop(&mut self) {
        xiaohu_gpu::pipeline::window_holds_title(false);
    }
}

/// Decides whether Windows IME detach is active for a session: default ON when
/// mouse & keyboard is enabled, OFF for controller-only sessions, with explicit
/// `XIAOHU_IME_DETACH=1|0` / `VICTORY_IME_DETACH=1|0` overrides.
fn ime_detach_wanted(env_val: Option<&str>, mnk_on: bool) -> bool {
    match env_val.map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) if matches!(v.as_str(), "0" | "off" | "false" | "no") => false,
        Some(v) if matches!(v.as_str(), "1" | "on" | "true" | "yes") => true,
        _ => mnk_on,
    }
}

/// Detaches the Windows IME from `hwnd` so CJK input methods never pop up
/// candidate boxes or intercept WASD/Shift keys during M&K gameplay.
/// Default ON when M&K is enabled, OFF for controller-only sessions; override
/// with `XIAOHU_IME_DETACH=0|1` (or `VICTORY_IME_DETACH=0|1`).
fn detach_ime(hwnd: HWND) {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let enabled = *ENABLED.get_or_init(|| {
        let val = std::env::var("XIAOHU_IME_DETACH")
            .or_else(|_| std::env::var("VICTORY_IME_DETACH"))
            .ok();
        ime_detach_wanted(val.as_deref(), super::gameinput::mouse::mnk_enabled())
    });
    if !enabled || hwnd.is_null() {
        return;
    }
    #[link(name = "imm32")]
    unsafe extern "system" {
        fn ImmAssociateContextEx(hwnd: HWND, himc: *mut c_void, flags: u32) -> i32;
    }
    // SAFETY: `hwnd` is a valid window handle on this thread; passing a null
    // HIMC with flags=0 detaches the IME only from this window.
    unsafe {
        let _ = ImmAssociateContextEx(hwnd, std::ptr::null_mut(), 0);
    }
}

extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Both direct `WM_CLOSE` (`Process.CloseMainWindow`, `taskkill` without
    // `/F`) and system close commands can arrive for any hooked window. Only
    // a close addressed to the title's presentation window ends the title.
    let close_target = is_close_request(message, wparam) && xiaohu_gpu::is_title_window(hwnd);
    if let Some(why) = close_request(message, wparam, close_target) {
        end_title(why, Box::new(|| {}));
        return 0;
    }
    if message == wm::WM_TIMER && hand_over::timer(hwnd, wparam) {
        return 0;
    }
    // Alt or F10 puts a window into menu mode: the system runs a modal menu
    // loop on the thread that owns the window, which is the title's. The
    // title then stops (no frames, no input) until a key ends the loop, and
    // nothing shows it, since the window has no menu bar;
    // the title aborts itself about half a minute later. A console has no window
    // menu. The mouse still opens it from the title bar.
    if message == wm::WM_SYSCOMMAND && wparam & 0xFFF0 == wm::SC_KEYMENU as usize {
        return 0;
    }
    let _stands = Stands::on(message, wparam);
    if session_ends(message, wparam) {
        finish_for_session_end();
    }
    // The screen saver, and Windows' keyboard shortcuts, while the window is in front.
    if super::front::message(hwnd, message, wparam) {
        return 0;
    }
    // Alt+Enter is the layer's (a console title has no such key): the
    // window the picture is shown in becomes a borderless one over its
    // monitor, or goes back.
    if message == wm::WM_SETTINGCHANGE {
        super::theme::apply_for_setting(hwnd, lparam);
    }
    if message == wm::WM_SETFOCUS {
        detach_ime(hwnd);
    }
    if xiaohu_gpu::refit_window(hwnd, message) {
        return 0;
    }
    if xiaohu_gpu::alt_enter(hwnd, message, wparam, lparam) {
        // SAFETY: plain parent check on this window thread.
        if unsafe { wm::GetParent(hwnd) }.is_null() {
            super::gameinput::mouse::on_alt_enter(hwnd);
        }
        return 0;
    }
    // Never the title class's brush (often white) under the picture.
    if xiaohu_gpu::erase_background(hwnd, message, wparam) {
        return 1;
    }
    match super::gameinput::mouse::handle_window_message(hwnd, message, wparam, lparam) {
        super::gameinput::mouse::WindowAction::PassThrough => {}
        super::gameinput::mouse::WindowAction::Handled(res) => return res,
        super::gameinput::mouse::WindowAction::DefProc => {
            // SAFETY: default system processing for consumed key/mouse/raw-input messages.
            return unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) };
        }
    }
    let title = if message == wm::WM_NCDESTROY {
        forget_title_proc(hwnd)
    } else {
        title_proc(hwnd)
    };
    if message == wm::WM_NCDESTROY {
        // Retire the presentation window if this is it (a compare-exchange
        // inside `window_destroyed`, so a newer replacement is untouched),
        // and drop it from the hooked-title-window registry outside `TITLE_PROCS`.
        xiaohu_gpu::window_destroyed(hwnd);
        xiaohu_gpu::forget_title_window(hwnd);
    }
    // SAFETY: `title` is the procedure or Win32 ANSI/Unicode call-proc token
    // saved by `hook`. Fall back to `DefWindowProcW` if absent rather than
    // calling `CallWindowProcW(NULL, ...)`.
    unsafe {
        match title.filter(|&p| p != 0) {
            Some(proc) => {
                let proc = std::mem::transmute::<isize, wm::WNDPROC>(proc);
                wm::CallWindowProcW(proc, hwnd, message, wparam, lparam)
            }
            None => wm::DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }
}

/// Ends the title cleanly when the layer's own fallback host window receives
/// a close request (`xiaohu_gpu::on_window_close`).
pub(crate) fn close_from_window() {
    end_title("window closed", Box::new(|| {}));
}

/// Whether `message` is a direct close or a masked system close command.
fn is_close_request(message: u32, wparam: WPARAM) -> bool {
    message == wm::WM_CLOSE
        || (message == wm::WM_SYSCOMMAND && wparam & 0xFFF0 == wm::SC_CLOSE as usize)
}

/// How a close asked of the window is logged, if `message` is one and `close_target`
/// says it was sent to the title's window: a user close (`WM_SYSCOMMAND`/`SC_CLOSE`)
/// or a `WM_CLOSE` sent by another program (`Process.CloseMainWindow`, `taskkill`
/// without `/F`). Helper/child windows are ignored.
fn close_request(message: u32, wparam: WPARAM, close_target: bool) -> Option<&'static str> {
    match message {
        wm::WM_SYSCOMMAND if close_target && wparam & 0xFFF0 == wm::SC_CLOSE as usize => Some("window closed"),
        wm::WM_CLOSE if close_target => Some("window closed (WM_CLOSE)"),
        _ => None,
    }
}

static ENDING: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
fn title_ending() -> bool {
    ENDING.load(Ordering::SeqCst)
}

/// Suspends the title as the console does when it ends it, runs `then`
/// (once), then ends the process. Returns at once; later calls do nothing.
pub(crate) fn end_title(why: &'static str, then: Box<dyn FnOnce() + Send>) {
    if ENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    tracing::info!("title: constraining then suspending ({why})");
    // Whoever comes first (the routines or the deadline) runs `then`; the
    // other waits for it, so the process never ends halfway through.
    let then = std::sync::Arc::new(Mutex::new(Some(then)));
    let finish = move |how: &str| {
        let mut then = then.lock().unwrap_or_else(|e| e.into_inner());
        tracing::info!("title: ending ({how})");
        if let Some(then) = then.take() {
            then();
        }
        end();
    };
    let late = finish.clone();
    // Not on the calling thread: titles hand the suspend to their window
    // thread and wait for it inside the routine.
    std::thread::spawn(move || {
        xiaohu_tracy::thread_name("xiaohu: title suspend routines");
        super::placement::title_thread();
        constrain_then_suspend(&CONSTRAINED, &ROUTINES);
        finish("suspended");
    });
    std::thread::spawn(move || {
        std::thread::sleep(SUSPEND_DEADLINE);
        late("did not finish suspending in time");
    });
    // Hard watchdog: even if `then` or cleanup blocks on a lock held by a
    // wedged thread, the process terminates once SUSPEND_DEADLINE + END_DEADLINE
    // has elapsed — UNLESS an XGameSave commit is in flight, in which case we
    // wait for the save commit to finish and grant post-save cleanup grace so a
    // live save is never cut off mid-write.
    std::thread::spawn(|| {
        xiaohu_tracy::thread_name("xiaohu: end deadline");
        let started = Instant::now();
        run_exit_watchdog_with(
            SUSPEND_DEADLINE + END_DEADLINE,
            CLEANUP_DEADLINE,
            || started.elapsed(),
            std::thread::sleep,
            super::xgamesave::in_flight_saves,
            super::xgamesave::wait_for_in_flight_saves,
            super::xgamesave::try_lock_saves_for_exit,
            |decision, elapsed| match decision {
                WatchdogDecision::WaitGrace => {
                    tracing::debug!(
                        elapsed_ms = elapsed.as_millis() as u64,
                        "title: exit watchdog decision=wait-grace"
                    );
                }
                WatchdogDecision::DeferSaveInFlight { in_flight } => {
                    tracing::warn!(
                        in_flight,
                        seconds = elapsed.as_secs(),
                        "title: exit watchdog decision=defer (XGameSave commit in flight; waiting for save to finish)"
                    );
                    xiaohu_core::logging::flush_on_termination();
                }
                WatchdogDecision::SaveFinished => {
                    tracing::info!(
                        seconds = elapsed.as_secs(),
                        "title: exit watchdog decision=save-finished (granting post-save cleanup grace)"
                    );
                    xiaohu_core::logging::flush_on_termination();
                }
                WatchdogDecision::Terminate => {
                    tracing::warn!(
                        seconds = elapsed.as_secs(),
                        "title: exit watchdog decision=terminate (no XGameSave commit in flight)"
                    );
                    xiaohu_core::logging::flush_on_termination();
                }
            },
            |_elapsed, _exit_saves_guard| terminate_if_idle(),
        );
    });
}

/// Decision made by the hard exit watchdog on each evaluation step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchdogDecision {
    /// Still inside the grace window; sleep until the deadline.
    WaitGrace,
    /// At least one `XGameSave` commit is currently in flight; NEVER terminate.
    /// Wait for the save commit(s) to finish before re-evaluating.
    DeferSaveInFlight { in_flight: usize },
    /// An in-flight save commit just completed; grant post-save cleanup grace.
    SaveFinished,
    /// Grace window elapsed and no `XGameSave` commit is in flight; terminate now.
    Terminate,
}

fn evaluate_watchdog(
    elapsed: Duration,
    deadline: Duration,
    in_flight_saves: usize,
) -> WatchdogDecision {
    if in_flight_saves > 0 {
        WatchdogDecision::DeferSaveInFlight {
            in_flight: in_flight_saves,
        }
    } else if elapsed < deadline {
        WatchdogDecision::WaitGrace
    } else {
        WatchdogDecision::Terminate
    }
}

/// Runs the exit watchdog decision loop using injectable clock, sleep,
/// in-flight-save query, save-wait, exit-lock, decision logger, and terminate
/// hooks so unit tests can verify every branch (including TOCTOU races) without
/// real sleeps or `TerminateProcess`.
#[allow(clippy::too_many_arguments)]
fn run_exit_watchdog_with<Now, Sleep, InFlight, WaitSaves, TryLockExit, OnDecision, OnTerminate, ExitGuard>(
    initial_deadline: Duration,
    post_save_grace: Duration,
    mut now: Now,
    mut sleep: Sleep,
    mut in_flight: InFlight,
    mut wait_saves: WaitSaves,
    mut try_lock_exit: TryLockExit,
    mut on_decision: OnDecision,
    mut on_terminate: OnTerminate,
) where
    Now: FnMut() -> Duration,
    Sleep: FnMut(Duration),
    InFlight: FnMut() -> usize,
    WaitSaves: FnMut(),
    TryLockExit: FnMut() -> Result<ExitGuard, usize>,
    OnDecision: FnMut(WatchdogDecision, Duration),
    OnTerminate: FnMut(Duration, ExitGuard) -> Result<(), usize>,
{
    let mut deadline = initial_deadline;
    loop {
        let elapsed = now();
        let active = in_flight();
        let decision = evaluate_watchdog(elapsed, deadline, active);
        match decision {
            WatchdogDecision::WaitGrace => {
                on_decision(decision, elapsed);
                sleep(deadline.saturating_sub(elapsed));
            }
            WatchdogDecision::DeferSaveInFlight { .. } => {
                on_decision(decision, elapsed);
                wait_saves();
                let after = now();
                on_decision(WatchdogDecision::SaveFinished, after);
                deadline = after.saturating_add(post_save_grace);
            }
            WatchdogDecision::Terminate => {
                // Atomically lock `SAVES` and verify `in_flight_saves() == 0`
                // before logging/flushing or terminating so a save commit that
                // started concurrently is never interrupted.
                let exit_guard = match try_lock_exit() {
                    Ok(guard) => guard,
                    Err(active) => {
                        let deferred = WatchdogDecision::DeferSaveInFlight {
                            in_flight: active.max(1),
                        };
                        on_decision(deferred, now());
                        wait_saves();
                        let after = now();
                        on_decision(WatchdogDecision::SaveFinished, after);
                        deadline = after.saturating_add(post_save_grace);
                        continue;
                    }
                };
                on_decision(WatchdogDecision::Terminate, elapsed);
                // Registration stays open through the log flush. The final
                // check holds admission through termination or releases both
                // locks before waiting for the new writer.
                match on_terminate(elapsed, exit_guard) {
                    Ok(()) => return,
                    Err(in_flight) => {
                        on_decision(WatchdogDecision::DeferSaveInFlight { in_flight }, now());
                        wait_saves();
                        let after = now();
                        on_decision(WatchdogDecision::SaveFinished, after);
                        deadline = after.saturating_add(post_save_grace);
                    }
                }
            }
            WatchdogDecision::SaveFinished => unreachable!("only emitted after wait_saves"),
        }
    }
}

/// How long [`end`]'s cleanup may take, and how long after [`SUSPEND_DEADLINE`]
/// the hard process-exit watchdog waits before forcing termination.
const CLEANUP_DEADLINE: Duration = Duration::from_secs(5);
const END_DEADLINE: Duration = Duration::from_secs(14);

/// Set in the environment of a relaunched `xiaohu`: an inherited handle
/// of the process it replaces.
const RELAUNCHED_FROM: &str = "XIAOHU_RELAUNCHED_FROM";

fn relaunch_creation_flags(priority_raised: bool) -> Option<u32> {
    priority_raised.then_some(windows_sys::Win32::System::Threading::NORMAL_PRIORITY_CLASS)
}

/// Starts `xiaohu` again with `args` (after the title has suspended); the
/// new process waits until this one has ended.
pub(crate) fn relaunch(args: Vec<std::ffi::OsString>) {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE,
    };
    let mut me: HANDLE = std::ptr::null_mut();
    // SAFETY: an inheritable duplicate of our own process handle.
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentProcess(),
            GetCurrentProcess(),
            &mut me,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    } != 0;
    let spawned = std::env::current_exe().and_then(|exe| {
        let mut command = std::process::Command::new(exe);
        command.args(&args);
        if duplicated {
            command.env(RELAUNCHED_FROM, (me as usize).to_string());
        }
        if let Some(flags) =
            relaunch_creation_flags(xiaohu_core::threads::process_priority_raised())
        {
            command.creation_flags(flags);
        }
        command.spawn()
    });
    match spawned {
        Ok(child) => tracing::info!(pid = child.id(), ?args, "relaunch: started"),
        Err(e) => tracing::warn!(%e, "relaunch: failed, the title just ends"),
    }
    if duplicated && !me.is_null() {
        // Our duplicate: the child has its own inherited copy by now (or
        // never started), so this process's handle goes back.
        // SAFETY: a handle `DuplicateHandle` made for us above.
        unsafe { CloseHandle(me) };
    }
}

/// In a relaunched `xiaohu`, waits (30 s at most) for the process it replaces.
/// Returns `true` when no predecessor handle is inherited or the predecessor
/// exited within the wait, and `false` on malformed/zero handles,
/// `WAIT_TIMEOUT`, or `WAIT_FAILED` so callers avoid truncating shared files.
pub fn wait_for_previous() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    wait_for_previous_with(
        || std::env::var_os(RELAUNCHED_FROM),
        || {
            // SAFETY: removing our own variable before any other thread reads it.
            unsafe { std::env::remove_var(RELAUNCHED_FROM) };
        },
        |handle| {
            wait_for_handle(
                handle as HANDLE,
                30_000,
                |handle, timeout| {
                    // SAFETY: the inherited process handle the previous process gave us.
                    unsafe { WaitForSingleObject(handle, timeout) }
                },
                |handle| {
                    // SAFETY: close the inherited process handle exactly once.
                    unsafe { CloseHandle(handle) };
                },
            )
        },
    )
}

fn parse_inherited_handle(raw: &std::ffi::OsStr) -> Option<usize> {
    raw.to_str()
        .and_then(|h| h.parse::<usize>().ok())
        .filter(|&handle| handle != 0)
}

fn wait_for_previous_with(
    read_env: impl FnOnce() -> Option<std::ffi::OsString>,
    remove_env: impl FnOnce(),
    wait_and_close: impl FnOnce(usize) -> bool,
) -> bool {
    let Some(raw) = read_env() else {
        return true;
    };
    remove_env();
    let Some(handle) = parse_inherited_handle(&raw) else {
        return false;
    };
    wait_and_close(handle)
}

fn wait_for_handle(
    handle: windows_sys::Win32::Foundation::HANDLE,
    timeout_ms: u32,
    wait: impl FnOnce(windows_sys::Win32::Foundation::HANDLE, u32) -> u32,
    close: impl FnOnce(windows_sys::Win32::Foundation::HANDLE),
) -> bool {
    let result = wait(handle, timeout_ms);
    close(handle);
    result == windows_sys::Win32::Foundation::WAIT_OBJECT_0
}

/// Runs exit cleanup `steps` sequentially on a dedicated thread for at most
/// `deadline`. Returns `Ok(())` when every step finishes in time, or
/// `Err(step)` naming the step still executing when `deadline` expired.
fn run_bounded_cleanup(
    deadline: Duration,
    steps: Vec<(&'static str, Box<dyn FnOnce() + Send>)>,
) -> Result<(), &'static str> {
    let first = steps.first().map_or("idle", |(name, _)| *name);
    let current = std::sync::Arc::new(Mutex::new(first));
    let at = current.clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        xiaohu_tracy::thread_name("xiaohu: end cleanup");
        for (label, work) in steps {
            *at.lock().unwrap_or_else(|e| e.into_inner()) = label;
            work();
        }
        let _ = done_tx.send(());
    });
    match done_rx.recv_timeout(deadline) {
        Ok(()) => Ok(()),
        Err(_) => Err(*current.lock().unwrap_or_else(|e| e.into_inner())),
    }
}

fn wait_for_saves_before_exit(phase: &'static str) {
    let active = super::xgamesave::in_flight_saves();
    if active > 0 {
        tracing::warn!(
            phase,
            in_flight = active,
            "title: exit decision=wait-save (waiting for in-flight XGameSave commit)"
        );
        xiaohu_core::logging::flush_on_termination();
        super::xgamesave::wait_for_in_flight_saves();
        tracing::info!(
            phase,
            "title: exit decision=save-finished (XGameSave commit completed)"
        );
        xiaohu_core::logging::flush_on_termination();
    }
}

/// How long a way out that does not go through [`end`] waits for the saves
/// under way. A save takes milliseconds, on a slow drive some hundred.
const SAVES_DEADLINE: Duration = Duration::from_secs(10);
/// The same when Windows ends the process: it gives a closed console 5 s.
pub(crate) const SAVES_DEADLINE_CONSOLE: Duration = Duration::from_secs(3);

/// For the ways the process ends that do not go through [`end`]: an update the
/// title has submitted is written beside its threads, and must reach the drive
/// before they are ended.
pub fn finish_saves_before_exit() {
    finish_saves_within(SAVES_DEADLINE);
}

/// Final check for exits outside the window shutdown path. Keep the same
/// deadline for a crash or a stuck worker. On success no new commit can
/// slip in before the caller ends the process.
pub(crate) fn hold_saves_before_exit() -> Option<std::sync::MutexGuard<'static, bool>> {
    match super::xgamesave::hold_idle_saves(SAVES_DEADLINE) {
        Ok(guard) => Some(guard),
        Err(active) => {
            tracing::warn!(active, "title: saves still outstanding at the exit deadline");
            None
        }
    }
}

/// The CRT may call back into the title on this thread during detach.
/// Refuse new writes after the last wait without holding a lock across
/// those callbacks. Only for irrevocable process exit.
pub fn seal_saves_before_exit() {
    if let Some(mut closed) = hold_saves_before_exit() {
        *closed = true;
    }
}

pub(crate) fn finish_saves_within(limit: Duration) {
    if super::xgamesave::in_flight_saves() == 0 {
        return;
    }
    let started = Instant::now();
    let done = super::xgamesave::finish_in_flight_saves(limit);
    let ms = started.elapsed().as_millis() as u64;
    if done {
        tracing::info!(ms, "title: the process ends once the save under way was written");
    } else {
        tracing::warn!(ms, "title: a save was still being written when the process ended; the one before it stays");
    }
}

/// Hooks that run once when an orderly shutdown begins. [`end`] runs them
/// before `TerminateProcess`, which skips any cleanup that would otherwise
/// run after `run` returns.
static ORDERLY_SHUTDOWN: Mutex<Vec<Box<dyn FnOnce() + Send>>> = Mutex::new(Vec::new());
static ORDERLY_SHUTDOWN_RAN: AtomicBool = AtomicBool::new(false);

/// Registers `hook` to run once when an orderly shutdown begins, before the
/// process terminates. A hook runs on the thread that ends the title, or on
/// the thread Windows makes for Ctrl+C or a console close while other
/// threads still run; keep it quick, lock-free toward the title's threads
/// and non-panicking. Register before the title can end: a hook
/// registered after the shutdown began never runs.
pub fn on_orderly_shutdown(hook: Box<dyn FnOnce() + Send>) {
    ORDERLY_SHUTDOWN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(hook);
}

/// Runs the registered orderly-shutdown hooks, each exactly once, in
/// registration order. [`end`] calls this before `TerminateProcess`; it is
/// separate so tests and console-control events can exercise the cleanup
/// without ending the process.
pub fn run_orderly_shutdown_hooks() {
    if ORDERLY_SHUTDOWN_RAN.swap(true, Ordering::SeqCst) {
        return;
    }
    let hooks = std::mem::take(&mut *ORDERLY_SHUTDOWN.lock().unwrap_or_else(|e| e.into_inner()));
    for hook in hooks {
        hook();
    }
}

/// Builds the ordered exit cleanup steps run under [`CLEANUP_DEADLINE`].
/// The player's own data comes first: achievements, playtime and the pads'
/// release are short (the waits in them end after 250 ms for the achievements'
/// lock and 200 ms for the pads), and a pipeline cache save that stands on a
/// lock or a slow drive must not cost them. The pipeline cache, which can be
/// made again, comes next, ahead of the shutdown hooks (such as
/// `capture::flush_async`, up to 5 s), so that a slow hook cannot starve it.
fn exit_cleanup_steps(
    save_achievements: Box<dyn FnOnce() + Send>,
    save_playtime: Box<dyn FnOnce() + Send>,
    stop_rumble: Box<dyn FnOnce() + Send>,
    save_pipeline_cache: Box<dyn FnOnce() + Send>,
    shutdown_hooks: Box<dyn FnOnce() + Send>,
    flush_logs: Box<dyn FnOnce() + Send>,
) -> Vec<(&'static str, Box<dyn FnOnce() + Send>)> {
    vec![
        ("saving achievements", save_achievements),
        ("saving playtime", save_playtime),
        ("releasing pad triggers and rumble", stop_rumble),
        ("saving the pipeline cache", save_pipeline_cache),
        ("running orderly shutdown hooks", shutdown_hooks),
        ("flushing logs", flush_logs),
    ]
}

/// The steps of [`exit_cleanup_steps`] with the work they stand for.
fn cleanup_at_exit() -> Vec<(&'static str, Box<dyn FnOnce() + Send>)> {
    exit_cleanup_steps(
        Box::new(crate::achievements::finish),
        Box::new(crate::playtime::checkpoint),
        Box::new(super::gameinput::stop_rumble),
        Box::new(xiaohu_gpu::pipeline::save_pipeline_cache),
        Box::new(run_orderly_shutdown_hooks),
        Box::new(xiaohu_core::logging::flush_on_termination),
    )
}

/// Whether Windows says that it ends the session now (shut down, restart, sign
/// out) and nobody stopped it. A program with a window is told so only here:
/// the console's events for it (5 and 6) never reach one.
fn session_ends(message: u32, wparam: WPARAM) -> bool {
    message == wm::WM_ENDSESSION && wparam != 0
}

/// What [`finish_for_session_end`] may take after the wait for a save
/// ([`SAVES_DEADLINE_CONSOLE`]): Windows gives a program 5 s in all.
const SESSION_CLEANUP: Duration = Duration::from_millis(1200);
/// And for a save the title began during that cleanup.
const SESSION_LAST_SAVE: Duration = Duration::from_millis(300);

/// Windows ends the process as soon as its windows have answered: a save under
/// way is waited for first, then the player's other data is written and the
/// pads and the keyboard shortcuts are put back, as at any other end. Off with
/// `XIAOHU_SESSION_END=0` (alias `VICTORY_SESSION_END`).
fn finish_for_session_end() {
    static RAN: AtomicBool = AtomicBool::new(false);
    if xiaohu_core::switch::asked_either("XIAOHU_SESSION_END", "VICTORY_SESSION_END") == Some(false) {
        return;
    }
    tracing::info!("title: Windows ends the session; finishing the save under way and cleaning up");
    finish_session_with(&RAN, ENDING.load(Ordering::SeqCst), finish_saves_within, || {
        if let Err(step) = run_bounded_cleanup(SESSION_CLEANUP, cleanup_at_exit()) {
            tracing::warn!(step, "title: the cleanup did not finish before Windows ends the session");
            xiaohu_core::logging::flush_on_termination();
        }
    });
}

/// `ending`: the title is being ended anyway, and [`end`] cleans up. Every
/// window of the process is told, the cleanup runs once.
fn finish_session_with(ran: &AtomicBool, ending: bool, saves: impl Fn(Duration), cleanup: impl FnOnce()) {
    saves(SAVES_DEADLINE_CONSOLE);
    if !ending && !ran.swap(true, Ordering::SeqCst) {
        cleanup();
        saves(SESSION_LAST_SAVE);
    }
}

/// Called with SAVES held. Never wait here for a writer that needs SAVES.
/// Keep new commits from being registered between the check and termination.
fn terminate_if_idle() -> Result<(), usize> {
    let _idle = super::xgamesave::hold_idle_saves(Duration::ZERO)?;
    // SAFETY: ends our own process.
    unsafe { TerminateProcess(GetCurrentProcess(), 0) };
    Ok(())
}

fn end() {
    // Always wait for any in-flight XGameSave commit before starting exit cleanup.
    wait_for_saves_before_exit("before cleanup");
    let steps = cleanup_at_exit();
    if let Err(step) = run_bounded_cleanup(CLEANUP_DEADLINE, steps) {
        tracing::warn!(
            step,
            seconds = CLEANUP_DEADLINE.as_secs(),
            "title: exit cleanup did not finish in time; flushing logs before terminating"
        );
        xiaohu_core::logging::flush_on_termination();
    }
    // Re-check and hold the `XGameSave` lock across `TerminateProcess` so no
    // save commit can start between cleanup and process termination.
    loop {
        wait_for_saves_before_exit("before terminate");
        if let Ok(_guard) = super::xgamesave::try_lock_saves_for_exit()
            && terminate_if_idle().is_ok()
        {
            return;
        }
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "lifecycle",
        dlls: &[
            "api-ms-win-core-psm-appnotify-*",
            "ext-ms-win-rtcore-ntuser-window-*",
        ],
        exports: vec![
            hle_export!(RegisterAppStateChangeNotification),
            hle_export!(UnregisterAppStateChangeNotification),
            hle_export!(RegisterAppConstrainedChangeNotification),
            hle_export!(UnregisterAppConstrainedChangeNotification),
            hle_export!(CreateWindowExW),
            hle_export!(CreateWindowExA),
        ],
    }
}
#[cfg(test)]
mod tests {
    use super::{
        WatchdogDecision, evaluate_watchdog, exit_cleanup_steps, ime_detach_wanted,
        run_bounded_cleanup, run_exit_watchdog_with,
    };
    use std::cell::Cell;
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    use std::time::Duration;

    #[test]
    fn only_the_messages_windows_answers_with_a_loop_of_its_own_may_stand() {
        use super::{may_stand, wm};
        for message in [wm::WM_NCLBUTTONDOWN, wm::WM_NCRBUTTONUP, wm::WM_CONTEXTMENU] {
            assert!(may_stand(message, 0));
        }
        // The low four bits are Windows' own.
        for command in [wm::SC_MOVE, wm::SC_MOVE | 2, wm::SC_SIZE | 8, wm::SC_MOUSEMENU | 3] {
            assert!(may_stand(wm::WM_SYSCOMMAND, command as usize));
        }
        for command in [wm::SC_CLOSE, wm::SC_MINIMIZE, wm::SC_RESTORE] {
            assert!(!may_stand(wm::WM_SYSCOMMAND, command as usize));
        }
        for message in [wm::WM_KEYDOWN, wm::WM_LBUTTONDOWN, wm::WM_PAINT, wm::WM_NCDESTROY] {
            assert!(!may_stand(message, wm::SC_MOVE as usize));
        }
    }

    #[test]
    fn the_end_of_the_session_waits_for_the_save_then_cleans_up_once() {
        use super::{
            SAVES_DEADLINE_CONSOLE, SESSION_CLEANUP, SESSION_LAST_SAVE, finish_session_with, session_ends, wm,
        };
        use std::cell::RefCell;
        assert!(session_ends(wm::WM_ENDSESSION, 1));
        assert!(!session_ends(wm::WM_ENDSESSION, 0), "another program stopped it");
        assert!(!session_ends(wm::WM_QUERYENDSESSION, 1), "only asked");
        assert!(SAVES_DEADLINE_CONSOLE + SESSION_CLEANUP + SESSION_LAST_SAVE < Duration::from_secs(5));

        let did = RefCell::new(Vec::new());
        let ran = AtomicBool::new(false);
        let told = |ending| {
            did.borrow_mut().clear();
            let saves = |limit: Duration| did.borrow_mut().push(limit.as_millis());
            finish_session_with(&ran, ending, saves, || did.borrow_mut().push(0));
            did.borrow().clone()
        };
        assert_eq!(told(true), [3000], "the way out under way cleans up itself");
        assert_eq!(told(false), [3000, 0, 300]);
        assert_eq!(told(false), [3000], "a second window of the process");
    }

    #[test]
    fn ime_detach_defaults_to_mnk_only_with_explicit_overrides() {
        assert!(!ime_detach_wanted(None, false));
        assert!(ime_detach_wanted(None, true));
        assert!(!ime_detach_wanted(Some("0"), true));
        assert!(!ime_detach_wanted(Some("off"), true));
        assert!(ime_detach_wanted(Some("1"), false));
        assert!(ime_detach_wanted(Some("on"), false));
    }

    #[test]
    fn bounded_cleanup_returns_ok_when_steps_finish_in_time() {
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let res = run_bounded_cleanup(
            Duration::from_secs(2),
            vec![("step one", Box::new(move || flag.store(true, Ordering::SeqCst)))],
        );
        assert_eq!(res, Ok(()));
        assert!(ran.load(Ordering::SeqCst));
    }

    #[test]
    fn bounded_cleanup_times_out_and_names_stuck_step() {
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let res = run_bounded_cleanup(
            Duration::from_millis(80),
            vec![
                ("fast step", Box::new(|| {})),
                (
                    "saving the pipeline cache",
                    Box::new(move || {
                        let _ = entered_tx.send(());
                        let _ = release_rx.recv_timeout(Duration::from_secs(2));
                    }),
                ),
            ],
        );
        let _ = entered_rx.recv_timeout(Duration::from_secs(1));
        let _ = release_tx.send(());
        assert_eq!(res, Err("saving the pipeline cache"));
    }

    #[test]
    fn pipeline_cache_saves_before_shutdown_hooks_so_slow_hooks_cannot_starve_it() {
        let cache_saved = Arc::new(AtomicBool::new(false));
        let ach_saved = Arc::new(AtomicBool::new(false));
        let play_saved = Arc::new(AtomicBool::new(false));
        let rumble_stopped = Arc::new(AtomicBool::new(false));
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let (hook_entered_tx, hook_entered_rx) = std::sync::mpsc::channel::<()>();

        let c = cache_saved.clone();
        let a = ach_saved.clone();
        let p = play_saved.clone();
        let r = rumble_stopped.clone();
        let steps = exit_cleanup_steps(
            Box::new(move || a.store(true, Ordering::SeqCst)),
            Box::new(move || p.store(true, Ordering::SeqCst)),
            Box::new(move || r.store(true, Ordering::SeqCst)),
            Box::new(move || c.store(true, Ordering::SeqCst)),
            Box::new(move || {
                let _ = hook_entered_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(2));
            }),
            Box::new(|| {}),
        );

        let res = run_bounded_cleanup(Duration::from_millis(500), steps);
        let _ = hook_entered_rx.recv_timeout(Duration::from_secs(1));
        let _ = release_tx.send(());

        assert_eq!(res, Err("running orderly shutdown hooks"));
        assert!(cache_saved.load(Ordering::SeqCst));
        assert!(ach_saved.load(Ordering::SeqCst));
        assert!(play_saved.load(Ordering::SeqCst));
        assert!(rumble_stopped.load(Ordering::SeqCst));
    }

    #[test]
    fn a_pipeline_cache_save_that_stands_still_does_not_cost_the_players_data() {
        let saved = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));
        let note = |what: &'static str| -> Box<dyn FnOnce() + Send> {
            let saved = saved.clone();
            Box::new(move || saved.lock().unwrap().push(what))
        };
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let steps = exit_cleanup_steps(
            note("achievements"),
            note("playtime"),
            note("pads"),
            Box::new(move || {
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
            }),
            Box::new(|| {}),
            Box::new(|| {}),
        );
        let res = run_bounded_cleanup(Duration::from_millis(500), steps);
        let seen = saved.lock().unwrap().clone();
        let _ = release_tx.send(());
        assert_eq!(res, Err("saving the pipeline cache"));
        assert_eq!(seen, ["achievements", "playtime", "pads"]);
    }

    #[test]
    fn evaluate_watchdog_never_terminates_while_save_is_in_flight() {
        let deadline = Duration::from_secs(15);
        assert_eq!(
            evaluate_watchdog(Duration::from_secs(0), deadline, 0),
            WatchdogDecision::WaitGrace
        );
        assert_eq!(
            evaluate_watchdog(Duration::from_secs(14), deadline, 0),
            WatchdogDecision::WaitGrace
        );
        assert_eq!(
            evaluate_watchdog(Duration::from_secs(15), deadline, 0),
            WatchdogDecision::Terminate
        );
        // Even well past the deadline, any active save MUST defer termination.
        assert_eq!(
            evaluate_watchdog(Duration::from_secs(15), deadline, 1),
            WatchdogDecision::DeferSaveInFlight { in_flight: 1 }
        );
        assert_eq!(
            evaluate_watchdog(Duration::from_secs(120), deadline, 2),
            WatchdogDecision::DeferSaveInFlight { in_flight: 2 }
        );
        assert_eq!(
            evaluate_watchdog(Duration::from_secs(0), deadline, 1),
            WatchdogDecision::DeferSaveInFlight { in_flight: 1 }
        );
    }

    #[test]
    fn watchdog_defers_during_save_waits_for_finish_and_grants_post_save_grace() {
        let clock = Cell::new(Duration::ZERO);
        let saves = Cell::new(0usize);
        let waited = Cell::new(0usize);
        let lock_held = Cell::new(false);
        let terminated_at = Cell::new(None);
        let mut decisions = Vec::new();

        struct MockGuard<'a>(&'a Cell<bool>);
        impl Drop for MockGuard<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }

        run_exit_watchdog_with(
            Duration::from_secs(15),
            Duration::from_secs(5),
            || clock.get(),
            |d| {
                let next = clock.get() + d;
                clock.set(next);
                // Simulate a save commit starting during the initial 15 s wait.
                if next == Duration::from_secs(15) {
                    saves.set(1);
                }
            },
            || saves.get(),
            || {
                assert!(saves.get() > 0, "wait_saves called only when save active");
                assert!(!lock_held.get(), "exit save lock must not be held during wait_saves");
                waited.set(waited.get() + 1);
                // Save takes 4 more seconds to finish committing.
                clock.set(clock.get() + Duration::from_secs(4));
                saves.set(0);
            },
            || {
                let active = saves.get();
                if active > 0 {
                    Err(active)
                } else {
                    lock_held.set(true);
                    Ok(MockGuard(&lock_held))
                }
            },
            |decision, elapsed| {
                // Must NEVER decide Terminate while a save is active.
                if decision == WatchdogDecision::Terminate {
                    assert_eq!(saves.get(), 0);
                }
                decisions.push((decision, elapsed));
            },
            |elapsed, _guard| {
                assert!(lock_held.get(), "exit save lock must stay held during terminate");
                assert_eq!(saves.get(), 0, "must never terminate while save in flight");
                terminated_at.set(Some(elapsed));
                Ok(())
            },
        );

        assert!(!lock_held.get());
        assert_eq!(waited.get(), 1);
        assert_eq!(terminated_at.get(), Some(Duration::from_secs(24)));
        assert_eq!(
            decisions,
            vec![
                (WatchdogDecision::WaitGrace, Duration::from_secs(0)),
                (
                    WatchdogDecision::DeferSaveInFlight { in_flight: 1 },
                    Duration::from_secs(15),
                ),
                (WatchdogDecision::SaveFinished, Duration::from_secs(19)),
                (WatchdogDecision::WaitGrace, Duration::from_secs(19)),
                (WatchdogDecision::Terminate, Duration::from_secs(24)),
            ]
        );
    }

    #[test]
    fn watchdog_rechecks_in_flight_save_immediately_before_terminating() {
        let clock = Cell::new(Duration::from_secs(15));
        let lock_attempts = Cell::new(0usize);
        let saves = Cell::new(0usize);
        let waited = Cell::new(0usize);
        let lock_held = Cell::new(false);
        let mut decisions = Vec::new();
        let terminated = Cell::new(false);

        struct MockGuard<'a>(&'a Cell<bool>);
        impl Drop for MockGuard<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }

        run_exit_watchdog_with(
            Duration::from_secs(15),
            Duration::from_secs(5),
            || clock.get(),
            |d| clock.set(clock.get() + d),
            || saves.get(),
            || {
                assert!(!lock_held.get(), "exit lock must be released before waiting");
                waited.set(waited.get() + 1);
                clock.set(clock.get() + Duration::from_secs(2));
                saves.set(0);
            },
            || {
                let n = lock_attempts.get();
                lock_attempts.set(n + 1);
                if n == 0 {
                    // Simulate a save starting in the TOCTOU window between
                    // `evaluate_watchdog == Terminate` and `try_lock_saves_for_exit`.
                    saves.set(1);
                    Err(1)
                } else {
                    lock_held.set(true);
                    Ok(MockGuard(&lock_held))
                }
            },
            |d, t| decisions.push((d, t)),
            |elapsed, _guard| {
                assert!(lock_held.get(), "exit lock must be held at TerminateProcess");
                assert_eq!(saves.get(), 0);
                assert_eq!(elapsed, Duration::from_secs(22));
                terminated.set(true);
                Ok(())
            },
        );

        assert!(terminated.get());
        assert_eq!(waited.get(), 1);
        assert_eq!(
            decisions,
            vec![
                (
                    WatchdogDecision::DeferSaveInFlight { in_flight: 1 },
                    Duration::from_secs(15),
                ),
                (WatchdogDecision::SaveFinished, Duration::from_secs(17)),
                (WatchdogDecision::WaitGrace, Duration::from_secs(17)),
                (WatchdogDecision::Terminate, Duration::from_secs(22)),
            ]
        );
    }

    #[test]
    fn watchdog_releases_exit_lock_and_defers_when_save_starts_during_terminate_flush() {
        let clock = Cell::new(Duration::from_secs(15));
        let saves = Cell::new(0usize);
        let flush_calls = Cell::new(0usize);
        let waited = Cell::new(0usize);
        let lock_held = Cell::new(false);
        let terminated = Cell::new(false);

        struct MockGuard<'a>(&'a Cell<bool>);
        impl Drop for MockGuard<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }

        run_exit_watchdog_with(
            Duration::from_secs(15),
            Duration::from_secs(5),
            || clock.get(),
            |d| clock.set(clock.get() + d),
            || saves.get(),
            || {
                // Must have dropped `exit_guard` before calling `wait_saves` so
                // the title's save thread can acquire `SAVES` and finish.
                assert!(!lock_held.get(), "exit lock must be dropped before wait_saves");
                assert_eq!(saves.get(), 1);
                waited.set(waited.get() + 1);
                clock.set(clock.get() + Duration::from_secs(3));
                saves.set(0);
            },
            || {
                let active = saves.get();
                if active > 0 {
                    Err(active)
                } else {
                    lock_held.set(true);
                    Ok(MockGuard(&lock_held))
                }
            },
            |decision, _elapsed| {
                if decision == WatchdogDecision::Terminate {
                    assert!(lock_held.get(), "exit lock must be held during terminate log flush");
                    let n = flush_calls.get();
                    flush_calls.set(n + 1);
                    if n == 0 {
                        // Simulate a save starting during `flush_on_termination()` I/O!
                        saves.set(1);
                    }
                }
            },
            |elapsed, _guard| {
                assert!(lock_held.get(), "exit lock must be held at TerminateProcess");
                if saves.get() != 0 {
                    return Err(saves.get());
                }
                assert_eq!(elapsed, Duration::from_secs(23));
                terminated.set(true);
                Ok(())
            },
        );

        assert!(terminated.get());
        assert_eq!(waited.get(), 1);
        assert_eq!(flush_calls.get(), 2);
    }
}

#[cfg(test)]
mod wndproc_tests {
    use super::*;
    use std::ffi::CString;
    use windows_sys::Win32::Graphics::Gdi::{
        BeginPaint, EndPaint, GetUpdateRect, InvalidateRect, PAINTSTRUCT,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleA;
    use windows_sys::core::w;

    const CUSTOM_MSG: u32 = wm::WM_APP + 0x42;
    static PAINT_COUNT: AtomicUsize = AtomicUsize::new(0);
    static CUSTOM_COUNT: AtomicUsize = AtomicUsize::new(0);

    extern "system" fn ansi_title_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == wm::WM_PAINT {
            PAINT_COUNT.fetch_add(1, Ordering::SeqCst);
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: valid HWND inside WM_PAINT.
            unsafe {
                BeginPaint(hwnd, &mut ps);
                EndPaint(hwnd, &ps);
            }
            return 0;
        }
        if message == CUSTOM_MSG {
            CUSTOM_COUNT.fetch_add(1, Ordering::SeqCst);
            return 0x1234;
        }
        // SAFETY: forwarding unhandled messages to the ANSI default procedure.
        unsafe { wm::DefWindowProcA(hwnd, message, wparam, lparam) }
    }

    #[test]
    fn subclassed_ansi_window_forwards_paint_and_cleans_up_without_window_props() {
        // `CreateWindowExA` hooks the window into `mouse::handle_window_message`
        // and registers the presenter callback; serialize with `mouse` tests that
        // install process-global `MockOsGuard` / capture state under `MOUSE_TEST_LOCK`.
        let _mouse_guard = crate::modules::gameinput::mouse::test_lock();
        PAINT_COUNT.store(0, Ordering::SeqCst);
        CUSTOM_COUNT.store(0, Ordering::SeqCst);

        let class_name = CString::new(format!("xiaohu_lifecycle_test_{}", std::process::id())).unwrap();
        // SAFETY: registering a temporary ANSI window class for this test process.
        let instance = unsafe { GetModuleHandleA(std::ptr::null()) };
        let wc = wm::WNDCLASSA {
            lpfnWndProc: Some(ansi_title_proc),
            hInstance: instance,
            lpszClassName: class_name.as_ptr().cast(),
            ..Default::default()
        };
        let atom = unsafe { wm::RegisterClassA(&wc) };
        assert_ne!(atom, 0, "RegisterClassA failed: {}", std::io::Error::last_os_error());

        // CreateWindowExA hooks the window via `hook(hwnd)` and produces a
        // Win32 ANSI->Unicode call-proc handle from `GetWindowLongPtrW`.
        let hwnd = CreateWindowExA(
            0,
            class_name.as_ptr().cast(),
            c"xiaohu-test".as_ptr().cast(),
            wm::WS_OVERLAPPEDWINDOW,
            0,
            0,
            64,
            64,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        assert!(!hwnd.is_null(), "CreateWindowExA failed: {}", std::io::Error::last_os_error());

        // Must not depend on `SetPropW(hwnd, L"xiaohu.wndproc", ...)`.
        // SAFETY: querying property on a live HWND we own.
        assert!(unsafe { wm::GetPropW(hwnd, w!("xiaohu.wndproc")) }.is_null());

        // Invalidate and dispatch WM_PAINT: must reach `ansi_title_proc` and
        // clear the pending update region.
        // SAFETY: valid HWND we own.
        unsafe {
            InvalidateRect(hwnd, std::ptr::null(), 0);
            wm::SendMessageW(hwnd, wm::WM_PAINT, 0, 0);
        }
        assert_eq!(PAINT_COUNT.load(Ordering::SeqCst), 1);
        let mut rect = RECT::default();
        // SAFETY: valid HWND we own.
        assert_eq!(unsafe { GetUpdateRect(hwnd, &mut rect, 0) }, 0, "update region must be validated");

        // Custom message reaches the original ANSI procedure.
        // SAFETY: valid HWND we own.
        assert_eq!(unsafe { wm::SendMessageW(hwnd, CUSTOM_MSG, 0, 0) }, 0x1234);
        assert_eq!(CUSTOM_COUNT.load(Ordering::SeqCst), 1);

        // Hooking the same window a second time must be a no-op (no recursion).
        hook(hwnd);
        // SAFETY: valid HWND we own.
        assert_eq!(unsafe { wm::SendMessageW(hwnd, CUSTOM_MSG, 0, 0) }, 0x1234);
        assert_eq!(CUSTOM_COUNT.load(Ordering::SeqCst), 2);

        // Destroying the window removes its entry on WM_NCDESTROY.
        // SAFETY: valid HWND we own.
        assert_ne!(unsafe { wm::DestroyWindow(hwnd) }, 0);
        assert!(
            title_proc(hwnd).is_none(),
            "WM_NCDESTROY must remove the TITLE_PROCS entry"
        );

        // SAFETY: unregistering our test class after its window is destroyed.
        unsafe { wm::UnregisterClassA(class_name.as_ptr().cast(), instance) };
    }
}

#[cfg(test)]
mod close_target_tests {
    use super::*;
    use windows_sys::core::w;

    #[test]
    fn predecessor_timeout_disallows_shared_trace_file_and_closes_handle() {
        let sentinel = 0x1234usize as windows_sys::Win32::Foundation::HANDLE;
        let closed = std::cell::Cell::new(false);
        let finished = wait_for_handle(
            sentinel,
            30_000,
            |handle, timeout| {
                assert_eq!(handle, sentinel);
                assert_eq!(timeout, 30_000);
                windows_sys::Win32::Foundation::WAIT_TIMEOUT
            },
            |handle| {
                assert_eq!(handle, sentinel);
                assert!(!closed.replace(true));
            },
        );
        assert!(!finished);
        assert!(closed.get());
    }

    #[test]
    fn predecessor_wait_requires_a_signaled_process_handle() {
        for (wait_result, expected) in [
            (windows_sys::Win32::Foundation::WAIT_OBJECT_0, true),
            (windows_sys::Win32::Foundation::WAIT_FAILED, false),
            (windows_sys::Win32::Foundation::WAIT_ABANDONED, false),
        ] {
            let sentinel = 0x5678usize as windows_sys::Win32::Foundation::HANDLE;
            let closed = std::cell::Cell::new(false);
            let finished = wait_for_handle(
                sentinel,
                30_000,
                |handle, timeout| {
                    assert_eq!(handle, sentinel);
                    assert_eq!(timeout, 30_000);
                    wait_result
                },
                |handle| {
                    assert_eq!(handle, sentinel);
                    assert!(!closed.replace(true));
                },
            );
            assert_eq!(finished, expected, "wait_result={wait_result}");
            assert!(closed.get(), "handle not closed for {wait_result}");
        }
    }

    #[test]
    fn predecessor_wait_handles_absent_malformed_zero_and_valid_handles() {
        // Absent env var: predecessor wait is not applicable, returns true without waiting.
        let mut removed = false;
        let mut waited = false;
        assert!(wait_for_previous_with(
            || None,
            || removed = true,
            |_| {
                waited = true;
                false
            },
        ));
        assert!(!removed);
        assert!(!waited);

        // Zero and malformed values: remove env var, skip Win32 wait/close, return false.
        for raw in ["", "0", "not-a-handle", "-1", " 42"] {
            let mut removed = false;
            let mut waited = false;
            let finished = wait_for_previous_with(
                || Some(raw.into()),
                || removed = true,
                |_| {
                    waited = true;
                    true
                },
            );
            assert!(!finished, "expected false for {raw:?}");
            assert!(removed, "expected env removal for {raw:?}");
            assert!(!waited, "must not wait on invalid handle {raw:?}");
        }

        // Valid handle value: removes env var and forwards parsed handle to wait/close.
        for wait_result in [true, false] {
            let mut removed = false;
            let mut seen_handle = None;
            let finished = wait_for_previous_with(
                || Some("42".into()),
                || removed = true,
                |handle| {
                    seen_handle = Some(handle);
                    wait_result
                },
            );
            assert_eq!(finished, wait_result);
            assert!(removed);
            assert_eq!(seen_handle, Some(42));
        }
    }

    #[test]
    fn predecessor_wait_for_handle_exercises_real_win32_event() {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        for (initial_state, expected) in [(0, false), (1, true)] {
            // SAFETY: unnamed manual-reset event created and owned by this test.
            let event = unsafe { CreateEventW(std::ptr::null(), 1, initial_state, std::ptr::null()) };
            assert!(!event.is_null());
            let closed = std::cell::Cell::new(false);
            let finished = wait_for_handle(
                event,
                0,
                |handle, timeout| {
                    // SAFETY: `handle` is an open Win32 event handle owned by this test.
                    unsafe { WaitForSingleObject(handle, timeout) }
                },
                |handle| {
                    // SAFETY: `handle` is closed once by `wait_for_handle`.
                    let ok = unsafe { CloseHandle(handle) };
                    assert_ne!(ok, 0);
                    closed.set(true);
                },
            );
            assert_eq!(finished, expected);
            assert!(closed.get());
        }
    }

    #[test]
    fn direct_and_system_close_requests_are_recognized_and_target_filtered() {
        assert!(is_close_request(wm::WM_CLOSE, 0));
        assert!(is_close_request(wm::WM_SYSCOMMAND, wm::SC_CLOSE as usize | 1));
        assert!(!is_close_request(wm::WM_SYSCOMMAND, wm::SC_MINIMIZE as usize));
        assert!(!is_close_request(wm::WM_SYSCOMMAND, wm::SC_KEYMENU as usize));
        assert!(!is_close_request(wm::WM_NCDESTROY, wm::SC_CLOSE as usize));
        assert_eq!(
            close_request(wm::WM_SYSCOMMAND, wm::SC_CLOSE as usize, true),
            Some("window closed")
        );
        assert_eq!(
            close_request(wm::WM_SYSCOMMAND, (wm::SC_CLOSE as usize) | 0x4, true),
            Some("window closed")
        );
        assert_eq!(
            close_request(wm::WM_CLOSE, 0, true),
            Some("window closed (WM_CLOSE)")
        );
        assert_eq!(close_request(wm::WM_SYSCOMMAND, wm::SC_CLOSE as usize, false), None);
        assert_eq!(close_request(wm::WM_CLOSE, 0, false), None);
        assert_eq!(close_request(wm::WM_SYSCOMMAND, wm::SC_MINIMIZE as usize, true), None);
    }

    struct Window(HWND);

    impl Window {
        fn new(parent: HWND, style: u32) -> Self {
            // SAFETY: a predefined STATIC class and NUL-terminated names; `parent`
            // is null or a live window; no creation data is used.
            let hwnd = unsafe {
                wm::CreateWindowExW(
                    0,
                    w!("STATIC"),
                    w!("xiaohu lifecycle test"),
                    style,
                    0,
                    0,
                    1,
                    1,
                    parent,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                )
            };
            assert!(!hwnd.is_null());
            Self(hwnd)
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            // SAFETY: destroy this test's own window once, after its children drop first.
            let _ = unsafe { wm::DestroyWindow(self.0) };
        }
    }

    /// Real windows fall into the ancestry categories the close-target
    /// predicate (`is_title_window` in `xiaohu-gpu`) distinguishes: an owned
    /// top-level window has an owner but is its own root, a child is not
    /// its own root, and an unowned top-level window is its own root.
    /// This pins only those categories against User32; the recorded-HWND
    /// routing itself is exercised in `xiaohu-gpu`'s host tests
    /// (`recorded_real_hwnd_is_the_only_close_target_and_survives_late_destroy`).
    #[test]
    fn real_windows_have_the_ancestry_categories_close_targeting_uses() {
        let owner = Window::new(std::ptr::null_mut(), wm::WS_OVERLAPPED);
        let presentation = Window::new(owner.0, wm::WS_POPUP); // owned top-level, not a child
        let helper = Window::new(owner.0, wm::WS_POPUP); // owned top-level helper
        let secondary = Window::new(std::ptr::null_mut(), wm::WS_OVERLAPPED); // unowned top-level helper
        let child = Window::new(owner.0, wm::WS_CHILD);

        // SAFETY: all windows are live; `GetParent` and `GetAncestor` only read User32 ancestry.
        unsafe {
            assert!(wm::GetParent(presentation.0) == owner.0);
            assert!(wm::GetAncestor(owner.0, wm::GA_ROOT) == owner.0);
            assert!(wm::GetAncestor(presentation.0, wm::GA_ROOT) == presentation.0);
            assert!(wm::GetAncestor(helper.0, wm::GA_ROOT) == helper.0);
            assert!(wm::GetAncestor(secondary.0, wm::GA_ROOT) == secondary.0);
            assert!(wm::GetAncestor(child.0, wm::GA_ROOT) == owner.0);
            assert!(wm::GetAncestor(child.0, wm::GA_ROOT) != child.0);
        }
    }
}

#[cfg(test)]
mod erase_tests {
    use super::*;
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetPixel,
        GetStockObject, PatBlt, ReleaseDC, SelectObject, WHITE_BRUSH, WHITENESS,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::core::w;

    extern "system" fn default_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: the system's default procedure for the test window.
        unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) }
    }

    /// A title window whose class erases with a white brush (as
    /// `COLOR_WINDOW + 1` is in the light theme), made through the layer's
    /// `CreateWindowExW` so `hook` puts our procedure in front of the
    /// title's, is erased black; the title's procedure alone would paint
    /// the class's brush.
    #[test]
    fn a_title_window_with_a_white_class_brush_is_erased_black() {
        // SAFETY: a class and a hidden window of this test's thread, a
        // memory device context, all released before the test ends.
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let class_name = w!("xiaohu-test-white-brush");
            let class = wm::WNDCLASSEXW {
                cbSize: size_of::<wm::WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(default_proc),
                hInstance: instance,
                hbrBackground: GetStockObject(WHITE_BRUSH),
                lpszClassName: class_name,
                ..std::mem::zeroed()
            };
            assert_ne!(wm::RegisterClassExW(&class), 0);
            let hwnd = super::CreateWindowExW(
                0,
                class_name,
                w!("xiaohu test"),
                wm::WS_OVERLAPPEDWINDOW,
                0,
                0,
                96,
                72,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            assert!(!hwnd.is_null());
            assert_eq!(
                wm::GetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC),
                window_proc as *const () as isize,
                "the layer's CreateWindowExW hooked the window"
            );
            let title = title_proc(hwnd)
                .expect("the title's own procedure is kept for forwarding");
            assert_eq!(title, default_proc as *const () as isize);
            let screen = GetDC(hwnd);
            let dc = CreateCompatibleDC(screen);
            let bitmap = CreateCompatibleBitmap(screen, 96, 72);
            let old = SelectObject(dc, bitmap);

            assert_ne!(PatBlt(dc, 0, 0, 96, 72, WHITENESS), 0);
            let title = std::mem::transmute::<isize, wm::WNDPROC>(title);
            assert_ne!(
                wm::CallWindowProcW(title, hwnd, wm::WM_ERASEBKGND, dc as usize, 0),
                0
            );
            assert_ne!(
                GetPixel(dc, 4, 4),
                0,
                "the title's own procedure paints its class's (white) brush"
            );

            assert_ne!(PatBlt(dc, 0, 0, 96, 72, WHITENESS), 0);
            assert_eq!(wm::SendMessageW(hwnd, wm::WM_ERASEBKGND, dc as usize, 0), 1);
            assert_eq!(
                GetPixel(dc, 4, 4),
                0,
                "erased black through the layer's procedure"
            );

            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            ReleaseDC(hwnd, screen);
            wm::DestroyWindow(hwnd);
            wm::UnregisterClassW(class_name, instance);
        }
    }

    #[test]
    fn relaunch_creation_flags_only_sets_normal_priority_when_raised() {
        assert_eq!(relaunch_creation_flags(false), None);
        assert_eq!(
            relaunch_creation_flags(true),
            Some(windows_sys::Win32::System::Threading::NORMAL_PRIORITY_CLASS)
        );
    }
}

#[cfg(test)]
mod title_window_hook_tests {
    use super::*;
    use windows_sys::core::w;

    struct TestHwnd(HWND);

    impl Drop for TestHwnd {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: destroys a test window owned by this thread if still alive.
                unsafe {
                    if wm::IsWindow(self.0) != 0 {
                        let _ = wm::DestroyWindow(self.0);
                    }
                }
                xiaohu_gpu::forget_title_window(self.0);
            }
        }
    }

    #[test]
    fn hooked_window_is_registered_with_gpu_and_forgotten_on_destroy() {
        let _mouse_guard = crate::modules::gameinput::mouse::test_lock();
        // SAFETY: self-contained Win32 STATIC popup windows created and destroyed
        // on this test thread, exercising `hook` -> `note_title_window` and
        // `WM_NCDESTROY` -> `forget_title_window` across create/destroy/recreate.
        unsafe {
            let hwnd1 = wm::CreateWindowExW(
                0,
                w!("STATIC"),
                w!("xiaohu-title-test-1"),
                wm::WS_POPUP,
                0,
                0,
                320,
                240,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            assert!(!hwnd1.is_null());
            let _guard1 = TestHwnd(hwnd1);
            assert!(!xiaohu_gpu::is_noted_title_window(hwnd1));
            hook(hwnd1);
            assert!(xiaohu_gpu::is_noted_title_window(hwnd1));

            assert_ne!(wm::DestroyWindow(hwnd1), 0);
            assert!(!xiaohu_gpu::is_noted_title_window(hwnd1));

            // Calling `hook` after the HWND is destroyed (`GetWindowLongPtrW == 0`)
            // must return early without leaking into the title-window registry.
            hook(hwnd1);
            assert!(!xiaohu_gpu::is_noted_title_window(hwnd1));

            let hwnd2 = wm::CreateWindowExW(
                0,
                w!("STATIC"),
                w!("xiaohu-title-test-2"),
                wm::WS_POPUP,
                0,
                0,
                320,
                240,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            assert!(!hwnd2.is_null());
            let _guard2 = TestHwnd(hwnd2);
            hook(hwnd2);
            assert!(xiaohu_gpu::is_noted_title_window(hwnd2));
            assert!(!xiaohu_gpu::is_noted_title_window(hwnd1));

            assert_ne!(wm::DestroyWindow(hwnd2), 0);
            assert!(!xiaohu_gpu::is_noted_title_window(hwnd2));
        }
    }

    #[test]
    fn closing_a_hooked_helper_while_another_hwnd_presents_does_not_end_title() {
        let _mouse_guard = crate::modules::gameinput::mouse::test_lock();
        // SAFETY: self-contained Win32 STATIC windows created and closed on this test thread.
        unsafe {
            let presentation = CreateWindowExW(
                0,
                w!("STATIC"),
                w!("xiaohu-title-present-test"),
                wm::WS_POPUP | wm::WS_VISIBLE,
                0,
                0,
                320,
                240,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            assert!(!presentation.is_null());
            let _guard_present = TestHwnd(presentation);

            let helper = CreateWindowExW(
                0,
                w!("STATIC"),
                w!("xiaohu-title-helper-test"),
                wm::WS_POPUP,
                0,
                0,
                64,
                64,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            assert!(!helper.is_null());
            let _guard_helper = TestHwnd(helper);

            assert!(xiaohu_gpu::is_noted_title_window(presentation));
            assert!(xiaohu_gpu::is_noted_title_window(helper));
            assert!(xiaohu_gpu::is_title_window(presentation));
            assert!(!xiaohu_gpu::is_title_window(helper));

            // Sending `WM_CLOSE` to the hooked helper must destroy only the helper
            // without ending the title, leaving the presentation window registered.
            wm::SendMessageW(helper, wm::WM_CLOSE, 0, 0);
            assert_eq!(wm::IsWindow(helper), 0);
            assert!(!title_ending());
            assert!(!xiaohu_gpu::is_noted_title_window(helper));
            assert!(title_proc(helper).is_none());
            assert!(xiaohu_gpu::is_noted_title_window(presentation));
            assert!(xiaohu_gpu::is_title_window(presentation));

            assert_ne!(wm::DestroyWindow(presentation), 0);
            assert!(!xiaohu_gpu::is_noted_title_window(presentation));
        }
    }
}

#[cfg(test)]
mod title_proc_cache_tests {
    use super::*;

    #[test]
    fn last_window_cache_switches_and_invalidates() {
        // Synthetic HWND values cannot collide with real windows in this test process.
        let first = (usize::MAX - 0x101) as HWND;
        let second = (usize::MAX - 0x102) as HWND;

        remember_title_proc(first, 0x1111);
        remember_title_proc(second, 0x2222);

        assert_eq!(title_proc(second), Some(0x2222));
        assert_eq!(title_proc(first), Some(0x1111));
        assert_eq!(title_proc(first), Some(0x1111));

        assert_eq!(forget_title_proc(first), Some(0x1111));
        assert_eq!(title_proc(first), None);
        assert_eq!(title_proc(second), Some(0x2222));
        assert_eq!(forget_title_proc(second), Some(0x2222));
    }
}
