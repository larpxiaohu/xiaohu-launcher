//! Disk-free reserve guard for translated shader and pipeline blob cache writes.
//!
//! Pauses on-disk cache writes while the volume holding the cache directory has
//! less than [`RESERVE_BYTES`] (4 GiB) available to the caller, and resumes once
//! free space reaches [`RESUME_BYTES`] (4.5 GiB, 512 MiB hysteresis). Rendering
//! and in-memory shader/pipeline use are never affected.
//!
//! Default ON (opt out with `XIAOHU_CACHE_DISK_RESERVE=0` /
//! `VICTORY_CACHE_DISK_RESERVE=0`) because it performs no work that alters
//! rendering or normal-disk caching and only intervenes when a drive is nearly
//! full, protecting game saves, logs, and crash dumps from cache write storms.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

/// Free space floor below which cache writes pause (4 GiB).
pub(crate) const RESERVE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Free space threshold required to resume paused cache writes (4.5 GiB = 512 MiB hysteresis).
pub(crate) const RESUME_BYTES: u64 = RESERVE_BYTES + 512 * 1024 * 1024;
/// Maximum interval between OS free-space queries for a volume.
pub(crate) const RECHECK_INTERVAL: Duration = Duration::from_millis(500);
/// Maximum bytes charged against a cached free-space reading before re-querying.
pub(crate) const RECHECK_CHARGED_BYTES: u64 = 64 * 1024 * 1024;

static ENABLED: OnceLock<bool> = OnceLock::new();

fn parse_switch(xiaohu: Option<&OsStr>, victory: Option<&OsStr>) -> bool {
    const OFF: &[&str] = &["0", "off", "false", "no"];
    let raw = xiaohu
        .filter(|v| !v.to_string_lossy().trim().is_empty())
        .or_else(|| victory.filter(|v| !v.to_string_lossy().trim().is_empty()));
    let Some(value) = raw else {
        return true;
    };
    let text = value.to_string_lossy();
    let trimmed = text.trim();
    !OFF.iter().any(|word| trimmed.eq_ignore_ascii_case(word))
}

/// Resolves `XIAOHU_CACHE_DISK_RESERVE` (alias `VICTORY_CACHE_DISK_RESERVE`,
/// default ON) once on startup and logs its state.
pub fn init_cache_disk_reserve() {
    let on = *ENABLED.get_or_init(|| {
        parse_switch(
            std::env::var_os("XIAOHU_CACHE_DISK_RESERVE").as_deref(),
            std::env::var_os("VICTORY_CACHE_DISK_RESERVE").as_deref(),
        )
    });
    tracing::info!(
        on,
        reserve_mib = RESERVE_BYTES / (1024 * 1024),
        resume_mib = RESUME_BYTES / (1024 * 1024),
        "cache disk reserve (XIAOHU_CACHE_DISK_RESERVE): {}",
        if on { "on" } else { "off" }
    );
}

#[inline]
fn enabled() -> bool {
    *ENABLED.get_or_init(|| {
        parse_switch(
            std::env::var_os("XIAOHU_CACHE_DISK_RESERVE").as_deref(),
            std::env::var_os("VICTORY_CACHE_DISK_RESERVE").as_deref(),
        )
    })
}

/// State transition produced by [`VolumeReserve::finish_probe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Transition {
    None,
    Paused { free_bytes: u64 },
    Resumed { free_bytes: u64 },
}

/// Decision returned by [`VolumeReserve::begin_write_check`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriteDecision {
    /// Cached reading answers the check without running an OS query.
    Cached(bool),
    /// Caller claimed `refresh_in_flight` and must run the OS query outside any
    /// lock, then finish via [`VolumeReserve::finish_probe`].
    Probe,
}

/// Decision returned by [`VolumeReserve::begin_enqueue_check`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EnqueueDecision {
    /// Cached decision (`true` = allow enqueue, `false` = paused).
    Cached(bool),
    /// Very first query for this volume: caller claimed `refresh_in_flight`
    /// and runs one OS query outside any lock.
    InitialProbe,
    /// Volume is paused and `RECHECK_INTERVAL` has elapsed: caller claimed
    /// `refresh_in_flight` to trigger a non-blocking background refresh and
    /// returns `false` immediately.
    BackgroundRefreshPaused,
}

/// Per-volume hysteresis state machine with cached free-space polling.
#[derive(Debug, Default)]
pub(crate) struct VolumeReserve {
    paused: bool,
    last_checked: Option<Instant>,
    cached_free: Option<u64>,
    charged_since_check: u64,
    refresh_in_flight: bool,
}

impl VolumeReserve {
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub(crate) fn is_paused(&self) -> bool {
        self.paused
    }

