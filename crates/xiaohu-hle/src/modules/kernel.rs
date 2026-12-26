//! Overrides of shared Windows APIs whose console meaning differs.
//!
//! Only the differences live here; everything else passes through to the
//! host (see `HostPolicy`).
#![allow(non_snake_case)]
// Title code calls these through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{CStr, c_void};
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Win32::Globalization::{CP_ACP, WideCharToMultiByte};

use crate::modules::files::host;
use crate::{HleModule, HostPolicy, hle_export, registry, runtime};

/// `GetModuleHandleW(NULL)` must return the title's image, not our exe;
/// title images and our console modules are found by name.
pub extern "system" fn GetModuleHandleW(name: *const u16) -> *mut c_void {
    if name.is_null() {
        return runtime::main_image().unwrap_or(0) as *mut c_void;
    }
    find_module(&wide(name), false).unwrap_or_else(|| host::get_module_handle_w(name))
}

/// See [`GetModuleHandleW`].
pub extern "system" fn GetModuleHandleA(name: *const u8) -> *mut c_void {
    if name.is_null() {
        return runtime::main_image().unwrap_or(0) as *mut c_void;
    }
    find_module(&narrow(name), false).unwrap_or_else(|| host::get_module_handle_a(name))
}

/// A NUL-terminated string from the title.
fn narrow(text: *const u8) -> String {
    // SAFETY: the title passes a NUL-terminated string.
    unsafe { CStr::from_ptr(text.cast()) }
        .to_string_lossy()
        .into_owned()
}

/// See [`narrow`].
fn wide(text: *const u16) -> String {
    // SAFETY: the title passes a NUL-terminated string.
    unsafe {
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
    }
}

/// A title image's path is its original file, not our cache copy;
/// `NULL` means the title's exe.
pub extern "system" fn GetModuleFileNameW(module: *mut c_void, out: *mut u16, size: u32) -> u32 {
    let Some(path) = title_path(module) else {
        return host::get_module_file_name_w(module, out, size);
    };
    let wide: Vec<u16> = path.encode_utf16().collect();
    copy_truncated(&wide, title_buffer(out, size))
}

/// See [`GetModuleFileNameW`].
pub extern "system" fn GetModuleFileNameA(module: *mut c_void, out: *mut u8, size: u32) -> u32 {
    let Some(path) = title_path(module) else {
        return host::get_module_file_name_a(module, out, size);
    };
    let path = wide_to_code_page(&path, CP_ACP);
    copy_truncated(&path, title_buffer(out, size))
}

/// The title's buffer of `size` elements; empty for a null pointer or zero
/// length (a Rust slice may not start at null or an unaligned pointer, even
/// when empty).
fn title_buffer<'a, T>(out: *mut T, size: u32) -> &'a mut [T] {
    if out.is_null() || size == 0 {
        return &mut [];
    }
    // SAFETY: the title passes a non-null buffer of `size` elements.
    unsafe { std::slice::from_raw_parts_mut(out, size as usize) }
}

/// Converts a Windows path for an `A` API using its specified code page.
fn wide_to_code_page(text: &str, code_page: u32) -> Vec<u8> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    let Ok(wide_len) = i32::try_from(wide.len()) else {
        return Vec::new();
    };
    // SAFETY: `wide` is valid UTF-16 and the null output requests the required size.
    let len = unsafe {
        WideCharToMultiByte(
            code_page,
            0,
            wide.as_ptr(),
            wide_len,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            std::ptr::null_mut(),
        )
    };
    if len <= 0 {
        return Vec::new();
    }
    let mut bytes = vec![0; len as usize];
    // SAFETY: `bytes` has the capacity returned by the sizing call above.
    let written = unsafe {
        WideCharToMultiByte(
            code_page,
            0,
            wide.as_ptr(),
            wide_len,
            bytes.as_mut_ptr(),
            len,
            std::ptr::null(),
            std::ptr::null_mut(),
        )
    };
    if written == len { bytes } else { Vec::new() }
}

fn title_path(module: *mut c_void) -> Option<String> {
    let base = if module.is_null() {
        runtime::main_image()?
    } else {
        module as usize
    };
    Some(runtime::image_path(base)?.to_string_lossy().into_owned())
}

/// The languages the title's package names for its texts (`Resource
/// Language` in its manifest), by their first part.
const TITLE_LANGUAGES: [&str; 10] = ["de", "en", "es", "fr", "it", "ko", "pl", "pt", "ru", "zh"];

/// The language of `shown` (those Windows is shown in, the preferred one
/// first) the title is told instead of `format`, the locale of the user's
/// dates and numbers. On the console the two are one setting; on a PC the
/// texts of an English Windows with German dates should be English. `None`:
/// `format` stands, which names the same language, maybe a variant the user
/// chose (`es-MX`), or Windows is shown in one the title does not have.
fn shown_instead<'a>(format: &str, shown: &'a [String]) -> Option<&'a str> {
    let language = |name: &str| name.split('-').next().unwrap_or_default().to_ascii_lowercase();
    let shown = shown.first()?.as_str();
    let wanted = language(shown);
    // Chinese in the other script is another language to a reader.
    let same = wanted == language(format) && (wanted != "zh" || traditional_chinese(shown) == traditional_chinese(format));
    (!same && TITLE_LANGUAGES.contains(&wanted.as_str())).then_some(shown)
}

/// Whether the locale `name` of a Chinese language is written in the
/// traditional script: by the script it names, else by its region.
fn traditional_chinese(name: &str) -> bool {
    let has = |part: &str| name.split('-').skip(1).any(|p| p.eq_ignore_ascii_case(part));
    has("Hant") || (!has("Hans") && ["TW", "HK", "MO", "CHT"].into_iter().any(has))
}

/// The locale the title is told where none is asked for; `None`: Windows' own
/// answer, the regional format.
fn shown_locale() -> Option<Vec<u16>> {
    let mut name = [0u16; 85];
    let written = host::user_locale(name.as_mut_ptr(), name.len() as i32);
    let format = String::from_utf16_lossy(&name[..usize::try_from(written - 1).unwrap_or(0)]);
    let shown = xiaohu_core::i18n::system_languages();
    let told = shown_instead(&format, &shown);
    tracing::info!(
        shown = shown.first().map_or("", String::as_str),
        %format,
        told = told.unwrap_or(&format),
        "the title's language: that of Windows (XIAOHU_GAME_LANGUAGE names another; `format`: the regional format's); one chosen in the game's own settings wins over it"
    );
    let wide: Vec<u16> = told?.encode_utf16().chain(Some(0)).collect();
    host::is_locale(&wide).then_some(wide)
}

/// The locale `XIAOHU_GAME_LANGUAGE` (alias `VICTORY_GAME_LANGUAGE`) names
/// (`es-MX`; `es_MX` is taken too): `None` when it is unset or `auto`, or,
/// with a warning, no locale's name.
fn asked_locale(value: Option<&str>) -> Option<Vec<u16>> {
    let name = value?.trim();
    if name.is_empty() || name.eq_ignore_ascii_case("auto") {
        return None;
    }
    let wide: Vec<u16> = name
        .replace('_', "-")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    if !host::is_locale(&wide) {
        tracing::warn!(
            "XIAOHU_GAME_LANGUAGE: Windows knows no locale {name:?}; the title follows Windows' own"
        );
        return None;
    }
    tracing::info!(
        "XIAOHU_GAME_LANGUAGE: the title is told {name} as the system's language; one chosen in the game's own settings wins over it"
    );
    Some(wide)
}

/// Writes `name`, which ends in a NUL, as `GetUserDefaultLocaleName` does:
/// the units written, or 0 where `out` has no room.
fn give_locale(name: &[u16], out: *mut u16, units: i32) -> i32 {
    if out.is_null() || usize::try_from(units).is_ok_and(|n| n < name.len()) || units < 0 {
        host::set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    }
    // SAFETY: the title's buffer has room for `units` units, at least the name's.
    unsafe { std::ptr::copy_nonoverlapping(name.as_ptr(), out, name.len()) };
    name.len() as i32
}

