//! Per-hitch subphase breakdown for `XIAOHU_HITCH_SUBPHASE` (alias
//! `VICTORY_HITCH_SUBPHASE`, default OFF; active only when
//! `XIAOHU_HITCH_EXPLAIN` is also on).
//!
//! On each title present interval over the explainer's threshold, logs one
//! extra line with:
//! 1. `Host::submit` split into lock wait, sweep, preparation, and
//!    `ExecuteCommandLists` (microseconds);
//! 2. system-wide busy time over the frame from `GetSystemTimes`
//!    (`kernel + user - idle`, as logical cores busy and microseconds) next to
//!    this process's processor time from `GetProcessTimes` over the same frame;
//! 3. the top five threads of this process by `QueryThreadCycleTime` delta over
//!    the frame (thread id, `GetThreadDescription` / `"guest"` label, and
//!    estimated milliseconds using `hitch_more`'s measured TSC rate);
//! 4. the frame's wall time (`frame_us`) and the diagnostic's own frame-thread
//!    self-check (`self_us`). Per-thread context-switch counts are skipped
//!    because Windows does not expose a cheap single-thread query (only
//!    whole-system `NtQuerySystemInformation(SystemProcessInformation)` at
//!    ~1-3 ms per call or elevated ETW kernel sessions).
//!
//! Cost rules:
//! - Off (default): at most one relaxed atomic load on any path (zero added
//!   work on per-draw code; background refresher thread is never started).
//! - On: the frame thread NEVER enumerates threads, opens/closes handles, or
//!   waits on locks. A low-priority background thread (`xiaohu-subphase`) runs
//!   `CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD)` every 10 s, opens up to
//!   [`MAX_THREADS`] (64) query handles with cached `GetThreadDescription`
//!   names, and publishes the immutable list via a lock-free atomic swap
//!   ([`ListExchange`]). The frame thread picks up the new list with one atomic
//!   swap (or keeps the old list if none is ready), bumps `adopted_gen`, and
//!   retires the old list for the background thread to close strictly after
//!   adoption. Per frame, the frame thread snapshots `GetSystemTimes`,
//!   `GetProcessTimes`, and `QueryThreadCycleTime` for at most 64 handles.
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::hitch_more::Role;

/// Maximum number of threads of this process sampled per frame.
pub(crate) const MAX_THREADS: usize = 64;
/// Number of top threads reported on each hitch frame.
pub(crate) const TOP_N: usize = 5;
/// Maximum number of live TIDs captured on the stack during a periodic refresh.
const SNAPSHOT_CAP: usize = 256;
/// How often the cached thread-handle table refreshes from the OS snapshot.
const REFRESH_INTERVAL: Duration = Duration::from_secs(10);
/// Maximum number of guest (title) TIDs remembered in the lock-free table.
const GUEST_SLOTS: usize = 64;
/// Maximum display length for a thread label in the log line.
const MAX_LABEL_LEN: usize = 32;
/// Minimum fraction of frame wall time spent on CPU for a thread to be
/// classified as `run` rather than `blocked` (waiting/preempted).
const RUNNING_WALL_FRACTION: f64 = 0.50;

/// Sub-phases of `Host::submit` accumulated between presents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum SubmitPhase {
    /// Waiting to acquire `Host::submitted`.
    Lock = 0,
    /// `Host::sweep` (including staged-view sweep) and `let_replaced_pools_go`.
    Sweep = 1,
    /// Submission preparation (`started..prepared`).
    Prep = 2,
    /// `ExecuteCommandLists` (`send_groups` / `send_lists`).
    Exec = 3,
}

const SUBMIT_PHASES: usize = 4;
static SUBMIT_NS: [AtomicU64; SUBMIT_PHASES] = [const { AtomicU64::new(0) }; SUBMIT_PHASES];

/// Records elapsed time for one `Host::submit` sub-phase. Callers gate on
/// `crate::perf_flags::hitch_subphase()` so off pays one relaxed load.
#[inline]
pub(crate) fn add_submit_phase(phase: SubmitPhase, elapsed: Duration) {
    let ns = elapsed.as_nanos().min(u64::MAX as u128) as u64;
    SUBMIT_NS[phase as usize].fetch_add(ns, Ordering::Relaxed);
}

fn take_submit_us() -> [u64; SUBMIT_PHASES] {
    std::array::from_fn(|i| SUBMIT_NS[i].swap(0, Ordering::Relaxed) / 1000)
}

static GUEST_TIDS: [AtomicU32; GUEST_SLOTS] = [const { AtomicU32::new(0) }; GUEST_SLOTS];

/// Notes that `tid` runs title ("guest") code so hitch subphase logs can label
/// it `"guest"` even when no OS thread description is set. One relaxed atomic
/// load when off.
#[inline]
pub fn note_guest_thread(tid: u32) {
    if !crate::perf_flags::hitch_subphase() || tid == 0 {
        return;
    }
    record_guest_tid(tid);
}

fn record_guest_tid(tid: u32) {
    for slot in &GUEST_TIDS {
        let cur = slot.load(Ordering::Relaxed);
        if cur == tid {
            return;
        }
        if cur == 0
            && slot
                .compare_exchange(0, tid, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            return;
        }
    }
}

fn is_guest_tid(tid: u32) -> bool {
    if tid == 0 {
        return false;
    }
    GUEST_TIDS.iter().any(|s| s.load(Ordering::Relaxed) == tid)
}

fn prune_guest_tids(live: &[u32]) {
    for slot in &GUEST_TIDS {
        let tid = slot.load(Ordering::Relaxed);
        if tid != 0 && !live.contains(&tid) {
            let _ = slot.compare_exchange(tid, 0, Ordering::Relaxed, Ordering::Relaxed);
        }
    }
}

/// Raw `GetSystemTimes` + `GetProcessTimes` counters in 100 ns units.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CpuTimesSample {
    /// System idle time in 100 ns ticks (summed over all logical processors).
    pub(crate) sys_idle_100ns: u64,
    /// System kernel time in 100 ns ticks (includes idle, per Win32 docs).
    pub(crate) sys_kernel_100ns: u64,
    /// System user time in 100 ns ticks.
    pub(crate) sys_user_100ns: u64,
    /// This process's kernel + user time in 100 ns ticks.
    pub(crate) proc_total_100ns: u64,
    /// The kernel part of it. A first touch of a page is in here.
    pub(crate) proc_kernel_100ns: u64,
}

/// System-wide and process-wide CPU usage across one frame interval.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct CpuBusyDelta {
    /// System-wide busy time in microseconds (`(d_kernel + d_user - d_idle) / 10`).
    pub(crate) sys_busy_us: u64,
    /// This process's processor time in microseconds (`d_proc / 10`).
    pub(crate) proc_busy_us: u64,
    /// The kernel part of it, in microseconds.
    pub(crate) proc_kernel_us: u64,
    /// Average logical cores busy system-wide over the frame.
    pub(crate) sys_cores: f64,
    /// Average logical cores busy in this process over the frame.
    pub(crate) proc_cores: f64,
}

/// Computes system-wide and this-process busy CPU time and logical cores busy
/// between `prev` and `curr`.
pub(crate) fn compute_cpu_busy_delta(
    prev: CpuTimesSample,
    curr: CpuTimesSample,
    frame_us: u64,
    logical_cpus: u32,
) -> CpuBusyDelta {
    let d_idle = curr.sys_idle_100ns.saturating_sub(prev.sys_idle_100ns);
    let d_kernel = curr.sys_kernel_100ns.saturating_sub(prev.sys_kernel_100ns);
    let d_user = curr.sys_user_100ns.saturating_sub(prev.sys_user_100ns);
    // Win32 GetSystemTimes includes idle time inside kernel time.
    let d_sys_total = d_kernel.saturating_add(d_user);
    let d_sys_busy = d_sys_total.saturating_sub(d_idle);
    let d_proc = curr.proc_total_100ns.saturating_sub(prev.proc_total_100ns);

    let sys_busy_us = d_sys_busy / 10;
    let proc_busy_us = d_proc / 10;
    let proc_kernel_us = curr.proc_kernel_100ns.saturating_sub(prev.proc_kernel_100ns) / 10;
    let cpus = f64::from(logical_cpus.max(1));

    let (sys_cores, proc_cores) = if d_sys_total > 0 {
        let denom = d_sys_total as f64;
        (
            (d_sys_busy as f64 / denom * cpus).clamp(0.0, cpus),
            (d_proc as f64 / denom * cpus).clamp(0.0, cpus),
        )
    } else if frame_us > 0 {
        let denom = frame_us as f64 * 10.0;
        (
            (d_sys_busy as f64 / denom).clamp(0.0, cpus),
            (d_proc as f64 / denom).clamp(0.0, cpus),
        )
    } else {
        (0.0, 0.0)
    };

    CpuBusyDelta {
        sys_busy_us,
        proc_busy_us,
        proc_kernel_us,
        sys_cores,
        proc_cores,
    }
}

