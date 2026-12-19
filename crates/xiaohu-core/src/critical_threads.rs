//! Opt-in scheduling protection for frame-critical threads (`XIAOHU_CRITICAL_THREADS` /
//! `VICTORY_CRITICAL_THREADS`, default OFF).
//!
//! Raising the whole process priority class (`XIAOHU_PROCESS_PRIORITY=1`) puts all
//! ~160 threads at dynamic priority `10` (`ABOVE_NORMAL_PRIORITY_CLASS`) while
//! `XIAOHU_TITLE_PRIORITY_MAX=0` caps the title's `HIGHEST (+2)` critical workers
//! back down to `0` (`NORMAL` = 10). Under a 16-core external CPU storm, dynamic-band
//! threads (`8..15`) still compete with boosted normal/above-normal/high background
//! tasks, and calling `SetThreadPriority` on an MMCSS thread immediately wipes its
//! MMCSS priority back down to `8`.
//!
//! When enabled (`XIAOHU_CRITICAL_THREADS=1|on|mmcss`, default OFF):
//! - Keeps the process at `NORMAL_PRIORITY_CLASS` and leaves all background workers
//!   (`dstorage`, `alloc_bg`, `heap-preresolve`, `drop`, `reaper`, `mips`, `texevents`,
//!   pipeline compiles, title `< 0` streaming/Bink threads) completely untouched.
//! - Registers ONLY the frame-critical pipeline threads in Windows MMCSS `"Games"`
//!   via `avrt.dll` (real-time-safe priority band `16..18`, governed by `mmcss.sys`
//!   `SystemResponsiveness` so OS/audio/input cannot starve) with a 3-tier hierarchy:
//!   - [`CriticalTier::FrameCore`] (`AVRT_PRIORITY_HIGH` = NT 18): title `Update`,
//!     `Render`, `Submit`, plus host `xiaohu-relay`, `xiaohu-land`, `xiaohu-late-wait`,
//!     `xiaohu-frame-pacer`, and `xiaohu-thin-*`.
//!   - [`CriticalTier::Recorder`] (`AVRT_PRIORITY_NORMAL` = NT 17): the title's 8
//!     `Subrender` command-list recorders.
//!   - [`CriticalTier::JobWorker`] (`AVRT_PRIORITY_LOW` = NT 16): up to
//!     [`MAX_JOB_MMCSS_SLOTS`] (13) title `HIGHEST (+2)` / `0x00FF` job workers that
//!     `Update` blocks on, capped so total MMCSS registrations stay well below
//!     Windows' 32-thread per-process MMCSS limit (leaving room for `"Pro Audio"`).
//! - Explicitly opts each promoted thread out of Windows 11 EcoQoS execution-speed
//!   throttling (`ThreadPowerThrottling` `EXECUTION_SPEED`, `StateMask = 0`).
//! - Records promoted TIDs so `xiaohu-hle`'s `SetThreadPriority` intercept does not
//!   clobber their MMCSS priority back to `NORMAL`.
//! - Falls back cleanly to Win32 `SetThreadPriority` (`+2` / `+1` / `+1`) if `avrt.dll`
//!   refuses registration or the job-worker slot cap is reached.
//!
//! Alternative mode `XIAOHU_CRITICAL_THREADS=prio` applies only the Win32 relative
//! priorities (`+2` / `+1` / `+1`) and EcoQoS opt-out to the same critical threads
//! without joining MMCSS (useful for A/B comparison without `mmcss.sys`'s 20%
//! responsiveness window).

use std::ffi::OsStr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};

/// Primary environment variable name (`XIAOHU_*` wins over `VICTORY_*`).
pub const PRIMARY_VAR: &str = "XIAOHU_CRITICAL_THREADS";
/// Legacy alias environment variable name.
pub const ALIAS_VAR: &str = "VICTORY_CRITICAL_THREADS";

const ACCEPTED_WORDS: [&str; 12] = [
    "0", "off", "false", "no", "1", "on", "true", "yes", "mmcss", "games", "prio", "priority",
];

/// Maximum number of title `JobWorker` threads allowed to take an MMCSS `"Games"`
/// slot. Windows caps MMCSS at 32 threads per process; reserving at most 13 slots
/// for job workers guarantees headroom for ~8 `FrameCore` threads, 8 `Recorder`
/// threads, and up to 3–5 `"Pro Audio"` sound threads.
pub const MAX_JOB_MMCSS_SLOTS: u32 = 13;