/// The title picks the language of its texts and subtitles by this name.
pub extern "system" fn GetUserDefaultLocaleName(out: *mut u16, units: i32) -> i32 {
    static ASKED: std::sync::OnceLock<Option<Vec<u16>>> = std::sync::OnceLock::new();
    let configured = ASKED.get_or_init(|| {
        let raw = std::env::var("XIAOHU_GAME_LANGUAGE")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var("VICTORY_GAME_LANGUAGE").ok());
        if raw.as_deref().is_some_and(|v| v.trim().eq_ignore_ascii_case("format")) {
            return None;
        }
        asked_locale(raw.as_deref()).or_else(shown_locale)
    });
    match configured {
        Some(name) => give_locale(name, out, units),
        None => host::user_locale(out, units),
    }
}

/// `GetModuleFileName`'s contract: copy with a NUL; if it does not fit,
/// truncate to the buffer, report `ERROR_INSUFFICIENT_BUFFER` and return
/// the buffer size. A name that fits clears the last error, as the host
/// does: titles tell a truncated name from a whole one by checking it.
fn copy_truncated<T: Copy + Default>(text: &[T], out: &mut [T]) -> u32 {
    let Some(room) = out.len().checked_sub(1) else {
        host::set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    };
    let n = text.len().min(room);
    out[..n].copy_from_slice(&text[..n]);
    out[n] = T::default();
    if n < text.len() {
        host::set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return out.len() as u32;
    }
    host::set_last_error(ERROR_SUCCESS);
    n as u32
}

const ERROR_SUCCESS: u32 = 0;
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

/// Console-only DLLs we implement load as a pseudo handle (titles load
/// `xgameruntime.dll` this way), the title's DLLs as the images we map
/// (on first use if nothing imports them); allow-listed host DLLs load from
/// System32 only, never from the current folder or an arbitrary path.
pub extern "system" fn LoadLibraryExA(
    name: *const u8,
    file: *mut c_void,
    flags: u32,
) -> *mut c_void {
    if name.is_null() {
        return host::load_null_library(file, flags);
    }
    load_host(&narrow(name), file, flags)
}

/// See [`LoadLibraryExA`].
pub extern "system" fn LoadLibraryExW(
    name: *const u16,
    file: *mut c_void,
    flags: u32,
) -> *mut c_void {
    if name.is_null() {
        return host::load_null_library(file, flags);
    }
    load_host(&wide(name), file, flags)
}

fn load_host(path: &str, file: *mut c_void, flags: u32) -> *mut c_void {
    if let Some(handle) = find_module(path, runs_code(flags)) {
        return handle;
    }
    if !is_allowed_host_path(path) {
        refuse(path);
        host::set_last_error(ERROR_MOD_NOT_FOUND);
        return std::ptr::null_mut();
    }
    crate::host::load_system_library(&dll_file(path), file, flags)
}

/// False for loads as data or resources (`DONT_RESOLVE_DLL_REFERENCES`,
/// `LOAD_LIBRARY_AS_DATAFILE(_EXCLUSIVE)`, `AS_IMAGE_RESOURCE`): those run
/// no code, so a title DLL we have not mapped can go to the host.
fn runs_code(flags: u32) -> bool {
    flags & (0x1 | 0x2 | 0x20 | 0x40) == 0
}

pub extern "system" fn LoadLibraryA(name: *const u8) -> *mut c_void {
    LoadLibraryExA(name, std::ptr::null_mut(), 0)
}

pub extern "system" fn LoadLibraryW(name: *const u16) -> *mut c_void {
    LoadLibraryExW(name, std::ptr::null_mut(), 0)
}

/// Looks up our implementations behind a pseudo handle; real modules go to
/// the host.
pub extern "system" fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void {
    // `NULL` is the process's exe, which for the title is its own image.
    let module = if module.is_null() {
        runtime::main_image().unwrap_or(0) as *mut c_void
    } else {
        module
    };
    let Some(m) = registry().iter().find(|m| handle(m) == module) else {
        return host_override(module, name).unwrap_or_else(|| host::get_proc_address(module, name));
    };
    // Values below 0x10000 are ordinals; we export by name only. A miss
    // fails as the host's does, with the last error set.
    if (name as usize) < 0x1_0000 {
        tracing::warn!(
            module = m.name,
            ordinal = name as usize,
            "GetProcAddress: by ordinal, not supported"
        );
        host::set_last_error(ERROR_PROC_NOT_FOUND);
        return std::ptr::null_mut();
    }
    // SAFETY: not an ordinal, so the title passes a NUL-terminated name.
    let name = unsafe { CStr::from_ptr(name.cast()) }.to_string_lossy();
    match m.exports.iter().find(|e| e.name == name) {
        Some(e) => e.address as *mut c_void,
        None => {
            tracing::warn!(module = m.name, %name, "GetProcAddress: not implemented");
            host::set_last_error(ERROR_PROC_NOT_FOUND);
            std::ptr::null_mut()
        }
    }
}

/// What a host module's `name` (or ordinal) is bound to at import binding
/// when we override it: a title that looks a function up by name must not
/// get past our overrides (the network guard, path rewriting).
fn host_override(module: *mut c_void, name: *const u8) -> Option<*mut c_void> {
    if module.is_null() || name.is_null() || runtime::image_path(module as usize).is_some() {
        return None;
    }
    let symbol = if (name as usize) < 0x1_0000 {
        format!("#{}", name as usize)
    } else {
        narrow(name)
    };
    let mut path = [0u16; 260];
    let len = host::get_module_file_name_w(module, path.as_mut_ptr(), path.len() as u32) as usize;
    let path = String::from_utf16_lossy(&path[..len.min(path.len())]);
    let file = path.rsplit('\\').next()?;
    crate::registry::lookup(file, &symbol).map(|address| address as *mut c_void)
}

/// Our pseudo modules and the title's images stay loaded: `LoadLibrary`
/// took no reference on them, so the host's count must not drop.
pub extern "system" fn FreeLibrary(module: *mut c_void) -> i32 {
    if registry().iter().any(|m| handle(m) == module)
        || runtime::image_path(module as usize).is_some()
    {
        return 1;
    }
    host::free_library(module)
}

/// Title images hear of thread starts and ends from us, not from the
/// Windows loader (`xiaohu_loader::disable_thread_calls`).
pub extern "system" fn DisableThreadLibraryCalls(module: *mut c_void) -> i32 {
    host::disable_thread_library_calls(module)
}

/// Title debug output goes to our log (no debugger needs to be attached).
pub extern "system" fn OutputDebugStringA(text: *const u8) {
    if !text.is_null() {
        let text = narrow(text);
        host::note_title_output(text.trim());
        tracing::info!(target: "title", "{}", text.trim_end());
    }
}

/// See [`OutputDebugStringA`].
pub extern "system" fn OutputDebugStringW(text: *const u16) {
    if !text.is_null() {
        let text = wide(text);
        host::note_title_output(text.trim());
        tracing::info!(target: "title", "{}", text.trim_end());
    }
}

/// Allow saves right through cleanup. The last check depends on whether
/// the host still has CRT exit callbacks to run.
fn finish_exit_with<R>(
    wait_saves: impl FnOnce(),
    run_hooks: impl FnOnce(),
    finish_metadata: impl FnOnce(),
    final_wait: impl FnOnce() -> R,
) -> R {
    wait_saves();
    run_hooks();
    finish_metadata();
    final_wait()
}

/// The CRT's `exit`, through which the title's entry point returns: logs
/// the code and the caller, runs the orderly-shutdown hooks, then exits on
/// the host.
///
/// The title ending itself is a clean end, whatever its code, as `run`
/// returning is: the host's exit never returns to `run`, so the hooks run
/// here, before the host's exit ends the other threads. After an unhandled
/// exception was reported, a run may still end through here (the title's
/// own filter, or the handler around its entry point): that run crashed, so
/// the hooks are left out. The report is the loader's
/// (`xiaohu_loader::unhandled_reported`), which both unhandled filters
/// reach.
pub extern "C" fn exit(code: i32) -> ! {
    crate::modules::gameinput::stop_rumble();
    tracing::info!(code, from = %host::callers(), "title: exits");
    finish_exit_with(
        super::lifecycle::finish_saves_before_exit,
        || {
            // Caught: a panic must not unwind out of this `extern "C"` function,
            // and the title still exits with its own code.
            if !host::unhandled_reported()
                && std::panic::catch_unwind(super::lifecycle::run_orderly_shutdown_hooks).is_err()
            {
                tracing::warn!("title exit: an orderly-shutdown step panicked; the title still exits");
            }
        },
        || {
            crate::playtime::checkpoint();
            xiaohu_core::logging::flush_on_termination();
            crate::achievements::finish();
        },
        // The loader checks again after the title's CRT exit functions.
        super::lifecycle::finish_saves_before_exit,
    );
    host::exit(code)
}