    fn needs_refresh(&self, now: Instant, bytes: u64) -> bool {
        let Some(last) = self.last_checked else {
            return true;
        };
        let Some(cached_free) = self.cached_free else {
            return now.saturating_duration_since(last) >= RECHECK_INTERVAL;
        };
        if now.saturating_duration_since(last) >= RECHECK_INTERVAL {
            return true;
        }
        if self.paused {
            return false;
        }
        let next_charged = self.charged_since_check.saturating_add(bytes);
        if next_charged >= RECHECK_CHARGED_BYTES {
            return true;
        }
        cached_free.saturating_sub(next_charged) < RESERVE_BYTES
    }

    /// Evaluates a writer-path check without running any OS query under lock.
    ///
    /// If a refresh is due and none is already in flight, claims
    /// `refresh_in_flight` and returns [`WriteDecision::Probe`] so the caller
    /// runs the OS query after releasing the lock. If another thread is already
    /// probing, returns the cached decision immediately without stalling.
    pub(crate) fn begin_write_check(&mut self, now: Instant, bytes: u64) -> WriteDecision {
        if !self.needs_refresh(now, bytes) || self.refresh_in_flight {
            if self.paused {
                return WriteDecision::Cached(false);
            }
            self.charged_since_check = self.charged_since_check.saturating_add(bytes);
            return WriteDecision::Cached(true);
        }
        self.refresh_in_flight = true;
        WriteDecision::Probe
    }

    /// Evaluates an enqueue-path check without running any OS query under lock.
    ///
    /// At most one initial probe runs on an uninitialized volume (outside any
    /// lock). Subsequent active checks never probe on the enqueue thread
    /// (background writers refresh via [`allow_write`]); paused checks trigger
    /// a non-blocking background refresh at most once per [`RECHECK_INTERVAL`].
    pub(crate) fn begin_enqueue_check(&mut self, now: Instant) -> EnqueueDecision {
        if self.last_checked.is_none() {
            if self.refresh_in_flight {
                return EnqueueDecision::Cached(!self.paused);
            }
            self.refresh_in_flight = true;
            return EnqueueDecision::InitialProbe;
        }
        if !self.paused {
            return EnqueueDecision::Cached(true);
        }
        if !self.refresh_in_flight
            && self
                .last_checked
                .is_some_and(|last| now.saturating_duration_since(last) >= RECHECK_INTERVAL)
        {
            self.refresh_in_flight = true;
            return EnqueueDecision::BackgroundRefreshPaused;
        }
        EnqueueDecision::Cached(false)
    }

    /// Completes an in-flight probe with the reading `fresh` obtained outside
    /// any lock.
    pub(crate) fn finish_probe(
        &mut self,
        now: Instant,
        bytes: u64,
        fresh: Option<u64>,
    ) -> (bool, Transition) {
        self.refresh_in_flight = false;
        self.last_checked = Some(now);
        self.charged_since_check = 0;
        self.cached_free = fresh;

        let Some(free) = fresh else {
            // Fail open when active so an unqueryable path never breaks caching;
            // keep paused if already paused until a valid reading confirms space.
            return (!self.paused, Transition::None);
        };

        if !self.paused {
            if free.saturating_sub(bytes) < RESERVE_BYTES {
                self.paused = true;
                (false, Transition::Paused { free_bytes: free })
            } else {
                self.charged_since_check = bytes;
                (true, Transition::None)
            }
        } else if free >= RESUME_BYTES && free.saturating_sub(bytes) >= RESERVE_BYTES {
            self.paused = false;
            self.charged_since_check = bytes;
            (true, Transition::Resumed { free_bytes: free })
        } else {
            (false, Transition::None)
        }
    }

    /// Releases an unclaimed/aborted `refresh_in_flight` slot (e.g., if a
    /// background refresh could not be dispatched or a probe panicked).
    pub(crate) fn cancel_probe(&mut self) {
        self.refresh_in_flight = false;
    }

    /// Evaluates whether a cache write of `bytes` may proceed at `now`,
    /// invoking `probe` only when the cached reading has expired, `64 MiB` has
    /// been charged, or the estimated remaining space would dip under 4 GiB.
    #[cfg(test)]
    pub(crate) fn check(
        &mut self,
        now: Instant,
        bytes: u64,
        probe: impl FnOnce() -> Option<u64>,
    ) -> (bool, Transition) {
        match self.begin_write_check(now, bytes) {
            WriteDecision::Cached(allowed) => (allowed, Transition::None),
            WriteDecision::Probe => {
                let fresh = probe();
                self.finish_probe(now, bytes, fresh)
            }
        }
    }
}

