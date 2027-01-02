//! Keeps D3D12 runtime background compiler threads ("D3D Background Thread*") and Streamline's
//! idle DLSS-G flip-tracker spinner ("nv.sl.dlss_g.thread.flip-tracker") off the game's active cores
//! when frame generation is not generating.
//!
//! Off by default (`XIAOHU_NATIVE_DRIVER_THREADS_ASIDE=1` turns both on; `XIAOHU_NATIVE_FLIP_TRACKER_ASIDE=1`
//! lowers only the idle Streamline flip-tracker's priority, leaving D3D background threads and affinity untouched).
//! - `"D3D Background Thread*"` threads are moved to the process's last core (highest two logical
//!   processors when at least 8 are available) at `THREAD_PRIORITY_LOWEST`.
//! - `"nv.sl.dlss_g.thread.flip-tracker"` spins even when DLSS frame generation is off; while
//!   [`quiet`] is true it is moved to `THREAD_PRIORITY_IDLE` (and last core only with `DRIVER_THREADS_ASIDE`),
//!   and restored before Streamline is asked to generate frames.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetProcessAffinityMask, GetThreadDescription, GetThreadPriority,
    GetThreadTimes, OpenThread, SetThreadAffinityMask, SetThreadPriority, THREAD_PRIORITY_IDLE,
    THREAD_PRIORITY_LOWEST, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SET_INFORMATION,
};

/// D3D12 runtime background PSO recompile threads.
const D3D_BG_PREFIX: &str = "D3D Background Thread";

/// Streamline DLSS-G flip-tracker thread that spins even when frame generation is off.
const FLIP_TRACKER: &str = "nv.sl.dlss_g.thread.flip-tracker";

/// Open handles to discovered flip-tracker threads with their original priority and affinity mask.
static SPINNERS: Mutex<Vec<(usize, i32, usize)>> = Mutex::new(Vec::new());
/// True while Streamline is not actively generating frames (initial state: FG starts off).
static QUIET: AtomicBool = AtomicBool::new(true);

fn bg_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_DRIVER_THREADS_ASIDE"))
}

fn flip_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| bg_enabled() || xiaohu_native_core::switch::on("XIAOHU_NATIVE_FLIP_TRACKER_ASIDE"))
}