/// The CRT's `abort` (also reached from `terminate`): logged like [`exit`].
pub extern "C" fn abort() -> ! {
    crate::modules::gameinput::stop_rumble();
    tracing::error!(from = %host::callers(), "title: aborts");
    host::abort()
}

/// The CRT's `terminate` and the STL's invalid-argument exit: logged, then
/// the host's `abort`.
pub extern "C" fn terminate() -> ! {
    crate::modules::gameinput::stop_rumble();
    tracing::error!(from = %host::callers(), "title: calls terminate");
    host::abort()
}

/// See [`terminate`].
pub extern "C" fn _invalid_parameter_noinfo_noreturn() -> ! {
    crate::modules::gameinput::stop_rumble();
    tracing::error!(from = %host::callers(), "title: passed an invalid parameter");
    host::abort()
}

/// Logs where the host C runtime's `abort` was called from: an exit (code 3,
/// or the fast-fail exception 0xC0000409 when the C runtime reports the
/// fault, as the Windows C runtime does by default in release builds) that
/// the title's own hooks above never see, from inside a host DLL the title
/// passes through to (its C++ runtime terminating on an exception nothing
/// catches, a library's own fatal check) or from ours.
/// Under Proton the title vanished this way during its first load with
/// nothing in any log. The handler returns, and the abort goes on.
pub fn report_host_aborts() {
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    unsafe extern "C" {
        fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    }
    extern "C" fn on_abort(_: i32) {
        crate::modules::gameinput::stop_rumble();
        // The exit code will be a crash's: only a compile on this very thread is to blame for it.
        // SAFETY: a plain query.
        let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        xiaohu_core::pipeline_in_flight::crashed(thread, "");
        let mut frames = [std::ptr::null_mut(); 40];
        // SAFETY: fills at most `frames.len()` return addresses.
        let n = unsafe {
            RtlCaptureStackBackTrace(
                0,
                frames.len() as u32,
                frames.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        };
        let stack: Vec<_> = frames[..usize::from(n)]
            .iter()
            .map(|&f| xiaohu_loader::locate(f as usize))
            .collect();
        xiaohu_loader::log_crash(&host_abort_line(&std::thread::current(), &stack));
    }
    const SIGABRT: i32 = 22;
    // SAFETY: the C runtime's `signal` with a handler of the right type.
    unsafe { signal(SIGABRT, on_abort) };
}

/// The crash-log line for a host abort on `thread`, its stack innermost
/// first.
fn host_abort_line(thread: &std::thread::Thread, stack: &[String]) -> String {
    format!(
        "host abort (the process ends with exit code 3, or 0xC0000409 if the C runtime reports \
         the fault) on thread {:?} ({}): {}",
        thread.id(),
        thread.name().unwrap_or("unnamed"),
        stack.join(" < ")
    )
}

/// The title's unhandled-exception filter. Ours stands in front of it and
/// reports the crash first; the title still gets its own back.
static TITLE_FILTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub extern "system" fn SetUnhandledExceptionFilter(filter: usize) -> usize {
    host::set_unhandled_exception_filter(report_unhandled);
    TITLE_FILTER.swap(filter, std::sync::atomic::Ordering::AcqRel)
}

extern "system" fn report_unhandled(info: *const c_void) -> i32 {
    crate::modules::gameinput::stop_rumble();
    host::report_unhandled(info);
    match TITLE_FILTER.load(std::sync::atomic::Ordering::Acquire) {
        0 => 0, // EXCEPTION_CONTINUE_SEARCH
        filter => {
            type Filter = extern "system" fn(*const c_void) -> i32;
            // SAFETY: the title registered this filter.
            let filter: Filter = unsafe { std::mem::transmute(filter) };
            filter(info)
        }
    }
}

/// Direct Win32 exit bypasses the CRT exit table: log caller before exiting.
pub extern "system" fn ExitProcess(code: u32) -> ! {
    crate::modules::gameinput::stop_rumble();
    tracing::info!(code, from = %host::callers(), "title: calls ExitProcess");
    finish_exit_with(
        super::lifecycle::finish_saves_before_exit,
        || {},
        || {
            crate::playtime::checkpoint();
            xiaohu_core::logging::flush_on_termination();
            crate::achievements::finish();
        },
        super::lifecycle::seal_saves_before_exit,
    );
    host::exit_process(code)
}

/// See [`exit`]; only the current process is logged.
pub extern "system" fn TerminateProcess(process: *mut c_void, code: u32) -> i32 {
    if host::is_current_process(process) {
        crate::modules::gameinput::stop_rumble();
        tracing::info!(code, from = %host::callers(), "title: terminates the process");
        let _idle = finish_exit_with(
            super::lifecycle::finish_saves_before_exit,
            || {},
            || {
                crate::playtime::checkpoint();
                xiaohu_core::logging::flush_on_termination();
                crate::achievements::finish();
            },
            super::lifecycle::hold_saves_before_exit,
        );
        return host::terminate_process(process, code);
    }
    host::terminate_process(process, code)
}

/// Raises the title's lowest two thread priorities (`IDLE` = -15 and
/// `LOWEST` = -2) to `BELOW_NORMAL` (-1). Six of the title's threads (the
/// streaming pager among them) ask for `IDLE`; on a PC shared with other
/// programs and pipeline-compilation workers, `IDLE` threads can be starved
/// for 1–5 seconds, stalling asset streaming. Opt out with
/// `VICTORY_TITLE_PRIORITIES=0` or `XIAOHU_TITLE_PRIORITIES=0`.
fn title_priority(asked: i32) -> i32 {
    const IDLE: i32 = -15;
    const LOWEST: i32 = -2;
    const BELOW_NORMAL: i32 = -1;
    match asked {
        IDLE..=LOWEST => BELOW_NORMAL,
        other => other,
    }
}

/// Default title thread priority ceiling (`THREAD_PRIORITY_NORMAL` = `0`):
/// prevents spinning console worker threads asking for `HIGHEST` (`2`) from
/// preempting frame-submit and helper threads while always preserving
/// `TIME_CRITICAL` (`15`, audio).
const DEFAULT_TITLE_PRIORITY_MAX: i32 = 0;

/// Parses `VICTORY_TITLE_PRIORITY_MAX` / `XIAOHU_TITLE_PRIORITY_MAX`:
/// - Unset / empty: `Some(0)` (`THREAD_PRIORITY_NORMAL`).
/// - `"off"`, `"none"`, `"unlimited"` (case-insensitive): `None` (uncapped).
/// - Numeric integer: `Some(n.clamp(-2, 2))`.
fn parse_priority_max(value: Option<&str>) -> Option<i32> {
    let Some(trimmed) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Some(DEFAULT_TITLE_PRIORITY_MAX);
    };
    if trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("unlimited")
    {
        return None;
    }
    match trimmed.parse::<i32>() {
        Ok(n) => Some(n.clamp(-2, 2)),
        Err(_) => Some(DEFAULT_TITLE_PRIORITY_MAX),
    }
}

/// `VICTORY_TITLE_PRIORITY_MAX` / `XIAOHU_TITLE_PRIORITY_MAX` (default `0`,
/// numeric `-2..=2`, or `off`/`none`/`unlimited` to disable): caps title
/// thread priorities while preserving `TIME_CRITICAL` (`15`, audio), so
/// spinning job threads requesting `HIGHEST` (`2`) cannot preempt frame-submit
/// threads.
fn priority_max() -> Option<i32> {
    static MAX: std::sync::OnceLock<Option<i32>> = std::sync::OnceLock::new();
    *MAX.get_or_init(|| {
        let raw = std::env::var("XIAOHU_TITLE_PRIORITY_MAX")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_TITLE_PRIORITY_MAX")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        let max = parse_priority_max(raw.as_deref());
        match max {
            Some(n) => tracing::info!(
                n,
                "title thread priorities capped (VICTORY_TITLE_PRIORITY_MAX / XIAOHU_TITLE_PRIORITY_MAX, default 0, off to disable), time-critical kept"
            ),
            None => tracing::info!(
                "title thread priority cap disabled (VICTORY_TITLE_PRIORITY_MAX / XIAOHU_TITLE_PRIORITY_MAX=off)"
            ),
        }
        max
    })
}

const THREAD_PRIORITY_TIME_CRITICAL: i32 = 15;
const THREAD_MODE_BACKGROUND_BEGIN: i32 = 0x0001_0000;
const THREAD_MODE_BACKGROUND_END: i32 = 0x0002_0000;