/// Returns `(0..26, uppercase_letter)` for Windows drive-letter paths without
/// allocating.
fn drive_letter_index(dir: &Path) -> Option<(usize, char)> {
    if let Some(Component::Prefix(prefix)) = dir.components().next() {
        match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                let upper = letter.to_ascii_uppercase();
                if upper.is_ascii_uppercase() {
                    return Some(((upper - b'A') as usize, upper as char));
                }
            }
            _ => {}
        }
    }
    None
}

/// Extracts a stable per-volume key and privacy-safe log label (drive letter
/// or generic marker — never user directory components).
fn volume_key_and_label(dir: &Path) -> (PathBuf, String) {
    if let Some((_, upper)) = drive_letter_index(dir) {
        let drive = format!("{upper}:\\");
        return (PathBuf::from(&drive), drive);
    }
    if let Some(Component::Prefix(prefix)) = dir.components().next() {
        match prefix.kind() {
            Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _) => {
                let raw = PathBuf::from(prefix.as_os_str());
                return (raw, "<network>".to_owned());
            }
            _ => {
                let raw = PathBuf::from(prefix.as_os_str());
                return (raw, "<volume>".to_owned());
            }
        }
    }
    (PathBuf::from("."), "<current>".to_owned())
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetDiskFreeSpaceExW(
        directory: *const u16,
        free_bytes_available: *mut u64,
        total_number_of_bytes: *mut u64,
        total_number_of_free_bytes: *mut u64,
    ) -> i32;
}

/// Bytes free to us on the volume of `dir` (which need not exist yet).
pub(crate) fn free_bytes(dir: &Path) -> Option<u64> {
    query_volume_free_bytes(dir)
}

fn query_volume_free_bytes(dir: &Path) -> Option<u64> {
    let probe_path = dir
        .ancestors()
        .find(|ancestor| !ancestor.as_os_str().is_empty() && ancestor.exists())
        .unwrap_or(dir);
    let wide: Vec<u16> = probe_path.as_os_str().encode_wide().chain([0]).collect();
    let mut free_to_caller: u64 = 0;
    // SAFETY: `wide` is NUL-terminated UTF-16 and `free_to_caller` is a valid out-pointer.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_to_caller,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free_to_caller)
}

struct VolumeEntry {
    label: String,
    initialized: AtomicBool,
    paused: AtomicBool,
    state: Mutex<VolumeReserve>,
}

struct RefreshGuard {
    entry: Arc<VolumeEntry>,
    active: bool,
}

impl RefreshGuard {
    fn new(entry: Arc<VolumeEntry>) -> Self {
        Self {
            entry,
            active: true,
        }
    }

    fn finish(mut self, now: Instant, bytes: u64, fresh: Option<u64>) -> (bool, Transition) {
        self.active = false;
        let mut state = self.entry.state.lock().unwrap_or_else(|e| e.into_inner());
        let res = state.finish_probe(now, bytes, fresh);
        // Publish `paused` before `initialized` with Release so readers that
        // observe `initialized` via Acquire always see the updated pause bit.
        self.entry.paused.store(state.paused, Ordering::Release);
        self.entry.initialized.store(true, Ordering::Release);
        res
    }
}

impl Drop for RefreshGuard {
    fn drop(&mut self) {
        if self.active {
            let mut state = self.entry.state.lock().unwrap_or_else(|e| e.into_inner());
            state.cancel_probe();
        }
    }
}

impl VolumeEntry {
    fn new(label: String) -> Self {
        Self {
            label,
            initialized: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            state: Mutex::new(VolumeReserve::default()),
        }
    }

    fn allow_write_with(
        self: &Arc<Self>,
        now: impl Fn() -> Instant,
        bytes: u64,
        probe: impl FnOnce() -> Option<u64>,
    ) -> (bool, Transition) {
        let decision = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.begin_write_check(now(), bytes)
        };
        match decision {
            WriteDecision::Cached(allowed) => (allowed, Transition::None),
            WriteDecision::Probe => {
                let guard = RefreshGuard::new(Arc::clone(self));
                let fresh = probe();
                guard.finish(now(), bytes, fresh)
            }
        }
    }

    fn allow_enqueue_with(
        self: &Arc<Self>,
        now: impl Fn() -> Instant,
        initial_probe: impl FnOnce() -> Option<u64>,
        schedule_refresh: impl FnOnce(RefreshGuard),
    ) -> (bool, Transition) {
        if self.initialized.load(Ordering::Acquire) && !self.paused.load(Ordering::Acquire) {
            return (true, Transition::None);
        }
        let decision = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.begin_enqueue_check(now())
        };
        match decision {
            EnqueueDecision::Cached(allowed) => (allowed, Transition::None),
            EnqueueDecision::InitialProbe => {
                let guard = RefreshGuard::new(Arc::clone(self));
                let fresh = initial_probe();
                guard.finish(now(), 0, fresh)
            }
            EnqueueDecision::BackgroundRefreshPaused => {
                let guard = RefreshGuard::new(Arc::clone(self));
                schedule_refresh(guard);
                (false, Transition::None)
            }
        }
    }
}