/// Selected operating mode for `XIAOHU_CRITICAL_THREADS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CriticalThreadsMode {
    /// Default OFF: zero OS calls, byte-for-byte unchanged behaviour.
    Off = 1,
    /// MMCSS `"Games"` 3-tier (`HIGH` / `NORMAL` / `LOW` = NT 18 / 17 / 16) +
    /// EcoQoS opt-out + `SetThreadPriority` clobber guard (Win32 fallback on refusal).
    Mmcss = 2,
    /// Pure Win32 critical-thread-only priority (`+2` / `+1` / `+1`) + EcoQoS opt-out
    /// + `SetThreadPriority` clobber guard, without MMCSS.
    Priority = 3,
}

impl CriticalThreadsMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Mmcss => "mmcss",
            Self::Priority => "prio",
        }
    }

    const fn from_fast(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::Off),
            2 => Some(Self::Mmcss),
            3 => Some(Self::Priority),
            _ => None,
        }
    }
}

/// Priority tier within the critical frame path. Ordered strictly so upgrades
/// (`JobWorker -> Recorder -> FrameCore`) are monotonic and never downgrade.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum CriticalTier {
    /// Title `HIGHEST (+2)` / `0x00FF` job workers that `Update` joins on.
    JobWorker = 1,
    /// Title `Subrender` command-list recording workers (`0x1F00` / `list::Reset`).
    Recorder = 2,
    /// Single-instance frame pipeline core (`Update`, `Render`, `Submit`, `relay`,
    /// `land`, `late-wait`, `frame-pacer`, `thin-*`).
    FrameCore = 3,
}

impl CriticalTier {
    const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::JobWorker),
            2 => Some(Self::Recorder),
            3 => Some(Self::FrameCore),
            _ => None,
        }
    }

    /// Relative MMCSS `"Games"` priority (`AVRT_PRIORITY_*`).
    #[cfg(windows)]
    const fn avrt_priority(self) -> windows_sys::Win32::System::Threading::AVRT_PRIORITY {
        use windows_sys::Win32::System::Threading::{
            AVRT_PRIORITY_HIGH, AVRT_PRIORITY_LOW, AVRT_PRIORITY_NORMAL,
        };
        match self {
            Self::JobWorker => AVRT_PRIORITY_LOW,
            Self::Recorder => AVRT_PRIORITY_NORMAL,
            Self::FrameCore => AVRT_PRIORITY_HIGH,
        }
    }

    /// Relative Win32 thread priority used in [`CriticalThreadsMode::Priority`] and
    /// as fallback when MMCSS registration is unavailable or capped.
    pub const fn win32_priority(self) -> i32 {
        match self {
            Self::JobWorker => 1, // THREAD_PRIORITY_ABOVE_NORMAL
            Self::Recorder => 1,  // THREAD_PRIORITY_ABOVE_NORMAL
            Self::FrameCore => 2, // THREAD_PRIORITY_HIGHEST
        }
    }
}

/// Parses `XIAOHU_CRITICAL_THREADS` and its alias `VICTORY_CRITICAL_THREADS`.
///
/// - A non-blank primary value (`XIAOHU_CRITICAL_THREADS`) always wins over the alias.
/// - Unset, blank, `0`, `off`, `false`, `no`, or any unknown word returns `Off`.
/// - `1`, `on`, `true`, `yes`, `mmcss`, `games` return `Mmcss`.
/// - `prio`, `priority` return `Priority`.
pub fn parse_critical_threads(
    primary: Option<&OsStr>,
    alias: Option<&OsStr>,
) -> CriticalThreadsMode {
    let non_blank = |v: &&OsStr| v.to_str().is_none_or(|s| !s.trim().is_empty());
    let (name, value) = if let Some(v) = primary.filter(non_blank) {
        (PRIMARY_VAR, v)
    } else if let Some(v) = alias.filter(non_blank) {
        (ALIAS_VAR, v)
    } else {
        return CriticalThreadsMode::Off;
    };
    match crate::switch::word_in(name, Some(value), &ACCEPTED_WORDS) {
        Some("1" | "on" | "true" | "yes" | "mmcss" | "games") => CriticalThreadsMode::Mmcss,
        Some("prio" | "priority") => CriticalThreadsMode::Priority,
        _ => CriticalThreadsMode::Off,
    }
}

/// Fast lock-free cached mode byte (`0` = uninitialized, `1` = Off, `2` = Mmcss, `3` = Priority).
static MODE_FAST: AtomicU8 = AtomicU8::new(0);
static MODE_INIT: OnceLock<CriticalThreadsMode> = OnceLock::new();