/// Holds `given` at `max` at most while keeping `TIME_CRITICAL` (`15`) and
/// background-mode commands (`THREAD_MODE_BACKGROUND_BEGIN/END`).
fn held_at(given: i32, max: Option<i32>) -> i32 {
    if matches!(
        given,
        THREAD_PRIORITY_TIME_CRITICAL | THREAD_MODE_BACKGROUND_BEGIN | THREAD_MODE_BACKGROUND_END
    ) {
        return given;
    }
    match max {
        Some(max) => given.min(max),
        None => given,
    }
}

/// What a thread that asked for `asked` gets under the cap `max`, `given` being
/// what the cap and the floor leave: with `light`
/// ([`xiaohu_core::threads::keep_light_priority`]) the one step above normal
/// it asked for, where the cap is at normal. A thread that asked for two steps
/// (a job thread) stays under the cap, and any other cap is the player's own.
fn light_step(asked: i32, given: i32, max: Option<i32>, light: bool) -> i32 {
    const ABOVE_NORMAL: i32 = 1;
    if light && asked == ABOVE_NORMAL && max == Some(0) { ABOVE_NORMAL } else { given }
}

/// `XIAOHU_TITLE_PRIORITY_MIN` (off): no thread of the title below this. The
/// title's streaming and other background threads ask for `IDLE`, `LOWEST` or
/// `BELOW_NORMAL` and get `BELOW_NORMAL` ([`title_priority`]): on the console
/// they fill what the frame leaves over. On a PC whose processors other
/// programs hold at normal priority nothing is left over, and such a thread
/// stands for as long as the others work, with any lock it holds. At `0` it
/// takes turns with them.
fn parse_priority_min(value: Option<&str>) -> Option<i32> {
    let value = value.map(str::trim).filter(|v| !v.is_empty())?;
    value.parse::<i32>().ok().map(|n| n.clamp(-2, 0))
}

fn priority_min() -> Option<i32> {
    static MIN: std::sync::OnceLock<Option<i32>> = std::sync::OnceLock::new();
    *MIN.get_or_init(|| {
        let min = parse_priority_min(std::env::var("XIAOHU_TITLE_PRIORITY_MIN").ok().as_deref());
        if let Some(n) = min {
            tracing::info!(n, "title thread priorities: none below this (XIAOHU_TITLE_PRIORITY_MIN)");
        }
        min
    })
}

/// Holds `given`, already under the cap `max`, at `min` at least. The cap wins
/// where the two cross.
fn lifted_to(given: i32, min: Option<i32>, max: Option<i32>) -> i32 {
    match min {
        Some(min) => given.max(max.map_or(min, |max| min.min(max))),
        None => given,
    }
}

/// Whether the call asks for Windows' background mode, or its end, while no
/// title thread may stand below normal. The mode is priority 4 whatever the
/// process has, so it goes unheard.
fn background_mode_unheard(asked: i32, min: Option<i32>) -> bool {
    min == Some(0) && matches!(asked, THREAD_MODE_BACKGROUND_BEGIN | THREAD_MODE_BACKGROUND_END)
}

fn keep_priority_boost() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_KEEP_PRIORITY_BOOST", "VICTORY_KEEP_PRIORITY_BOOST").unwrap_or(true)
    })
}

fn boost_disable_arg(asked_disable: i32, keep_boost: bool) -> i32 {
    if keep_boost { 0 } else { asked_disable }
}

/// Windows lifts a thread for a moment when what it waits for arrives. The
/// title switches that off once, at its start, for the whole process: its
/// threads, ours and the driver's, those made later too. We leave the lift on
/// (`XIAOHU_KEEP_PRIORITY_BOOST`, default on; `0` passes the title's call on):
/// beside 12 busy programs, at normal process priority, the title made 28 and
/// 22 frames a second without it, 49 and 55 with it, and none took over 40 ms.
/// The log says once what the title asked and what Windows then has in effect.
pub extern "system" fn SetProcessPriorityBoost(process: *mut c_void, disable_boost: i32) -> i32 {
    static SAID: std::sync::Once = std::sync::Once::new();
    let keep = keep_priority_boost();
    let done = host::set_process_priority_boost(process, boost_disable_arg(disable_boost, keep));
    SAID.call_once(|| {
        // The title reads the call's error, not the log's.
        let error = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        tracing::info!(
            asked = lift_word(Some(disable_boost != 0)),
            in_effect = lift_word(host::process_priority_boost_disabled(process)),
            accepted = done != 0,
            kept_by_switch = keep,
            "kernel: the title sets Windows' lift of woken threads for the whole process (XIAOHU_KEEP_PRIORITY_BOOST)"
        );
        host::set_last_error(error as u32);
    });
    done
}

/// Windows' lift of woken threads, from its "disabled" flag, for the log.
fn lift_word(disabled: Option<bool>) -> &'static str {
    match disabled {
        Some(true) => "off",
        Some(false) => "on",
        None => "not told",
    }
}

/// [`title_priority`], [`priority_max`] and [`priority_min`].
pub extern "system" fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32 {
    static AS_SET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let as_set = *AS_SET.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_TITLE_PRIORITIES", "VICTORY_TITLE_PRIORITIES") == Some(false)
    });
    let base = if as_set { priority } else { title_priority(priority) };
    let (min, max) = (priority_min(), priority_max());
    if background_mode_unheard(priority, min) {
        return 1;
    }
    let light = xiaohu_core::threads::keep_light_priority();
    let given = light_step(priority, lifted_to(held_at(base, max), min, max), max, light);
    if light && given == 1 {
        // A handful is expected; more, or a busy one among them, speaks
        // against the switch. The places tell which they are.
        static KEPT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if KEPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 16 {
            tracing::info!(
                thread = host::thread_id_of(thread),
                made_by = %host::callers(),
                "title thread keeps one step above normal (XIAOHU_KEEP_LIGHT_PRIORITY)"
            );
        }
    }
    if max.is_some() && (-16..=47).contains(&priority) {
        static ASKED_BITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let bit = 1u64 << (priority + 16) as u32;
        if ASKED_BITS.load(std::sync::atomic::Ordering::Relaxed) & bit == 0
            && ASKED_BITS.fetch_or(bit, std::sync::atomic::Ordering::Relaxed) & bit == 0
        {
            tracing::info!(
                asked = priority,
                given,
                "title thread requested priority (logged once per value)"
            );
        }
    }
    if xiaohu_core::threads::critical_threads_enabled()
        && !matches!(
            priority,
            THREAD_PRIORITY_TIME_CRITICAL
                | THREAD_MODE_BACKGROUND_BEGIN
                | THREAD_MODE_BACKGROUND_END
        )
    {
        let tid = host::thread_id_of(thread);
        if tid != 0 && xiaohu_core::threads::is_critical_tid(tid) {
            xiaohu_core::threads::record_clobber_prevented();
            return 1;
        }
        const THREAD_PRIORITY_HIGHEST: i32 = 2;
        if priority == THREAD_PRIORITY_HIGHEST && tid != 0 {
            if tid == host::current_thread_id() {
                let ok = host::set_thread_priority(thread, given);
                if ok != 0 {
                    super::waits::bump_priority_epoch();
                }
                xiaohu_core::threads::promote_critical_thread(
                    xiaohu_core::threads::CriticalTier::JobWorker,
                );
                return ok;
            }
            xiaohu_core::threads::note_pending_critical_tid(
                tid,
                xiaohu_core::threads::CriticalTier::JobWorker,
            );
        }
    }
    let ok = host::set_thread_priority(thread, given);
    if ok != 0 {
        super::waits::bump_priority_epoch();
    }
    ok
}

/// The pseudo handle of one of our modules: its address, never a real image.
fn handle(m: &HleModule) -> *mut c_void {
    m as *const HleModule as *mut c_void
}

/// The file name a module name means: its last component, and, as the
/// Windows loader reads it, a name without extension is a DLL.
fn dll_file(path: &str) -> String {
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    if file.contains('.') {
        file.to_owned()
    } else {
        format!("{file}.dll")
    }
}