/// One thread's cycle delta over a frame interval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ThreadDelta {
    pub(crate) tid: u32,
    pub(crate) cycles: u64,
}

/// Inserts `candidate` into a descending-sorted top-`N` stack buffer (ties
/// break deterministically by smaller `tid`; zero-cycle entries are ignored).
pub(crate) fn top_n_insert<const N: usize>(
    buf: &mut [ThreadDelta; N],
    count: &mut usize,
    candidate: ThreadDelta,
) {
    if N == 0 || candidate.cycles == 0 {
        return;
    }
    let better = |a: ThreadDelta, b: ThreadDelta| {
        a.cycles > b.cycles || (a.cycles == b.cycles && a.tid < b.tid)
    };
    let len = *count;
    if len == N && !better(candidate, buf[N - 1]) {
        return;
    }
    let mut pos = if len < N {
        *count = len + 1;
        len
    } else {
        N - 1
    };
    while pos > 0 && better(candidate, buf[pos - 1]) {
        buf[pos] = buf[pos - 1];
        pos -= 1;
    }
    buf[pos] = candidate;
}

/// Selects up to `N` threads with the largest cycle deltas (descending; ties
/// break by smaller `tid`; zero-cycle deltas are excluded).
#[cfg(test)]
pub(crate) fn select_top_n<const N: usize>(deltas: &[ThreadDelta]) -> ([ThreadDelta; N], usize) {
    let mut buf = [ThreadDelta::default(); N];
    let mut count = 0usize;
    for &d in deltas {
        top_n_insert(&mut buf, &mut count, d);
    }
    (buf, count)
}

/// Converts a `QueryThreadCycleTime` delta into an estimate of milliseconds
/// using `ticks_per_us` (from `hitch_more`'s measured TSC rate).
pub(crate) fn cycles_to_ms(cycles: u64, ticks_per_us: Option<f64>) -> Option<f64> {
    ticks_per_us
        .filter(|r| r.is_finite() && *r > 0.0)
        .map(|r| cycles as f64 / (r * 1_000.0))
}

/// Classifies a thread over a hitch frame as `"run"` (on CPU for at least
/// half the frame's wall time) or `"blocked"` (cycle-time delta well below
/// wall time, i.e. waiting on a lock, I/O, driver call, or preempted).
pub(crate) fn classify_thread_activity(cpu_ms: Option<f64>, frame_us: u64) -> &'static str {
    let Some(ms) = cpu_ms else {
        return "?";
    };
    if frame_us == 0 || !ms.is_finite() || ms < 0.0 {
        return "?";
    }
    let wall_ms = frame_us as f64 / 1_000.0;
    if ms >= wall_ms * RUNNING_WALL_FRACTION {
        "run"
    } else {
        "blocked"
    }
}

fn sanitize_name(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut out = String::with_capacity(trimmed.len().min(MAX_LABEL_LEN));
    for ch in trimmed.chars().take(MAX_LABEL_LEN) {
        if ch.is_control() || matches!(ch, ',' | ';' | '"' | '(' | ')' | '[' | ']') {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    out
}

/// Resolves a concise log label for a thread from its optional OS description
/// (`GetThreadDescription`), whether our code knows it as a guest/title thread,
/// its optional known `hitch_more::Role`, and whether it is the frame thread
/// (calling `present`).
pub(crate) fn resolve_thread_label(
    description: Option<&str>,
    is_guest: bool,
    role: Option<Role>,
    is_frame_thread: bool,
) -> String {
    let desc = description.map(str::trim).filter(|s| !s.is_empty());
    if is_frame_thread {
        return match desc {
            Some(raw) => {
                let clean = sanitize_name(raw);
                if clean.eq_ignore_ascii_case("frame") || clean.starts_with("frame:") {
                    clean
                } else {
                    format!("frame:{clean}")
                }
            }
            None => "frame".to_owned(),
        };
    }
    if let Some(raw) = desc {
        let clean = sanitize_name(raw);
        if (is_guest || role.is_some())
            && !clean.eq_ignore_ascii_case("guest")
            && !clean.starts_with("guest:")
        {
            return format!("guest:{clean}");
        }
        return clean;
    }
    match role {
        Some(Role::Update) => "guest:update".to_owned(),
        Some(Role::Render) => "guest:render".to_owned(),
        Some(Role::Submit) => "guest:submit".to_owned(),
        None if is_guest => "guest".to_owned(),
        None => "unnamed".to_owned(),
    }
}

/// Formats one thread's summary (`<tid>(<label>)=<ms>ms[<run|blocked>]`).
pub(crate) fn format_thread_entry(
    tid: u32,
    label: &str,
    cycles: Option<u64>,
    frame_us: u64,
    ticks_per_us: Option<f64>,
) -> String {
    let mut out = String::with_capacity(40);
    match cycles {
        Some(c) => match cycles_to_ms(c, ticks_per_us) {
            Some(ms) => {
                let state = classify_thread_activity(Some(ms), frame_us);
                let _ = write!(out, "{tid}({label})={ms:.2}ms[{state}]");
            }
            None => {
                let _ = write!(out, "{tid}({label})={c}cyc[?]");
            }
        },
        None => {
            let _ = write!(out, "{tid}({label})=?[?]");
        }
    }
    out
}

/// Formats up to `TOP_N` resolved thread entries into a single compact log field,
/// tagging each thread with `[run]` or `[blocked]` relative to `frame_us`.
pub(crate) fn format_top_threads(
    entries: &[(u32, String, u64)],
    frame_us: u64,
    ticks_per_us: Option<f64>,
) -> String {
    if entries.is_empty() {
        return "none".to_owned();
    }
    let mut out = String::with_capacity(entries.len() * 42);
    for (idx, (tid, label, cycles)) in entries.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        out.push_str(&format_thread_entry(
            *tid,
            label,
            Some(*cycles),
            frame_us,
            ticks_per_us,
        ));
    }
    out
}

#[repr(C)]
struct ThreadEntry32 {
    dw_size: u32,
    cnt_usage: u32,
    th32_thread_id: u32,
    th32_owner_process_id: u32,
    tp_base_pri: i32,
    tp_delta_pri: i32,
    dw_flags: u32,
}

const _: () = assert!(std::mem::size_of::<ThreadEntry32>() == 28);
const TH32CS_SNAPTHREAD: u32 = 0x0000_0004;
const STILL_ACTIVE: u32 = 259;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateToolhelp32Snapshot(
        dw_flags: u32,
        th32_process_id: u32,
    ) -> windows_sys::Win32::Foundation::HANDLE;
    fn Thread32First(
        h_snapshot: windows_sys::Win32::Foundation::HANDLE,
        lpte: *mut ThreadEntry32,
    ) -> i32;
    fn Thread32Next(
        h_snapshot: windows_sys::Win32::Foundation::HANDLE,
        lpte: *mut ThreadEntry32,
    ) -> i32;
    fn GetExitCodeThread(
        h_thread: windows_sys::Win32::Foundation::HANDLE,
        lp_exit_code: *mut u32,
    ) -> i32;
}

pub(crate) fn logical_cpus() -> u32 {
    static CPUS: OnceLock<u32> = OnceLock::new();
    *CPUS.get_or_init(|| {
        std::thread::available_parallelism()
            .map(|n| n.get().min(u32::MAX as usize) as u32)
            .unwrap_or(1)
    })
}