#[cold]
#[inline(never)]
fn init_mode_slow() -> CriticalThreadsMode {
    *MODE_INIT.get_or_init(|| {
        let primary = std::env::var_os(PRIMARY_VAR);
        let alias = std::env::var_os(ALIAS_VAR);
        let mode = parse_critical_threads(primary.as_deref(), alias.as_deref());
        MODE_FAST.store(mode as u8, Ordering::Release);
        match mode {
            CriticalThreadsMode::Off => {
                tracing::info!("critical threads: unchanged ({PRIMARY_VAR} off)");
            }
            CriticalThreadsMode::Mmcss | CriticalThreadsMode::Priority => {
                tracing::info!(
                    mode = mode.as_str(),
                    max_job_mmcss_slots = MAX_JOB_MMCSS_SLOTS,
                    "critical threads: enabled ({PRIMARY_VAR})"
                );
            }
        }
        mode
    })
}

/// Reads `XIAOHU_CRITICAL_THREADS` once at startup and logs whether it is active.
pub fn init_critical_threads() -> CriticalThreadsMode {
    let raw = MODE_FAST.load(Ordering::Relaxed);
    CriticalThreadsMode::from_fast(raw).unwrap_or_else(init_mode_slow)
}

/// Fast one-load check for whether `XIAOHU_CRITICAL_THREADS` is enabled.
#[inline(always)]
pub fn critical_threads_enabled() -> bool {
    let raw = MODE_FAST.load(Ordering::Relaxed);
    if raw == CriticalThreadsMode::Off as u8 {
        return false;
    }
    if raw != 0 {
        return true;
    }
    init_mode_slow() != CriticalThreadsMode::Off
}

#[inline(always)]
fn current_mode() -> CriticalThreadsMode {
    let raw = MODE_FAST.load(Ordering::Relaxed);
    CriticalThreadsMode::from_fast(raw).unwrap_or_else(init_mode_slow)
}

// ---------------------------------------------------------------------------
// Lock-free TID tracking tables (promoted TIDs + pending suspended-thread TIDs)
// ---------------------------------------------------------------------------

const TID_TABLE_CAP: usize = 64;

struct TidSet {
    slots: [AtomicU32; TID_TABLE_CAP],
}

impl TidSet {
    const fn new() -> Self {
        Self {
            slots: [const { AtomicU32::new(0) }; TID_TABLE_CAP],
        }
    }

    fn insert(&self, tid: u32) -> bool {
        if tid == 0 {
            return false;
        }
        for slot in &self.slots {
            if slot.load(Ordering::Relaxed) == tid {
                return true;
            }
        }
        for slot in &self.slots {
            if slot.load(Ordering::Relaxed) == 0
                && slot
                    .compare_exchange(0, tid, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            {
                return true;
            }
        }
        false
    }

    fn contains(&self, tid: u32) -> bool {
        if tid == 0 {
            return false;
        }
        self.slots.iter().any(|s| s.load(Ordering::Acquire) == tid)
    }

    fn remove(&self, tid: u32) {
        if tid == 0 {
            return;
        }
        for slot in &self.slots {
            if slot.load(Ordering::Relaxed) == tid {
                let _ = slot.compare_exchange(tid, 0, Ordering::Release, Ordering::Relaxed);
            }
        }
    }
}

struct PendingTidMap {
    /// Packed `(tier as u64) << 32 | (tid as u64)`, `0` = empty.
    slots: [AtomicU64; TID_TABLE_CAP],
}

impl PendingTidMap {
    const fn new() -> Self {
        Self {
            slots: [const { AtomicU64::new(0) }; TID_TABLE_CAP],
        }
    }

    #[inline]
    const fn pack(tid: u32, tier: CriticalTier) -> u64 {
        (tid as u64) | ((tier as u64) << 32)
    }

    #[inline]
    const fn unpack(word: u64) -> (u32, Option<CriticalTier>) {
        let tid = word as u32;
        let tier = CriticalTier::from_u8((word >> 32) as u8);
        (tid, tier)
    }