/// True if `path` is either a bare DLL name or an explicit path directly inside
/// Windows' `System32` directory (no subdirectories or traversal). Prevents an
/// already `HostPolicy`-allowed DLL (checked in [`find_module`]) from being
/// planted in the current folder or an arbitrary path.
fn is_allowed_host_path(path: &str) -> bool {
    if crate::host::is_bare_dll_name(path) {
        return true;
    }
    let normalized = path.replace('/', "\\");
    let Some((dir, file)) = normalized.rsplit_once('\\') else {
        return false;
    };
    if !crate::host::is_bare_dll_name(file) {
        return false;
    }
    let system_root = std::env::var("SystemRoot")
        .or_else(|_| std::env::var("WINDIR"))
        .unwrap_or_else(|_| r"C:\Windows".to_owned());
    let sys32 = format!("{}\\system32", system_root.trim_end_matches(['\\', '/']));
    dir.eq_ignore_ascii_case(&sys32)
}

/// The title's images and our console modules by name; `None` leaves the
/// name to the host, which only DLLs `HostPolicy` passes through get (as at
/// import binding); others fail. With `load`, a title DLL not mapped yet is
/// mapped now.
fn find_module(path: &str, load: bool) -> Option<*mut c_void> {
    let file = dll_file(path);
    // Loads go through the title DLL loader first: it waits for a DLL that
    // another thread is still initialising, as the Windows loader lock does.
    if load {
        match runtime::load_title_dll(&file) {
            Ok(Some(base)) => return Some(base as *mut c_void),
            Ok(None) => {}
            // Not the host: it would load the unpatched DLL from the title's folder.
            Err(error) => {
                tracing::error!(dll = file, %error, "title DLL: mapping failed");
                host::set_last_error(ERROR_MOD_NOT_FOUND);
                return Some(std::ptr::null_mut());
            }
        }
    }
    if let Some(base) = runtime::image_named(&file) {
        return Some(base as *mut c_void);
    }
    // DLLs the host has too are real host modules, whatever `--strict` says.
    let host_dll = HostPolicy::default().allows(&file);
    if !host_dll && let Some(m) = registry().iter().find(|m| m.serves(&file)) {
        if load {
            tracing::debug!(dll = file, "pseudo module: loaded");
        }
        return Some(handle(m));
    }
    if host_dll {
        return None;
    }
    // Any other host DLL (wininet, urlmon, ...) is beyond what we guard, and
    // the console does not have it.
    refuse(&file);
    host::set_last_error(ERROR_MOD_NOT_FOUND);
    Some(std::ptr::null_mut())
}

/// Logs a DLL name the title is refused, once.
fn refuse(file: &str) {
    static REFUSED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let file = file.to_ascii_lowercase();
    let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    if !refused.contains(&file) {
        // (The title asks for this one at every start and goes on without.)
        if file == "rpcrt4.dll" {
            tracing::info!(dll = file, "host DLL: outside the host policy, refused");
        } else {
            tracing::warn!(dll = file, "host DLL: outside the host policy, refused");
        }
        refused.push(file);
    }
}

/// The title's `main` arguments: the count and the vector the C runtime's
/// `__argc` and `__argv` would hold in a process of the title's own.
struct TitleArgs {
    argc: usize,
    argv: usize,
}

static TITLE_ARGS: std::sync::OnceLock<TitleArgs> = std::sync::OnceLock::new();

/// Builds the value in `cell` on the first call only: `get_or_init` never
/// runs a later call's closure, so a repeat [`set_title_args`] allocates
/// nothing (the title-args test counts builds to pin this).
fn init_once<T>(cell: &std::sync::OnceLock<T>, build: impl FnOnce() -> T) -> &T {
    cell.get_or_init(build)
}

/// The title's executable and the arguments given for it. Set once, before
/// the title starts; without it the title reads ours from the host's C
/// runtime, where its first argument is our subcommand (the title compares
/// `argv[1]` alone with `-skipToIIS`, title+0x2216220).
pub fn set_title_args(exe: &std::path::Path, args: &[String]) {
    // Set once: `init_once` runs the building closure exactly once, so
    // concurrent repeat calls neither race a check-then-set nor allocate
    // and leak a losing set of strings/vector into the process.
    init_once(&TITLE_ARGS, || {
        let strings: Vec<*mut std::ffi::c_char> =
            std::iter::once(exe.to_string_lossy().into_owned())
                .chain(args.iter().cloned())
                .filter_map(|arg| std::ffi::CString::new(arg).ok())
                .map(std::ffi::CString::into_raw)
                .collect();
        let argc = Box::leak(Box::new(strings.len() as i32));
        // The vector ends with a null pointer, as the C runtime's does.
        let vector: &'static mut [*mut std::ffi::c_char] = Box::leak(
            strings
                .into_iter()
                .chain(std::iter::once(std::ptr::null_mut()))
                .collect(),
        );
        let argv = Box::leak(Box::new(vector.as_mut_ptr()));
        TitleArgs {
            argc: std::ptr::from_mut(argc) as usize,
            argv: std::ptr::from_mut(argv) as usize,
        }
    });
}

/// `int* __p___argc()`: the address of the title's argument count.
pub extern "C" fn __p___argc() -> *mut i32 {
    match TITLE_ARGS.get() {
        Some(args) => args.argc as *mut i32,
        None => host!("ucrtbase.dll", "__p___argc": extern "C" fn() -> *mut i32)(),
    }
}

/// `char*** __p___argv()`: the address of the title's argument vector.
pub extern "C" fn __p___argv() -> *mut *mut *mut std::ffi::c_char {
    match TITLE_ARGS.get() {
        Some(args) => args.argv as *mut *mut *mut std::ffi::c_char,
        None => {
            host!("ucrtbase.dll", "__p___argv": extern "C" fn() -> *mut *mut *mut std::ffi::c_char)(
            )
        }
    }
}

/// `_register_thread_local_exe_atexit_callback`, which the title's C runtime
/// calls at its start with what runs the destructors of its executable's
/// thread-local objects: taken here and not handed to the host's C runtime.
/// That one keeps a single callback for the process and ends the process
/// at a second (`terminate`), and the host program's own start-up may have
/// registered one first (the build with the Tracy client does). The
/// title's is not called: it would run at the title's return from `main`,
/// where the process ends.
pub extern "C" fn _register_thread_local_exe_atexit_callback(_callback: usize) {}

const ERROR_MOD_NOT_FOUND: u32 = 126;
const ERROR_PROC_NOT_FOUND: u32 = 127;

/// What the title has asked to commit over the calls below: every successful
/// `MEM_COMMIT` adds its size, and nothing subtracts.
///
/// It is **not** live title memory, and must not be read as a balance
/// against the console's memory or the card's. `VirtualFree` is not
/// subtracted (a release gives back a whole reservation, and what that
/// reservation held is not known at this layer), and a second commit over
/// pages already committed is counted again. Take it as how much the title
/// has asked for over the run — a figure the layer had none of before, and
/// the one that makes a run's memory line add up.
///
/// Why it exists: a title's `VirtualAlloc` is the one allocation in the
/// process that neither the layer's pools nor Rust's allocator sees, so
/// without it a run's memory has a hole in it exactly where the title is
/// largest: one run of this title committed 35 GB in 2048 MB regions while a
/// tracking allocator in `xiaohu` caught nothing at all.
static TITLE_COMMIT_REQUESTED: AtomicU64 = AtomicU64::new(0);

/// `VirtualAlloc`, called by the title and answered by the host's own: the
/// layer adds what it commits to [`TITLE_COMMIT_REQUESTED`] and names every
/// ask of 256 MiB or more, and otherwise does what it did before this was
/// served at all, which was nothing (the import went straight to the host).
/// Measuring only: an ask the console's memory cannot hold is still made.
pub extern "system" fn VirtualAlloc(
    address: *const c_void,
    size: usize,
    kind: u32,
    protect: u32,
) -> *mut c_void {
    // SAFETY: the host's own export, with the arguments it takes.
    let done =
        unsafe { windows_sys::Win32::System::Memory::VirtualAlloc(address, size, kind, protect) };
    if !done.is_null() && kind & MEM_COMMIT != 0 {
        let requested =
            TITLE_COMMIT_REQUESTED.fetch_add(size as u64, Ordering::Relaxed) + size as u64;
        if size >= BIG_ASK {
            tracing::warn!(
                size_mb = size >> 20,
                requested_mb = requested >> 20,
                kind = format_args!("{kind:#x}"),
                protect = format_args!("{protect:#x}"),
                "title VirtualAlloc: a big ask"
            );
        }
    }
    done
}