pub(crate) fn sample_cpu_times() -> Option<CpuTimesSample> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessTimes, GetSystemTimes,
    };
    let ft = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut p_kernel, mut p_user) = (zero, zero, zero, zero);
    let (mut s_idle, mut s_kernel, mut s_user) = (zero, zero, zero);
    // SAFETY: current process pseudo-handle and valid stack FILETIME pointers.
    let ok = unsafe {
        GetSystemTimes(&mut s_idle, &mut s_kernel, &mut s_user) != 0
            && GetProcessTimes(
                GetCurrentProcess(),
                &mut created,
                &mut exited,
                &mut p_kernel,
                &mut p_user,
            ) != 0
    };
    ok.then(|| CpuTimesSample {
        sys_idle_100ns: ft(s_idle),
        sys_kernel_100ns: ft(s_kernel),
        sys_user_100ns: ft(s_user),
        proc_total_100ns: ft(p_kernel).saturating_add(ft(p_user)),
        proc_kernel_100ns: ft(p_kernel),
    })
}

/// The process's page faults frame by frame: the long frame's own count, and
/// beside it the usual one, the mean of the frames since the last long frame
/// (the explainer writes nothing for those).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FaultMeter {
    /// The system's count at the last present; it wraps at 32 bits.
    last: Option<u32>,
    quiet_faults: u64,
    quiet_frames: u64,
}

impl FaultMeter {
    /// One frame ended with the count at `now` (`None`: not known). For a
    /// long frame: its faults and the usual number, as far as known.
    fn frame(&mut self, now: Option<u32>, long: bool) -> (Option<u32>, Option<u64>) {
        let here = match (self.last, now) {
            (Some(last), Some(now)) => Some(now.wrapping_sub(last)),
            _ => None,
        };
        self.last = now;
        if long {
            let usual = self.quiet_faults.checked_div(self.quiet_frames);
            self.quiet_faults = 0;
            self.quiet_frames = 0;
            return (here, usual);
        }
        if let Some(here) = here {
            self.quiet_faults += u64::from(here);
            self.quiet_frames += 1;
        }
        (None, None)
    }
}

fn open_query_thread(tid: u32) -> usize {
    use windows_sys::Win32::System::Threading::{OpenThread, THREAD_QUERY_LIMITED_INFORMATION};
    // SAFETY: query-only handle for a thread id in this process.
    let h = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, tid) };
    if h.is_null() { 0 } else { h as usize }
}

fn close_thread_handle(handle: usize) {
    if handle == 0 {
        return;
    }
    // SAFETY: handle was opened by `open_query_thread` and is owned by `SubphaseState`.
    unsafe {
        let _ = windows_sys::Win32::Foundation::CloseHandle(
            handle as windows_sys::Win32::Foundation::HANDLE,
        );
    }
}

fn query_thread_cycles(handle: usize) -> Option<u64> {
    if handle == 0 {
        return None;
    }
    let mut cycles = 0u64;
    // SAFETY: query-only handle owned by `SubphaseState` while the lock is held.
    let ok = unsafe {
        windows_sys::Win32::System::WindowsProgramming::QueryThreadCycleTime(
            handle as windows_sys::Win32::Foundation::HANDLE,
            &mut cycles,
        )
    };
    (ok != 0).then_some(cycles)
}

fn thread_exited(handle: usize) -> bool {
    if handle == 0 {
        return true;
    }
    let mut code = STILL_ACTIVE;
    // SAFETY: query-only handle owned by `SubphaseState`.
    let ok = unsafe {
        GetExitCodeThread(
            handle as windows_sys::Win32::Foundation::HANDLE,
            &mut code,
        )
    };
    ok != 0 && code != STILL_ACTIVE
}

fn query_thread_description(handle: usize) -> Option<String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::System::Threading::GetThreadDescription;
    if handle == 0 {
        return None;
    }
    let mut text: *mut u16 = std::ptr::null_mut();
    // SAFETY: query-only handle; on success `text` is a NUL-terminated UTF-16
    // string allocated by Windows and freed via `LocalFree`.
    unsafe {
        if GetThreadDescription(
            handle as windows_sys::Win32::Foundation::HANDLE,
            &mut text,
        ) < 0
            || text.is_null()
        {
            return None;
        }
        let mut n = 0usize;
        while *text.add(n) != 0 && n < 256 {
            n += 1;
        }
        let name = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
        let _ = LocalFree(text.cast());
        (!name.trim().is_empty()).then_some(name)
    }
}