    /// Records `tid` with `tier`, upgrading in place if `tid` is already stored
    /// at a lower tier.
    fn insert_or_upgrade(&self, tid: u32, tier: CriticalTier) -> bool {
        if tid == 0 {
            return false;
        }
        let target = Self::pack(tid, tier);
        for slot in &self.slots {
            let mut cur = slot.load(Ordering::Acquire);
            while cur != 0 && cur as u32 == tid {
                let (_, cur_tier) = Self::unpack(cur);
                if cur_tier.is_some_and(|t| t >= tier) {
                    return true;
                }
                match slot.compare_exchange(cur, target, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => return true,
                    Err(next) => cur = next,
                }
            }
        }
        for slot in &self.slots {
            if slot.load(Ordering::Relaxed) == 0
                && slot
                    .compare_exchange(0, target, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            {
                return true;
            }
        }
        false
    }

    /// Removes and returns the highest recorded tier for `tid`, if any.
    fn take(&self, tid: u32) -> Option<CriticalTier> {
        if tid == 0 {
            return None;
        }
        let mut best: Option<CriticalTier> = None;
        for slot in &self.slots {
            let cur = slot.load(Ordering::Acquire);
            if cur != 0
                && cur as u32 == tid
                && slot
                    .compare_exchange(cur, 0, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
                && let (_, Some(tier)) = Self::unpack(cur)
            {
                best = Some(match best {
                    Some(prev) => prev.max(tier),
                    None => tier,
                });
            }
        }
        best
    }
}

static PROMOTED_TIDS: TidSet = TidSet::new();
static PENDING_TIDS: PendingTidMap = PendingTidMap::new();

// ---------------------------------------------------------------------------
// Live diagnostic counters (printed once per run when counts settle / change)
// ---------------------------------------------------------------------------

static COUNT_FRAME_CORE: AtomicU32 = AtomicU32::new(0);
static COUNT_RECORDER: AtomicU32 = AtomicU32::new(0);
static COUNT_JOB_WORKER: AtomicU32 = AtomicU32::new(0);
static COUNT_MMCSS_OK: AtomicU32 = AtomicU32::new(0);
static COUNT_MMCSS_FALLBACK: AtomicU32 = AtomicU32::new(0);
static COUNT_PRIO_OK: AtomicU32 = AtomicU32::new(0);
static COUNT_ECOQOS_OPT_OUT: AtomicU32 = AtomicU32::new(0);
static COUNT_CLOBBERS_PREVENTED: AtomicU32 = AtomicU32::new(0);
static ACTIVE_JOB_MMCSS_SLOTS: AtomicU32 = AtomicU32::new(0);

fn tier_counter(tier: CriticalTier) -> &'static AtomicU32 {
    match tier {
        CriticalTier::FrameCore => &COUNT_FRAME_CORE,
        CriticalTier::Recorder => &COUNT_RECORDER,
        CriticalTier::JobWorker => &COUNT_JOB_WORKER,
    }
}

fn try_claim_job_mmcss_slot(counter: &AtomicU32, limit: u32) -> bool {
    counter
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < limit).then_some(n + 1)
        })
        .is_ok()
}

fn release_job_mmcss_slot(counter: &AtomicU32) {
    let _ = counter.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
        (n > 0).then_some(n - 1)
    });
}

/// Records that `tid` (usually a newly created suspended title thread) should be
/// promoted to `tier` as soon as it starts executing on its own thread.
/// One relaxed atomic load when `XIAOHU_CRITICAL_THREADS` is off.
#[inline]
pub fn note_pending_critical_tid(tid: u32, tier: CriticalTier) {
    if !critical_threads_enabled() || tid == 0 {
        return;
    }
    let _ = PENDING_TIDS.insert_or_upgrade(tid, tier);
}

/// Promotes the calling thread if its `tid` was previously marked pending via
/// [`note_pending_critical_tid`]. One relaxed atomic load when off.
#[inline]
pub fn promote_pending_critical_thread(tid: u32) {
    if !critical_threads_enabled() || tid == 0 {
        return;
    }
    if let Some(tier) = PENDING_TIDS.take(tid) {
        promote_critical_thread(tier);
    }
}

/// Returns `true` if `tid` is currently protected by `XIAOHU_CRITICAL_THREADS`
/// (so `SetThreadPriority` must not clobber its MMCSS / elevated priority).
/// One relaxed atomic load when off.
#[inline]
pub fn is_critical_tid(tid: u32) -> bool {
    if !critical_threads_enabled() || tid == 0 {
        return false;
    }
    PROMOTED_TIDS.contains(tid)
}

/// Records one `SetThreadPriority` call that was skipped to avoid clobbering a
/// critical thread's MMCSS / elevated priority.
#[inline]
pub fn record_clobber_prevented() {
    COUNT_CLOBBERS_PREVENTED.fetch_add(1, Ordering::Relaxed);
}

