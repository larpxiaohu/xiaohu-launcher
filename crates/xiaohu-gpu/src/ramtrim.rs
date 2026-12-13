//! Incremental working-set trimmer for cold read-only shader-cache mappings
//! (`XIAOHU_RAM_TRIM` / `VICTORY_RAM_TRIM`, default off).
//!
//! After shader warmup and world entry, driver shader caches (`*.nvph`,
//! `DXCache`, `GLCache`, `D3DSCache`, etc.) can remain mapped as multi-gigabyte
//! clean read-only `MEM_MAPPED` views in the process working set. On 16 GB RAM
//! PCs, keeping those cold pages in the working set pushes Windows to page out
//! active private game and layer memory, causing paging stutters.
//!
//! When enabled, a `THREAD_PRIORITY_IDLE` background thread waits until world
//! entry settles and pipeline workers are completely idle, then incrementally
//! walks committed `MEM_MAPPED` `PAGE_READONLY` views backed by known cold
//! shader-cache or layer-cache files and releases their pages from the working
//! set via `VirtualUnlock` in bounded `4 MiB` / `<= 2 ms` bursts.
//!
//! Safety invariants:
//! - Default OFF: zero threads spawned and zero work performed when disabled.
//! - Strictly gated off whenever any pipeline worker or in-flight D3D12 PSO
//!   creation is active (`crate::pipeline::is_busy()`), with a quiet cooldown
//!   after compilation stops so driver cache lookups are never stalled.
//! - Never touches writable, executable, private, image, anonymous, or
//!   non-cache mappings, so nothing used per frame or locked by the layer is
//!   ever trimmed, and clean file-backed pages never cause pagefile writes.

use std::ffi::c_void;
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_READONLY, VirtualQuery, VirtualUnlock,
};

/// Maximum bytes passed to a single `VirtualUnlock` call (keeps the kernel
/// working-set lock hold to microseconds).
pub(crate) const CHUNK_BYTES: usize = 4 << 20;

/// Minimum size of a committed read-only mapped region worth inspecting on its
/// first encounter (skips small OS/NLS/font mappings).
const MIN_REGION_BYTES: usize = 256 << 10;

/// Maximum wall time spent inside one background wakeup burst.
const BURST_BUDGET: Duration = Duration::from_millis(2);

/// Maximum `CHUNK_BYTES` slices unlocked inside one background wakeup burst.
const MAX_CHUNKS_PER_BURST: usize = 4;

/// How many `VirtualQuery` steps between busy/time-budget checks during scan.
const QUERY_CHECK_STRIDE: usize = 64;

/// Pause between incremental bursts within a single pass.
const BURST_PAUSE: Duration = Duration::from_millis(50);

/// Settle delay after world entry before starting the first trim pass.
const WORLD_SETTLE: Duration = Duration::from_secs(5);

/// Continuous pipeline-idle duration required before starting or resuming work.
const COMPILE_QUIET: Duration = Duration::from_secs(3);

/// Minimum pause between completed address-space passes.
const PASS_INTERVAL: Duration = Duration::from_secs(30);

/// Polling interval while waiting for world entry or pipeline quiet.
const POLL_WAIT: Duration = Duration::from_millis(500);

/// Available physical RAM threshold below which periodic follow-up passes run
/// even if no new pipelines compiled since the previous pass.
const LOW_RAM_RETRIM_BYTES: u64 = 6 << 30;

static ENABLED: OnceLock<bool> = OnceLock::new();

/// Resolves `XIAOHU_RAM_TRIM` (alias `VICTORY_RAM_TRIM`, default off) once at
/// startup and logs its state once.
pub fn init_ram_trim() -> bool {
    crate::perf_flags::env_bool_default_off_with_alias(
        &ENABLED,
        "XIAOHU_RAM_TRIM",
        "VICTORY_RAM_TRIM",
        "cold shader-cache working-set trimmer",
    )
}

/// Whether `XIAOHU_RAM_TRIM` is enabled.
#[inline]
pub(crate) fn enabled() -> bool {
    ENABLED.get().copied().unwrap_or_else(init_ram_trim)
}

/// Pure switch parser mirroring [`init_ram_trim`]: primary `XIAOHU_RAM_TRIM`
/// overrides `VICTORY_RAM_TRIM` whenever set (even if off or malformed).
#[cfg(test)]
fn parse_ram_trim(primary: Option<&std::ffi::OsStr>, alias: Option<&std::ffi::OsStr>) -> bool {
    xiaohu_core::switch::explicit_on(primary.or(alias))
}

/// Starts the low-priority cold shader-cache working-set trimmer thread once
/// when `XIAOHU_RAM_TRIM` is enabled. No-op when disabled.
pub(crate) fn start() {
    if !enabled() {
        return;
    }
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("xiaohu-ramtrim".into())
            .spawn(worker_main);
    });
}