/// Enumerates live TIDs of the current process into `out` without heap
/// allocation. Returns `(written_len, total_in_process)`.
fn snapshot_process_tids(out: &mut [u32; SNAPSHOT_CAP]) -> Option<(usize, usize)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;

    // SAFETY: no preconditions.
    let pid = unsafe { GetCurrentProcessId() };
    // SAFETY: kernel32 snapshot of system threads; closed before returning.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snap.is_null() || snap == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut entry = ThreadEntry32 {
        dw_size: std::mem::size_of::<ThreadEntry32>() as u32,
        cnt_usage: 0,
        th32_thread_id: 0,
        th32_owner_process_id: 0,
        tp_base_pri: 0,
        tp_delta_pri: 0,
        dw_flags: 0,
    };
    let mut written = 0usize;
    let mut total = 0usize;
    // SAFETY: `snap` is a valid snapshot handle and `entry.dw_size` is set.
    unsafe {
        if Thread32First(snap, &mut entry) != 0 {
            loop {
                if entry.th32_owner_process_id == pid && entry.th32_thread_id != 0 {
                    total += 1;
                    if written < out.len() {
                        out[written] = entry.th32_thread_id;
                        written += 1;
                    }
                }
                entry.dw_size = std::mem::size_of::<ThreadEntry32>() as u32;
                if Thread32Next(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    Some((written, total))
}

/// Selects up to [`MAX_THREADS`] unique non-zero TIDs from `live`, placing
/// `frame_tid` first (when non-zero), then priority TIDs (guest/role threads),
/// then remaining process threads.
pub(crate) fn select_tids_bounded(
    live: &[u32],
    frame_tid: u32,
    mut is_priority: impl FnMut(u32) -> bool,
) -> Vec<u32> {
    fn push_unique(selected: &mut Vec<u32>, tid: u32) {
        if tid != 0 && selected.len() < MAX_THREADS && !selected.contains(&tid) {
            selected.push(tid);
        }
    }

    let mut selected = Vec::with_capacity(live.len().saturating_add(1).min(MAX_THREADS));
    push_unique(&mut selected, frame_tid);
    for &tid in live {
        if selected.len() >= MAX_THREADS {
            break;
        }
        if is_priority(tid) {
            push_unique(&mut selected, tid);
        }
    }
    for &tid in live {
        if selected.len() >= MAX_THREADS {
            break;
        }
        push_unique(&mut selected, tid);
    }
    selected
}

/// One thread entry prepared off the frame thread by the background refresher.
pub(crate) struct PublishedThread {
    pub(crate) tid: u32,
    pub(crate) handle: usize,
    pub(crate) name: Option<String>,
}

/// Immutable thread-handle table built on the background refresher thread and
/// handed to the frame thread via [`ListExchange`].
///
/// The frame thread never opens or closes thread handles. Once it adopts a new
/// generation, it bumps `adopted_gen` and pushes the replaced list onto the
/// exchange's retired stack so the background thread closes the old handles.
pub(crate) struct PublishedList {
    pub(crate) generation: u64,
    pub(crate) entries: Vec<PublishedThread>,
    pub(crate) total_process_threads: usize,
    next_retired: *mut PublishedList,
}

// SAFETY: Every `PublishedList` has a single exclusive owner at all times:
// created on the background thread, transferred once through `pending` to the
// frame thread (`FrameState::active`), and finally transferred once through
// `retired_head` back to the background thread for handle closing and drop.
// `next_retired` is only written while pushing onto `retired_head` and walked
// while draining it on the background thread.
unsafe impl Send for PublishedList {}

impl PublishedList {
    pub(crate) fn new(
        generation: u64,
        entries: Vec<PublishedThread>,
        total_process_threads: usize,
    ) -> Self {
        Self {
            generation,
            entries,
            total_process_threads,
            next_retired: std::ptr::null_mut(),
        }
    }

    fn close_handles(&mut self, close_fn: &mut impl FnMut(usize)) {
        for entry in &mut self.entries {
            if entry.handle != 0 {
                close_fn(entry.handle);
                entry.handle = 0;
            }
        }
    }
}

/// Lock-free single-producer (background refresher) / single-consumer (frame
/// thread) exchange for [`PublishedList`].
///
/// Guarantee that old handles are never closed while the frame thread uses
/// them:
/// - The frame thread exclusively owns its active `Box<PublishedList>`.
/// - The background thread holds no reference to the active list and can never
///   close its handles while it is active.
/// - When the frame thread picks up a newer list from `pending` (one atomic
///   swap, never waiting), it replaces its active list, bumps `adopted_gen`
///   with `Release` ordering to the new list's generation, and pushes the
///   superseded old list onto `retired_head` with `Release` ordering.
/// - The background thread drains `retired_head` with `AcqRel` and loads
///   `adopted_gen` with `Acquire`, closing handles only for lists retired
///   after adoption (`generation < adopted_gen`) or unadopted lists swapped
///   back out of `pending` before the frame thread ever saw them.
pub(crate) struct ListExchange {
    pending: AtomicPtr<PublishedList>,
    retired_head: AtomicPtr<PublishedList>,
    adopted_gen: AtomicU64,
}

// SAFETY: All interior state is manipulated through atomic pointers and
// atomic integers transferring exclusive `Box<PublishedList>` ownership.
unsafe impl Sync for ListExchange {}

impl ListExchange {
    pub(crate) const fn new() -> Self {
        Self {
            pending: AtomicPtr::new(std::ptr::null_mut()),
            retired_head: AtomicPtr::new(std::ptr::null_mut()),
            adopted_gen: AtomicU64::new(0),
        }
    }

    /// Background thread: publishes `list` for the frame thread to swap in.
    /// If an earlier published list was never claimed by the frame thread, its
    /// handles are closed immediately on the background thread.
    pub(crate) fn publish(&self, list: PublishedList, mut close_fn: impl FnMut(usize)) {
        let ptr = Box::into_raw(Box::new(list));
        let prev = self.pending.swap(ptr, Ordering::AcqRel);
        if !prev.is_null() {
            // SAFETY: `prev` was never claimed by the frame thread; swapping it
            // back out restores exclusive ownership to the background thread.
            let mut unadopted = unsafe { Box::from_raw(prev) };
            unadopted.close_handles(&mut close_fn);
        }
    }

    /// Frame thread: picks up the latest published list without ever waiting.
    /// Returns `None` immediately when no new list is ready.
    pub(crate) fn take_pending(&self) -> Option<Box<PublishedList>> {
        if self.pending.load(Ordering::Relaxed).is_null() {
            return None;
        }
        let ptr = self.pending.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if ptr.is_null() {
            None
        } else {
            // SAFETY: `ptr` was allocated by `Box::into_raw` in `publish` and
            // uniquely claimed by this atomic swap.
            Some(unsafe { Box::from_raw(ptr) })
        }
    }

    /// Frame thread: publishes `new_generation` as adopted and retires `old`
    /// onto the lock-free retired stack for the background thread to close.
    pub(crate) fn mark_adopted_and_retire(
        &self,
        new_generation: u64,
        old: Option<Box<PublishedList>>,
    ) {
        self.adopted_gen.store(new_generation, Ordering::Release);
        if let Some(old_box) = old {
            let old_ptr = Box::into_raw(old_box);
            let mut head = self.retired_head.load(Ordering::Relaxed);
            loop {
                // SAFETY: `old_ptr` is uniquely owned by the frame thread until
                // the `compare_exchange_weak` succeeds.
                unsafe {
                    (*old_ptr).next_retired = head;
                }
                match self.retired_head.compare_exchange_weak(
                    head,
                    old_ptr,
                    Ordering::Release,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break,
                    Err(actual) => head = actual,
                }
            }
        }
    }

    /// Background thread: closes handles and frees every list retired by the
    /// frame thread after adopting a newer generation.
    pub(crate) fn reclaim_retired(&self, mut close_fn: impl FnMut(usize)) -> usize {
        if self.retired_head.load(Ordering::Relaxed).is_null() {
            return 0;
        }
        let mut node = self.retired_head.swap(std::ptr::null_mut(), Ordering::AcqRel);
        let adopted = self.adopted_gen.load(Ordering::Acquire);
        let mut reclaimed = 0usize;
        while !node.is_null() {
            // SAFETY: `node` was pushed by `mark_adopted_and_retire` and the
            // entire chain was exclusively detached by `retired_head.swap(null)`.
            let mut boxed = unsafe { Box::from_raw(node) };
            node = boxed.next_retired;
            boxed.next_retired = std::ptr::null_mut();
            debug_assert!(
                boxed.generation < adopted,
                "retired list generation {} must precede adopted generation {}",
                boxed.generation,
                adopted
            );
            boxed.close_handles(&mut close_fn);
            reclaimed += 1;
        }
        reclaimed
    }

    #[cfg(test)]
    pub(crate) fn adopted_generation(&self) -> u64 {
        self.adopted_gen.load(Ordering::Acquire)
    }
}

impl Drop for ListExchange {
    fn drop(&mut self) {
        let pending = *self.pending.get_mut();
        if !pending.is_null() {
            // SAFETY: exclusive `&mut self` during drop.
            let _ = unsafe { Box::from_raw(pending) };
        }
        let mut node = *self.retired_head.get_mut();
        while !node.is_null() {
            // SAFETY: exclusive `&mut self` during drop.
            let boxed = unsafe { Box::from_raw(node) };
            node = boxed.next_retired;
        }
    }
}

#[derive(Clone, Copy, Default)]
struct CycleBaseline {
    tid: u32,
    last_cycles: u64,
    has_baseline: bool,
}

/// Frame-thread-only sampling state. Never shared with the background refresher.
struct FrameState {
    active: Option<Box<PublishedList>>,
    baselines: [CycleBaseline; MAX_THREADS],
    prev_cpu: Option<CpuTimesSample>,
    faults: FaultMeter,
}

impl FrameState {
    const fn new() -> Self {
        Self {
            active: None,
            baselines: [CycleBaseline {
                tid: 0,
                last_cycles: 0,
                has_baseline: false,
            }; MAX_THREADS],
            prev_cpu: None,
            faults: FaultMeter {
                last: None,
                quiet_faults: 0,
                quiet_frames: 0,
            },
        }
    }

    fn len(&self) -> usize {
        self.active
            .as_ref()
            .map_or(0, |l| l.entries.len().min(MAX_THREADS))
    }

    fn total_process_threads(&self) -> usize {
        self.active
            .as_ref()
            .map_or(0, |l| l.total_process_threads)
    }

    fn name_for_tid(&self, tid: u32) -> Option<&str> {
        let active = self.active.as_ref()?;
        let count = active.entries.len().min(MAX_THREADS);
        active.entries[..count]
            .iter()
            .find(|e| e.tid == tid)
            .and_then(|e| e.name.as_deref())
    }

    #[cfg(test)]
    fn contains_tid(&self, tid: u32) -> bool {
        let Some(active) = self.active.as_ref() else {
            return false;
        };
        let count = active.entries.len().min(MAX_THREADS);
        active.entries[..count].iter().any(|e| e.tid == tid)
    }

    /// Cheap non-blocking swap: adopts a newly published list if one is ready,
    /// preserves cycle baselines for surviving TIDs, bumps `adopted_gen`, and
    /// retires the previous list for the background thread to close.
    fn adopt_pending(&mut self, exchange: &ListExchange) -> bool {
        let Some(new_list) = exchange.take_pending() else {
            return false;
        };
        let new_gen = new_list.generation;
        let prev_len = self.len();
        let new_len = new_list.entries.len().min(MAX_THREADS);
        let mut next_baselines = [CycleBaseline::default(); MAX_THREADS];
        for (dst_idx, entry) in new_list.entries[..new_len].iter().enumerate() {
            let mut carried = CycleBaseline {
                tid: entry.tid,
                last_cycles: 0,
                has_baseline: false,
            };
            for prev in &self.baselines[..prev_len] {
                if prev.tid == entry.tid && prev.has_baseline {
                    carried.last_cycles = prev.last_cycles;
                    carried.has_baseline = true;
                    break;
                }
            }
            next_baselines[dst_idx] = carried;
        }
        self.baselines = next_baselines;
        let old_list = self.active.replace(new_list);
        exchange.mark_adopted_and_retire(new_gen, old_list);
        true
    }

    /// Snapshots `QueryThreadCycleTime` once for at most [`MAX_THREADS`] (64)
    /// active handles. Zero heap allocations.
    fn sample_threads(
        &mut self,
        want_top: bool,
        frame_tid: u32,
    ) -> ([ThreadDelta; TOP_N], usize, Option<u64>) {
        self.sample_threads_with(want_top, frame_tid, query_thread_cycles)
    }

    fn sample_threads_with(
        &mut self,
        want_top: bool,
        frame_tid: u32,
        mut query_cycles: impl FnMut(usize) -> Option<u64>,
    ) -> ([ThreadDelta; TOP_N], usize, Option<u64>) {
        let mut top = [ThreadDelta::default(); TOP_N];
        let mut top_len = 0usize;
        let mut frame_cycles = None;
        let Some(active) = self.active.as_ref() else {
            return (top, top_len, frame_cycles);
        };
        let count = active.entries.len().min(MAX_THREADS);
        for (idx, entry) in active.entries[..count].iter().enumerate() {
            if let Some(cycles) = query_cycles(entry.handle) {
                let base = &mut self.baselines[idx];
                let delta = if base.has_baseline && base.tid == entry.tid {
                    Some(cycles.saturating_sub(base.last_cycles))
                } else {
                    None
                };
                base.tid = entry.tid;
                base.last_cycles = cycles;
                base.has_baseline = true;
                if entry.tid == frame_tid {
                    frame_cycles = delta;
                }
                if want_top
                    && let Some(d) = delta
                    && d > 0
                {
                    top_n_insert(
                        &mut top,
                        &mut top_len,
                        ThreadDelta {
                            tid: entry.tid,
                            cycles: d,
                        },
                    );
                }
            }
        }
        (top, top_len, frame_cycles)
    }

    #[cfg(test)]
    fn take_active_for_close(&mut self, mut close_fn: impl FnMut(usize)) {
        if let Some(mut active) = self.active.take() {
            active.close_handles(&mut close_fn);
        }
    }
}

/// Runs on the background refresher thread ONLY: enumerates process threads
/// via `CreateToolhelp32Snapshot`, opens up to [`MAX_THREADS`] query handles,
/// queries their optional OS thread descriptions, and returns an immutable
/// [`PublishedList`] ready for lock-free swap onto the frame thread.
fn build_published_list(generation: u64, frame_tid: u32) -> Option<PublishedList> {
    let mut live_buf = [0u32; SNAPSHOT_CAP];
    let (written, total) = snapshot_process_tids(&mut live_buf)?;
    let live = &live_buf[..written];
    if total <= written {
        prune_guest_tids(live);
    }

    let selected = select_tids_bounded(live, frame_tid, |tid| {
        is_guest_tid(tid) || crate::hitch_more::role_of_tid(tid).is_some()
    });
    let mut entries = Vec::with_capacity(selected.len());
    for tid in selected {
        let handle = open_query_thread(tid);
        if handle == 0 {
            continue;
        }
        if thread_exited(handle) {
            close_thread_handle(handle);
            continue;
        }
        let name = query_thread_description(handle);
        entries.push(PublishedThread { tid, handle, name });
    }

    let total_process_threads = total.max(entries.len());
    Some(PublishedList::new(generation, entries, total_process_threads))
}

static EXCHANGE: ListExchange = ListExchange::new();
static FRAME_STATE: OnceLock<Mutex<FrameState>> = OnceLock::new();
static BG_THREAD: OnceLock<std::thread::Thread> = OnceLock::new();
static FRAME_TID: AtomicU32 = AtomicU32::new(0);
static WAKE_PENDING: AtomicBool = AtomicBool::new(false);
static PREV_SELF_US: AtomicU64 = AtomicU64::new(0);

fn try_frame_state() -> Option<std::sync::MutexGuard<'static, FrameState>> {
    let lock = FRAME_STATE.get_or_init(|| Mutex::new(FrameState::new()));
    match lock.try_lock() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

fn note_frame_tid(frame_tid: u32) {
    if frame_tid == 0 {
        return;
    }
    if FRAME_TID.load(Ordering::Relaxed) != frame_tid {
        FRAME_TID.store(frame_tid, Ordering::Relaxed);
        WAKE_PENDING.store(true, Ordering::Release);
        if let Some(bg) = BG_THREAD.get() {
            bg.unpark();
        }
    }
}

fn refresh_worker_loop() {
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadDescription, SetThreadPriority, THREAD_PRIORITY_LOWEST,
        };
        const NAME_UTF16: &[u16] = &[
            b'x' as u16, b'i' as u16, b'a' as u16, b'o' as u16, b'h' as u16, b'u' as u16,
            b'-' as u16, b's' as u16, b'u' as u16, b'b' as u16, b'p' as u16, b'h' as u16,
            b'a' as u16, b's' as u16, b'e' as u16, 0,
        ];
        // SAFETY: current thread pseudo-handle and NUL-terminated UTF-16 literal.
        // Low priority ensures `CreateToolhelp32Snapshot` never preempts frame
        // submission, render threads, or background GPU allocation workers.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
            let _ = SetThreadDescription(GetCurrentThread(), NAME_UTF16.as_ptr());
        }
    }

    let mut next_gen: u64 = 1;
    loop {
        EXCHANGE.reclaim_retired(close_thread_handle);
        WAKE_PENDING.store(false, Ordering::Relaxed);

        let frame_tid = FRAME_TID.load(Ordering::Relaxed);
        if let Some(list) = build_published_list(next_gen, frame_tid) {
            next_gen = next_gen.wrapping_add(1).max(1);
            EXCHANGE.publish(list, close_thread_handle);
        }

        let deadline = Instant::now() + REFRESH_INTERVAL;
        loop {
            EXCHANGE.reclaim_retired(close_thread_handle);
            if WAKE_PENDING.swap(false, Ordering::AcqRel) {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            std::thread::park_timeout(deadline.saturating_duration_since(now));
        }
    }
}

fn elapsed_us(start: Instant) -> u64 {
    start.elapsed().as_micros().min(u64::MAX as u128) as u64
}

struct HitchLogRecord<'a> {
    frame: u64,
    frame_us: u64,
    self_us: u64,
    submit_us: [u64; SUBMIT_PHASES],
    cpu: CpuBusyDelta,
    /// Page faults of the process in the frame, and a usual frame's.
    page_faults: Option<u32>,
    page_faults_usual: Option<u64>,
    frame_thread: &'a str,
    threads_sampled: usize,
    threads_total: usize,
    top_threads: &'a str,
}