static DRIVE_VOLUMES: [OnceLock<Arc<VolumeEntry>>; 26] = [const { OnceLock::new() }; 26];

fn volume_entry(dir: &Path) -> Arc<VolumeEntry> {
    if let Some((idx, upper)) = drive_letter_index(dir) {
        return Arc::clone(DRIVE_VOLUMES[idx].get_or_init(|| {
            Arc::new(VolumeEntry::new(format!("{upper}:\\")))
        }));
    }
    let (key, label) = volume_key_and_label(dir);
    static OTHER_VOLUMES: OnceLock<RwLock<HashMap<PathBuf, Arc<VolumeEntry>>>> = OnceLock::new();
    let map = OTHER_VOLUMES.get_or_init(|| RwLock::new(HashMap::new()));
    if let Some(entry) = map.read().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return Arc::clone(entry);
    }
    let mut guard = map.write().unwrap_or_else(|e| e.into_inner());
    Arc::clone(
        guard
            .entry(key)
            .or_insert_with(|| Arc::new(VolumeEntry::new(label))),
    )
}

fn log_transition(label: &str, transition: Transition) {
    match transition {
        Transition::None => {}
        Transition::Paused { free_bytes } => {
            tracing::warn!(
                volume = %label,
                free_mib = free_bytes / (1024 * 1024),
                reserve_mib = RESERVE_BYTES / (1024 * 1024),
                resume_mib = RESUME_BYTES / (1024 * 1024),
                "cache disk reserve: pausing shader and pipeline cache writes (low free space; rendering unaffected)"
            );
        }
        Transition::Resumed { free_bytes } => {
            tracing::info!(
                volume = %label,
                free_mib = free_bytes / (1024 * 1024),
                resume_mib = RESUME_BYTES / (1024 * 1024),
                "cache disk reserve: resuming shader and pipeline cache writes"
            );
        }
    }
}

struct RefreshJob {
    guard: RefreshGuard,
    dir: PathBuf,
}

fn refresh_sender() -> Option<&'static Mutex<SyncSender<RefreshJob>>> {
    static SENDER: OnceLock<Option<Mutex<SyncSender<RefreshJob>>>> = OnceLock::new();
    SENDER
        .get_or_init(|| {
            let (tx, rx) = sync_channel::<RefreshJob>(8);
            let spawned = std::thread::Builder::new()
                .name("xiaohu-cache-space".to_owned())
                .spawn(move || {
                    for job in rx {
                        let fresh = query_volume_free_bytes(&job.dir);
                        let label = job.guard.entry.label.clone();
                        let (_, transition) = job.guard.finish(Instant::now(), 0, fresh);
                        log_transition(&label, transition);
                    }
                });
            match spawned {
                Ok(_) => Some(Mutex::new(tx)),
                Err(e) => {
                    tracing::warn!(error = %e, "cache disk reserve: refresh thread not started");
                    None
                }
            }
        })
        .as_ref()
}

fn try_schedule_background_refresh(guard: RefreshGuard, dir: &Path) {
    let Some(sender) = refresh_sender() else {
        return;
    };
    if let Ok(tx) = sender.try_lock() {
        let _ = tx.try_send(RefreshJob {
            guard,
            dir: dir.to_path_buf(),
        });
    }
    // If the sender lock is busy or the channel is full, `guard` drops here
    // and clears `refresh_in_flight` without blocking the caller.
}

#[cfg(test)]
struct TestBypassEntry {
    id: u64,
    dir: PathBuf,
}

#[cfg(test)]
fn test_bypass_dirs() -> &'static RwLock<Vec<TestBypassEntry>> {
    static DIRS: OnceLock<RwLock<Vec<TestBypassEntry>>> = OnceLock::new();
    DIRS.get_or_init(|| RwLock::new(Vec::new()))
}

#[cfg(test)]
fn is_test_dir_bypassed(dir: &Path) -> bool {
    test_bypass_dirs()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|entry| dir.starts_with(&entry.dir))
}

#[cfg(test)]
pub(crate) struct TestSpaceBypass {
    id: u64,
}

#[cfg(test)]
impl Drop for TestSpaceBypass {
    fn drop(&mut self) {
        let mut dirs = test_bypass_dirs()
            .write()
            .unwrap_or_else(|e| e.into_inner());
        dirs.retain(|entry| entry.id != self.id);
    }
}