/// `VirtualAllocEx`, counted into [`TITLE_COMMIT_REQUESTED`] like
/// [`VirtualAlloc`], for **whatever process handle the title passes** — the
/// figure covers every target, not only the title's own process. A title
/// passes its own process in practice, and the alternative (counting only
/// the current process's pseudo-handle) would silently drop the ask of one
/// that duplicated its own handle, so the total is left as it is and named
/// for what it covers.
pub extern "system" fn VirtualAllocEx(
    process: *mut c_void,
    address: *const c_void,
    size: usize,
    kind: u32,
    protect: u32,
) -> *mut c_void {
    // SAFETY: the host's own export, with the arguments it takes.
    let done = unsafe {
        windows_sys::Win32::System::Memory::VirtualAllocEx(process, address, size, kind, protect)
    };
    if !done.is_null() && kind & MEM_COMMIT != 0 {
        let requested =
            TITLE_COMMIT_REQUESTED.fetch_add(size as u64, Ordering::Relaxed) + size as u64;
        if size >= BIG_ASK {
            tracing::warn!(
                size_mb = size >> 20,
                requested_mb = requested >> 20,
                kind = format_args!("{kind:#x}"),
                "title VirtualAllocEx: a big ask"
            );
        }
    }
    done
}

/// `VirtualFree`, answered by the host's own. It cannot subtract from
/// [`TITLE_COMMIT_REQUESTED`]: a release gives back a whole reservation and
/// what that reservation held is not known here.
pub extern "system" fn VirtualFree(address: *mut c_void, size: usize, kind: u32) -> i32 {
    // SAFETY: the host's own export, with the arguments it takes.
    unsafe { windows_sys::Win32::System::Memory::VirtualFree(address, size, kind) }
}

/// `MEM_COMMIT`, which `windows-sys` types as a plain `u32`.
const MEM_COMMIT: u32 = 0x1000;

/// An ask at or above this size is named in the log: the sizes a title
/// takes its streaming memory in, and the ones a run's memory line cannot
/// otherwise account for.
const BIG_ASK: usize = 256 << 20;

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "kernel",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-libraryloader-*",
            // Where a title's memory calls actually come from: without this
            // the exports below are never reached, and a title that imports
            // its memory functions through the API set commits memory the
            // layer neither counts nor bounds.
            "api-ms-win-core-memory-*",
            "api-ms-win-core-localization-*",
            "api-ms-win-core-processthreads-*",
            "api-ms-win-core-debug-*",
            "api-ms-win-core-errorhandling-*",
            "api-ms-win-crt-runtime-*",
        ],
        exports: vec![
            hle_export!(VirtualAlloc),
            hle_export!(VirtualAllocEx),
            hle_export!(VirtualFree),
            hle_export!(GetModuleHandleW),
            hle_export!(GetModuleHandleA),
            hle_export!(GetModuleFileNameW),
            hle_export!(GetModuleFileNameA),
            hle_export!(GetUserDefaultLocaleName),
            hle_export!(LoadLibraryExA),
            hle_export!(LoadLibraryExW),
            hle_export!(LoadLibraryA),
            hle_export!(LoadLibraryW),
            hle_export!(GetProcAddress),
            hle_export!(FreeLibrary),
            hle_export!(DisableThreadLibraryCalls),
            hle_export!(OutputDebugStringA),
            hle_export!(OutputDebugStringW),
            hle_export!(exit),
            hle_export!(ExitProcess),
            hle_export!(abort),
            hle_export!(terminate),
            hle_export!(_invalid_parameter_noinfo_noreturn),
            hle_export!(TerminateProcess),
            hle_export!(SetThreadPriority),
            hle_export!(SetProcessPriorityBoost),
            hle_export!(SetUnhandledExceptionFilter),
            hle_export!(__p___argc),
            hle_export!(__p___argv),
            hle_export!(_register_thread_local_exe_atexit_callback),
        ],
    }
}

/// The return addresses above the caller, as `module+rva`, for logs.
#[cfg(feature = "diagnostics")]
pub(crate) fn callers() -> String {
    host::callers()
}

mod host {
    use std::ffi::c_void;

    use windows_sys::Win32::Foundation::{FreeLibrary, SetLastError};
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    use windows_sys::Win32::System::LibraryLoader::{
        DisableThreadLibraryCalls, GetModuleFileNameA, GetModuleFileNameW, GetModuleHandleA,
        GetModuleHandleW, GetProcAddress, LoadLibraryExW,
    };
    use windows_sys::Win32::System::Threading::{
        ExitProcess, GetCurrentThreadId, GetProcessPriorityBoost, GetThreadId, SetProcessPriorityBoost, SetThreadPriority,
        TerminateProcess,
    };

    unsafe extern "C" {
        #[link_name = "exit"]
        fn crt_exit(code: i32) -> !;
        #[link_name = "abort"]
        fn crt_abort() -> !;
    }

    // SAFETY (every function): forwarding the title's own arguments to the
    // host API of the same name.

    pub(super) fn get_module_handle_w(name: *const u16) -> *mut c_void {
        // SAFETY: see above.
        unsafe { GetModuleHandleW(name) }
    }

    pub(super) fn get_module_handle_a(name: *const u8) -> *mut c_void {
        // SAFETY: see above.
        unsafe { GetModuleHandleA(name) }
    }

    pub(super) fn get_module_file_name_w(module: *mut c_void, out: *mut u16, size: u32) -> u32 {
        // SAFETY: see above.
        unsafe { GetModuleFileNameW(module, out, size) }
    }

    pub(super) fn get_module_file_name_a(module: *mut c_void, out: *mut u8, size: u32) -> u32 {
        // SAFETY: see above.
        unsafe { GetModuleFileNameA(module, out, size) }
    }

    /// Whether `name`, which ends in a NUL, is a locale Windows knows.
    pub(super) fn is_locale(name: &[u16]) -> bool {
        // SAFETY: a string that ends in a NUL.
        name.last() == Some(&0)
            && unsafe { windows_sys::Win32::Globalization::IsValidLocaleName(name.as_ptr()) } != 0
    }

    pub(super) fn user_locale(out: *mut u16, units: i32) -> i32 {
        // SAFETY: the title's own buffer and its size.
        unsafe { windows_sys::Win32::Globalization::GetUserDefaultLocaleName(out, units) }
    }

    pub(super) fn set_last_error(code: u32) {
        // SAFETY: see above.
        unsafe { SetLastError(code) }
    }

    pub(super) fn load_null_library(file: *mut c_void, flags: u32) -> *mut c_void {
        // SAFETY: forwarding a null library name preserves the host's error code.
        unsafe { LoadLibraryExW(std::ptr::null(), file, flags) }
    }

    pub(super) fn get_proc_address(module: *mut c_void, name: *const u8) -> *mut c_void {
        // SAFETY: see above.
        unsafe { GetProcAddress(module, name) }.map_or(std::ptr::null_mut(), |f| f as *mut c_void)
    }

    pub(super) fn free_library(module: *mut c_void) -> i32 {
        // SAFETY: see above.
        unsafe { FreeLibrary(module) }
    }

    pub(super) fn disable_thread_library_calls(module: *mut c_void) -> i32 {
        match xiaohu_loader::disable_thread_calls(module as usize) {
            Some(done) => i32::from(done),
            // SAFETY: see above.
            None => unsafe { DisableThreadLibraryCalls(module) },
        }
    }

    pub(super) fn exit(code: i32) -> ! {
        // SAFETY: see above.
        unsafe { crt_exit(code) }
    }

    pub(super) fn abort() -> ! {
        // SAFETY: see above.
        unsafe { crt_abort() }
    }

    pub(super) fn exit_process(code: u32) -> ! {
        // SAFETY: see above.
        unsafe { ExitProcess(code) }
    }

    pub(super) fn is_current_process(process: *mut c_void) -> bool {
        use windows_sys::Win32::System::Threading::{GetCurrentProcessId, GetProcessId};
        // SAFETY: a handle supplied by the title. A failed query returns zero.
        process as isize == -1 || unsafe { GetProcessId(process) == GetCurrentProcessId() }
    }

    pub(super) fn terminate_process(process: *mut c_void, code: u32) -> i32 {
        // SAFETY: see above.
        unsafe { TerminateProcess(process, code) }
    }

    pub(super) fn set_thread_priority(thread: *mut c_void, priority: i32) -> i32 {
        // SAFETY: see above.
        unsafe { SetThreadPriority(thread, priority) }
    }

    pub(super) fn current_thread_id() -> u32 {
        // SAFETY: no preconditions.
        unsafe { GetCurrentThreadId() }
    }