fn emit_hitch_log(rec: &HitchLogRecord<'_>) {
    tracing::info!(
        frame = rec.frame,
        frame_us = rec.frame_us,
        self_us = rec.self_us,
        submit_lock_us = rec.submit_us[SubmitPhase::Lock as usize],
        submit_sweep_us = rec.submit_us[SubmitPhase::Sweep as usize],
        submit_prep_us = rec.submit_us[SubmitPhase::Prep as usize],
        submit_exec_us = rec.submit_us[SubmitPhase::Exec as usize],
        sys_cores = format_args!("{:.2}", rec.cpu.sys_cores),
        proc_cores = format_args!("{:.2}", rec.cpu.proc_cores),
        sys_busy_us = rec.cpu.sys_busy_us,
        proc_cpu_us = rec.cpu.proc_busy_us,
        proc_kernel_us = rec.cpu.proc_kernel_us,
        page_faults = rec.page_faults,
        page_faults_usual = rec.page_faults_usual,
        frame_thread = %rec.frame_thread,
        threads_sampled = rec.threads_sampled,
        threads_total = rec.threads_total,
        top_threads = %rec.top_threads,
        "hitch explainer subphase: submit breakdown, system vs process cpu, top threads"
    );
}

/// Called once from [`crate::hitch::init`] when both `XIAOHU_HITCH_EXPLAIN`
/// and `XIAOHU_HITCH_SUBPHASE` are enabled. Spawns the low-priority background
/// refresher thread (never started when the switch is off).
pub(crate) fn init() {
    if !crate::perf_flags::hitch_subphase() {
        return;
    }
    let _ = logical_cpus();
    let _ = FRAME_STATE.get_or_init(|| Mutex::new(FrameState::new()));
    let _ = BG_THREAD.get_or_init(|| {
        match std::thread::Builder::new()
            .name("xiaohu-subphase".to_owned())
            .spawn(refresh_worker_loop)
        {
            Ok(handle) => handle.thread().clone(),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "hitch explainer subphase: failed to start background thread refresher"
                );
                std::thread::current()
            }
        }
    });
}