/// Exempts `dir` (and its subdirectories) from the real-drive 4 GiB disk-free
/// reserve while the returned guard is alive, so disk-writing cache unit tests
/// remain deterministic even when the host temporary volume is low on space.
#[cfg(test)]
pub(crate) fn bypass_for_test_dir(dir: &Path) -> TestSpaceBypass {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    test_bypass_dirs()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .push(TestBypassEntry {
            id,
            dir: dir.to_path_buf(),
        });
    TestSpaceBypass { id }
}

/// Fast enqueue-path check for shader and pipeline cache writers.
///
/// After the volume's one-time initial query (run outside any lock), this
/// reads only cached per-volume state (lock-free atomics when active) and never
/// runs an OS filesystem/volume query or waits on one on the calling thread.
/// Background writers refresh free space via [`allow_write`]; while paused,
/// refreshes are scheduled non-blockingly off-thread at most every 500 ms.
pub(crate) fn allow_enqueue(dir: &Path) -> bool {
    #[cfg(test)]
    if is_test_dir_bypassed(dir) {
        return true;
    }
    if !enabled() {
        return true;
    }
    if let Some((idx, _)) = drive_letter_index(dir)
        && let Some(entry) = DRIVE_VOLUMES[idx].get()
        && entry.initialized.load(Ordering::Acquire)
        && !entry.paused.load(Ordering::Acquire)
    {
        return true;
    }
    let entry = volume_entry(dir);
    let (allowed, transition) = entry.allow_enqueue_with(
        Instant::now,
        || query_volume_free_bytes(dir),
        |guard| try_schedule_background_refresh(guard, dir),
    );
    log_transition(&entry.label, transition);
    allowed
}