    pub(super) fn thread_id_of(thread: *mut c_void) -> u32 {
        if thread.is_null() {
            return 0;
        }
        // SAFETY: forwarding the title's thread handle to `GetThreadId`.
        unsafe { GetThreadId(thread) }
    }

    pub(super) fn set_process_priority_boost(process: *mut c_void, disable_boost: i32) -> i32 {
        // SAFETY: see above.
        unsafe { SetProcessPriorityBoost(process, disable_boost) }
    }

    /// Whether `process` has Windows' lift of woken threads switched off;
    /// `None` if Windows does not say.
    pub(super) fn process_priority_boost_disabled(process: *mut c_void) -> Option<bool> {
        let mut disabled = 0;
        // SAFETY: the title's own handle; one flag is written.
        (unsafe { GetProcessPriorityBoost(process, &mut disabled) } != 0).then_some(disabled != 0)
    }

    pub(super) fn set_unhandled_exception_filter(filter: extern "system" fn(*const c_void) -> i32) {
        // SAFETY: our filter takes the exception pointers as an opaque pointer.
        unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::SetUnhandledExceptionFilter(
                std::mem::transmute::<
                    extern "system" fn(*const c_void) -> i32,
                    windows_sys::Win32::System::Diagnostics::Debug::LPTOP_LEVEL_EXCEPTION_FILTER,
                >(filter),
            )
        };
    }

    pub(super) fn report_unhandled(info: *const c_void) {
        // SAFETY: the system's exception pointers, passed to the filter.
        unsafe { xiaohu_loader::report_unhandled(info.cast()) };
    }

    pub(super) fn unhandled_reported() -> bool {
        xiaohu_loader::unhandled_reported()
    }

    pub(super) fn note_title_output(line: &str) {
        xiaohu_loader::note_title_output(line);
    }

    /// Our caller's callers, as `module+rva`.
    pub(super) fn callers() -> String {
        let mut frames = [std::ptr::null_mut(); 12];
        // SAFETY: fills at most `frames.len()` return addresses.
        let n = unsafe {
            RtlCaptureStackBackTrace(
                2,
                frames.len() as u32,
                frames.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        };
        let names: Vec<_> = frames[..usize::from(n)]
            .iter()
            .map(|&f| xiaohu_loader::locate(f as usize))
            .collect();
        names.join(" < ")
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::GetLastError;

    #[test]
    fn the_title_is_given_the_locale_asked_for() {
        for (asked, name) in [("es-MX", "es-MX"), (" zh_CN ", "zh-CN"), ("fr-FR", "fr-FR")] {
            let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            assert_eq!(asked_locale(Some(asked)).as_deref(), Some(&name[..]), "{asked}");
        }
        for none in [None, Some(""), Some("Auto"), Some("not a locale"), Some("../x")] {
            assert_eq!(asked_locale(none), None, "{none:?}");
        }
        let name: Vec<u16> = "es-MX\0".encode_utf16().collect();
        let mut out = [7u16; 85];
        assert_eq!(give_locale(&name, out.as_mut_ptr(), 85), 6);
        assert_eq!(out[..7], [name[0], name[1], name[2], name[3], name[4], 0, 7]);
        // SAFETY: a plain query.
        let error = || unsafe { GetLastError() };
        for (at, units) in [
            (out.as_mut_ptr(), 5),
            (out.as_mut_ptr(), -1),
            (std::ptr::null_mut(), 85),
        ] {
            host::set_last_error(0);
            assert_eq!(give_locale(&name, at, units), 0);
            assert_eq!(error(), ERROR_INSUFFICIENT_BUFFER);
        }
    }

    #[test]
    fn the_title_speaks_the_language_windows_is_shown_in() {
        for (format, shown, told) in [
            ("de-DE", "en-US", Some("en-US")),
            ("nl-NL", "en-GB", Some("en-GB")),
            ("en-US", "zh-CN", Some("zh-CN")),
            // One language: the variant of the format, as before.
            ("es-MX", "es-ES", None),
            ("de-DE", "de-DE", None),
            // Chinese: the script counts, not the region alone.
            ("zh-CN", "zh-TW", Some("zh-TW")),
            ("zh-HK", "zh-Hans-CN", Some("zh-Hans-CN")),
            ("zh-HK", "zh-TW", None),
            ("zh-SG", "zh-Hans-CN", None),
            ("zh-Hans-HK", "zh-CN", None),
            // Not the title's: the format, as before.
            ("ru-RU", "uk-UA", None),
        ] {
            assert_eq!(shown_instead(format, &[shown.to_owned(), "fr-FR".to_owned()]), told, "{format}, {shown}");
        }
        assert_eq!(shown_instead("de-DE", &[]), None);
    }

    #[test]
    fn only_the_light_threads_keep_their_step() {
        let given = |asked, max, light| {
            light_step(asked, lifted_to(held_at(title_priority(asked), max), None, max), max, light)
        };
        let all = [-15, -2, -1, 0, 1, 2, 15];
        assert_eq!(all.map(|asked| given(asked, Some(0), false)), [-1, -1, -1, 0, 0, 0, 15]);
        assert_eq!(all.map(|asked| given(asked, Some(0), true)), [-1, -1, -1, 0, 1, 0, 15]);
        // Any other cap, or none, means what it says.
        for max in [Some(-1), Some(1), Some(2), None] {
            for asked in all {
                assert_eq!(given(asked, max, true), given(asked, max, false), "{asked} {max:?}");
            }
        }
        for mode in [THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END] {
            assert_eq!(given(mode, Some(0), true), mode);
        }
    }

    #[test]
    fn a_floor_lifts_background_threads_and_nothing_else() {
        assert_eq!([None, Some(""), Some("off"), Some("x")].map(parse_priority_min), [None; 4]);
        assert_eq!(parse_priority_min(Some(" 0 ")), Some(0));
        assert_eq!(parse_priority_min(Some("-1")), Some(-1));
        assert_eq!(parse_priority_min(Some("-15")), Some(-2));
        assert_eq!(parse_priority_min(Some("2")), Some(0), "it never puts a thread above normal");

        let given = |asked, min| lifted_to(held_at(title_priority(asked), Some(0)), min, Some(0));
        for asked in [-15, -2, -1, 0, 1, 2, 15] {
            assert_eq!(given(asked, None), held_at(title_priority(asked), Some(0)), "off: as before");
        }
        assert_eq!([-15, -2, -1, 0, 2].map(|asked| given(asked, Some(0))), [0; 5]);
        assert_eq!(given(15, Some(0)), 15, "TIME_CRITICAL audio is kept");
        assert_eq!(lifted_to(-2, Some(0), Some(-1)), -1, "the cap wins");
        assert_eq!(lifted_to(2, Some(0), None), 2, "without a cap the title's high ones stay");

        assert!(!background_mode_unheard(THREAD_MODE_BACKGROUND_BEGIN, None));
        assert!(!background_mode_unheard(THREAD_MODE_BACKGROUND_BEGIN, Some(-1)));
        assert!(background_mode_unheard(THREAD_MODE_BACKGROUND_BEGIN, Some(0)));
        assert!(background_mode_unheard(THREAD_MODE_BACKGROUND_END, Some(0)));
        assert!(!background_mode_unheard(-15, Some(0)));
    }

    #[test]
    fn thread_priority_lifting_and_cap_preserve_time_critical() {
        assert_eq!(title_priority(-15), -1);
        assert_eq!(title_priority(-2), -1);
        assert_eq!(title_priority(-1), -1);
        assert_eq!(title_priority(0), 0);
        assert_eq!(title_priority(2), 2);
        assert_eq!(title_priority(15), 15);

        assert_eq!(parse_priority_max(None), Some(0));
        assert_eq!(parse_priority_max(Some("")), Some(0));
        assert_eq!(parse_priority_max(Some("bad")), Some(0));
        assert_eq!(parse_priority_max(Some("off")), None);
        assert_eq!(parse_priority_max(Some("NONE")), None);
        assert_eq!(parse_priority_max(Some(" unlimited ")), None);
        assert_eq!(parse_priority_max(Some("-15")), Some(-2));
        assert_eq!(parse_priority_max(Some("-2")), Some(-2));
        assert_eq!(
            held_at(THREAD_MODE_BACKGROUND_BEGIN, Some(0)),
            THREAD_MODE_BACKGROUND_BEGIN
        );
        assert_eq!(
            held_at(THREAD_MODE_BACKGROUND_END, Some(0)),
            THREAD_MODE_BACKGROUND_END
        );
        assert_eq!(boost_disable_arg(1, true), 0);
        assert_eq!(boost_disable_arg(0, true), 0);
        assert_eq!(boost_disable_arg(1, false), 1);
        assert_eq!(boost_disable_arg(0, false), 0);
        assert_eq!([Some(true), Some(false), None].map(super::lift_word), ["off", "on", "not told"]);
        assert_eq!(parse_priority_max(Some("0")), Some(0));
        assert_eq!(parse_priority_max(Some("1")), Some(1));
        assert_eq!(parse_priority_max(Some("2")), Some(2));
        assert_eq!(parse_priority_max(Some("99")), Some(2));

        assert_eq!(held_at(2, Some(0)), 0, "default cap holds HIGHEST at NORMAL");
        assert_eq!(held_at(1, Some(0)), 0, "default cap holds ABOVE_NORMAL at NORMAL");
        assert_eq!(held_at(-1, Some(0)), -1, "BELOW_NORMAL stays below cap");
        assert_eq!(held_at(2, Some(1)), 1);
        assert_eq!(held_at(2, Some(2)), 2);
        assert_eq!(held_at(0, Some(1)), 0);
        assert_eq!(held_at(15, Some(0)), 15, "TIME_CRITICAL audio is always kept");
        assert_eq!(held_at(15, Some(-2)), 15, "TIME_CRITICAL audio is kept even under lowest cap");
        assert_eq!(held_at(2, None), 2, "off/none/unlimited leaves HIGHEST uncapped");

        assert_eq!(
            crate::registry::lookup("kernel32.dll", "SetThreadPriority"),
            Some(SetThreadPriority as *const () as usize)
        );
        assert_eq!(
            crate::registry::lookup("kernel32.dll", "ExitProcess"),
            Some(ExitProcess as *const () as usize)
        );
    }

    #[test]
    fn get_module_file_name_null_buffer_and_error_success_contract() {
        let base = 0x7300_0000_0000usize;
        runtime::set_image_path(base, std::path::Path::new(r"C:\title\game.exe"));
        let module = base as *mut c_void;

        assert_eq!(GetModuleFileNameW(module, std::ptr::null_mut(), 0), 0);
        assert_eq!(GetModuleFileNameA(module, std::ptr::null_mut(), 0), 0);
        // SAFETY: reads this thread's last error.
        assert_eq!(unsafe { GetLastError() }, ERROR_INSUFFICIENT_BUFFER);

        let mut buf = [0u16; 64];
        let written = GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32);
        assert!(written > 0);
        // Fitting name must clear last error to ERROR_SUCCESS.
        assert_eq!(unsafe { GetLastError() }, ERROR_SUCCESS);
    }

    #[test]
    fn title_buffer_handles_null_and_zero_size_unaligned_without_ub() {
        let slice = title_buffer::<u16>(std::ptr::null_mut(), 0);
        assert!(slice.is_empty());
        let slice = title_buffer::<u8>(std::ptr::null_mut(), 16);
        assert!(slice.is_empty());
        let unaligned = 1usize as *mut u16;
        let slice = title_buffer::<u16>(unaligned, 0);
        assert!(slice.is_empty());
    }

    #[test]
    fn copy_truncated_sets_and_clears_last_error() {
        let mut small = [0u8; 4];
        let n = copy_truncated(b"abcdef", &mut small);
        assert_eq!(n, 4);
        assert_eq!(&small, b"abc\0");
        assert_eq!(unsafe { GetLastError() }, ERROR_INSUFFICIENT_BUFFER);

        let mut big = [0u8; 16];
        let n = copy_truncated(b"abc", &mut big);
        assert_eq!(n, 3);
        assert_eq!(&big[..4], b"abc\0");
        assert_eq!(unsafe { GetLastError() }, ERROR_SUCCESS);
    }

    #[test]
    fn host_path_policy_blocks_dll_planting_outside_system32() {
        assert!(is_allowed_host_path("kernel32.dll"));
        assert!(is_allowed_host_path("user32"));
        assert!(is_allowed_host_path(r"C:\Windows\System32\kernel32.dll"));
        assert!(is_allowed_host_path(r"c:/windows/system32/ntdll.dll"));
        assert!(!is_allowed_host_path(r".\kernel32.dll"));
        assert!(!is_allowed_host_path(r"..\kernel32.dll"));
        assert!(!is_allowed_host_path(r"C:\Temp\kernel32.dll"));
        assert!(!is_allowed_host_path(
            r"C:\Windows\System32\sub\kernel32.dll"
        ));
        assert!(!is_allowed_host_path(r"\\evil\share\kernel32.dll"));
        assert!(!is_allowed_host_path(""));
    }

    #[test]
    fn module_filename_a_uses_the_requested_ansi_code_page() {
        assert_eq!(
            wide_to_code_page("C:\\Xiaohu\\caf\u{e9}.exe", 1252),
            b"C:\\Xiaohu\\caf\xe9.exe"
        );
    }

    #[test]
    fn host_abort_line_names_both_ways_the_process_ends() {
        let stack = ["xiaohu.exe+0x10".to_owned(), "ucrtbase.dll+0x20".to_owned()];
        let victim = std::thread::Builder::new().name("victim".to_owned());
        let (line, id) = victim
            .spawn(move || {
                let thread = std::thread::current();
                (host_abort_line(&thread, &stack), thread.id())
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(
            line,
            format!(
                "host abort (the process ends with exit code 3, or 0xC0000409 if the C runtime \
                 reports the fault) on thread {id:?} (victim): xiaohu.exe+0x10 < ucrtbase.dll+0x20"
            )
        );
    }

    /// The report finds an abort by how its line begins (`$hostAbort` in `scripts/report.ps1`).
    /// Its words were changed here once and not there: no report named an abort for two weeks.
    #[test]
    fn the_report_script_knows_the_host_abort_line() {
        let line = host_abort_line(&std::thread::current(), &["demo.dll+0x30".to_owned()]);
        assert!(line.starts_with("host abort (the process ends with exit code 3"), "{line}");
        assert!(line.ends_with("): demo.dll+0x30"), "{line}");
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/report.ps1");
        let script = std::fs::read_to_string(script).unwrap();
        let pattern = r"$hostAbort = 'host abort \(the process (?:exits with|ends with exit) code 3'";
        assert!(script.contains(pattern), "scripts/report.ps1 looks for other words");
    }

    #[test]
    fn title_args_are_set_once() {
        super::set_title_args(
            std::path::Path::new(r"C:\first\game.exe"),
            &["-skipToIIS".to_owned()],
        );
        super::set_title_args(std::path::Path::new(r"C:\second\game.exe"), &[]);
        let argc = super::__p___argc();
        assert!(!argc.is_null());
        assert_eq!(unsafe { *argc }, 2);
        let argv = super::__p___argv();
        assert!(!argv.is_null());
        let first = unsafe { **argv };
        assert!(!first.is_null());
        assert_eq!(
            unsafe { std::ffi::CStr::from_ptr(first) }.to_string_lossy(),
            r"C:\first\game.exe"
        );
    }

    #[test]
    fn repeat_title_args_builds_nothing() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let cell = std::sync::OnceLock::new();
        let builds = AtomicUsize::new(0);
        let first = super::init_once(&cell, || {
            builds.fetch_add(1, Ordering::SeqCst);
            2
        });
        let second = super::init_once(&cell, || {
            builds.fetch_add(1, Ordering::SeqCst);
            1
        });
        assert_eq!(*first, 2);
        assert!(std::ptr::eq(first, second));
        assert_eq!(builds.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn finish_exit_waits_for_a_save_started_during_shutdown_hooks() {
        use std::cell::{Cell, RefCell};
        let events = RefCell::new(Vec::new());
        let save_pending = Cell::new(false);
        let drained_late_save = Cell::new(false);
        super::finish_exit_with(
            || events.borrow_mut().push("wait"),
            || {
                events.borrow_mut().push("hooks");
                save_pending.set(true);
            },
            || {
                events.borrow_mut().push("meta");
            },
            || {
                events.borrow_mut().push("wait");
                drained_late_save.set(save_pending.replace(false));
            },
        );
        assert_eq!(*events.borrow(), ["wait", "hooks", "meta", "wait"]);
        assert!(drained_late_save.get());
        assert!(!save_pending.get());
    }
}