/// Normalizes a user-configured cache directory path into a lowercase NT-path
/// suffix fragment (`\sub\dir\`) that can match against `K32GetMappedFileNameW`
/// device paths without needing drive-letter resolution.
fn normalize_dir_fragment(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    if let Some(inner) = s.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        s = inner.trim();
    }
    if s.is_empty() {
        return None;
    }
    let normalized = s.replace('/', "\\");
    let mut rest = normalized.as_str();
    if let Some(stripped) = rest.strip_prefix("\\\\?\\") {
        rest = stripped;
    }
    let bytes = rest.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        rest = &rest[2..];
    }
    rest = rest.trim_end_matches('\\');
    if !rest.starts_with('\\') || rest.len() < 4 {
        return None;
    }
    let mut out = rest.to_ascii_lowercase();
    out.push('\\');
    Some(out)
}

/// Collects optional user-configured shader/pipeline cache directory fragments
/// once at worker startup.
fn collect_extra_cache_dirs() -> Vec<String> {
    const VARS: &[&str] = &[
        "XIAOHU_NV_DXCACHE_DIR",
        "VICTORY_NV_DXCACHE_DIR",
        "NV_CACHE_DIR",
        "__GL_SHADER_DISK_CACHE_PATH",
        "XIAOHU_PIPELINE_CACHE_DIR",
        "VICTORY_PIPELINE_CACHE_DIR",
    ];
    let mut dirs = Vec::new();
    for &var in VARS {
        if let Some(val) = std::env::var_os(var)
            && let Some(text) = val.to_str()
            && let Some(frag) = normalize_dir_fragment(text)
            && !dirs.contains(&frag)
        {
            dirs.push(frag);
        }
    }
    dirs
}

/// Returns `true` iff `nt_path` (from `K32GetMappedFileNameW`) names a known
/// cold shader-cache or layer-cache file safe to release from the working set.
///
/// Empty paths (anonymous `MEM_MAPPED` sections) always return `false`.
pub(crate) fn is_cold_cache_path(nt_path: &str, extra_dirs: &[String]) -> bool {
    if nt_path.is_empty() {
        return false;
    }
    let lower = nt_path.to_ascii_lowercase();

    // NVIDIA persistent shader cache blobs regardless of folder name.
    if lower.ends_with(".nvph") {
        return true;
    }

    // Standard GPU driver shader cache folders.
    const KNOWN_DIRS: &[&str] = &[
        "\\dxcache\\",
        "\\dxccache\\",
        "\\glcache\\",
        "\\d3dscache\\",
        "\\nv_cache\\",
        "\\nvcache\\",
        "\\intel\\shadercache\\",
    ];
    if KNOWN_DIRS.iter().any(|needle| lower.contains(needle)) {
        return true;
    }

    // Layer cold mapped cache catalogs (if mapped read-only).
    if let Some(file_name) = lower.rsplit('\\').next()
        && matches!(
            file_name,
            "created-pipelines.bin" | "created-shaders.bin" | "warm-map.bin"
        )
    {
        return true;
    }

    // Explicit user-configured cache directories.
    extra_dirs.iter().any(|dir| lower.contains(dir.as_str()))
}

/// Returns `true` iff a `VirtualQuery` region is strictly a committed,
/// clean read-only file/section mapping eligible for cold-page trimming.
#[inline]
pub(crate) fn is_eligible_region(
    state: u32,
    mem_type: u32,
    protect: u32,
    region_size: usize,
    known_alloc_eligible: bool,
) -> bool {
    state == MEM_COMMIT
        && mem_type == MEM_MAPPED
        && protect == PAGE_READONLY
        && (region_size >= MIN_REGION_BYTES || (known_alloc_eligible && region_size > 0))
}