/// Emits one `INFO` summary line whenever promoted-thread counts change (typically
/// once after startup once all critical threads have registered). No-op (one relaxed
/// atomic load) when `XIAOHU_CRITICAL_THREADS` is off.
pub fn critical_threads_status_line() {
    if !critical_threads_enabled() {
        return;
    }
    let snapshot = [
        COUNT_FRAME_CORE.load(Ordering::Relaxed),
        COUNT_RECORDER.load(Ordering::Relaxed),
        COUNT_JOB_WORKER.load(Ordering::Relaxed),
        COUNT_MMCSS_OK.load(Ordering::Relaxed),
        COUNT_MMCSS_FALLBACK.load(Ordering::Relaxed),
        COUNT_PRIO_OK.load(Ordering::Relaxed),
        COUNT_ECOQOS_OPT_OUT.load(Ordering::Relaxed),
        COUNT_CLOBBERS_PREVENTED.load(Ordering::Relaxed),
    ];
    let total = snapshot[0] + snapshot[1] + snapshot[2];
    if total == 0 {
        return;
    }
    static LAST_LOGGED: std::sync::Mutex<[u32; 8]> = std::sync::Mutex::new([0; 8]);
    let mut last = LAST_LOGGED.lock().unwrap_or_else(|e| e.into_inner());
    if *last == snapshot {
        return;
    }
    *last = snapshot;
    drop(last);
    tracing::info!(
        mode = current_mode().as_str(),
        frame_core = snapshot[0],
        recorder = snapshot[1],
        job_worker = snapshot[2],
        mmcss_ok = snapshot[3],
        mmcss_fallback = snapshot[4],
        prio_ok = snapshot[5],
        ecoqos_opt_out = snapshot[6],
        clobbers_prevented = snapshot[7],
        "critical threads: active ({PRIMARY_VAR})"
    );
}