fn filetime_u64(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

fn cpu_delta_ms(before_100ns: u64, after_100ns: u64) -> f64 {
    after_100ns.saturating_sub(before_100ns) as f64 / 10_000.0
}

/// Total user + kernel CPU time of `thread` in 100-ns ticks, or `None` on failure.
unsafe fn thread_cpu_100ns(thread: usize) -> Option<u64> {
    // SAFETY: valid thread handle with `THREAD_QUERY_LIMITED_INFORMATION`.
    unsafe {
        let [mut created, mut exited, mut kernel, mut user]: [FILETIME; 4] = std::mem::zeroed();
        if GetThreadTimes(thread as _, &mut created, &mut exited, &mut kernel, &mut user) == 0 {
            return None;
        }
        Some(filetime_u64(kernel).saturating_add(filetime_u64(user)))
    }
}

/// Newly found flip-tracker thread awaiting its one-time 2 s CPU sample before parking.
struct Pending {
    id: u32,
    thread: usize,
    priority: i32,
    processors: usize,
    before_100ns: Option<u64>,
    quiet_at_start: bool,
    found_at: Instant,
}

/// Moves Streamline's flip-tracker thread aside while `aside` is true (FG off), or restores its
/// original priority (and affinity mask when `DRIVER_THREADS_ASIDE` is set) while `aside` is false.
pub(super) fn quiet(aside: bool) {
    if QUIET.swap(aside, Ordering::Relaxed) != aside && flip_enabled() {
        place();
    }
}

/// Puts them where [`QUIET`] says, which is read with the list in hand: whoever comes last does what counts by then, also where the scanner finds the thread
/// in the moment generating begins.
fn place() {
    let set_affinity = bg_enabled();
    let mask = if set_affinity { last_core() } else { 0 };
    let spinners = SPINNERS.lock().unwrap_or_else(|e| e.into_inner());
    let aside = QUIET.load(Ordering::Relaxed);
    for &(thread, priority, processors) in spinners.iter() {
        // SAFETY: handle opened by `look` with `THREAD_SET_INFORMATION` and kept for the process lifetime.
        unsafe {
            SetThreadPriority(thread as _, if aside { THREAD_PRIORITY_IDLE } else { priority });
            if set_affinity && mask != 0 && processors != 0 {
                SetThreadAffinityMask(thread as _, if aside { mask } else { processors });
            }
        }
    }
}

/// Finishes any pending 2 s CPU measurements, logs them once, and moves those threads into [`SPINNERS`].
fn settle_pending(pending: &mut Vec<Pending>) {
    if pending.is_empty() {
        return;
    }
    let mut added = false;
    for item in pending.drain(..) {
        let elapsed_ms = item.found_at.elapsed().as_millis() as u64;
        // SAFETY: handle opened by `look` with `THREAD_QUERY_LIMITED_INFORMATION`.
        let after = unsafe { thread_cpu_100ns(item.thread) };
        match (item.before_100ns, after) {
            (Some(b), Some(a)) => {
                let cpu_ms = cpu_delta_ms(b, a);
                let state = match (item.quiet_at_start, QUIET.load(Ordering::Relaxed)) {
                    (true, true) => "FG off, before parking",
                    (false, false) => "FG on",
                    _ => "FG changed during sample",
                };
                tracing::info!(
                    id = item.id,
                    cpu_ms = format_args!("{cpu_ms:.1}"),
                    elapsed_ms,
                    "driver threads: Streamline flip-tracker thread found ({cpu_ms:.1} ms of processor time in {elapsed_ms} ms, {state})"
                );
            }
            _ => {
                tracing::info!(id = item.id, "driver threads: Streamline flip-tracker thread found (GetThreadTimes unavailable)");
            }
        }
        SPINNERS.lock().unwrap_or_else(|e| e.into_inner()).push((
            item.thread,
            item.priority,
            item.processors,
        ));
        added = true;
    }
    if added {
        place();
    }
}

/// Starts the background scanner thread if `XIAOHU_NATIVE_DRIVER_THREADS_ASIDE=1` or `XIAOHU_NATIVE_FLIP_TRACKER_ASIDE=1` is set.
/// Scans every 2 s for the first two minutes, then every 15 s.
/// (Not where pipelines are made before play: there the driver's threads are the work somebody waits for.)
pub(super) fn keep_aside() {
    let bg = bg_enabled();
    let flip = flip_enabled();
    if (!bg && !flip) || super::only_compiles().is_some() {
        return;
    }
    if bg {
        tracing::info!(
            "PC renderer: D3D background threads and idle Streamline flip-tracker threads will be parked on the last core (XIAOHU_NATIVE_DRIVER_THREADS_ASIDE=1)"
        );
    } else {
        tracing::info!(
            "PC renderer: idle Streamline flip-tracker threads will be lowered to idle priority (XIAOHU_NATIVE_FLIP_TRACKER_ASIDE=1)"
        );
    }
    let started = std::thread::Builder::new().name("xiaohu-driver-threads".into()).spawn(move || {
        let mask = if bg { last_core() } else { 0 };
        let mut done: HashSet<u32> = HashSet::new();
        let mut pending: Vec<Pending> = Vec::new();
        for round in 0u32.. {
            settle_pending(&mut pending);
            let found = look(mask, bg, &mut done, &mut pending);
            if found > 0 {
                tracing::info!(
                    found,
                    kept = done.len(),
                    processors = format_args!("{mask:#x}"),
                    "driver threads: D3D background threads kept on the last core at lowest priority"
                );
            }
            let wait_secs = if !pending.is_empty() || round < 60 { 2 } else { 15 };
            std::thread::sleep(Duration::from_secs(wait_secs));
        }
    });
    if let Err(e) = started {
        tracing::warn!(error = %e, "driver threads: background scanner could not be started");
    }
}

/// Pure helper: given a process affinity mask, returns the top two logical processors when at least
/// 8 logical processors are available, or 0 (leave affinity unchanged, lower priority only).
fn last_core_of(process: usize) -> usize {
    if process.count_ones() < 8 {
        return 0;
    }
    let high = usize::BITS - 1 - process.leading_zeros();
    let below = process & !(1usize << high);
    (1usize << high) | below.checked_ilog2().map_or(0, |b| 1usize << b)
}

fn last_core() -> usize {
    let (mut process, mut system) = (0usize, 0usize);
    // SAFETY: plain query of our own process affinity mask.
    if unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system) } == 0 {
        return 0;
    }
    last_core_of(process)
}