/// Decides whether a trim pass should start now.
///
/// Pass 0 (first pass after world entry) always runs so initial warmup cache
/// pages are released. Subsequent passes run when new pipelines have been
/// compiled/loaded or when available host physical RAM is below 6 GiB.
#[inline]
pub(crate) fn should_run_pass(
    pass_index: u64,
    current_pipeline_activity: u64,
    last_pipeline_activity: u64,
    avail_phys_bytes: Option<u64>,
) -> bool {
    if pass_index == 0 {
        return true;
    }
    current_pipeline_activity != last_pipeline_activity
        || avail_phys_bytes.is_some_and(|avail| avail < LOW_RAM_RETRIM_BYTES)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegionInfo {
    alloc_base: usize,
    base: usize,
    size: usize,
    state: u32,
    mem_type: u32,
    protect: u32,
}

trait VmBackend {
    fn query(&self, addr: usize) -> Option<RegionInfo>;
    fn mapped_file_name(&self, addr: usize) -> Option<String>;
    fn unlock(&self, addr: usize, len: usize);
}

struct WindowsVm;

impl VmBackend for WindowsVm {
    fn query(&self, addr: usize) -> Option<RegionInfo> {
        // SAFETY: plain output struct zero-initialized for `VirtualQuery`.
        let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `VirtualQuery` validates `addr` in kernel mode without dereferencing it.
        let queried = unsafe {
            VirtualQuery(
                addr as *const c_void,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if queried == 0 || mbi.RegionSize == 0 {
            return None;
        }
        Some(RegionInfo {
            alloc_base: mbi.AllocationBase as usize,
            base: mbi.BaseAddress as usize,
            size: mbi.RegionSize,
            state: mbi.State,
            mem_type: mbi.Type,
            protect: mbi.Protect,
        })
    }

    fn mapped_file_name(&self, addr: usize) -> Option<String> {
        use windows_sys::Win32::System::ProcessStatus::K32GetMappedFileNameW;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        let mut buf = [0u16; 1024];
        // SAFETY: valid process handle, address validated in kernel mode, valid output buffer.
        let len = unsafe {
            K32GetMappedFileNameW(
                GetCurrentProcess(),
                addr as *const c_void,
                buf.as_mut_ptr(),
                buf.len() as u32,
            )
        } as usize;
        if len == 0 || len > buf.len() {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len]))
    }

    fn unlock(&self, addr: usize, len: usize) {
        if len == 0 {
            return;
        }
        // SAFETY: `VirtualUnlock` validates the range in kernel mode and never
        // discards data; on unlocked clean file-backed pages it returns FALSE
        // with ERROR_NOT_LOCKED while moving those pages out of the working set.
        let _ = unsafe { VirtualUnlock(addr as *const c_void, len) };
    }
}

#[derive(Clone, Copy, Debug)]
struct BurstBudget {
    chunk_bytes: usize,
    max_chunks: usize,
    max_duration: Duration,
    query_check_stride: usize,
}

impl Default for BurstBudget {
    fn default() -> Self {
        Self {
            chunk_bytes: CHUNK_BYTES,
            max_chunks: MAX_CHUNKS_PER_BURST,
            max_duration: BURST_BUDGET,
            query_check_stride: QUERY_CHECK_STRIDE,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PassSummary {
    views: u64,
    trimmed_bytes: u64,
    work_time: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BurstOutcome {
    PausedBusy,
    Yielded,
    PassComplete(PassSummary),
}

struct Scanner {
    cursor: usize,
    end_limit: Option<usize>,
    last_alloc: Option<(usize, bool)>,
    pass_views: u64,
    pass_trimmed_bytes: u64,
    pass_work_time: Duration,
}

impl Scanner {
    fn new() -> Self {
        Self {
            cursor: 0,
            end_limit: None,
            last_alloc: None,
            pass_views: 0,
            pass_trimmed_bytes: 0,
            pass_work_time: Duration::ZERO,
        }
    }

    #[cfg(test)]
    fn new_bounded(start: usize, end: usize) -> Self {
        Self {
            cursor: start,
            end_limit: Some(end),
            last_alloc: None,
            pass_views: 0,
            pass_trimmed_bytes: 0,
            pass_work_time: Duration::ZERO,
        }
    }

    fn finish_pass(&mut self, burst_elapsed: Duration) -> BurstOutcome {
        self.pass_work_time += burst_elapsed;
        let summary = PassSummary {
            views: self.pass_views,
            trimmed_bytes: self.pass_trimmed_bytes,
            work_time: self.pass_work_time,
        };
        self.cursor = 0;
        self.last_alloc = None;
        self.pass_views = 0;
        self.pass_trimmed_bytes = 0;
        self.pass_work_time = Duration::ZERO;
        BurstOutcome::PassComplete(summary)
    }

    fn step_burst(
        &mut self,
        backend: &impl VmBackend,
        extra_dirs: &[String],
        budget: BurstBudget,
        mut is_busy: impl FnMut() -> bool,
    ) -> BurstOutcome {
        let burst_start = Instant::now();
        let mut chunks_done = 0usize;
        let mut queries_since_check = 0usize;

        if is_busy() {
            return BurstOutcome::PausedBusy;
        }

        loop {
            if let Some(limit) = self.end_limit
                && self.cursor >= limit
            {
                return self.finish_pass(burst_start.elapsed());
            }

            if queries_since_check >= budget.query_check_stride {
                queries_since_check = 0;
                if is_busy() {
                    self.pass_work_time += burst_start.elapsed();
                    return BurstOutcome::PausedBusy;
                }
                if burst_start.elapsed() >= budget.max_duration {
                    self.pass_work_time += burst_start.elapsed();
                    return BurstOutcome::Yielded;
                }
            }

            let Some(region) = backend.query(self.cursor) else {
                return self.finish_pass(burst_start.elapsed());
            };
            queries_since_check += 1;

            let Some(mut region_end) = region.base.checked_add(region.size) else {
                return self.finish_pass(burst_start.elapsed());
            };
            if let Some(limit) = self.end_limit {
                region_end = region_end.min(limit);
            }
            if region_end <= self.cursor {
                return self.finish_pass(burst_start.elapsed());
            }

            let known_alloc_eligible = self
                .last_alloc
                .is_some_and(|(alloc, eligible)| alloc == region.alloc_base && eligible);

            if is_eligible_region(
                region.state,
                region.mem_type,
                region.protect,
                region.size,
                known_alloc_eligible,
            ) {
                let eligible = match self.last_alloc {
                    Some((alloc, cached)) if alloc == region.alloc_base => cached,
                    _ => {
                        let matched = backend
                            .mapped_file_name(region.base)
                            .is_some_and(|name| is_cold_cache_path(&name, extra_dirs));
                        self.last_alloc = Some((region.alloc_base, matched));
                        if matched {
                            self.pass_views += 1;
                        }
                        matched
                    }
                };

                if eligible {
                    let mut chunk_start = self.cursor.max(region.base);
                    while chunk_start < region_end {
                        if is_busy() {
                            self.cursor = chunk_start;
                            self.pass_work_time += burst_start.elapsed();
                            return BurstOutcome::PausedBusy;
                        }
                        if chunks_done >= budget.max_chunks
                            || (chunks_done > 0 && burst_start.elapsed() >= budget.max_duration)
                        {
                            self.cursor = chunk_start;
                            self.pass_work_time += burst_start.elapsed();
                            return BurstOutcome::Yielded;
                        }

                        let len = (region_end - chunk_start).min(budget.chunk_bytes);
                        backend.unlock(chunk_start, len);
                        chunk_start += len;
                        chunks_done += 1;
                        self.pass_trimmed_bytes += len as u64;
                    }
                    self.cursor = region_end;
                    if chunks_done >= budget.max_chunks
                        || burst_start.elapsed() >= budget.max_duration
                    {
                        self.pass_work_time += burst_start.elapsed();
                        return BurstOutcome::Yielded;
                    }
                    continue;
                }
            }

            self.cursor = region_end;
        }
    }
}

fn working_set_bytes() -> Option<u64> {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    // SAFETY: plain output struct zero-initialized with `cb` set.
    let mut pmc: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: current process pseudo-handle and valid output pointer.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) } != 0;
    ok.then_some(pmc.WorkingSetSize as u64)
}

fn wait_for_pipeline_quiet() {
    let mut quiet_since: Option<Instant> = None;
    loop {
        if crate::pipeline::is_busy() {
            quiet_since = None;
        } else {
            let since = *quiet_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= COMPILE_QUIET {
                return;
            }
        }
        std::thread::sleep(POLL_WAIT);
    }
}

fn worker_main() {
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_IDLE,
        };
        // SAFETY: lowering our own background maintenance thread to IDLE priority.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE);
        }
    }

    let extra_dirs = collect_extra_cache_dirs();

    // Wait until the title has entered the world before touching any cache pages.
    while !crate::pipeline::world_entered(crate::queue::presented()) {
        std::thread::sleep(POLL_WAIT);
    }
    std::thread::sleep(WORLD_SETTLE);

    let backend = WindowsVm;
    let budget = BurstBudget::default();
    let mut scanner = Scanner::new();
    let mut pass_index = 0u64;
    let mut last_activity = 0u64;

    loop {
        wait_for_pipeline_quiet();

        let activity_now = crate::pipeline::activity_count();
        let avail_ram = crate::host::available_physical_ram();
        if !should_run_pass(pass_index, activity_now, last_activity, avail_ram) {
            std::thread::sleep(PASS_INTERVAL);
            continue;
        }

        let ws_before = working_set_bytes().unwrap_or(0);
        let summary = loop {
            match scanner.step_burst(&backend, &extra_dirs, budget, crate::pipeline::is_busy) {
                BurstOutcome::Yielded => std::thread::sleep(BURST_PAUSE),
                BurstOutcome::PausedBusy => wait_for_pipeline_quiet(),
                BurstOutcome::PassComplete(summary) => break summary,
            }
        };
        let ws_after = working_set_bytes().unwrap_or(0);

        pass_index += 1;
        last_activity = activity_now.max(crate::pipeline::activity_count());

        if summary.trimmed_bytes > 0 {
            tracing::info!(
                pass = pass_index,
                views = summary.views,
                trimmed_mib = summary.trimmed_bytes / (1024 * 1024),
                ws_before_mib = ws_before / (1024 * 1024),
                ws_after_mib = ws_after / (1024 * 1024),
                work_ms = summary.work_time.as_millis() as u64,
                "ramtrim: released cold shader-cache pages from working set"
            );
        } else if pass_index == 1 {
            tracing::info!(
                pass = pass_index,
                views = 0,
                trimmed_mib = 0,
                "ramtrim: post-world-entry scan found no cold shader-cache views to trim"
            );
        }

        std::thread::sleep(PASS_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::ffi::OsStr;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_IMAGE, MEM_PRIVATE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_GUARD,
        PAGE_NOACCESS, PAGE_READWRITE, PAGE_WRITECOMBINE, PAGE_WRITECOPY,
    };

    #[test]
    fn switch_defaults_off_and_honours_primary_over_alias() {
        assert!(!parse_ram_trim(None, None));
        assert!(parse_ram_trim(Some(OsStr::new("1")), None));
        assert!(parse_ram_trim(Some(OsStr::new(" on ")), None));
        assert!(parse_ram_trim(Some(OsStr::new("TRUE")), None));
        assert!(parse_ram_trim(Some(OsStr::new("yes")), None));
        assert!(!parse_ram_trim(Some(OsStr::new("0")), None));
        assert!(!parse_ram_trim(Some(OsStr::new("off")), None));
        assert!(!parse_ram_trim(Some(OsStr::new("invalid")), None));

        // Alias works when primary is unset.
        assert!(parse_ram_trim(None, Some(OsStr::new("1"))));
        assert!(!parse_ram_trim(None, Some(OsStr::new("0"))));

        // Explicit primary overrides alias (including turning it off or malformed).
        assert!(!parse_ram_trim(Some(OsStr::new("0")), Some(OsStr::new("1"))));
        assert!(!parse_ram_trim(
            Some(OsStr::new("typo")),
            Some(OsStr::new("1"))
        ));
        assert!(parse_ram_trim(Some(OsStr::new("1")), Some(OsStr::new("0"))));
    }

    #[test]
    fn cold_cache_path_matching_accepts_shader_caches_and_rejects_everything_else() {
        let extra = vec![
            normalize_dir_fragment(r#" "E:\vt\custom-nvcache\" "#).unwrap(),
            normalize_dir_fragment(r"\\?\D:/cache/my_pipelines").unwrap(),
        ];
        assert_eq!(extra[0], r"\vt\custom-nvcache\");
        assert_eq!(extra[1], r"\cache\my_pipelines\");

        // Root and tiny paths must be rejected so a bad env var never matches a whole drive.
        assert_eq!(normalize_dir_fragment(r"C:\"), None);
        assert_eq!(normalize_dir_fragment(r"\"), None);
        assert_eq!(normalize_dir_fragment(r"C:\a"), None);
        assert_eq!(normalize_dir_fragment(""), None);

        // Positive cases: NVIDIA, Microsoft, AMD, Intel, layer catalogs, custom cache dirs.
        for path in [
            r"\Device\HarddiskVolume3\Users\Player\AppData\Local\NVIDIA\DXCache\1a2b3c4d.nvph",
            r"\Device\HarddiskVolume3\Users\Player\AppData\Local\NVIDIA\DXCache\abc.bin",
            r"\Device\HarddiskVolume3\Users\Player\AppData\Local\NVIDIA\GLCache\deadbeef.toc",
            r"\Device\HarddiskVolume3\Users\Player\AppData\Local\D3DSCache\1234\cache.bin",
            r"\Device\HarddiskVolume3\ProgramData\NVIDIA Corporation\NV_Cache\blob.bin",
            r"\Device\HarddiskVolume3\Users\Player\AppData\Local\AMD\DxCache\shader.bin",
            r"\Device\HarddiskVolume3\Users\Player\AppData\Local\Intel\ShaderCache\a.bin",
            r"\Device\HarddiskVolume5\AnyFolder\driver_cache.NVPH",
            r"\Device\HarddiskVolume5\vt\cache\pipelines\created-pipelines.bin",
            r"\Device\HarddiskVolume5\vt\cache\pipelines\created-shaders.bin",
            r"\Device\HarddiskVolume5\vt\cache\pipelines\warm-map.bin",
            r"\Device\HarddiskVolume5\vt\custom-nvcache\index.toc",
            r"\Device\HarddiskVolume4\cache\my_pipelines\pack0.bin",
        ] {
            assert!(
                is_cold_cache_path(path, &extra),
                "expected cold cache match for {path}"
            );
        }

        // Negative cases: anonymous, OS files, fonts, DLLs, game files, partial dir lookalikes.
        for path in [
            "",
            r"\Device\HarddiskVolume3\Windows\System32\locale.nls",
            r"\Device\HarddiskVolume3\Windows\Fonts\segoeui.ttf",
            r"\Device\HarddiskVolume3\Windows\System32\nvwgf2umx.dll",
            r"\Device\HarddiskVolume5\Game\game_scarlett_master.exe",
            r"\Device\HarddiskVolume5\Game\x64a.rpf",
            r"\Device\HarddiskVolume5\vt\custom-nvcache2\data.bin",
            r"\Device\HarddiskVolume5\mydxcache\data.bin",
            r"\Device\HarddiskVolume5\dxcache_backup\data.bin",
            r"\Device\HarddiskVolume5\cache\file.nvph.bak",
            r"\Device\HarddiskVolume5\saves\victory-settings.txt",
        ] {
            assert!(
                !is_cold_cache_path(path, &extra),
                "expected rejection for {path}"
            );
        }
    }

    #[test]
    fn region_eligibility_requires_committed_mapped_clean_readonly() {
        assert!(is_eligible_region(
            MEM_COMMIT,
            MEM_MAPPED,
            PAGE_READONLY,
            1 << 20,
            false
        ));
        // Tail below MIN_REGION_BYTES allowed only for an already-approved AllocationBase.
        assert!(!is_eligible_region(
            MEM_COMMIT,
            MEM_MAPPED,
            PAGE_READONLY,
            64 << 10,
            false
        ));
        assert!(is_eligible_region(
            MEM_COMMIT,
            MEM_MAPPED,
            PAGE_READONLY,
            64 << 10,
            true
        ));

        // Reject writable, private, image, reserve, free, executable, guard, write-combined.
        for (state, mem_type, protect) in [
            (MEM_RESERVE, MEM_MAPPED, PAGE_READONLY),
            (MEM_FREE, MEM_MAPPED, PAGE_READONLY),
            (MEM_COMMIT, MEM_PRIVATE, PAGE_READONLY),
            (MEM_COMMIT, MEM_IMAGE, PAGE_READONLY),
            (MEM_COMMIT, MEM_MAPPED, PAGE_READWRITE),
            (MEM_COMMIT, MEM_MAPPED, PAGE_WRITECOPY),
            (MEM_COMMIT, MEM_MAPPED, PAGE_EXECUTE_READ),
            (MEM_COMMIT, MEM_MAPPED, PAGE_NOACCESS),
            (MEM_COMMIT, MEM_MAPPED, PAGE_READONLY | PAGE_GUARD),
            (MEM_COMMIT, MEM_MAPPED, PAGE_READONLY | PAGE_WRITECOMBINE),
        ] {
            assert!(
                !is_eligible_region(state, mem_type, protect, 4 << 20, false),
                "must reject state={state:#x} type={mem_type:#x} protect={protect:#x}"
            );
        }
    }

    #[test]
    fn pass_trigger_runs_first_pass_and_gates_followups_on_activity_or_low_ram() {
        // First pass always runs, even with plentiful RAM and zero activity.
        assert!(should_run_pass(0, 0, 0, Some(32 << 30)));
        // Follow-up pass skipped when nothing compiled and plenty of RAM is free.
        assert!(!should_run_pass(1, 100, 100, Some(12 << 30)));
        // Follow-up pass runs if new pipelines were compiled/loaded.
        assert!(should_run_pass(1, 101, 100, Some(12 << 30)));
        // Follow-up pass runs if available physical RAM is tight (< 6 GiB).
        assert!(should_run_pass(1, 100, 100, Some(4 << 30)));
        // Unknown RAM with no new pipeline activity does not spin.
        assert!(!should_run_pass(1, 100, 100, None));
    }

    struct FakeVm {
        regions: Vec<(RegionInfo, Option<String>)>,
        unlocks: RefCell<Vec<(usize, usize)>>,
        name_queries: AtomicUsize,
    }

    impl FakeVm {
        fn new(regions: Vec<(RegionInfo, Option<String>)>) -> Self {
            Self {
                regions,
                unlocks: RefCell::new(Vec::new()),
                name_queries: AtomicUsize::new(0),
            }
        }
    }

    impl VmBackend for FakeVm {
        fn query(&self, addr: usize) -> Option<RegionInfo> {
            for (r, _) in &self.regions {
                let end = r.base + r.size;
                if addr < end {
                    if addr >= r.base {
                        return Some(RegionInfo {
                            alloc_base: r.alloc_base,
                            base: addr,
                            size: end - addr,
                            state: r.state,
                            mem_type: r.mem_type,
                            protect: r.protect,
                        });
                    }
                    // Free gap before this region.
                    return Some(RegionInfo {
                        alloc_base: 0,
                        base: addr,
                        size: r.base - addr,
                        state: MEM_FREE,
                        mem_type: 0,
                        protect: 0,
                    });
                }
            }
            None
        }

        fn mapped_file_name(&self, addr: usize) -> Option<String> {
            self.name_queries.fetch_add(1, Ordering::Relaxed);
            self.regions
                .iter()
                .find(|(r, _)| addr >= r.base && addr < r.base + r.size)
                .and_then(|(_, name)| name.clone())
        }

        fn unlock(&self, addr: usize, len: usize) {
            self.unlocks.borrow_mut().push((addr, len));
        }
    }

    #[test]
    fn scanner_slices_in_4mib_chunks_respects_busy_gate_and_resumes_exact_cursor() {
        let base_cache = 0x1000_0000usize;
        let base_rw = 0x2000_0000usize;
        let base_other = 0x3000_0000usize;
        let fake = FakeVm::new(vec![
            (
                RegionInfo {
                    alloc_base: base_cache,
                    base: base_cache,
                    size: 10 << 20, // 10 MiB = 4 + 4 + 2 MiB
                    state: MEM_COMMIT,
                    mem_type: MEM_MAPPED,
                    protect: PAGE_READONLY,
                },
                Some(r"\Device\HarddiskVolume3\NVIDIA\DXCache\big.nvph".into()),
            ),
            (
                RegionInfo {
                    alloc_base: base_rw,
                    base: base_rw,
                    size: 8 << 20, // hot writable mapping: must NEVER be unlocked
                    state: MEM_COMMIT,
                    mem_type: MEM_MAPPED,
                    protect: PAGE_READWRITE,
                },
                Some(r"\Device\HarddiskVolume3\NVIDIA\DXCache\writable.nvph".into()),
            ),
            (
                RegionInfo {
                    alloc_base: base_other,
                    base: base_other,
                    size: 8 << 20, // read-only non-cache file: must NEVER be unlocked
                    state: MEM_COMMIT,
                    mem_type: MEM_MAPPED,
                    protect: PAGE_READONLY,
                },
                Some(r"\Device\HarddiskVolume3\Game\x64a.rpf".into()),
            ),
        ]);

        let budget = BurstBudget {
            chunk_bytes: 4 << 20,
            max_chunks: 2,
            max_duration: Duration::from_secs(5),
            query_check_stride: 64,
        };
        let mut scanner = Scanner::new();

        // When busy is true, zero unlocks happen and cursor stays at 0.
        assert_eq!(
            scanner.step_burst(&fake, &[], budget, || true),
            BurstOutcome::PausedBusy
        );
        assert!(fake.unlocks.borrow().is_empty());

        // Burst 1: unlocks first 2 chunks (4 MiB + 4 MiB) and yields at +8 MiB.
        assert_eq!(
            scanner.step_burst(&fake, &[], budget, || false),
            BurstOutcome::Yielded
        );
        assert_eq!(
            *fake.unlocks.borrow(),
            vec![(base_cache, 4 << 20), (base_cache + (4 << 20), 4 << 20)]
        );
        assert_eq!(scanner.cursor, base_cache + (8 << 20));

        // Mid-pass busy signal pauses without unlocking the remaining 2 MiB.
        let busy = AtomicBool::new(true);
        assert_eq!(
            scanner.step_burst(&fake, &[], budget, || busy.load(Ordering::Relaxed)),
            BurstOutcome::PausedBusy
        );
        assert_eq!(fake.unlocks.borrow().len(), 2);

        // Once quiet again, Burst 2 finishes the final 2 MiB tail, skips writable + game RPF,
        // and completes the pass. `mapped_file_name` was queried only once for `base_cache`.
        busy.store(false, Ordering::Relaxed);
        match scanner.step_burst(&fake, &[], budget, || false) {
            BurstOutcome::PassComplete(summary) => {
                assert_eq!(summary.views, 1);
                assert_eq!(summary.trimmed_bytes, 10 << 20);
            }
            other => panic!("expected PassComplete, got {other:?}"),
        }
        assert_eq!(
            *fake.unlocks.borrow(),
            vec![
                (base_cache, 4 << 20),
                (base_cache + (4 << 20), 4 << 20),
                (base_cache + (8 << 20), 2 << 20),
            ]
        );
        // Once for `base_cache`, once for `base_other`; zero for `base_rw` (filtered before name query).
        assert_eq!(fake.name_queries.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn windows_virtual_unlock_trims_readonly_nvph_and_preserves_writable_mapping() {
        use std::io::Write;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile,
        };
        use windows_sys::Win32::System::ProcessStatus::K32QueryWorkingSetEx;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        const MAP_BYTES: usize = 2 << 20; // 2 MiB
        const PAGE: usize = 4096;

        let dir = std::env::temp_dir().join(format!(
            "xiaohu-ramtrim-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());

        let ro_path = dir.join("sample_cache.nvph");
        let rw_path = dir.join("hot_writable.nvph");
        let block = vec![0x5Au8; 64 * 1024];
        for p in [&ro_path, &rw_path] {
            let mut f = std::fs::File::create(p).expect("create backing file");
            for _ in 0..(MAP_BYTES / block.len()) {
                f.write_all(&block).expect("write backing file");
            }
            f.sync_all().expect("sync backing file");
        }

        let ro_file = std::fs::File::open(&ro_path).expect("open ro file");
        let rw_file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&rw_path)
            .expect("open rw file");

        // SAFETY: valid file handles and non-zero mapping sizes.
        let ro_map = unsafe {
            CreateFileMappingW(
                ro_file.as_raw_handle() as HANDLE,
                std::ptr::null(),
                PAGE_READONLY,
                0,
                MAP_BYTES as u32,
                std::ptr::null(),
            )
        };
        assert!(!ro_map.is_null(), "CreateFileMappingW (RO) failed");
        let ro_view = unsafe { MapViewOfFile(ro_map, FILE_MAP_READ, 0, 0, MAP_BYTES) };
        assert!(!ro_view.Value.is_null(), "MapViewOfFile (RO) failed");

        let rw_map = unsafe {
            CreateFileMappingW(
                rw_file.as_raw_handle() as HANDLE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                MAP_BYTES as u32,
                std::ptr::null(),
            )
        };
        assert!(!rw_map.is_null(), "CreateFileMappingW (RW) failed");
        let rw_view = unsafe { MapViewOfFile(rw_map, FILE_MAP_WRITE, 0, 0, MAP_BYTES) };
        assert!(!rw_view.Value.is_null(), "MapViewOfFile (RW) failed");

        let ro_base = ro_view.Value as usize;
        let rw_base = rw_view.Value as usize;

        // Fault every page of both mappings into the process working set.
        let mut checksum = 0u8;
        for off in (0..MAP_BYTES).step_by(PAGE) {
            // SAFETY: offsets are strictly within the mapped 2 MiB views.
            unsafe {
                checksum ^= std::ptr::read_volatile((ro_base + off) as *const u8);
                let ptr = (rw_base + off) as *mut u8;
                let v = std::ptr::read_volatile(ptr);
                std::ptr::write_volatile(ptr, v ^ 0x01);
            }
        }
        std::hint::black_box(checksum);

        let count_resident = |base: usize| -> usize {
            let pages = MAP_BYTES / PAGE;
            let mut entries: Vec<[usize; 2]> = (0..pages).map(|i| [base + i * PAGE, 0]).collect();
            let ok = unsafe {
                K32QueryWorkingSetEx(
                    GetCurrentProcess(),
                    entries.as_mut_ptr().cast(),
                    (entries.len() * std::mem::size_of::<[usize; 2]>()) as u32,
                )
            };
            assert_ne!(ok, 0, "K32QueryWorkingSetEx failed");
            entries.iter().filter(|e| e[1] & 1 != 0).count()
        };

        let ro_before = count_resident(ro_base);
        let rw_before = count_resident(rw_base);
        assert!(
            ro_before > 0,
            "read-only mapping pages must be resident after touching them"
        );
        assert!(
            rw_before > 0,
            "read-write mapping pages must be resident after touching them"
        );

        let backend = WindowsVm;
        let budget = BurstBudget {
            chunk_bytes: CHUNK_BYTES,
            max_chunks: 8,
            max_duration: Duration::from_secs(5),
            query_check_stride: 64,
        };

        // Scan the read-only `.nvph` range: must match and trim all 2 MiB.
        let mut ro_scanner = Scanner::new_bounded(ro_base, ro_base + MAP_BYTES);
        match ro_scanner.step_burst(&backend, &[], budget, || false) {
            BurstOutcome::PassComplete(summary) => {
                assert_eq!(summary.views, 1);
                assert_eq!(summary.trimmed_bytes, MAP_BYTES as u64);
            }
            other => panic!("expected PassComplete on RO mapping, got {other:?}"),
        }

        // Scan the read-write `.nvph` range: must trim 0 bytes even though its filename ends in `.nvph`.
        let mut rw_scanner = Scanner::new_bounded(rw_base, rw_base + MAP_BYTES);
        match rw_scanner.step_burst(&backend, &[], budget, || false) {
            BurstOutcome::PassComplete(summary) => {
                assert_eq!(summary.views, 0);
                assert_eq!(summary.trimmed_bytes, 0);
            }
            other => panic!("expected PassComplete on RW mapping, got {other:?}"),
        }

        let ro_after = count_resident(ro_base);
        let rw_after = count_resident(rw_base);
        assert_eq!(
            ro_after, 0,
            "VirtualUnlock should remove touched clean read-only mapped pages from working set (before={ro_before}, after={ro_after})"
        );
        assert_eq!(
            rw_after, rw_before,
            "writable mapped pages must remain untouched in working set"
        );

        // SAFETY: unmap views and close mapping handles before temp files are deleted.
        unsafe {
            let _ = UnmapViewOfFile(ro_view);
            let _ = UnmapViewOfFile(rw_view);
            let _ = CloseHandle(ro_map);
            let _ = CloseHandle(rw_map);
        }
    }
}