// ---------------------------------------------------------------------------
// Platform implementation (Windows MMCSS "Games" + EcoQoS opt-out + Win32 prio)
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod win {
    use super::*;
    use std::cell::{Cell, RefCell};
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Threading::{
        AVRT_PRIORITY, GetCurrentThread, GetCurrentThreadId, SetThreadInformation,
        SetThreadPriority, THREAD_POWER_THROTTLING_CURRENT_VERSION,
        THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE,
        ThreadPowerThrottling,
    };
    use windows_sys::core::BOOL;

    type Register = unsafe extern "system" fn(*const u16, *mut u32) -> HANDLE;
    type Revert = unsafe extern "system" fn(HANDLE) -> BOOL;
    type SetPriority = unsafe extern "system" fn(HANDLE, AVRT_PRIORITY) -> BOOL;

    struct Avrt {
        register: Register,
        revert: Revert,
        priority: SetPriority,
    }

    impl Avrt {
        fn load() -> Option<Self> {
            use windows_sys::Win32::System::LibraryLoader::{
                GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
            };
            // SAFETY: System32 `avrt.dll` stays loaded for the process lifetime,
            // including TLS teardown. Each export matches `avrt.h`.
            unsafe {
                let module = LoadLibraryExW(
                    windows_sys::w!("avrt.dll"),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                );
                if module.is_null() {
                    return None;
                }
                let register =
                    GetProcAddress(module, c"AvSetMmThreadCharacteristicsW".as_ptr().cast())?;
                let revert =
                    GetProcAddress(module, c"AvRevertMmThreadCharacteristics".as_ptr().cast())?;
                let priority = GetProcAddress(module, c"AvSetMmThreadPriority".as_ptr().cast())?;
                Some(Self {
                    register: std::mem::transmute::<_, Register>(register),
                    revert: std::mem::transmute::<_, Revert>(revert),
                    priority: std::mem::transmute::<_, SetPriority>(priority),
                })
            }
        }

        fn join_games(&'static self) -> Option<HANDLE> {
            let mut task_index = 0u32;
            // SAFETY: `w!("Games")` is NUL-terminated UTF-16 and `task_index` is writable.
            let handle = unsafe { (self.register)(windows_sys::w!("Games"), &mut task_index) };
            (!handle.is_null()).then_some(handle)
        }

        fn set_priority(&self, handle: HANDLE, prio: AVRT_PRIORITY) -> bool {
            // SAFETY: `handle` is a live MMCSS registration owned by this thread.
            unsafe { (self.priority)(handle, prio) != 0 }
        }

        fn revert(&self, handle: HANDLE) {
            // SAFETY: `handle` is a live MMCSS registration owned by this thread.
            unsafe {
                (self.revert)(handle);
            }
        }
    }

    fn avrt() -> Option<&'static Avrt> {
        static API: OnceLock<Option<Avrt>> = OnceLock::new();
        API.get_or_init(Avrt::load).as_ref()
    }

    fn disable_current_thread_ecoqos() -> bool {
        let state = THREAD_POWER_THROTTLING_STATE {
            Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        // SAFETY: plain stack struct on the calling thread's pseudo-handle.
        unsafe {
            SetThreadInformation(
                GetCurrentThread(),
                ThreadPowerThrottling,
                (&raw const state).cast(),
                size_of_val(&state) as u32,
            ) != 0
        }
    }

    struct ThreadGuard {
        tid: u32,
        tier: CriticalTier,
        mmcss: Option<(HANDLE, &'static Avrt)>,
        holds_job_slot: bool,
    }

    impl Drop for ThreadGuard {
        fn drop(&mut self) {
            if let Some((handle, api)) = self.mmcss.take() {
                api.revert(handle);
            }
            if self.holds_job_slot {
                release_job_mmcss_slot(&ACTIVE_JOB_MMCSS_SLOTS);
            }
            PROMOTED_TIDS.remove(self.tid);
        }
    }

    thread_local! {
        /// Fast-path cached tier byte (`0` = not yet promoted, `1..=3` = `CriticalTier`).
        static CURRENT_TIER: Cell<u8> = const { Cell::new(0) };
        static GUARD: RefCell<Option<ThreadGuard>> = const { RefCell::new(None) };
    }

    pub(super) fn promote_current(mode: CriticalThreadsMode, tier: CriticalTier) {
        if CURRENT_TIER.with(Cell::get) >= tier as u8 {
            return;
        }
        promote_current_slow(mode, tier);
    }

    #[cold]
    #[inline(never)]
    fn promote_current_slow(mode: CriticalThreadsMode, tier: CriticalTier) {
        let _ = GUARD.try_with(|cell| {
            let Ok(mut slot) = cell.try_borrow_mut() else {
                return;
            };
            // Case 1: already promoted on this thread -> monotonic upgrade in place.
            if let Some(guard) = slot.as_mut() {
                if guard.tier >= tier {
                    CURRENT_TIER.with(|c| c.set(guard.tier as u8));
                    return;
                }
                let old_tier = guard.tier;
                if let Some((handle, api)) = guard.mmcss {
                    let _ = api.set_priority(handle, tier.avrt_priority());
                    if guard.holds_job_slot && tier != CriticalTier::JobWorker {
                        guard.holds_job_slot = false;
                        release_job_mmcss_slot(&ACTIVE_JOB_MMCSS_SLOTS);
                    }
                } else {
                    // Fallback / Priority mode: upgrade Win32 priority (or try MMCSS
                    // now if we previously hit the job-worker slot cap!).
                    if mode == CriticalThreadsMode::Mmcss
                        && let Some(api) = avrt()
                        && let Some(handle) = api.join_games()
                    {
                        let _ = api.set_priority(handle, tier.avrt_priority());
                        guard.mmcss = Some((handle, api));
                        COUNT_MMCSS_OK.fetch_add(1, Ordering::Relaxed);
                    } else {
                        // SAFETY: current thread pseudo-handle with valid priority offset.
                        let _ = unsafe { SetThreadPriority(GetCurrentThread(), tier.win32_priority()) };
                    }
                }
                guard.tier = tier;
                CURRENT_TIER.with(|c| c.set(tier as u8));
                let _ = tier_counter(old_tier).fetch_update(
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                    |n| (n > 0).then_some(n - 1),
                );
                tier_counter(tier).fetch_add(1, Ordering::Relaxed);
                return;
            }

            // Case 2: first promotion on this thread.
            // SAFETY: queries the calling thread's OS id.
            let tid = unsafe { GetCurrentThreadId() };
            if disable_current_thread_ecoqos() {
                COUNT_ECOQOS_OPT_OUT.fetch_add(1, Ordering::Relaxed);
            }
            let mut mmcss = None;
            let mut holds_job_slot = false;
            match mode {
                CriticalThreadsMode::Off => return,
                CriticalThreadsMode::Mmcss => {
                    let allow_mmcss = if tier == CriticalTier::JobWorker {
                        holds_job_slot =
                            try_claim_job_mmcss_slot(&ACTIVE_JOB_MMCSS_SLOTS, MAX_JOB_MMCSS_SLOTS);
                        holds_job_slot
                    } else {
                        true
                    };
                    if allow_mmcss
                        && let Some(api) = avrt()
                        && let Some(handle) = api.join_games()
                    {
                        let _ = api.set_priority(handle, tier.avrt_priority());
                        mmcss = Some((handle, api));
                        COUNT_MMCSS_OK.fetch_add(1, Ordering::Relaxed);
                    } else {
                        if holds_job_slot {
                            holds_job_slot = false;
                            release_job_mmcss_slot(&ACTIVE_JOB_MMCSS_SLOTS);
                        }
                        // SAFETY: current thread pseudo-handle with valid priority offset.
                        let _ = unsafe { SetThreadPriority(GetCurrentThread(), tier.win32_priority()) };
                        COUNT_MMCSS_FALLBACK.fetch_add(1, Ordering::Relaxed);
                    }
                }
                CriticalThreadsMode::Priority => {
                    // SAFETY: current thread pseudo-handle with valid priority offset.
                    if unsafe { SetThreadPriority(GetCurrentThread(), tier.win32_priority()) } != 0
                    {
                        COUNT_PRIO_OK.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            PROMOTED_TIDS.insert(tid);
            tier_counter(tier).fetch_add(1, Ordering::Relaxed);
            CURRENT_TIER.with(|c| c.set(tier as u8));
            *slot = Some(ThreadGuard {
                tid,
                tier,
                mmcss,
                holds_job_slot,
            });
        });
    }

    #[cfg(test)]
    mod win_tests {
        use super::*;
        use windows_sys::Win32::System::Threading::{
            AVRT_PRIORITY_HIGH, AVRT_PRIORITY_LOW, AVRT_PRIORITY_NORMAL,
        };

        const FAKE_HANDLE: HANDLE = std::ptr::without_provenance_mut(0x1234);

        thread_local! {
            static REG_CALLS: Cell<u32> = const { Cell::new(0) };
            static REVERT_CALLS: Cell<u32> = const { Cell::new(0) };
            static LAST_AVRT: Cell<Option<AVRT_PRIORITY>> = const { Cell::new(None) };
        }

        extern "system" fn mock_reg(_: *const u16, idx: *mut u32) -> HANDLE {
            REG_CALLS.set(REG_CALLS.get() + 1);
            // SAFETY: caller passes a valid `&mut u32`.
            unsafe { *idx = 7 };
            FAKE_HANDLE
        }

        extern "system" fn mock_revert(_: HANDLE) -> BOOL {
            REVERT_CALLS.set(REVERT_CALLS.get() + 1);
            1
        }

        extern "system" fn mock_prio(_: HANDLE, p: AVRT_PRIORITY) -> BOOL {
            LAST_AVRT.set(Some(p));
            1
        }

        static MOCK_API: Avrt = Avrt {
            register: mock_reg,
            revert: mock_revert,
            priority: mock_prio,
        };

        #[test]
        fn mock_avrt_join_upgrade_and_drop_revert_cleanly() {
            REG_CALLS.set(0);
            REVERT_CALLS.set(0);
            LAST_AVRT.set(None);

            let handle = MOCK_API.join_games().expect("mock join succeeds");
            assert_eq!(handle, FAKE_HANDLE);
            assert_eq!(REG_CALLS.get(), 1);

            assert!(MOCK_API.set_priority(handle, CriticalTier::JobWorker.avrt_priority()));
            assert_eq!(LAST_AVRT.get(), Some(AVRT_PRIORITY_LOW));

            assert!(MOCK_API.set_priority(handle, CriticalTier::Recorder.avrt_priority()));
            assert_eq!(LAST_AVRT.get(), Some(AVRT_PRIORITY_NORMAL));

            assert!(MOCK_API.set_priority(handle, CriticalTier::FrameCore.avrt_priority()));
            assert_eq!(LAST_AVRT.get(), Some(AVRT_PRIORITY_HIGH));

            let guard = ThreadGuard {
                tid: 999_001,
                tier: CriticalTier::FrameCore,
                mmcss: Some((handle, &MOCK_API)),
                holds_job_slot: false,
            };
            PROMOTED_TIDS.insert(999_001);
            assert!(PROMOTED_TIDS.contains(999_001));
            drop(guard);
            assert_eq!(REVERT_CALLS.get(), 1);
            assert!(!PROMOTED_TIDS.contains(999_001));
        }

        #[test]
        fn live_mmcss_games_join_and_revert_on_worker_thread() {
            let ok = std::thread::spawn(|| {
                let Some(api) = avrt() else {
                    return true; // harmless on minimal OS without avrt.dll
                };
                let Some(handle) = api.join_games() else {
                    return true;
                };
                let _ = api.set_priority(handle, CriticalTier::FrameCore.avrt_priority());
                let _ = disable_current_thread_ecoqos();
                api.revert(handle);
                true
            })
            .join()
            .expect("worker thread did not panic");
            assert!(ok);
        }
    }
}

/// Promotes the calling thread to `tier` when `XIAOHU_CRITICAL_THREADS` is active.
///
/// Cost when OFF (default): one relaxed atomic load (zero TLS access, zero OS calls).
/// Cost when ON after first promotion on a thread: one thread-local byte comparison.
#[inline]
pub fn promote_critical_thread(tier: CriticalTier) {
    let mode = current_mode();
    if mode == CriticalThreadsMode::Off {
        return;
    }
    #[cfg(windows)]
    win::promote_current(mode, tier);
    #[cfg(not(windows))]
    let _ = tier;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_critical_threads_defaults_off_and_honors_precedence() {
        assert_eq!(parse_critical_threads(None, None), CriticalThreadsMode::Off);
        for off in ["", "  ", "0", "off", "OFF", "false", "no", "unknown", "realtime"] {
            assert_eq!(
                parse_critical_threads(Some(OsStr::new(off)), None),
                CriticalThreadsMode::Off,
                "{off:?} should stay Off"
            );
        }
        for mmcss in ["1", " 1 ", "on", "ON", "true", "yes", "mmcss", "MMCSS", "games"] {
            assert_eq!(
                parse_critical_threads(Some(OsStr::new(mmcss)), None),
                CriticalThreadsMode::Mmcss,
                "{mmcss:?} should select Mmcss"
            );
        }
        for prio in ["prio", "PRIO", "priority", " Priority "] {
            assert_eq!(
                parse_critical_threads(Some(OsStr::new(prio)), None),
                CriticalThreadsMode::Priority,
                "{prio:?} should select Priority"
            );
        }
        // Alias works when primary is absent or blank.
        assert_eq!(
            parse_critical_threads(None, Some(OsStr::new("1"))),
            CriticalThreadsMode::Mmcss
        );
        assert_eq!(
            parse_critical_threads(Some(OsStr::new("   ")), Some(OsStr::new("prio"))),
            CriticalThreadsMode::Priority
        );
        // Primary overrides alias (including explicitly disabling).
        assert_eq!(
            parse_critical_threads(Some(OsStr::new("0")), Some(OsStr::new("1"))),
            CriticalThreadsMode::Off
        );
        assert_eq!(
            parse_critical_threads(Some(OsStr::new("prio")), Some(OsStr::new("mmcss"))),
            CriticalThreadsMode::Priority
        );
    }

    #[test]
    fn tier_ordering_and_win32_fallback_priorities_are_monotonic() {
        assert!(CriticalTier::FrameCore > CriticalTier::Recorder);
        assert!(CriticalTier::Recorder > CriticalTier::JobWorker);
        assert!(CriticalTier::FrameCore.win32_priority() >= CriticalTier::Recorder.win32_priority());
        assert!(CriticalTier::Recorder.win32_priority() >= CriticalTier::JobWorker.win32_priority());
        assert_eq!(CriticalTier::FrameCore.win32_priority(), 2);
        assert_eq!(CriticalTier::Recorder.win32_priority(), 1);
        assert_eq!(CriticalTier::JobWorker.win32_priority(), 1);
    }

    #[test]
    fn pending_tid_map_keeps_highest_tier_and_takes_once() {
        let map = PendingTidMap::new();
        assert_eq!(map.take(42), None);
        assert!(map.insert_or_upgrade(42, CriticalTier::JobWorker));
        assert!(map.insert_or_upgrade(42, CriticalTier::Recorder));
        // Lower tier must not downgrade an existing entry.
        assert!(map.insert_or_upgrade(42, CriticalTier::JobWorker));
        assert_eq!(map.take(42), Some(CriticalTier::Recorder));
        assert_eq!(map.take(42), None);
    }

    #[test]
    fn tid_set_insert_contains_and_remove() {
        let set = TidSet::new();
        assert!(!set.contains(0));
        assert!(!set.insert(0));
        assert!(set.insert(101));
        assert!(set.insert(101)); // idempotent
        assert!(set.contains(101));
        assert!(!set.contains(102));
        set.remove(101);
        assert!(!set.contains(101));
    }

    #[test]
    fn job_mmcss_slot_cap_enforces_limit_and_releases() {
        let slots = AtomicU32::new(0);
        for _ in 0..MAX_JOB_MMCSS_SLOTS {
            assert!(try_claim_job_mmcss_slot(&slots, MAX_JOB_MMCSS_SLOTS));
        }
        assert!(!try_claim_job_mmcss_slot(&slots, MAX_JOB_MMCSS_SLOTS));
        release_job_mmcss_slot(&slots);
        assert!(try_claim_job_mmcss_slot(&slots, MAX_JOB_MMCSS_SLOTS));
    }
}