/// Returns `true` if a shader or pipeline cache write of `bytes` into `dir` is
/// allowed under the 4 GiB disk-free reserve (4.5 GiB resume hysteresis).
/// Any OS free-space query runs outside the per-volume mutex. Logs once when
/// writes pause and once when writes resume.
pub(crate) fn allow_write(dir: &Path, bytes: u64) -> bool {
    #[cfg(test)]
    if is_test_dir_bypassed(dir) {
        return true;
    }
    if !enabled() {
        return true;
    }
    let entry = volume_entry(dir);
    let (allowed, transition) =
        entry.allow_write_with(Instant::now, bytes, || query_volume_free_bytes(dir));
    log_transition(&entry.label, transition);
    allowed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;

    #[test]
    fn switch_defaults_on_and_honors_opt_out_and_alias() {
        let os = OsStr::new;
        assert!(parse_switch(None, None));
        assert!(parse_switch(Some(os("")), None));
        assert!(parse_switch(Some(os("  ")), None));
        assert!(parse_switch(Some(os("1")), None));
        assert!(parse_switch(Some(os("on")), None));
        assert!(parse_switch(Some(os("true")), None));
        assert!(parse_switch(Some(os("yes")), None));

        for off in ["0", "off", "OFF", "false", "no", " 0 "] {
            assert!(!parse_switch(Some(os(off)), None), "expected off for {off:?}");
            assert!(!parse_switch(None, Some(os(off))), "expected alias off for {off:?}");
        }
        // XIAOHU_ takes precedence over VICTORY_.
        assert!(parse_switch(Some(os("1")), Some(os("0"))));
        assert!(!parse_switch(Some(os("0")), Some(os("1"))));
        // Blank XIAOHU_ falls back to VICTORY_.
        assert!(!parse_switch(Some(os("  ")), Some(os("0"))));
    }

    #[test]
    fn caches_within_interval_and_rechecks_on_time_or_bytes() {
        let mut gate = VolumeReserve::new();
        let t0 = Instant::now();
        let probes = Cell::new(0u32);
        let probe_10g = || {
            probes.set(probes.get() + 1);
            Some(10 * GIB)
        };

        // Initial check probes once.
        assert_eq!(gate.check(t0, 1 * MIB, probe_10g), (true, Transition::None));
        assert_eq!(probes.get(), 1);

        // Subsequent writes within 500 ms and < 64 MiB use cached estimate.
        let t1 = t0 + Duration::from_millis(200);
        assert_eq!(gate.check(t1, 10 * MIB, probe_10g), (true, Transition::None));
        assert_eq!(gate.check(t1, 20 * MIB, probe_10g), (true, Transition::None));
        assert_eq!(probes.get(), 1);

        // Crossing 64 MiB charged within 500 ms forces a refresh.
        assert_eq!(gate.check(t1, 40 * MIB, probe_10g), (true, Transition::None));
        assert_eq!(probes.get(), 2);

        // Crossing 500 ms forces a refresh even with 0 bytes.
        let t2 = t1 + RECHECK_INTERVAL;
        assert_eq!(gate.check(t2, 0, probe_10g), (true, Transition::None));
        assert_eq!(probes.get(), 3);
    }

    #[test]
    fn rechecks_immediately_when_estimate_approaches_reserve() {
        let mut gate = VolumeReserve::new();
        let t0 = Instant::now();
        let probes = Cell::new(0u32);

        // Start at 4 GiB + 20 MiB free.
        assert_eq!(
            gate.check(t0, 5 * MIB, || {
                probes.set(probes.get() + 1);
                Some(4 * GIB + 20 * MIB)
            }),
            (true, Transition::None)
        );
        assert_eq!(probes.get(), 1);

        // Next 10 MiB keeps estimate at 4 GiB + 5 MiB -> cached, no probe.
        assert_eq!(
            gate.check(t0 + Duration::from_millis(10), 10 * MIB, || {
                probes.set(probes.get() + 1);
                Some(4 * GIB + 20 * MIB)
            }),
            (true, Transition::None)
        );
        assert_eq!(probes.get(), 1);

        // Next 10 MiB would push estimate below 4 GiB -> probes immediately and pauses.
        assert_eq!(
            gate.check(t0 + Duration::from_millis(20), 10 * MIB, || {
                probes.set(probes.get() + 1);
                Some(4 * GIB + 5 * MIB)
            }),
            (false, Transition::Paused { free_bytes: 4 * GIB + 5 * MIB })
        );
        assert_eq!(probes.get(), 2);
        assert!(gate.is_paused());
    }

    #[test]
    fn pauses_under_4gib_and_resumes_at_4_5gib_with_single_transitions() {
        let mut gate = VolumeReserve::new();
        let t0 = Instant::now();

        // Drop under 4 GiB -> single Paused transition.
        let low = 4 * GIB - 1;
        assert_eq!(
            gate.check(t0, 0, || Some(low)),
            (false, Transition::Paused { free_bytes: low })
        );
        assert!(gate.is_paused());

        // Calls within 500 ms stay paused without re-probing or repeating Paused.
        let probes = Cell::new(0u32);
        assert_eq!(
            gate.check(t0 + Duration::from_millis(100), 1 * MIB, || {
                probes.set(probes.get() + 1);
                Some(10 * GIB)
            }),
            (false, Transition::None)
        );
        assert_eq!(probes.get(), 0);

        // After 500 ms at 4.25 GiB (between 4.0 and 4.5 GiB): hysteresis keeps paused.
        let t1 = t0 + RECHECK_INTERVAL;
        assert_eq!(
            gate.check(t1, 0, || Some(4 * GIB + 256 * MIB)),
            (false, Transition::None)
        );
        assert!(gate.is_paused());

        // Just below 4.5 GiB: still paused.
        let t2 = t1 + RECHECK_INTERVAL;
        assert_eq!(
            gate.check(t2, 0, || Some(RESUME_BYTES - 1)),
            (false, Transition::None)
        );
        assert!(gate.is_paused());

        // At 4.5 GiB, but a huge single write (600 MiB) would dip below 4.0 GiB: stay paused.
        let t3 = t2 + RECHECK_INTERVAL;
        assert_eq!(
            gate.check(t3, 600 * MIB, || Some(RESUME_BYTES)),
            (false, Transition::None)
        );
        assert!(gate.is_paused());

        // At 4.5 GiB with a normal write: single Resumed transition.
        let t4 = t3 + RECHECK_INTERVAL;
        assert_eq!(
            gate.check(t4, 1 * MIB, || Some(RESUME_BYTES)),
            (true, Transition::Resumed { free_bytes: RESUME_BYTES })
        );
        assert!(!gate.is_paused());

        // Next write stays allowed with Transition::None (no duplicate Resumed log).
        assert_eq!(
            gate.check(t4 + Duration::from_millis(50), 1 * MIB, || Some(RESUME_BYTES)),
            (true, Transition::None)
        );
    }

    #[test]
    fn probe_failure_fails_open_when_active_and_holds_pause_when_paused() {
        let mut gate = VolumeReserve::new();
        let t0 = Instant::now();

        // Active + probe fails -> fail open, do not block caching.
        assert_eq!(gate.check(t0, 4 * MIB, || None), (true, Transition::None));
        assert!(!gate.is_paused());

        // Probe succeeds low -> pauses.
        let t1 = t0 + RECHECK_INTERVAL;
        assert_eq!(
            gate.check(t1, 0, || Some(2 * GIB)),
            (false, Transition::Paused { free_bytes: 2 * GIB })
        );
        assert!(gate.is_paused());

        // Paused + probe fails -> stays paused until space is confirmed.
        let t2 = t1 + RECHECK_INTERVAL;
        assert_eq!(gate.check(t2, 0, || None), (false, Transition::None));
        assert!(gate.is_paused());
    }

    #[test]
    fn volume_key_extracts_drive_letter_without_user_paths() {
        let (key, label) = volume_key_and_label(Path::new(r"E:\cache\shaders"));
        assert_eq!(key, PathBuf::from(r"E:\"));
        assert_eq!(label, r"E:\");

        let (lower_key, lower_label) = volume_key_and_label(Path::new(r"e:\cache\shaders"));
        assert_eq!(lower_key, PathBuf::from(r"E:\"));
        assert_eq!(lower_label, r"E:\");

        let (_, unc_label) = volume_key_and_label(Path::new(r"\\server\share\cache"));
        assert_eq!(unc_label, "<network>");
    }

    #[test]
    fn probe_runs_outside_lock_without_stalling_enqueue_or_concurrent_writers() {
        let entry = Arc::new(VolumeEntry::new(r"E:\".to_owned()));
        let t0 = Instant::now();

        // Prime the volume as active at t0.
        assert_eq!(
            entry.allow_write_with(|| t0, 1 * MIB, || Some(10 * GIB)),
            (true, Transition::None)
        );

        // Start a slow writer refresh at t0 + 1s that blocks inside the probe
        // until the enqueue caller and a second concurrent writer both finish.
        // Holding the mutex during the probe would deadlock this test.
        let (entered_tx, entered_rx) = sync_channel::<()>(1);
        let (release_tx, release_rx) = sync_channel::<()>(1);
        let t1 = t0 + Duration::from_secs(1);
        let writer_entry = Arc::clone(&entry);
        let writer = std::thread::spawn(move || {
            writer_entry.allow_write_with(|| t1, 4 * MIB, || {
                entered_tx.send(()).unwrap();
                release_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("enqueue and concurrent writer must finish while probe is blocked");
                Some(3 * GIB)
            })
        });

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("writer entered unlocked probe");

        // While the OS probe is stalled on the writer thread:
        // 1. Enqueue path must return cached `true` immediately with zero probe.
        let enqueue_probes = Cell::new(0u32);
        assert_eq!(
            entry.allow_enqueue_with(
                || t1 + Duration::from_secs(5),
                || {
                    enqueue_probes.set(enqueue_probes.get() + 1);
                    Some(10 * GIB)
                },
                |_| panic!("active enqueue must not schedule background refresh"),
            ),
            (true, Transition::None)
        );
        assert_eq!(enqueue_probes.get(), 0);

        // 2. A second concurrent writer must also return cached `true` without
        //    blocking or issuing a duplicate probe.
        let dup_probes = Cell::new(0u32);
        assert_eq!(
            entry.allow_write_with(|| t1 + Duration::from_millis(50), 2 * MIB, || {
                dup_probes.set(dup_probes.get() + 1);
                Some(10 * GIB)
            }),
            (true, Transition::None)
        );
        assert_eq!(dup_probes.get(), 0);

        // Release the blocked probe: transitions to Paused once.
        release_tx.send(()).unwrap();
        assert_eq!(
            writer.join().unwrap(),
            (false, Transition::Paused { free_bytes: 3 * GIB })
        );
        assert!(entry.paused.load(Ordering::Acquire));

        // While paused and blocked in a background refresh, enqueue still
        // returns `false` immediately without blocking or double-scheduling.
        let t2 = t1 + RECHECK_INTERVAL;
        let mut scheduled_guard: Option<RefreshGuard> = None;
        assert_eq!(
            entry.allow_enqueue_with(
                || t2,
                || panic!("already initialized"),
                |guard| {
                    scheduled_guard = Some(guard);
                },
            ),
            (false, Transition::None)
        );
        let guard = scheduled_guard.expect("paused enqueue schedules one background refresh after 500ms");

        // Second enqueue while background refresh is in flight does not schedule another.
        assert_eq!(
            entry.allow_enqueue_with(
                || t2 + Duration::from_secs(2),
                || panic!("already initialized"),
                |_| panic!("must not double-schedule while refresh is in flight"),
            ),
            (false, Transition::None)
        );

        // Background refresh completes with 4.5 GiB free -> Resumed once, enqueue allows again.
        assert_eq!(
            guard.finish(t2 + Duration::from_millis(20), 0, Some(RESUME_BYTES)),
            (true, Transition::Resumed { free_bytes: RESUME_BYTES })
        );
        assert!(!entry.paused.load(Ordering::Acquire));
        assert_eq!(
            entry.allow_enqueue_with(
                || t2 + Duration::from_secs(10),
                || panic!("no probe on active enqueue"),
                |_| panic!("no refresh on active enqueue"),
            ),
            (true, Transition::None)
        );
    }

    #[test]
    fn enqueue_probes_only_once_on_first_use_then_never_stalls_or_reprobes() {
        let entry = Arc::new(VolumeEntry::new(r"C:\".to_owned()));
        let t0 = Instant::now();
        let initial_probes = Cell::new(0u32);

        // Very first call for this volume runs one initial probe (outside lock).
        assert_eq!(
            entry.allow_enqueue_with(
                || t0,
                || {
                    initial_probes.set(initial_probes.get() + 1);
                    Some(10 * GIB)
                },
                |_| panic!("should not schedule background refresh on active initial probe"),
            ),
            (true, Transition::None)
        );
        assert_eq!(initial_probes.get(), 1);

        // Later enqueues well past RECHECK_INTERVAL never re-probe on the caller.
        for sec in 1..=10u64 {
            assert_eq!(
                entry.allow_enqueue_with(
                    || t0 + Duration::from_secs(sec),
                    || {
                        initial_probes.set(initial_probes.get() + 1);
                        Some(10 * GIB)
                    },
                    |_| panic!("active enqueue must not schedule background refresh"),
                ),
                (true, Transition::None)
            );
        }
        assert_eq!(initial_probes.get(), 1);

        // Dropping an unfulfilled RefreshGuard clears `refresh_in_flight` so
        // the next writer/refresh can proceed cleanly.
        let t_pause = t0 + Duration::from_secs(11);
        assert_eq!(
            entry.allow_write_with(|| t_pause, 0, || Some(2 * GIB)),
            (false, Transition::Paused { free_bytes: 2 * GIB })
        );
        let t_retry = t_pause + RECHECK_INTERVAL;
        let mut scheduled = 0u32;
        assert_eq!(
            entry.allow_enqueue_with(
                || t_retry,
                || panic!("already initialized"),
                |guard| {
                    scheduled += 1;
                    drop(guard); // simulates try_send failure
                },
            ),
            (false, Transition::None)
        );
        assert_eq!(scheduled, 1);

        // Because dropping the guard cleared `refresh_in_flight`, a subsequent
        // check after the drop can schedule again and resume once space returns.
        let mut resumed = None;
        assert_eq!(
            entry.allow_enqueue_with(
                || t_retry + Duration::from_millis(10),
                || panic!("already initialized"),
                |guard| {
                    scheduled += 1;
                    resumed = Some(guard.finish(
                        t_retry + Duration::from_millis(20),
                        0,
                        Some(RESUME_BYTES),
                    ));
                },
            ),
            (false, Transition::None)
        );
        assert_eq!(scheduled, 2);
        assert_eq!(
            resumed,
            Some((true, Transition::Resumed { free_bytes: RESUME_BYTES }))
        );
        assert!(!entry.paused.load(Ordering::Acquire));
    }

    #[test]
    fn test_dir_bypass_overrides_paused_volume_and_restores_on_drop() {
        let dir = Path::new(r"\\xiaohu-test-paused-volume\share\target-cache");
        let sub = dir.join("ab");
        let sibling = Path::new(r"\\xiaohu-test-paused-volume\share\other-cache");

        // Prime a synthetic non-existent UNC volume entry as paused (< 4 GiB)
        // without touching any real drive-letter volume state; stamp `last_checked`
        // ahead of now so `saturating_duration_since` stays 0 and never triggers a
        // real SMB probe even under heavy scheduling jitter.
        let entry = volume_entry(dir);
        let future = Instant::now() + Duration::from_secs(60);
        let (allowed, _) = entry.allow_write_with(|| future, 0, || Some(1 * GIB));
        assert!(!allowed);
        assert!(entry.paused.load(Ordering::Acquire));

        let reserve_active = enabled();
        if reserve_active {
            assert!(!allow_write(dir, 64));
            assert!(!allow_enqueue(dir));
        }
        assert!(!is_test_dir_bypassed(dir));

        {
            let outer = bypass_for_test_dir(dir);
            assert!(is_test_dir_bypassed(dir));
            assert!(is_test_dir_bypassed(&sub));
            assert!(!is_test_dir_bypassed(sibling));
            assert!(allow_write(dir, 64));
            assert!(allow_write(&sub, 64));
            assert!(allow_enqueue(dir));
            assert!(allow_enqueue(&sub));
            if reserve_active {
                assert!(!allow_write(sibling, 64));
                assert!(!allow_enqueue(sibling));
            }

            // Overlapping guard on the same directory must not remove the outer guard on drop.
            {
                let _inner = bypass_for_test_dir(dir);
                assert!(is_test_dir_bypassed(dir));
            }
            assert!(is_test_dir_bypassed(dir));
            assert!(allow_write(dir, 64));
            drop(outer);
        }

        assert!(!is_test_dir_bypassed(dir));
        if reserve_active {
            assert!(!allow_write(dir, 64));
            assert!(!allow_enqueue(dir));
        }
    }
}