/// Scans this process's threads for newly created D3D background or Streamline flip-tracker threads.
fn look(mask: usize, park_bg: bool, done: &mut HashSet<u32>, pending: &mut Vec<Pending>) -> usize {
    let mut found = 0;
    // SAFETY: snapshot of our own process threads; every non-null handle is closed unless retained in `SPINNERS`.
    unsafe {
        let pid = GetCurrentProcessId();
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return 0;
        }
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more {
            let id = entry.th32ThreadID;
            if entry.th32OwnerProcessID == pid && !done.contains(&id) {
                let thread = OpenThread(THREAD_SET_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION, 0, id);
                if !thread.is_null() {
                    let mut text: *mut u16 = std::ptr::null_mut();
                    if GetThreadDescription(thread, &mut text) >= 0 && !text.is_null() {
                        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
                        let name = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
                        LocalFree(text.cast());
                        if park_bg && name.starts_with(D3D_BG_PREFIX) {
                            if mask != 0 {
                                SetThreadAffinityMask(thread, mask);
                            }
                            SetThreadPriority(thread, THREAD_PRIORITY_LOWEST);
                            done.insert(id);
                            found += 1;
                        } else if name == FLIP_TRACKER {
                            // `THREAD_PRIORITY_ERROR_RETURN` (`0x7fffffff`): thread exited or query failed; close handle rather than parking with an invalid restore priority.
                            let priority = GetThreadPriority(thread);
                            if priority != i32::MAX {
                                done.insert(id);
                                let process = if park_bg {
                                    let (mut process, mut system) = (0usize, 0usize);
                                    GetProcessAffinityMask(GetCurrentProcess(), &mut process, &mut system);
                                    process
                                } else {
                                    0
                                };
                                pending.push(Pending {
                                    id,
                                    thread: thread as usize,
                                    priority,
                                    processors: process,
                                    before_100ns: thread_cpu_100ns(thread as usize),
                                    quiet_at_start: QUIET.load(Ordering::Relaxed),
                                    found_at: Instant::now(),
                                });
                                more = Thread32Next(snapshot, &mut entry) != 0;
                                continue;
                            }
                        }
                    }
                    CloseHandle(thread);
                }
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_threads_aside_switch_defaults_off() {
        if std::env::var_os("XIAOHU_NATIVE_DRIVER_THREADS_ASIDE").is_none() {
            assert!(!bg_enabled());
            if std::env::var_os("XIAOHU_NATIVE_FLIP_TRACKER_ASIDE").is_none() {
                assert!(!flip_enabled());
            }
        }
    }

    #[test]
    fn cpu_delta_ms_converts_100ns_ticks() {
        assert_eq!(cpu_delta_ms(100_000, 100_000), 0.0);
        assert!((cpu_delta_ms(100_000, 2_600_000) - 250.0).abs() < 1e-6);
        assert_eq!(cpu_delta_ms(500, 100), 0.0);
        let ft = FILETIME { dwLowDateTime: 0x1234_5678, dwHighDateTime: 0x9ABC_DEF0 };
        assert_eq!(filetime_u64(ft), 0x9ABC_DEF0_1234_5678);
    }

    #[test]
    fn last_core_mask_picks_top_two_bits_from_eight_processors_on() {
        assert_eq!(last_core_of(0), 0);
        assert_eq!(last_core_of(0b0011_1111), 0); // 6 logical CPUs: priority only
        assert_eq!(last_core_of(0b0111_1111), 0); // 7 logical CPUs: priority only
        assert_eq!(last_core_of(0b1111_1111), 0b1100_0000); // 8 logical CPUs: top 2
        assert_eq!(last_core_of(0x0FFF), 0x0C00); // 12 logical CPUs (6c12t): CPUs 10 & 11
        assert_eq!(last_core_of(0xFFFF), 0xC000); // 16 logical CPUs (8c16t): CPUs 14 & 15
    }

    #[test]
    fn quiet_tracks_generation_state() {
        let before = QUIET.load(Ordering::Relaxed);
        quiet(false);
        assert!(!QUIET.load(Ordering::Relaxed));
        quiet(true);
        assert!(QUIET.load(Ordering::Relaxed));
        QUIET.store(before, Ordering::Relaxed);
    }
}