/// Called once per title present from [`crate::hitch::present`].
/// Off (default): one relaxed atomic load and immediate return.
pub(crate) fn present(frame: u64, now: Instant, hitch: Option<Duration>) {
    if !crate::perf_flags::hitch_subphase() {
        return;
    }

    let self_start = Instant::now();
    // `hitch_subphase::present` runs right after `hitch::present` snapshots
    // `now`, so the previous frame's tail executed inside this frame's wall
    // interval. Combine it with this frame's work before logging so `self_us`
    // catches stalls at either edge of `present`.
    let prev_self_us = PREV_SELF_US.load(Ordering::Relaxed);

    let submit_us = take_submit_us();
    let cpu_now = sample_cpu_times();
    let faults_now = crate::host::process_memory().page_faults;
    let is_hitch = hitch.is_some();
    // SAFETY: no preconditions.
    let frame_tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    note_frame_tid(frame_tid);

    let Some(mut st) = try_frame_state() else {
        PREV_SELF_US.store(elapsed_us(self_start), Ordering::Relaxed);
        return;
    };

    st.adopt_pending(&EXCHANGE);

    let cpu_delta = match (st.prev_cpu, cpu_now, hitch) {
        (Some(prev), Some(curr), Some(elapsed)) => Some(compute_cpu_busy_delta(
            prev,
            curr,
            elapsed.as_micros() as u64,
            logical_cpus(),
        )),
        _ => None,
    };
    if cpu_now.is_some() {
        st.prev_cpu = cpu_now;
    }
    let (page_faults, page_faults_usual) = st.faults.frame(faults_now, is_hitch);

    let (top, top_len, frame_cycles) = st.sample_threads(is_hitch, frame_tid);
    let sampled = st.len();
    let total_threads = st.total_process_threads().max(sampled);

    let Some(elapsed) = hitch else {
        drop(st);
        PREV_SELF_US.store(elapsed_us(self_start), Ordering::Relaxed);
        return;
    };

    let frame_label = resolve_thread_label(
        st.name_for_tid(frame_tid),
        is_guest_tid(frame_tid),
        crate::hitch_more::role_of_tid(frame_tid),
        true,
    );
    let mut resolved_top = Vec::with_capacity(top_len);
    for entry in &top[..top_len] {
        let label = resolve_thread_label(
            st.name_for_tid(entry.tid),
            is_guest_tid(entry.tid),
            crate::hitch_more::role_of_tid(entry.tid),
            entry.tid == frame_tid,
        );
        resolved_top.push((entry.tid, label, entry.cycles));
    }
    drop(st);

    let frame_us = elapsed.as_micros() as u64;
    let rate = crate::hitch_more::tsc_rate_at(now);
    let frame_thread = format_thread_entry(frame_tid, &frame_label, frame_cycles, frame_us, rate);
    let top_threads = format_top_threads(&resolved_top, frame_us, rate);
    let cpu = cpu_delta.unwrap_or_default();
    let self_us = prev_self_us.saturating_add(elapsed_us(self_start));

    emit_hitch_log(&HitchLogRecord {
        frame,
        frame_us,
        self_us,
        submit_us,
        cpu,
        page_faults,
        page_faults_usual,
        frame_thread: &frame_thread,
        threads_sampled: sampled,
        threads_total: total_threads,
        top_threads: &top_threads,
    });
    PREV_SELF_US.store(elapsed_us(self_start), Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn top_n_selection_handles_empty_short_exact_overflow_zeros_and_ties() {
        let (_, n) = select_top_n::<5>(&[]);
        assert_eq!(n, 0);

        // Zero-cycle entries are excluded.
        let (_, n) = select_top_n::<5>(&[
            ThreadDelta { tid: 1, cycles: 0 },
            ThreadDelta { tid: 2, cycles: 0 },
        ]);
        assert_eq!(n, 0);

        // Fewer than N entries, sorted descending.
        let (buf, n) = select_top_n::<5>(&[
            ThreadDelta { tid: 10, cycles: 500 },
            ThreadDelta { tid: 20, cycles: 0 },
            ThreadDelta { tid: 30, cycles: 900 },
        ]);
        assert_eq!(n, 2);
        assert_eq!(
            &buf[..n],
            &[
                ThreadDelta { tid: 30, cycles: 900 },
                ThreadDelta { tid: 10, cycles: 500 },
            ]
        );

        // More than N entries with ties breaking by smaller TID.
        let input = [
            ThreadDelta { tid: 100, cycles: 10 },
            ThreadDelta { tid: 50, cycles: 400 },
            ThreadDelta { tid: 20, cycles: 400 },
            ThreadDelta { tid: 80, cycles: 1_000 },
            ThreadDelta { tid: 70, cycles: 250 },
            ThreadDelta { tid: 60, cycles: 250 },
            ThreadDelta { tid: 40, cycles: 250 },
            ThreadDelta { tid: 10, cycles: 0 },
            ThreadDelta { tid: 90, cycles: 999 },
        ];
        let (buf, n) = select_top_n::<5>(&input);
        assert_eq!(n, 5);
        assert_eq!(
            &buf[..n],
            &[
                ThreadDelta { tid: 80, cycles: 1_000 },
                ThreadDelta { tid: 90, cycles: 999 },
                ThreadDelta { tid: 20, cycles: 400 },
                ThreadDelta { tid: 50, cycles: 400 },
                ThreadDelta { tid: 40, cycles: 250 },
            ]
        );
    }

    #[test]
    fn cpu_busy_delta_shows_external_contention_and_bounds_cores() {
        // 16 logical CPUs over a 50 ms interval: total = 16 * 500_000 (100 ns ticks).
        // System busy = 10 cores (idle = 6 cores); this process = 2.5 cores.
        let prev = CpuTimesSample {
            sys_idle_100ns: 1_000_000,
            sys_kernel_100ns: 2_000_000,
            sys_user_100ns: 500_000,
            proc_total_100ns: 100_000,
            proc_kernel_100ns: 40_000,
        };
        let curr = CpuTimesSample {
            sys_idle_100ns: prev.sys_idle_100ns + 3_000_000,
            sys_kernel_100ns: prev.sys_kernel_100ns + 5_000_000, // 3M idle + 2M kernel busy
            sys_user_100ns: prev.sys_user_100ns + 3_000_000,     // 3M user busy => 5M busy / 8M total = 10 cores
            proc_total_100ns: prev.proc_total_100ns + 1_250_000, // 1.25M / 8M * 16 = 2.5 cores
            proc_kernel_100ns: prev.proc_kernel_100ns + 300_000,
        };
        let d = compute_cpu_busy_delta(prev, curr, 50_000, 16);
        assert_eq!(d.sys_busy_us, 500_000);
        assert_eq!(d.proc_busy_us, 125_000);
        assert_eq!(d.proc_kernel_us, 30_000);
        assert!((d.sys_cores - 10.0).abs() < 1e-6, "got {}", d.sys_cores);
        assert!((d.proc_cores - 2.5).abs() < 1e-6, "got {}", d.proc_cores);
        assert!(d.sys_cores > d.proc_cores * 3.0);

        // Zero elapsed kernel ticks falls back safely without NaN.
        let zero = compute_cpu_busy_delta(curr, curr, 50_000, 16);
        assert_eq!(zero.sys_busy_us, 0);
        assert_eq!(zero.proc_busy_us, 0);
        assert_eq!(zero.sys_cores, 0.0);
        assert_eq!(zero.proc_cores, 0.0);
    }

    #[test]
    fn cycles_to_ms_handles_rates_and_invalid_inputs() {
        assert_eq!(cycles_to_ms(90_000_000, Some(3_000.0)), Some(30.0));
        assert_eq!(cycles_to_ms(0, Some(4_700.0)), Some(0.0));
        assert_eq!(cycles_to_ms(10_000, None), None);
        assert_eq!(cycles_to_ms(10_000, Some(0.0)), None);
        assert_eq!(cycles_to_ms(10_000, Some(-1.0)), None);
        assert_eq!(cycles_to_ms(10_000, Some(f64::NAN)), None);
        assert_eq!(cycles_to_ms(10_000, Some(f64::INFINITY)), None);
    }

    #[test]
    fn thread_activity_classifies_running_vs_blocked_against_wall_time() {
        // 110 ms hitch frame: >= 55 ms CPU => running, < 55 ms CPU => blocked.
        assert_eq!(classify_thread_activity(Some(95.0), 110_000), "run");
        assert_eq!(classify_thread_activity(Some(55.0), 110_000), "run");
        assert_eq!(classify_thread_activity(Some(11.4), 110_000), "blocked");
        assert_eq!(classify_thread_activity(Some(0.0), 110_000), "blocked");
        assert_eq!(classify_thread_activity(None, 110_000), "?");
        assert_eq!(classify_thread_activity(Some(10.0), 0), "?");
        assert_eq!(classify_thread_activity(Some(f64::NAN), 50_000), "?");
    }

    #[test]
    fn thread_label_uses_description_and_marks_guest_and_frame_threads() {
        assert_eq!(resolve_thread_label(Some("xiaohu-drop"), false, None, false), "xiaohu-drop");
        assert_eq!(resolve_thread_label(Some("JobWorker0"), true, None, false), "guest:JobWorker0");
        assert_eq!(resolve_thread_label(Some("guest"), true, None, false), "guest");
        assert_eq!(resolve_thread_label(Some("guest:sim"), true, None, false), "guest:sim");
        assert_eq!(resolve_thread_label(None, true, None, false), "guest");
        assert_eq!(resolve_thread_label(Some("  "), true, Some(Role::Render), false), "guest:render");
        assert_eq!(resolve_thread_label(None, false, Some(Role::Update), false), "guest:update");
        assert_eq!(resolve_thread_label(None, false, Some(Role::Submit), false), "guest:submit");
        assert_eq!(resolve_thread_label(None, false, None, false), "unnamed");
        // Frame thread is named explicitly even when unnamed or carrying an OS description.
        assert_eq!(resolve_thread_label(None, true, Some(Role::Submit), true), "frame");
        assert_eq!(resolve_thread_label(Some("RenderMain"), true, Some(Role::Submit), true), "frame:RenderMain");
        assert_eq!(resolve_thread_label(Some("frame"), true, None, true), "frame");
        // Delimiters in OS descriptions are sanitized so the log line stays parseable.
        assert_eq!(
            resolve_thread_label(Some("drv(a,b)[c]\n"), false, None, false),
            "drv_a_b__c_"
        );
    }

    #[test]
    fn format_top_threads_formats_ms_activity_and_fallback_cycles() {
        assert_eq!(format_top_threads(&[], 100_000, Some(3_000.0)), "none");
        let entries = vec![
            (101, "guest:render".to_owned(), 210_000_000), // 70.00 ms of 100 ms => run
            (202, "frame".to_owned(), 30_000_000),         // 10.00 ms of 100 ms => blocked
        ];
        assert_eq!(
            format_top_threads(&entries, 100_000, Some(3_000.0)),
            "101(guest:render)=70.00ms[run], 202(frame)=10.00ms[blocked]"
        );
        assert_eq!(
            format_top_threads(&entries, 100_000, None),
            "101(guest:render)=210000000cyc[?], 202(frame)=30000000cyc[?]"
        );
        assert_eq!(
            format_thread_entry(303, "frame", None, 100_000, Some(3_000.0)),
            "303(frame)=?[?]"
        );
    }

    #[test]
    fn submit_phase_accumulators_sum_and_reset_cleanly() {
        // Clear any residual state from other tests.
        let _ = take_submit_us();
        add_submit_phase(SubmitPhase::Lock, Duration::from_nanos(1_500));
        add_submit_phase(SubmitPhase::Lock, Duration::from_nanos(2_500));
        add_submit_phase(SubmitPhase::Sweep, Duration::from_micros(340));
        add_submit_phase(SubmitPhase::Prep, Duration::from_micros(1_890));
        add_submit_phase(SubmitPhase::Exec, Duration::from_micros(425));
        let first = take_submit_us();
        assert_eq!(first, [4, 340, 1_890, 425]);
        assert_eq!(take_submit_us(), [0, 0, 0, 0]);
    }

    #[test]
    fn live_state_samples_current_process_threads_and_cpu_times() {
        // SAFETY: no preconditions.
        let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        let exchange = ListExchange::new();
        let list = build_published_list(1, me).expect("snapshot should succeed");
        exchange.publish(list, close_thread_handle);

        let mut st = FrameState::new();
        assert!(st.adopt_pending(&exchange));
        assert!(st.len() >= 1, "should discover at least the test thread");
        assert!(st.len() <= MAX_THREADS);
        assert!(st.total_process_threads() >= st.len());
        assert!(st.contains_tid(me), "frame thread must always be tracked");

        // First sample establishes baselines for the newly adopted list.
        let _ = st.sample_threads(false, me);

        // Burn a tiny amount of CPU so our thread advances its cycle counter.
        let mut acc = 0u64;
        for i in 0..50_000u64 {
            acc = acc.wrapping_add(std::hint::black_box(i));
        }
        let _ = std::hint::black_box(acc);

        let (top, top_len, frame_cycles) = st.sample_threads(true, me);
        assert!(top_len >= 1, "at least one thread should have non-zero cycles");
        assert!(top[0].cycles > 0);
        assert!(frame_cycles.is_some_and(|c| c > 0));
        assert!(sample_cpu_times().is_some());

        st.take_active_for_close(close_thread_handle);
        let _ = exchange.reclaim_retired(close_thread_handle);
    }

    #[test]
    fn swap_protocol_adopts_new_list_and_closes_old_handles_only_after_adoption() {
        let exchange = ListExchange::new();
        let mut st = FrameState::new();
        let mut closed = Vec::<usize>::new();

        // No list published yet: adopt is a non-blocking no-op.
        assert!(!st.adopt_pending(&exchange));
        assert_eq!(exchange.adopted_generation(), 0);
        assert_eq!(exchange.reclaim_retired(|h| closed.push(h)), 0);
        assert!(closed.is_empty());

        // Background publishes generation 1 with mock handles 101, 102.
        let list1 = PublishedList::new(
            1,
            vec![
                PublishedThread { tid: 10, handle: 101, name: Some("frame".to_owned()) },
                PublishedThread { tid: 20, handle: 102, name: Some("worker".to_owned()) },
            ],
            2,
        );
        exchange.publish(list1, |h| closed.push(h));
        // Still unadopted: nothing closed, adopted generation remains 0.
        assert_eq!(exchange.reclaim_retired(|h| closed.push(h)), 0);
        assert!(closed.is_empty());
        assert_eq!(exchange.adopted_generation(), 0);

        // Frame thread adopts generation 1 and records a baseline for tid 10.
        assert!(st.adopt_pending(&exchange));
        assert_eq!(exchange.adopted_generation(), 1);
        assert_eq!(st.len(), 2);
        assert_eq!(st.name_for_tid(10), Some("frame"));
        let _ = st.sample_threads_with(false, 10, |h| Some(if h == 101 { 1_000 } else { 500 }));
        // No new list ready: second adopt returns false and keeps gen 1.
        assert!(!st.adopt_pending(&exchange));
        assert_eq!(exchange.reclaim_retired(|h| closed.push(h)), 0);
        assert!(closed.is_empty());

        // Background publishes generation 2 with fresh handles 201, 202, 203.
        let list2 = PublishedList::new(
            2,
            vec![
                PublishedThread { tid: 10, handle: 201, name: Some("frame".to_owned()) },
                PublishedThread { tid: 30, handle: 202, name: Some("render".to_owned()) },
                PublishedThread { tid: 40, handle: 203, name: None },
            ],
            3,
        );
        exchange.publish(list2, |h| closed.push(h));
        // CRITICAL: before the frame thread adopts gen 2, gen 1's handles MUST
        // NOT be closed because the frame thread is still actively sampling gen 1.
        assert_eq!(exchange.reclaim_retired(|h| closed.push(h)), 0);
        assert!(closed.is_empty(), "old handles closed before adoption: {closed:?}");
        assert_eq!(exchange.adopted_generation(), 1);

        // Frame thread adopts generation 2: baseline for tid 10 survives the swap!
        assert!(st.adopt_pending(&exchange));
        assert_eq!(exchange.adopted_generation(), 2);
        assert_eq!(st.len(), 3);
        let (_, _, frame_delta) = st.sample_threads_with(true, 10, |h| {
            Some(match h {
                201 => 1_750,
                202 => 900,
                _ => 100,
            })
        });
        assert_eq!(frame_delta, Some(750), "surviving tid must keep cycle baseline across swap");

        // Now background reclaims retired lists: gen 1's handles close, gen 2 stays open.
        assert_eq!(exchange.reclaim_retired(|h| closed.push(h)), 1);
        assert_eq!(closed, vec![101, 102]);
        closed.clear();

        // If background publishes gen 3 and then gen 4 before frame adopts gen 3,
        // unadopted gen 3 closes immediately on publish while active gen 2 stays open.
        let list3 = PublishedList::new(
            3,
            vec![PublishedThread { tid: 10, handle: 301, name: None }],
            1,
        );
        let list4 = PublishedList::new(
            4,
            vec![PublishedThread { tid: 10, handle: 401, name: Some("frame".to_owned()) }],
            1,
        );
        exchange.publish(list3, |h| closed.push(h));
        assert!(closed.is_empty());
        exchange.publish(list4, |h| closed.push(h));
        assert_eq!(closed, vec![301], "superseded unadopted list must close on bg publish");
        closed.clear();

        // Active gen 2 still open until frame adopts gen 4.
        assert_eq!(exchange.reclaim_retired(|h| closed.push(h)), 0);
        assert!(closed.is_empty());

        assert!(st.adopt_pending(&exchange));
        assert_eq!(exchange.adopted_generation(), 4);
        assert_eq!(exchange.reclaim_retired(|h| closed.push(h)), 1);
        assert_eq!(closed, vec![201, 202, 203]);
    }

    #[test]
    fn bound_of_64_enforced_in_selection_and_per_frame_sampling() {
        // 120 live TIDs with duplicates and a few priority guest TIDs near the end.
        let mut live: Vec<u32> = (1000..1120).collect();
        live.push(1000);
        let frame_tid = 9999;
        let selected = select_tids_bounded(&live, frame_tid, |tid| tid == 1110 || tid == 1115);
        assert_eq!(selected.len(), MAX_THREADS);
        assert_eq!(selected[0], frame_tid, "frame thread must be prioritized first");
        assert!(selected.contains(&1110) && selected.contains(&1115));

        // Even if an oversized list were published, per-frame sampling reads at most 64 handles.
        let oversized_entries: Vec<PublishedThread> = (1..=80u32)
            .map(|i| PublishedThread {
                tid: i,
                handle: i as usize,
                name: None,
            })
            .collect();
        let exchange = ListExchange::new();
        exchange.publish(PublishedList::new(1, oversized_entries, 80), |_| {});
        let mut st = FrameState::new();
        assert!(st.adopt_pending(&exchange));
        assert_eq!(st.len(), MAX_THREADS);

        let mut queried = 0usize;
        let _ = st.sample_threads_with(true, 1, |h| {
            queried += 1;
            Some(h as u64 * 100)
        });
        assert_eq!(queried, MAX_THREADS);
    }

    #[test]
    fn frame_sample_with_64_handles_costs_under_100_us() {
        // SAFETY: no preconditions.
        let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        let mut entries = Vec::with_capacity(MAX_THREADS);
        for i in 0..MAX_THREADS {
            let handle = open_query_thread(me);
            assert_ne!(handle, 0, "OpenThread failed on slot {i}");
            entries.push(PublishedThread {
                tid: if i == 0 { me } else { 100_000 + i as u32 },
                handle,
                name: (i == 0).then(|| "test-frame".to_owned()),
            });
        }

        let exchange = ListExchange::new();
        exchange.publish(PublishedList::new(1, entries, MAX_THREADS), close_thread_handle);
        let mut st = FrameState::new();
        assert!(st.adopt_pending(&exchange));
        assert_eq!(st.len(), MAX_THREADS);

        // Warm up baselines and caches.
        let _ = st.sample_threads(true, me);

        let mut samples = [Duration::ZERO; 25];
        for slot in &mut samples {
            let t0 = Instant::now();
            let (top, top_len, frame_cycles) = st.sample_threads(true, me);
            *slot = t0.elapsed();
            std::hint::black_box((top, top_len, frame_cycles));
        }
        samples.sort_unstable();
        let median = samples[samples.len() / 2];

        st.take_active_for_close(close_thread_handle);
        let _ = exchange.reclaim_retired(close_thread_handle);

        eprintln!(
            "hitch_subphase 64-handle frame sample: min={:.2}us median={:.2}us max={:.2}us",
            samples[0].as_secs_f64() * 1e6,
            median.as_secs_f64() * 1e6,
            samples[samples.len() - 1].as_secs_f64() * 1e6,
        );

        assert!(
            median < Duration::from_micros(100),
            "64-handle frame sample median was {:?} (min {:?}, max {:?}), expected < 100 us",
            median,
            samples[0],
            samples[samples.len() - 1],
        );
    }

    #[test]
    fn formatted_log_line_includes_self_us() {
        use std::sync::{Arc, Mutex as StdMutex};

        struct BufWriter(Arc<StdMutex<Vec<u8>>>);
        impl std::io::Write for BufWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let bytes = Arc::new(StdMutex::new(Vec::<u8>::new()));
        let sink = bytes.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || BufWriter(sink.clone()))
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            emit_hitch_log(&HitchLogRecord {
                frame: 1234,
                frame_us: 51_200,
                self_us: 37,
                submit_us: [10, 20, 30, 40],
                cpu: CpuBusyDelta {
                    sys_busy_us: 200_000,
                    proc_busy_us: 90_000,
                    proc_kernel_us: 12_000,
                    sys_cores: 4.0,
                    proc_cores: 1.8,
                },
                page_faults: Some(31_000),
                page_faults_usual: Some(2_800),
                frame_thread: "74896(frame)=12.34ms[blocked]",
                threads_sampled: 64,
                threads_total: 160,
                top_threads: "101(guest:render)=20.00ms[blocked]",
            });
        });

        let line = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
        assert!(
            line.contains("self_us=37"),
            "expected self_us=37 in formatted subphase line, got: {line}"
        );
        assert!(line.contains("frame_us=51200"), "missing frame_us in: {line}");
        assert!(line.contains("threads_sampled=64"), "missing threads_sampled in: {line}");
        assert!(
            line.contains("proc_kernel_us=12000 page_faults=31000 page_faults_usual=2800"),
            "missing the page faults in: {line}"
        );
    }

    #[test]
    fn page_faults_of_a_long_frame_stand_beside_the_usual_ones() {
        let mut m = FaultMeter::default();
        // The first count is only a start, whatever it is.
        assert_eq!(m.frame(Some(u32::MAX - 99), false), (None, None));
        // Two usual frames of 200 and 400; the count wraps in the first.
        assert_eq!(m.frame(Some(100), false), (None, None));
        assert_eq!(m.frame(Some(500), false), (None, None));
        assert_eq!(m.frame(Some(30_500), true), (Some(30_000), Some(300)));
        // Counted anew behind a long frame, which is not a usual one.
        assert_eq!(m.frame(Some(30_510), true), (Some(10), None));
        assert_eq!(m.frame(Some(30_560), false), (None, None));
        assert_eq!(m.frame(Some(30_600), true), (Some(40), Some(50)));
        // A count that is not known (Wine) is said as none, and spoils no later one.
        assert_eq!(m.frame(None, true), (None, None));
        assert_eq!(m.frame(Some(7), false), (None, None));
        assert_eq!(m.frame(Some(9), true), (Some(2), None));
    }
}
