//! The console's DirectStorage (`XCRDAPI.dll`): a factory that opens files
//! and creates request queues and status arrays the title polls. Its
//! interfaces have grown since 2020 (new interface ids, new slots); the
//! slots here are the ones the title calls, read from its call
//! sites. Slots nobody has needed yet log their offset.
//!
//! Submitted requests of every queue run on one pool of workers, as the
//! console's hardware runs them: in parallel, started in queue order,
//! queues served by weighted round robin over their priorities (about 10x
//! per level, counted in bytes), with at most the staging buffer's worth of
//! compressed source in flight. Each request reads its source (a file or
//! memory), inflates zlib data and/or unpacks BCPack data, and writes the
//! destination, an address (a request whose destination is physical pages
//! fails, [`execute`]). Completion is what stays
//! in order: a status entry is written once every request enqueued before
//! it on its queue has finished, with the first failure (in queue order)
//! since the previous status entry, or success.
//!
//! A BCPack request from a file is served from the decoded-result store
//! when it holds the same request's bytes, and its decoded bytes are kept
//! there when not ([`store`]); every other request is decoded.
//! Diagnostics builds count the requests and their time ([`stats`]).
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::{CStr, c_char, c_void};
use std::ops::{Deref, DerefMut};
use std::os::windows::fs::FileExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use xiaohu_formats::bcpack::{self, Tables};
use xiaohu_gpu::mips::Destination;

mod completion;
mod destinations;
mod stats;
mod store;

use stats::{Phase, Served, Stamp};

use super::xasync::{E_INVALIDARG, E_NOTIMPL, E_PENDING};
use super::xgameruntime::{Guid, HRESULT, Methods, Object, S_OK, add_ref, missing, put};
use crate::{HleModule, hle_export};

/// The factory interface the title asks for.
const FACTORY: Guid = Guid::new(
    0x6295_9d11,
    0xd45f,
    0x4884,
    [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae],
);
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_HANDLE_EOF)`: the source ends early.
const END_OF_FILE: HRESULT = 0x8007_0026_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_INVALID_DATA)`: a bad compressed stream.
const INVALID_DATA: HRESULT = 0x8007_000D_u32 as i32;
/// What a request reports when running it panicked on a worker
/// (`execute_guarded`, `landed_guarded`): the worker fails it with this
/// rather than dying and leaving its lane's staging held, its status
/// unwritten and `close_lane` waiting on its `running` set forever.
/// `E_FAIL`: the panic is a fault on our side, not something wrong with
/// the title's request, so it is not reported as `E_INVALIDARG`.
const WORKER_PANICKED: HRESULT = E_FAIL;

type Out = *mut *mut c_void;

static FACTORY_OBJECT: Object = Object::new("dstorage factory", &FACTORY_VTABLE);

pub extern "system" fn DStorageGetFactory(iid: *const Guid, out: Out) -> HRESULT {
    // SAFETY: the title passes a GUID (null tolerated).
    match unsafe { iid.as_ref() } {
        Some(&iid) if iid == FACTORY => {
            put(out, std::ptr::from_ref(&FACTORY_OBJECT).cast_mut().cast())
        }
        iid => {
            tracing::warn!(iid = ?iid.map(Guid::to_string), "DStorageGetFactory: unknown interface");
            E_NOINTERFACE
        }
    }
}

/// One of our objects with state: the runtime's object header (method
/// table first), a reference count, then `T`.
#[repr(C)]
struct Instance<T> {
    base: Object,
    refs: AtomicU32,
    state: T,
}

impl<T> Instance<T> {
    fn create(base: Object, state: T) -> *mut c_void {
        Box::into_raw(Box::new(Instance {
            base,
            refs: AtomicU32::new(1),
            state,
        }))
        .cast()
    }
}

extern "system" fn add_ref_instance<T>(this: *const Instance<T>) -> u32 {
    // SAFETY: an instance we created and the title still holds.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn release<T>(this: *mut Instance<T>) -> u32 {
    // SAFETY: as above.
    let left = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference; created by `Instance::create`.
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

fn iid_text(iid: *const Guid) -> String {
    // SAFETY: the title passes a GUID (null tolerated).
    unsafe { iid.as_ref() }.map_or_else(|| "null".into(), Guid::to_string)
}

/// `HRESULT_FROM_WIN32` of a host error.
fn from_win32(error: &std::io::Error) -> HRESULT {
    error
        .raw_os_error()
        .map_or(E_INVALIDARG, |e| (0x8007_0000 | (e as u32 & 0xffff)) as i32)
}

// The factory.

type Factory = *const Object;

/// Opens `path` for reading; the file object owns the handle.
extern "system" fn open_file(_: Factory, path: *const u16, iid: *const Guid, out: Out) -> HRESULT {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
    const FILE_FLAG_RANDOM_ACCESS: u32 = 0x1000_0000;
    if path.is_null() {
        return E_INVALIDARG;
    }
    let own_handles = own_handles_enabled();
    let fast_read = super::files::file_read_fast();
    let flags = if own_handles {
        // Synchronous buffered handle: each worker reopens its own synchronous
        // file object (`ReOpenFile`) on drives without a seek penalty so cache
        // hits stay on NTFS Fast I/O with no `FILE_OBJECT` lock contention,
        // while drives that seek (or unknown) read one at a time.
        0
    } else if fast_read {
        // Opt-in (`XIAOHU_FILE_READ_FAST=1`): keep concurrent overlapped I/O
        // while dropping `FILE_FLAG_RANDOM_ACCESS` so Windows Cache Manager
        // read-ahead accelerates clustered archive streaming.
        FILE_FLAG_OVERLAPPED
    } else {
        // Default path (`XIAOHU_DSTORAGE_OWN_HANDLES=0` / unset): single overlapped
        // handle shared across all worker threads.
        FILE_FLAG_OVERLAPPED | FILE_FLAG_RANDOM_ACCESS
    };
    // Goes through `files`, so paths on our virtual drives work too.
    let handle = super::files::CreateFileW(
        path,
        GENERIC_READ,
        FILE_SHARE_READ,
        std::ptr::null(),
        OPEN_EXISTING,
        flags,
        std::ptr::null_mut(),
    );
    // SAFETY: the title passes a NUL-terminated path.
    let name = unsafe {
        let len = (0..).take_while(|&i| *path.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(path, len))
    };
    if handle as isize == -1 {
        let error = std::io::Error::last_os_error();
        tracing::warn!(path = name, %error, "dstorage: opening a file failed");
        return from_win32(&error);
    }
    // SAFETY: a handle we just opened and nobody else owns.
    let file = unsafe { std::fs::File::from_raw_handle(handle) };
    let id = store::FileId::of(&name, &file);
    note_title_drive(&file);
    let state = if own_handles {
        let seeks = seek_penalty(&file);
        match seeks {
            Some(false) => log_own_handles_status_once(true, seeks, "no seek penalty"),
            Some(true) => log_own_handles_status_once(false, seeks, "drive seeks"),
            None => log_own_handles_status_once(false, seeks, "seek penalty unknown"),
        }
        tracing::debug!(
            path = name,
            iid = iid_text(iid),
            seek_penalty = ?seeks,
            own_handles = true,
            "dstorage: file opened"
        );
        File::new(file, seeks, id)
    } else {
        tracing::debug!(
            path = name,
            iid = iid_text(iid),
            own_handles = false,
            "dstorage: file opened"
        );
        File::new_overlapped(file, id)
    };
    let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
    put(out, file)
}

/// `(capacity, name, iid, out)`.
extern "system" fn create_status_array(
    _: Factory,
    capacity: u32,
    name: *const c_char,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    tracing::debug!(
        capacity,
        name = text(name),
        iid = iid_text(iid),
        "dstorage: status array"
    );
    let array = Instance::create(
        Object::new("dstorage status array", &STATUS_VTABLE),
        StatusArray::new(capacity as usize, xiaohu_gpu::dstorage_barrier_prio()),
    );
    put(out, array)
}

/// The queue's description: as in 2020 (source type, capacity, priority,
/// name), plus a field the title sets to 1.
#[repr(C)]
struct QueueDesc {
    source_type: u64,
    capacity: u16,
    priority: i8,
    name: *const c_char,
    unknown: u64,
}

extern "system" fn create_queue(
    _: Factory,
    desc: *const QueueDesc,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    // SAFETY: the title passes its description (null tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let name = text(desc.name);
    tracing::debug!(
        source = desc.source_type,
        capacity = desc.capacity,
        priority = desc.priority,
        name,
        unknown = desc.unknown,
        iid = iid_text(iid),
        "dstorage: queue"
    );
    let Some(scheduler) = scheduler() else {
        return E_OUTOFMEMORY;
    };
    let mut lanes = scheduler.lock();
    let id = lanes.next_id;
    lanes.next_id += 1;
    let lane = Lane::new(desc.priority, desc.capacity);
    lanes.lanes.insert(id, lane);
    drop(lanes);
    put(
        out,
        Instance::create(Object::new("dstorage queue", &QUEUE_VTABLE), Queue { id }),
    )
}

// Host physical RAM & adaptive 16 GB safety helpers.

#[repr(C)]
struct MemoryStatusEx {
    dw_length: u32,
    dw_memory_load: u32,
    ull_total_phys: u64,
    ull_avail_phys: u64,
    ull_total_page_file: u64,
    ull_avail_page_file: u64,
    ull_total_virtual: u64,
    ull_avail_virtual: u64,
    ull_avail_extended_virtual: u64,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    fn GetPhysicallyInstalledSystemMemory(total_memory_in_kilobytes: *mut u64) -> i32;
}

/// Queries `(total_phys_bytes, avail_phys_bytes, avail_page_file_bytes)` via
/// `GlobalMemoryStatusEx`.
fn query_host_memory_full() -> Option<(u64, u64, u64)> {
    let mut ms = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    // SAFETY: properly sized `MEMORYSTATUSEX` struct.
    if unsafe { GlobalMemoryStatusEx(&mut ms) } != 0 {
        Some((xiaohu_core::sim_pc::total_ram(ms.ull_total_phys), ms.ull_avail_phys, ms.ull_avail_page_file))
    } else {
        None
    }
}

/// Queries `(total_phys_bytes, avail_phys_bytes)` via `GlobalMemoryStatusEx`.
fn query_host_memory() -> Option<(u64, u64)> {
    query_host_memory_full().map(|(total, avail, _)| (total, avail))
}

/// Total host physical RAM in bytes (0 if unavailable).
fn total_phys_bytes() -> u64 {
    static TOTAL: OnceLock<u64> = OnceLock::new();
    *TOTAL.get_or_init(|| query_host_memory().map_or(0, |(t, _)| t))
}

/// Total installed physical RAM in bytes (0 if unavailable). Uses
/// `GetPhysicallyInstalledSystemMemory` so BIOS/iGPU hardware-reserved memory
/// does not push a 16 GiB or 24 GiB PC below its installed-RAM tier, falling
/// back to `GlobalMemoryStatusEx` rounded up to whole GiB.
fn installed_ram_bytes() -> u64 {
    static INSTALLED: OnceLock<u64> = OnceLock::new();
    *INSTALLED.get_or_init(|| {
        let mut kib: u64 = 0;
        // SAFETY: `kib` is a valid aligned `u64` out-pointer for Win32.
        if unsafe { GetPhysicallyInstalledSystemMemory(&mut kib) } != 0 && kib > 0 {
            return xiaohu_core::sim_pc::total_ram(kib.saturating_mul(1024));
        }
        let total = total_phys_bytes();
        if total == 0 {
            0
        } else {
            total.div_ceil(1 << 30).saturating_mul(1 << 30)
        }
    })
}

/// True on systems with less than 20 GiB total physical RAM (e.g., 16 GB PCs).
fn is_low_ram_host() -> bool {
    let total = total_phys_bytes();
    total > 0 && total < (20 << 30)
}

/// Cached `(avail_phys_bytes, avail_page_file_bytes)` refreshed at most every
/// 250 ms so hot paths never spam `GlobalMemoryStatusEx`.
fn cached_avail_memory() -> (u64, u64) {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    static LAST_MS: AtomicU64 = AtomicU64::new(0);
    static CACHED_PHYS: AtomicU64 = AtomicU64::new(u64::MAX);
    static CACHED_COMMIT: AtomicU64 = AtomicU64::new(u64::MAX);
    let now = EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let last = LAST_MS.load(Ordering::Relaxed);
    let cached_phys = CACHED_PHYS.load(Ordering::Relaxed);
    let cached_commit = CACHED_COMMIT.load(Ordering::Relaxed);
    if cached_phys != u64::MAX && now.saturating_sub(last) < 250 {
        return (cached_phys, cached_commit);
    }
    if let Some((_, avail_phys, avail_commit)) = query_host_memory_full() {
        CACHED_PHYS.store(avail_phys, Ordering::Relaxed);
        CACHED_COMMIT.store(avail_commit, Ordering::Relaxed);
        LAST_MS.store(now, Ordering::Relaxed);
        (avail_phys, avail_commit)
    } else {
        (cached_phys, cached_commit)
    }
}

/// Cached available physical RAM (refreshed at most every 250 ms) so hot paths
/// never spam `GlobalMemoryStatusEx`.
fn avail_phys_bytes() -> u64 {
    cached_avail_memory().0
}

/// The staging size override in MiB, clamped to the documented 16..512
/// (None leaves the title's requested size). The parse is widened to
/// `u128` so a value past `u64` clamps like a valid-huge one instead of
/// falling through to the default.
fn staging_mb(value: Option<&str>) -> Option<u64> {
    let mb = value?.trim().parse::<u128>().ok()?;
    Some(mb.clamp(16, 512) as u64)
}

fn staging_override() -> Option<u64> {
    static BYTES: OnceLock<Option<u64>> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let value = std::env::var("XIAOHU_DSTORAGE_STAGING_MB")
            .or_else(|_| std::env::var("VICTORY_DSTORAGE_STAGING_MB"))
            .or_else(|_| std::env::var("DARNER_DSTORAGE_STAGING_MB"))
            .ok();
        staging_mb(value.as_deref()).map(|mb| mb << 20)
    })
}

/// Safe staging ceiling (`VICTORY_DSTORAGE_STAGING_CAP_MB` / `XIAOHU_DSTORAGE_STAGING_CAP_MB`).
/// When unset, auto-engages a 64 MiB safe ceiling on `< 20 GB` RAM hosts so
/// DirectStorage bursts cannot push 16 GB PCs into commit OOM. Explicit `=0`
/// disables the auto ceiling; explicit `*_DSTORAGE_STAGING_MB` always wins.
fn staging_cap() -> Option<u64> {
    static CAP: OnceLock<Option<u64>> = OnceLock::new();
    *CAP.get_or_init(|| {
        let explicit = std::env::var("XIAOHU_DSTORAGE_STAGING_CAP_MB")
            .or_else(|_| std::env::var("VICTORY_DSTORAGE_STAGING_CAP_MB"))
            .ok();
        match explicit.as_deref().map(str::trim) {
            Some("0") => None,
            Some(s) => s.parse::<u64>().ok().map(|mb| mb.clamp(16, 512) << 20),
            None => {
                if is_low_ram_host() {
                    let cap = 64u64 << 20;
                    tracing::info!(
                        cap_mb = cap >> 20,
                        ram_gb = total_phys_bytes() >> 30,
                        "dstorage: auto staging ceiling for <20 GB RAM host (VICTORY_DSTORAGE_STAGING_CAP_MB=0 disables)"
                    );
                    Some(cap)
                } else {
                    None
                }
            }
        }
    })
}

/// `XIAOHU_DSTORAGE_STAGING_YIELDS` (alias `VICTORY_DSTORAGE_STAGING_YIELDS`):
/// the size of `XIAOHU_DSTORAGE_STAGING_MB` shrinks while memory is short. The
/// start sets it together with a size of its own (small PCs: 64 MiB), which
/// would otherwise count as a person's and switch the shrinking off.
fn staging_yields() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on_either("XIAOHU_DSTORAGE_STAGING_YIELDS", "VICTORY_DSTORAGE_STAGING_YIELDS"))
}

/// The size `fixed` by the environment with `avail` bytes of RAM free: under
/// 1 GiB the 32 MiB the title asks for, if it `yields`.
fn fixed_staging(fixed: u64, yields: bool, avail: impl FnOnce() -> u64) -> u64 {
    if yields && fixed > STAGING && avail() < (1 << 30) { STAGING } else { fixed }
}

/// Effective staging limit at request start: honors explicit override, applies
/// `staging_cap()` ceiling, and steps down dynamically under `<2 GiB` / `<1 GiB`
/// free physical RAM when a cap is active.
fn effective_staging_limit(configured: u64) -> u64 {
    if let Some(fixed) = staging_override() {
        return fixed_staging(fixed, staging_yields(), avail_phys_bytes);
    }
    let Some(cap) = staging_cap() else {
        return configured;
    };
    let mut limit = configured.min(cap);
    let avail = avail_phys_bytes();
    if avail < (1 << 30) {
        limit = limit.min(32 << 20);
    } else if avail < (2 << 30) {
        limit = limit.min(64 << 20);
    }
    limit
}

/// Parses `XIAOHU_DSTORAGE_STAGING_WARM` / `VICTORY_DSTORAGE_STAGING_WARM`.
/// Default is off (`Ok(false)`); returns `Err(raw)` for unrecognized values.
fn parse_staging_warm(raw: Option<&str>) -> Result<bool, &str> {
    let Some(v) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(false);
    };
    if v.eq_ignore_ascii_case("0")
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
    {
        Ok(false)
    } else if v.eq_ignore_ascii_case("1")
        || v.eq_ignore_ascii_case("on")
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("yes")
    {
        Ok(true)
    } else {
        Err(v)
    }
}

/// Hard cap in bytes for warm DirectStorage scratch buffers retained across
/// idle periods, chosen from installed physical RAM:
/// - `< 16 GiB` (or unknown `0`): `0` (nothing extra under 16 GiB installed)
/// - `16 GiB .. < 24 GiB`: `64 MiB`
/// - `>= 24 GiB`: `128 MiB`
fn warm_cap_bytes_for_ram(installed_ram_bytes: u64) -> usize {
    const GIB: u64 = 1 << 30;
    if installed_ram_bytes < 16 * GIB {
        0
    } else if installed_ram_bytes < 24 * GIB {
        64 << 20
    } else {
        128 << 20
    }
}

#[cfg(test)]
thread_local! {
    static TEST_WARM_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static TEST_WARM_CAP_OVERRIDE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Resolves `XIAOHU_DSTORAGE_STAGING_WARM` (alias `VICTORY_DSTORAGE_STAGING_WARM`,
/// default OFF) once at startup and logs its state once.
pub fn init_staging_warm() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_DSTORAGE_STAGING_WARM")
            .or_else(|_| std::env::var("VICTORY_DSTORAGE_STAGING_WARM"))
            .ok();
        let on = match parse_staging_warm(raw.as_deref()) {
            Ok(v) => v,
            Err(bad) => {
                tracing::warn!(
                    value = bad,
                    "dstorage: unrecognized XIAOHU_DSTORAGE_STAGING_WARM value; using default off"
                );
                false
            }
        };
        let ram = installed_ram_bytes();
        let cap_mb = if on { warm_cap_bytes_for_ram(ram) >> 20 } else { 0 };
        tracing::info!(
            on,
            ram_gib = ram >> 30,
            warm_cap_mb = cap_mb,
            "dstorage: warm staging scratch pool (XIAOHU_DSTORAGE_STAGING_WARM)"
        );
        on
    })
}

#[inline]
fn staging_warm_enabled() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_WARM_OVERRIDE.with(std::cell::Cell::get) {
        return v;
    }
    init_staging_warm()
}

/// Releases any warm DirectStorage scratch buffers if memory pressure is active.
pub fn release_warm_on_pressure() {
    buffer_pool::release_under_pressure();
}

/// Reusable scratch buffer pool (`VICTORY_DSTORAGE_BUFFER_BUDGET` / `XIAOHU_DSTORAGE_BUFFER_BUDGET`
/// in MiB; default 48 MiB on `<20 GB` RAM hosts, 64 MiB otherwise; `0` disables pooling).
/// Eliminates per-read VirtualAlloc/page-fault churn while strictly bounding spare RAM
/// under memory pressure and draining idle spares back to the OS after 30 s.
///
/// With `XIAOHU_DSTORAGE_STAGING_WARM=1` (alias `VICTORY_DSTORAGE_STAGING_WARM=1`,
/// default OFF), idle drains retain a bounded set of already-touched (committed and
/// faulted-in) scratch buffers across idle periods up to a RAM-tiered hard cap
/// (`0 MiB` under `16 GiB`, `64 MiB` from `16 GiB`, `128 MiB` from `24 GiB`),
/// releasing the entire warm set immediately under physical-RAM, OS-commit, or
/// pager streaming memory pressure.
mod buffer_pool {
    use super::*;

    pub(super) const ONE_MIB: usize = 1 << 20;
    pub(super) const SPARE_MAX: usize = 16 << 20;
    pub(super) const IDLE_DRAIN: Duration = Duration::from_secs(30);

    /// Warm scratch size classes (ascending). Every request in `1..=SPARE_MAX`
    /// rounds up to one of these six classes, and `max_fit = (2 * needed).max(1 MiB)`
    /// matches every request size to its class without cross-bucket fragmentation.
    pub(super) const WARM_SIZES: [usize; 6] = [
        256 << 10, // 256 KiB
        1 << 20,   // 1 MiB
        2 << 20,   // 2 MiB
        4 << 20,   // 4 MiB
        8 << 20,   // 8 MiB
        16 << 20,  // 16 MiB
    ];

    /// Per-class warm quotas for the 64 MiB tier (`16 GiB <= installed RAM < 24 GiB`):
    /// 16x256 KiB (4 MiB) + 12x1 MiB (12 MiB) + 6x2 MiB (12 MiB) + 5x4 MiB (20 MiB)
    /// + 2x8 MiB (16 MiB) + 0x16 MiB = 41 buffers, 64 MiB max idle held.
    pub(super) const WARM_QUOTA_64: [usize; 6] = [16, 12, 6, 5, 2, 0];

    /// Per-class warm quotas for the 128 MiB tier (`installed RAM >= 24 GiB`):
    /// 32x256 KiB (8 MiB) + 24x1 MiB (24 MiB) + 12x2 MiB (24 MiB) + 10x4 MiB (40 MiB)
    /// + 2x8 MiB (16 MiB) + 1x16 MiB (16 MiB) = 81 buffers, 128 MiB max idle held.
    pub(super) const WARM_QUOTA_128: [usize; 6] = [32, 24, 12, 10, 2, 1];

    /// Memory-pressure floors for warm retention: `< 2 GiB` available physical RAM
    /// (matching `pressure_limits()` and the 16 GB RAM guard) or `< 2 GiB` available
    /// OS commit headroom (matching `cardmem::COMMIT_TIGHT_BYTES`), or any active
    /// pager/cardmem streaming pressure (`xiaohu_gpu::cardmem::pressure_level() > 0`).
    pub(super) const WARM_MIN_AVAIL_PHYS: u64 = 2 << 30;
    pub(super) const WARM_MIN_AVAIL_COMMIT: u64 = 2 << 30;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum BufferBudget {
        Explicit(usize),
        Default(usize),
    }

    impl BufferBudget {
        #[inline]
        const fn bytes(self) -> usize {
            match self {
                Self::Explicit(b) | Self::Default(b) => b,
            }
        }
    }

    fn configured_budget_kind() -> BufferBudget {
        static BUDGET: OnceLock<BufferBudget> = OnceLock::new();
        *BUDGET.get_or_init(|| {
            let env = std::env::var("XIAOHU_DSTORAGE_BUFFER_BUDGET")
                .or_else(|_| std::env::var("VICTORY_DSTORAGE_BUFFER_BUDGET"))
                .ok();
            match env.as_deref().and_then(|s| s.trim().parse::<usize>().ok()) {
                Some(0) => BufferBudget::Explicit(0),
                Some(v) => {
                    let mb = v.clamp(8, 256);
                    tracing::debug!(budget_mb = mb, "dstorage: scratch buffer pool budget");
                    BufferBudget::Explicit(mb << 20)
                }
                None => {
                    let mb = if is_low_ram_host() { 48 } else { 64 };
                    tracing::debug!(budget_mb = mb, "dstorage: scratch buffer pool budget");
                    BufferBudget::Default(mb << 20)
                }
            }
        })
    }

    fn configured_budget() -> usize {
        configured_budget_kind().bytes()
    }

    fn pressure_limits() -> (usize, usize) {
        let base = configured_budget();
        if base == 0 {
            return (0, 0);
        }
        let avail = avail_phys_bytes();
        if avail < (1 << 30) {
            (base.min(24 << 20), 4 << 20)
        } else if avail < (2 << 30) {
            (base.min(32 << 20), 8 << 20)
        } else {
            (base, SPARE_MAX)
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct PressureSample {
        pub(super) avail_phys: u64,
        pub(super) avail_commit: u64,
        pub(super) pager_pressure_level: u32,
    }

    #[inline]
    pub(super) fn current_pressure_sample() -> PressureSample {
        #[cfg(test)]
        if let Some(sample) = TEST_PRESSURE.with(std::cell::Cell::get) {
            return sample;
        }
        let (avail_phys, avail_commit) = cached_avail_memory();
        PressureSample {
            avail_phys,
            avail_commit,
            pager_pressure_level: xiaohu_gpu::cardmem::pressure_level(),
        }
    }

    #[inline]
    pub(super) const fn is_memory_pressure(sample: PressureSample) -> bool {
        is_host_memory_pressure(sample) || sample.pager_pressure_level > 0
    }

    /// Only the PC's own memory is short. The streaming pressure is the
    /// card's: on an 8 GB card it can stand for minutes with plenty of RAM
    /// free, and giving a reader's few MB of RAM back does nothing for it.
    #[inline]
    pub(super) const fn is_host_memory_pressure(sample: PressureSample) -> bool {
        sample.avail_phys < WARM_MIN_AVAIL_PHYS || sample.avail_commit < WARM_MIN_AVAIL_COMMIT
    }

    #[cfg(test)]
    thread_local! {
        /// What this thread's looks at the memory find, in place of the PC's.
        pub(super) static TEST_PRESSURE: std::cell::Cell<Option<PressureSample>> =
            const { std::cell::Cell::new(None) };
    }

    #[inline]
    pub(super) const fn warm_quotas_for_cap(warm_cap: usize) -> [usize; 6] {
        if warm_cap == 0 {
            [0; 6]
        } else if warm_cap < (128 << 20) {
            WARM_QUOTA_64
        } else {
            WARM_QUOTA_128
        }
    }

    #[inline]
    pub(super) fn warm_class_index(cap: usize) -> Option<usize> {
        if cap == 0 || cap > SPARE_MAX {
            return None;
        }
        WARM_SIZES.iter().position(|&size| cap <= size)
    }

    #[inline]
    pub(super) fn round_cap_for(needed: usize, warm_active: bool) -> usize {
        if needed == 0 {
            0
        } else if warm_active {
            WARM_SIZES
                .iter()
                .copied()
                .find(|&size| size >= needed)
                .unwrap_or_else(|| needed.next_multiple_of(ONE_MIB))
        } else if needed >= ONE_MIB {
            needed.next_multiple_of(ONE_MIB)
        } else {
            needed.next_power_of_two().max(4096)
        }
    }

    fn effective_warm_cap() -> usize {
        if !staging_warm_enabled() {
            return 0;
        }
        let ram_cap = {
            #[cfg(test)]
            {
                TEST_WARM_CAP_OVERRIDE
                    .with(std::cell::Cell::get)
                    .unwrap_or_else(|| warm_cap_bytes_for_ram(installed_ram_bytes()))
            }
            #[cfg(not(test))]
            {
                warm_cap_bytes_for_ram(installed_ram_bytes())
            }
        };
        if ram_cap == 0 {
            return 0;
        }
        let mut cap = match configured_budget_kind() {
            BufferBudget::Explicit(0) => return 0,
            BufferBudget::Explicit(b) => ram_cap.min(b),
            BufferBudget::Default(_) => ram_cap,
        };
        if let Some(sc) = staging_cap() {
            cap = cap.min(sc as usize);
        }
        cap
    }

    #[derive(Clone, Copy, Debug)]
    pub(super) struct WarmConfig {
        pub(super) enabled: bool,
        pub(super) warm_cap: usize,
        pub(super) active_budget: usize,
        pub(super) max_single: usize,
    }

    fn live_config() -> WarmConfig {
        let warm_cap = effective_warm_cap();
        if warm_cap > 0 {
            let active_budget = match configured_budget_kind() {
                BufferBudget::Explicit(b) => b,
                BufferBudget::Default(b) => b.max(warm_cap),
            };
            WarmConfig {
                enabled: true,
                warm_cap,
                active_budget,
                max_single: SPARE_MAX,
            }
        } else {
            let (budget, max_single) = pressure_limits();
            WarmConfig {
                enabled: false,
                warm_cap: 0,
                active_budget: budget,
                max_single,
            }
        }
    }

    /// Touches one byte per 4 KiB OS page across `0..buf.len()` so every page
    /// is committed and faulted into physical RAM (defeating lazy demand-zero
    /// `VirtualAlloc` pages from `alloc_zeroed`).
    pub(super) fn touch_pages(buf: &mut [u8]) {
        const PAGE: usize = 4096;
        let mut off = 0usize;
        while off < buf.len() {
            // SAFETY: `off < buf.len()`, valid mutable initialized byte.
            unsafe {
                let p = buf.as_mut_ptr().add(off);
                let b = std::ptr::read_volatile(p);
                std::ptr::write_volatile(p, b);
            }
            off += PAGE;
        }
        if let Some(last) = buf.last_mut() {
            // SAFETY: `last` points to a valid initialized byte inside `buf`.
            unsafe {
                let p = std::ptr::from_mut(last);
                let b = std::ptr::read_volatile(p);
                std::ptr::write_volatile(p, b);
            }
        }
    }

    /// Ensures `buf` is initialized to its full capacity and every 4 KiB page
    /// has been faulted in at least once.
    pub(super) fn prepare_warm_buf(buf: &mut Vec<u8>, touched: &mut bool) {
        let cap = buf.capacity();
        if buf.len() < cap {
            buf.resize(cap, 0);
        }
        if !*touched {
            touch_pages(buf);
            *touched = true;
        }
    }

    pub(super) struct WarmCounters {
        pub(super) hits: AtomicU64,
        pub(super) misses: AtomicU64,
        pub(super) pressure_releases: AtomicU64,
        pub(super) pressure_released_bufs: AtomicU64,
    }

    impl WarmCounters {
        pub(super) const fn new() -> Self {
            Self {
                hits: AtomicU64::new(0),
                misses: AtomicU64::new(0),
                pressure_releases: AtomicU64::new(0),
                pressure_released_bufs: AtomicU64::new(0),
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct WarmStats {
        pub(super) held_count: usize,
        pub(super) held_bytes: usize,
        pub(super) cap_bytes: usize,
        pub(super) hits: u64,
        pub(super) misses: u64,
        pub(super) pressure_releases: u64,
        pub(super) pressure_released_bufs: u64,
    }

    pub(super) struct Spare {
        pub(super) buf: Vec<u8>,
        pub(super) touched: bool,
    }

    pub(super) struct Pool {
        pub(super) spares: Vec<Spare>,
        pub(super) bytes: usize,
        pub(super) last_used: Option<Instant>,
        /// Buffers that left the pool for good and are not freed yet: up to
        /// all of its 64 MB, which Windows takes milliseconds to take back.
        /// Whoever holds the pool's lock frees them after it ([`with_pool`]).
        pub(super) gone: Vec<Spare>,
    }

    impl Pool {
        pub(super) const fn new() -> Self {
            Self {
                spares: Vec::new(),
                bytes: 0,
                last_used: None,
                gone: Vec::new(),
            }
        }

        /// Every spare leaves the pool. Asks for no memory while nothing else
        /// waits in `gone`: it is called when there is none to be had.
        fn let_all_go(&mut self) {
            if self.gone.is_empty() {
                std::mem::swap(&mut self.gone, &mut self.spares);
            } else {
                self.gone.append(&mut self.spares);
            }
            self.bytes = 0;
        }

        fn trim(&mut self, budget: usize, max_single: usize) {
            if !self.needs_trim(budget, max_single) {
                return;
            }
            // The pool may have grown while we reserved the discard list,
            // or the reservation itself may have failed under pressure.
            if budget == 0 || self.gone.capacity() - self.gone.len() < self.spares.len() {
                self.let_all_go();
                return;
            }
            let mut i = 0;
            while i < self.spares.len() {
                if self.spares[i].buf.capacity() > max_single {
                    let v = self.spares.swap_remove(i);
                    self.bytes = self.bytes.saturating_sub(v.buf.capacity());
                    self.gone.push(v);
                } else {
                    i += 1;
                }
            }
            while self.bytes > budget {
                let Some(v) = self.spares.pop() else {
                    self.bytes = 0;
                    break;
                };
                self.bytes = self.bytes.saturating_sub(v.buf.capacity());
                self.gone.push(v);
            }
        }

        fn needs_trim(&self, budget: usize, max_single: usize) -> bool {
            self.bytes > budget || (max_single < SPARE_MAX
                && self.spares.iter().any(|s| s.buf.capacity() > max_single))
        }

        pub(super) fn release_for_pressure(&mut self, counters: &WarmCounters) -> usize {
            let count = self.spares.len();
            if count > 0 {
                let released_bytes = self.bytes;
                self.let_all_go();
                counters.pressure_releases.fetch_add(1, Ordering::Relaxed);
                counters
                    .pressure_released_bufs
                    .fetch_add(count as u64, Ordering::Relaxed);
                tracing::debug!(
                    released_bufs = count,
                    released_mb = released_bytes >> 20,
                    "dstorage: released warm staging buffers under memory pressure"
                );
            }
            count
        }

        /// Trims the pool down to the bounded per-class warm set and hard byte
        /// cap (`warm_cap`) across idle periods, keeping already-touched buffers.
        pub(super) fn trim_warm_idle(&mut self, warm_cap: usize) {
            if warm_cap == 0 {
                self.let_all_go();
                return;
            }
            let quotas = warm_quotas_for_cap(warm_cap);
            let mut kept_per_class = [0usize; WARM_SIZES.len()];
            // Prefer keeping buffers that are already page-touched.
            let mut old = std::mem::take(&mut self.spares);
            let mut touched_first = Vec::with_capacity(old.len());
            let mut untouched = Vec::new();
            for s in old.drain(..) {
                if s.touched {
                    touched_first.push(s);
                } else {
                    untouched.push(s);
                }
            }
            touched_first.extend(untouched);
            // The old list can hold every discard without growing.
            if self.gone.is_empty() {
                self.gone = old;
            }
            self.bytes = 0;
            for mut s in touched_first {
                let cap = s.buf.capacity();
                if let Some(cls) = warm_class_index(cap)
                    && kept_per_class[cls] < quotas[cls]
                {
                    prepare_warm_buf(&mut s.buf, &mut s.touched);
                    kept_per_class[cls] += 1;
                    self.bytes += s.buf.capacity();
                    self.spares.push(s);
                } else {
                    self.gone.push(s);
                }
            }
            // Enforce the hard total byte cap, dropping largest spares first so
            // hot small/medium size classes survive under tighter explicit caps.
            while self.bytes > warm_cap {
                let Some((idx, _)) = self
                    .spares
                    .iter()
                    .enumerate()
                    .max_by_key(|(_, s)| s.buf.capacity())
                else {
                    self.bytes = 0;
                    break;
                };
                let dropped = self.spares.swap_remove(idx);
                self.bytes = self.bytes.saturating_sub(dropped.buf.capacity());
                self.gone.push(dropped);
            }
        }

        pub(super) fn take_raw(
            &mut self,
            needed: usize,
            now: Instant,
            cfg: WarmConfig,
            pressure: PressureSample,
            counters: &WarmCounters,
        ) -> Option<Spare> {
            if cfg.enabled && cfg.warm_cap > 0 && is_memory_pressure(pressure) {
                self.release_for_pressure(counters);
                return None;
            }
            if cfg.active_budget == 0 || needed == 0 || needed > cfg.max_single {
                return None;
            }
            self.trim(cfg.active_budget, cfg.max_single);
            self.last_used = Some(now);
            let max_fit = needed.saturating_mul(2).max(ONE_MIB);
            let best = self
                .spares
                .iter()
                .enumerate()
                .filter(|(_, s)| s.buf.capacity() >= needed && s.buf.capacity() <= max_fit)
                .min_by_key(|(_, s)| s.buf.capacity())
                .map(|(i, _)| i);
            if let Some(idx) = best {
                let spare = self.spares.swap_remove(idx);
                self.bytes = self.bytes.saturating_sub(spare.buf.capacity());
                if cfg.enabled {
                    counters.hits.fetch_add(1, Ordering::Relaxed);
                }
                return Some(spare);
            }
            None
        }

        pub(super) fn return_raw(
            &mut self,
            spare: Spare,
            now: Instant,
            cfg: WarmConfig,
            pressure: PressureSample,
            counters: &WarmCounters,
        ) -> Option<Spare> {
            let cap = spare.buf.capacity();
            if cap == 0 {
                return None;
            }
            if cfg.enabled && cfg.warm_cap > 0 && is_memory_pressure(pressure) {
                self.release_for_pressure(counters);
                return Some(spare);
            }
            if cfg.active_budget == 0 || cap > cfg.max_single {
                return Some(spare);
            }
            self.trim(cfg.active_budget, cfg.max_single);
            self.last_used = Some(now);
            if self.bytes.saturating_add(cap) <= cfg.active_budget && self.spares.try_reserve(1).is_ok() {
                self.bytes += cap;
                self.spares.push(spare);
                None
            } else {
                Some(spare)
            }
        }

        pub(super) fn drain_idle_at(
            &mut self,
            now: Instant,
            cfg: WarmConfig,
            pressure: PressureSample,
            counters: &WarmCounters,
        ) {
            if cfg.enabled && cfg.warm_cap > 0 {
                if is_memory_pressure(pressure) {
                    self.release_for_pressure(counters);
                    return;
                }
                if !self.spares.is_empty()
                    && self
                        .last_used
                        .is_none_or(|t| now.saturating_duration_since(t) >= IDLE_DRAIN)
                {
                    self.trim_warm_idle(cfg.warm_cap);
                }
                return;
            }
            if !self.spares.is_empty()
                && self
                    .last_used
                    .is_none_or(|t| now.saturating_duration_since(t) >= IDLE_DRAIN)
            {
                self.let_all_go();
            }
        }
    }

    static POOL: Mutex<Pool> = Mutex::new(Pool::new());
    static POOL_BYTES_APPROX: AtomicUsize = AtomicUsize::new(0);
    static WARM_COUNTERS: WarmCounters = WarmCounters::new();

    /// `f` on the pool, under its lock. What `f` let go of ([`Pool::gone`]) is
    /// freed before this returns, but with the lock free: every storage worker
    /// that takes or gives back a buffer stood behind it.
    pub(super) fn with_pool<R>(f: impl FnOnce(&mut Pool) -> R) -> R {
        with_limits(None, f)
    }

    fn with_limits<R>(limits: Option<WarmConfig>, f: impl FnOnce(&mut Pool) -> R) -> R {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cfg) = limits
            && pool.needs_trim(cfg.active_budget, cfg.max_single)
        {
            let count = pool.spares.len();
            drop(pool);
            let mut gone = Vec::new();
            let _ = gone.try_reserve_exact(count);
            pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
            pool.gone = gone;
        }
        let out = f(&mut pool);
        POOL_BYTES_APPROX.store(pool.bytes, Ordering::Relaxed);
        let gone = std::mem::take(&mut pool.gone);
        drop(pool);
        #[cfg(test)]
        if !gone.is_empty()
            && let Some(look) = AT_FREE.with(std::cell::Cell::take)
        {
            look(POOL.try_lock().is_ok());
        }
        drop(gone);
        out
    }

    #[cfg(test)]
    thread_local! {
        /// Asked on this thread as [`with_pool`] is about to free buffers: whether
        /// the pool's lock is to be had.
        pub(super) static AT_FREE: std::cell::Cell<Option<Box<dyn FnOnce(bool)>>> =
            const { std::cell::Cell::new(None) };
    }

    pub(super) struct PooledBuf {
        buf: Vec<u8>,
        used: usize,
        touched: bool,
    }

    /// Fallible allocation helper: tries `alloc` bytes first; if that fails,
    /// releases idle warm pool buffers and retries exact `needed` bytes before
    /// returning `Err(E_OUTOFMEMORY)` instead of aborting the process.
    fn try_alloc_vec(needed: usize, alloc: usize, zeroed: bool) -> Result<Vec<u8>, super::HRESULT> {
        let mut buf = Vec::new();
        if buf.try_reserve_exact(alloc).is_err() {
            if POOL_BYTES_APPROX.load(Ordering::Relaxed) > 0 {
                with_pool(|pool| pool.release_for_pressure(&WARM_COUNTERS));
            }
            if alloc != needed {
                buf.try_reserve_exact(needed).map_err(|_| super::E_OUTOFMEMORY)?;
            } else if buf.try_reserve_exact(alloc).is_err() {
                return Err(super::E_OUTOFMEMORY);
            }
        }
        if zeroed && needed > 0 {
            buf.resize(needed, 0);
        }
        Ok(buf)
    }

    impl PooledBuf {
        /// Fallibly acquires a buffer of `needed` initialized bytes, shedding
        /// warm spares and returning `Err(E_OUTOFMEMORY)` under tight PC commit
        /// rather than aborting the process.
        pub(super) fn try_take(needed: usize) -> Result<Self, super::HRESULT> {
            let cfg = live_config();
            let pressure = if cfg.enabled {
                current_pressure_sample()
            } else {
                PressureSample {
                    avail_phys: u64::MAX,
                    avail_commit: u64::MAX,
                    pager_pressure_level: 0,
                }
            };
            let pressed = cfg.enabled && is_memory_pressure(pressure);
            if cfg.active_budget > 0 && needed > 0 && needed <= cfg.max_single {
                let found = with_limits(Some(cfg), |pool| pool.take_raw(needed, Instant::now(), cfg, pressure, &WARM_COUNTERS));
                if let Some(mut spare) = found {
                    // Only zero-initialize any newly exposed tail beyond previous `len`.
                    if spare.buf.len() < needed {
                        spare.buf.resize(needed, 0);
                    }
                    return Ok(Self {
                        buf: spare.buf,
                        used: needed,
                        touched: spare.touched,
                    });
                }
            } else if pressed && POOL_BYTES_APPROX.load(Ordering::Relaxed) > 0 {
                with_pool(|pool| pool.release_for_pressure(&WARM_COUNTERS));
            }
            if cfg.enabled && needed > 0 {
                WARM_COUNTERS.misses.fetch_add(1, Ordering::Relaxed);
            }
            let alloc = if !pressed && cfg.active_budget > 0 && needed <= cfg.max_single {
                round_cap_for(needed, cfg.enabled)
            } else {
                needed
            };
            let buf = try_alloc_vec(needed, alloc, true)?;
            Ok(Self {
                buf,
                used: needed,
                touched: false,
            })
        }

        /// Fallibly acquires a buffer with at least `needed` bytes of
        /// uninitialized capacity (`len == 0`), shedding warm spares and
        /// returning `Err(E_OUTOFMEMORY)` on allocation failure.
        pub(super) fn try_take_uninit(needed: usize) -> Result<Self, super::HRESULT> {
            let cfg = live_config();
            let pressure = if cfg.enabled {
                current_pressure_sample()
            } else {
                PressureSample {
                    avail_phys: u64::MAX,
                    avail_commit: u64::MAX,
                    pager_pressure_level: 0,
                }
            };
            let pressed = cfg.enabled && is_memory_pressure(pressure);
            if cfg.active_budget > 0 && needed > 0 && needed <= cfg.max_single {
                let found = with_limits(Some(cfg), |pool| pool.take_raw(needed, Instant::now(), cfg, pressure, &WARM_COUNTERS));
                if let Some(mut spare) = found {
                    spare.buf.clear();
                    return Ok(Self {
                        buf: spare.buf,
                        used: 0,
                        touched: spare.touched,
                    });
                }
            } else if pressed && POOL_BYTES_APPROX.load(Ordering::Relaxed) > 0 {
                with_pool(|pool| pool.release_for_pressure(&WARM_COUNTERS));
            }
            if cfg.enabled && needed > 0 {
                WARM_COUNTERS.misses.fetch_add(1, Ordering::Relaxed);
            }
            let alloc = if !pressed && cfg.active_budget > 0 && needed <= cfg.max_single {
                round_cap_for(needed, cfg.enabled)
            } else {
                needed
            };
            let buf = try_alloc_vec(needed, alloc, false)?;
            Ok(Self {
                buf,
                used: 0,
                touched: false,
            })
        }

        #[cfg(test)]
        pub(super) fn take_uninit(needed: usize) -> Self {
            Self::try_take_uninit(needed).expect("test allocation")
        }

        #[inline]
        pub(super) fn spare_capacity_mut(&mut self, needed: usize) -> &mut [std::mem::MaybeUninit<u8>] {
            debug_assert!(self.buf.is_empty() && self.buf.capacity() >= needed);
            &mut self.buf.spare_capacity_mut()[..needed]
        }

        /// Marks the first `len` bytes as initialized and live.
        ///
        /// # Safety
        /// `len <= self.buf.capacity()` and the first `len` bytes must have been initialized.
        #[inline]
        pub(super) unsafe fn assume_init(&mut self, len: usize) {
            debug_assert!(len <= self.buf.capacity());
            // SAFETY: caller guarantees `0..len` are initialized and within capacity.
            unsafe { self.buf.set_len(len) };
            self.used = len;
        }

        #[inline]
        pub(super) fn truncate(&mut self, len: usize) {
            self.used = self.used.min(len);
        }
    }

    impl Deref for PooledBuf {
        type Target = [u8];

        #[inline]
        fn deref(&self) -> &[u8] {
            &self.buf[..self.used]
        }
    }

    impl DerefMut for PooledBuf {
        #[inline]
        fn deref_mut(&mut self) -> &mut [u8] {
            &mut self.buf[..self.used]
        }
    }

    impl Drop for PooledBuf {
        fn drop(&mut self) {
            let mut buf = std::mem::take(&mut self.buf);
            let cap = buf.capacity();
            if cap == 0 {
                return;
            }
            let cfg = live_config();
            if cfg.enabled {
                let pressure = current_pressure_sample();
                if is_memory_pressure(pressure) {
                    if POOL_BYTES_APPROX.load(Ordering::Relaxed) > 0 {
                        with_pool(|pool| pool.release_for_pressure(&WARM_COUNTERS));
                    }
                    return;
                }
                if cfg.active_budget == 0 || cap > cfg.max_single {
                    return;
                }
                if POOL_BYTES_APPROX.load(Ordering::Relaxed).saturating_add(cap) > cfg.active_budget {
                    return;
                }
                // Commit and fault every 4 KiB page outside the pool mutex so
                // the next batch reuses warm pages with zero page faults.
                let mut touched = self.touched;
                prepare_warm_buf(&mut buf, &mut touched);
                let spare = Spare { buf, touched };
                drop(with_limits(Some(cfg), |pool| pool.return_raw(spare, Instant::now(), cfg, pressure, &WARM_COUNTERS)));
                return;
            }
            if cfg.active_budget == 0 || cap > cfg.max_single {
                return;
            }
            let spare = Spare { buf, touched: false };
            let calm = PressureSample { avail_phys: u64::MAX, avail_commit: u64::MAX, pager_pressure_level: 0 };
            drop(with_limits(Some(cfg), |pool| pool.return_raw(spare, Instant::now(), cfg, calm, &WARM_COUNTERS)));
        }
    }

    /// Bytes the pool holds, as of its last change.
    pub(super) fn held_bytes() -> usize {
        POOL_BYTES_APPROX.load(Ordering::Relaxed)
    }

    /// Returns idle pooled buffers back to the OS once the pool has been
    /// unused for at least 30 seconds (or trims to the warm set / releases
    /// under pressure when `XIAOHU_DSTORAGE_STAGING_WARM=1`).
    pub(super) fn drain_idle() {
        let cfg = live_config();
        let pressure = if cfg.enabled {
            current_pressure_sample()
        } else {
            PressureSample {
                avail_phys: u64::MAX,
                avail_commit: u64::MAX,
                pager_pressure_level: 0,
            }
        };
        with_pool(|pool| pool.drain_idle_at(Instant::now(), cfg, pressure, &WARM_COUNTERS));
        maybe_log_warm_stats();
    }

    pub(super) fn release_under_pressure() {
        let cfg = live_config();
        if !cfg.enabled {
            return;
        }
        let pressure = current_pressure_sample();
        if is_memory_pressure(pressure) {
            with_pool(|pool| pool.release_for_pressure(&WARM_COUNTERS));
        }
    }

    pub(super) fn warm_stats() -> WarmStats {
        let (held_count, held_bytes) = {
            let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
            (pool.spares.len(), pool.bytes)
        };
        WarmStats {
            held_count,
            held_bytes,
            cap_bytes: effective_warm_cap(),
            hits: WARM_COUNTERS.hits.load(Ordering::Relaxed),
            misses: WARM_COUNTERS.misses.load(Ordering::Relaxed),
            pressure_releases: WARM_COUNTERS.pressure_releases.load(Ordering::Relaxed),
            pressure_released_bufs: WARM_COUNTERS.pressure_released_bufs.load(Ordering::Relaxed),
        }
    }

    /// Periodic 30-second status line emitted only when
    /// `XIAOHU_DSTORAGE_STAGING_WARM=1`.
    pub(super) fn maybe_log_warm_stats() {
        if !staging_warm_enabled() {
            return;
        }
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        static NEXT_MS: AtomicU64 = AtomicU64::new(10_000);
        let now = EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64;
        let next = NEXT_MS.load(Ordering::Relaxed);
        if now < next {
            return;
        }
        if NEXT_MS
            .compare_exchange(
                next,
                now.saturating_add(30_000),
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_err()
        {
            return;
        }
        let s = warm_stats();
        tracing::info!(
            warm_held_count = s.held_count,
            warm_held_mb = format_args!("{:.2}", s.held_bytes as f64 / (1024.0 * 1024.0)),
            warm_cap_mb = s.cap_bytes >> 20,
            hits = s.hits,
            misses = s.misses,
            pressure_releases = s.pressure_releases,
            pressure_released_bufs = s.pressure_released_bufs,
            "dstorage: warm staging buffers (XIAOHU_DSTORAGE_STAGING_WARM)"
        );
    }
}

/// Coalescing limits for `XIAOHU_FILE_READ_FAST=1`.
const COALESCE_MAX_GAP: u64 = 32 << 10;
const COALESCE_MAX_SPAN: usize = 1 << 20;
const COALESCE_MAX_WASTE: u64 = 128 << 10;

const GROUP_UNSTARTED: u8 = 0;
const GROUP_READING: u8 = 1;
const GROUP_READY: u8 = 2;
const GROUP_FALLBACK: u8 = 3;

/// [`CoalescedRead::picked`] once a worker has begun the read: picks count no
/// more, for good.
const GROUP_BEGUN: u32 = 1 << 31;

/// Total bytes currently held by live coalesced batch read buffers.
static COALESCED_LIVE_BYTES: AtomicU64 = AtomicU64::new(0);
/// Bytes of the groups a worker was given a member of and has not begun to read
/// ([`CoalescedRead::pick`]): they are about to be asked of the same budget.
static COALESCED_PICKED_BYTES: AtomicU64 = AtomicU64::new(0);
/// Workers that waited for another one's read of their group, and their
/// microseconds, since the start.
static GROUP_WAITS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// `XIAOHU_DSTORAGE_GROUP_SPREAD=1` (alias `VICTORY_DSTORAGE_GROUP_SPREAD`),
/// off by default: a worker is not given a member of a group another worker is
/// about to read, only one of a group nobody has yet, while the budget of the
/// groups' buffers has room for it. Without it only a read that has begun counts,
/// and the workers a batch wakes together all take members of its first group
/// and wait for the one read.
fn group_spread_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::on_either("XIAOHU_DSTORAGE_GROUP_SPREAD", "VICTORY_DSTORAGE_GROUP_SPREAD");
        if on {
            tracing::info!("dstorage: the readers of a batch begin with different groups (XIAOHU_DSTORAGE_GROUP_SPREAD=1)");
        }
        on
    })
}

fn coalesce_budget() -> u64 {
    if is_low_ram_host() {
        8 << 20
    } else {
        16 << 20
    }
}

fn try_reserve_coalesced_bytes(bytes: u64, budget: u64) -> bool {
    let mut cur = COALESCED_LIVE_BYTES.load(Ordering::Relaxed);
    loop {
        let Some(next) = cur.checked_add(bytes) else {
            return false;
        };
        if next > budget {
            return false;
        }
        match COALESCED_LIVE_BYTES.compare_exchange_weak(
            cur,
            next,
            Ordering::AcqRel,
            Ordering::Relaxed,
        ) {
            Ok(_) => return true,
            Err(actual) => cur = actual,
        }
    }
}

struct CoalescedBuf {
    buf: buffer_pool::PooledBuf,
    budget_held: u64,
}

impl Drop for CoalescedBuf {
    fn drop(&mut self) {
        if self.budget_held > 0 {
            COALESCED_LIVE_BYTES.fetch_sub(self.budget_held, Ordering::Relaxed);
        }
    }
}

struct CoalescedSlice {
    buf: Arc<CoalescedBuf>,
    start: usize,
    end: usize,
}

impl Deref for CoalescedSlice {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        &self.buf.buf[self.start..self.end]
    }
}

/// Shared extent read across multiple nearby requests to the same file within
/// a single submitted DirectStorage batch segment (`XIAOHU_FILE_READ_FAST=1`).
struct CoalescedRead {
    offset: u64,
    len: usize,
    sort_cost: u64,
    sort_id: u32,
    state: std::sync::atomic::AtomicU8,
    /// Workers that have a member and have not begun the read, or
    /// [`GROUP_BEGUN`]; only the choice of the next request looks at it, nobody
    /// waits for it ([`CoalescedRead::pick`]).
    picked: AtomicU32,
    remaining: AtomicUsize,
    inner: Mutex<Option<Arc<CoalescedBuf>>>,
    done: Condvar,
}

impl CoalescedRead {
    fn new(offset: u64, len: usize, members: usize, sort_cost: u64, sort_id: u32) -> Self {
        Self {
            offset,
            len,
            sort_cost,
            sort_id,
            state: std::sync::atomic::AtomicU8::new(GROUP_UNSTARTED),
            picked: AtomicU32::new(0),
            remaining: AtomicUsize::new(members),
            inner: Mutex::new(None),
            done: Condvar::new(),
        }
    }

    #[inline]
    fn is_reading(&self) -> bool {
        self.state.load(Ordering::Acquire) == GROUP_READING
    }

    #[inline]
    fn is_unstarted(&self) -> bool {
        self.state.load(Ordering::Acquire) == GROUP_UNSTARTED
    }

    /// A worker was given a member: if nobody reads the group yet, it will. The
    /// group's bytes count from the first such worker on.
    fn pick(&self) {
        let was = self
            .picked
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| (n != GROUP_BEGUN).then(|| n + 1));
        if was == Ok(0) {
            COALESCED_PICKED_BYTES.fetch_add(self.len as u64, Ordering::Relaxed);
        }
    }

    /// The worker is done with a member it was given ([`CoalescedRead::pick`]).
    /// Without a read begun by anybody the group is free again with the last
    /// such worker, not with the first: another one can be about to read it.
    fn unpick(&self) {
        let was = self
            .picked
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| (n != 0 && n != GROUP_BEGUN).then(|| n - 1));
        if was == Ok(1) {
            COALESCED_PICKED_BYTES.fetch_sub(self.len as u64, Ordering::Relaxed);
        }
    }

    /// The read has begun, and its buffer is counted as live or refused.
    fn begun(&self) {
        let was = self.picked.swap(GROUP_BEGUN, Ordering::AcqRel);
        if was != 0 && was != GROUP_BEGUN {
            COALESCED_PICKED_BYTES.fetch_sub(self.len as u64, Ordering::Relaxed);
        }
    }

    /// Whether a worker given a member now would wait for another one's read.
    fn is_anothers(&self) -> bool {
        self.is_reading() || (self.is_unstarted() && self.picked.load(Ordering::Acquire) != 0)
    }

    /// Whether the budget has room for the group if a worker began it now; a
    /// group begun over it is read piece by piece.
    fn has_room(&self, budget: u64) -> bool {
        !self.is_unstarted()
            || COALESCED_LIVE_BYTES
                .load(Ordering::Relaxed)
                .saturating_add(COALESCED_PICKED_BYTES.load(Ordering::Relaxed))
                .saturating_add(self.len as u64)
                <= budget
    }

    /// Releases one member's interest in this group; the last member drops the
    /// group's reference to its pooled buffer immediately.
    fn release_member(&self) {
        if self.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
            let dropped = self.inner.lock().unwrap_or_else(|e| e.into_inner()).take();
            drop(dropped);
        }
    }

    /// Reads the coalesced extent once (on the first worker to arrive) or waits
    /// for the leader to publish it, returning the caller's exact sub-slice.
    /// Returns `None` on budget saturation, I/O error, or leader panic so the
    /// caller falls back to its individual read path.
    fn get_slice(&self, file: &File, req_offset: u64, req_size: usize) -> Option<CoalescedSlice> {
        self.get_slice_with_budget(file, req_offset, req_size, coalesce_budget())
    }

    fn get_slice_with_budget(
        &self,
        file: &File,
        req_offset: u64,
        req_size: usize,
        budget: u64,
    ) -> Option<CoalescedSlice> {
        let rel_start = usize::try_from(req_offset.checked_sub(self.offset)?).ok()?;
        let rel_end = rel_start.checked_add(req_size)?;
        if rel_end > self.len {
            return None;
        }
        let mut state = self.state.load(Ordering::Acquire);
        if state == GROUP_UNSTARTED {
            match self.state.compare_exchange(
                GROUP_UNSTARTED,
                GROUP_READING,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    let reserved = try_reserve_coalesced_bytes(self.len as u64, budget);
                    self.begun();
                    if !reserved {
                        let _g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                        self.state.store(GROUP_FALLBACK, Ordering::Release);
                        self.done.notify_all();
                        return None;
                    }
                    struct LeaderGuard<'a> {
                        group: &'a CoalescedRead,
                        budget_held: u64,
                        armed: bool,
                    }
                    impl Drop for LeaderGuard<'_> {
                        fn drop(&mut self) {
                            if self.armed {
                                let _g = self.group.inner.lock().unwrap_or_else(|e| e.into_inner());
                                self.group.state.store(GROUP_FALLBACK, Ordering::Release);
                                COALESCED_LIVE_BYTES.fetch_sub(self.budget_held, Ordering::Relaxed);
                                self.group.done.notify_all();
                            }
                        }
                    }
                    let mut guard = LeaderGuard {
                        group: self,
                        budget_held: self.len as u64,
                        armed: true,
                    };
                    let Ok(mut buf) = buffer_pool::PooledBuf::try_take(self.len) else {
                        drop(guard);
                        return None;
                    };
                    let res = stats::timed(Phase::Read, || {
                        read_file_range(file, self.offset, &mut buf)
                    });
                    if res.is_ok() {
                        guard.armed = false;
                        let arc = Arc::new(CoalescedBuf {
                            buf,
                            budget_held: self.len as u64,
                        });
                        {
                            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                            *inner = Some(Arc::clone(&arc));
                            self.state.store(GROUP_READY, Ordering::Release);
                            self.done.notify_all();
                        }
                        return Some(CoalescedSlice {
                            buf: arc,
                            start: rel_start,
                            end: rel_end,
                        });
                    }
                    drop(guard);
                    return None;
                }
                Err(actual) => state = actual,
            }
        }
        if state == GROUP_FALLBACK {
            return None;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_reading() {
            let began = Instant::now();
            while self.is_reading() {
                inner = self.done.wait(inner).unwrap_or_else(|e| e.into_inner());
            }
            GROUP_WAITS[0].fetch_add(1, Ordering::Relaxed);
            GROUP_WAITS[1].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        if self.state.load(Ordering::Acquire) == GROUP_READY
            && let Some(arc) = inner.as_ref().map(Arc::clone)
        {
            return Some(CoalescedSlice {
                buf: arc,
                start: rel_start,
                end: rel_end,
            });
        }
        None
    }
}

/// Maximum capacity retained per worker TLS scratch slot (4 MiB) when
/// `XIAOHU_DSTORAGE_TLS_SCRATCH` is enabled (the default). Two slots (`Read` and
/// `Packed`) hold at most 8 MiB per worker. After 5 idle seconds regular readers
/// release slots over 256 KiB. A PC short of RAM or commit on return clears the
/// affected slot; a card short of memory does not.
/// Outliers above 4 MiB are dropped immediately after the request
/// finishes so a single large read never pins memory on the worker thread.
const SCRATCH_RETAIN_CAP: usize = 4 << 20;

#[cfg(test)]
thread_local! {
    static TEST_TLS_SCRATCH_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

fn tls_scratch_enabled_from(primary: Option<&std::ffi::OsStr>, alias: Option<&std::ffi::OsStr>) -> bool {
    xiaohu_core::switch::asked_either_in(
        "XIAOHU_DSTORAGE_TLS_SCRATCH",
        primary,
        "VICTORY_DSTORAGE_TLS_SCRATCH",
        alias,
    )
    .unwrap_or(true)
}

/// Bounded thread-local scratch buffers (`XIAOHU_DSTORAGE_TLS_SCRATCH`,
/// alias `VICTORY_DSTORAGE_TLS_SCRATCH`, default ON since 3.3.4; `=0` turns them off). When off, or when
/// `XIAOHU_DSTORAGE_STAGING_WARM=1` is active, DirectStorage uses the shared
/// `buffer_pool` (which tracks warm size classes and caps globally).
fn tls_scratch_enabled() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_TLS_SCRATCH_OVERRIDE.with(|c| c.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let primary = std::env::var_os("XIAOHU_DSTORAGE_TLS_SCRATCH");
        let alias = std::env::var_os("VICTORY_DSTORAGE_TLS_SCRATCH");
        let on = tls_scratch_enabled_from(primary.as_deref(), alias.as_deref());
        if on {
            tracing::info!(
                per_slot_cap_mb = SCRATCH_RETAIN_CAP >> 20,
                max_per_thread_mb = (SCRATCH_RETAIN_CAP * 2) >> 20,
                "dstorage: bounded thread-local scratch buffers enabled (XIAOHU_DSTORAGE_TLS_SCRATCH=1)"
            );
        }
        on
    })
}

fn tls_scratch_active() -> bool {
    tls_scratch_enabled() && !staging_warm_enabled()
}

/// Keep small buffers warm across pauses, but release streaming peaks
/// after a quiet interval even if the worker never gets another request.
const IDLE_SCRATCH_CAP: usize = 256 << 10;
const SCRATCH_IDLE: std::time::Duration = std::time::Duration::from_secs(5);

/// `XIAOHU_DSTORAGE_POOL_DRAIN` (alias `VICTORY_DSTORAGE_POOL_DRAIN`), on by
/// default: a worker that goes to sleep while the shared buffer pool holds
/// memory looks at it again after [`buffer_pool::IDLE_DRAIN`]. Without it (`0`)
/// a worker without large buffers of its own sleeps with no timer, and one
/// with them looks once, after 5 s, when the pool never counts as unused for
/// 30: the pool's 48 or 64 MiB stayed committed for good.
fn pool_drain_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_DSTORAGE_POOL_DRAIN", "VICTORY_DSTORAGE_POOL_DRAIN").unwrap_or(true)
    })
}

/// How long a worker with nothing to do sleeps before it looks at the spare
/// buffers: `idle` with `large` ones of its own; the pool's time while the
/// pool holds `pooled` bytes and `drain`; for as long as nobody wakes it
/// (`None`) otherwise.
fn idle_timer(large: bool, pooled: usize, drain: bool, idle: Duration) -> Option<Duration> {
    if large {
        Some(idle)
    } else {
        (drain && pooled > 0).then_some(buffer_pool::IDLE_DRAIN)
    }
}

fn visit_scratch(mut visit: impl FnMut(&mut Vec<u8>)) {
    ScratchSlot::Read.with(&mut visit);
    ScratchSlot::Packed.with(&mut visit);
    store::with_reader_scratch(visit);
}

fn has_large_scratch() -> bool {
    let mut large = false;
    visit_scratch(|buf| large |= buf.capacity() > IDLE_SCRATCH_CAP);
    large
}

#[derive(Clone, Copy, Debug)]
enum ScratchSlot {
    Read,
    Packed,
}

impl ScratchSlot {
    fn with<R>(self, f: impl FnOnce(&mut Vec<u8>) -> R) -> R {
        thread_local! {
            static READ_SCRATCH: std::cell::RefCell<Vec<u8>> =
                const { std::cell::RefCell::new(Vec::new()) };
            static PACKED_SCRATCH: std::cell::RefCell<Vec<u8>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        match self {
            Self::Read => READ_SCRATCH.with_borrow_mut(f),
            Self::Packed => PACKED_SCRATCH.with_borrow_mut(f),
        }
    }

    /// Releases both TLS scratch slots on the calling thread back to the OS.
    #[cfg(test)]
    fn clear_current_thread() {
        for slot in [Self::Read, Self::Packed] {
            slot.with(|buf| {
                *buf = Vec::new();
            });
        }
    }
}

#[derive(Debug)]
struct ScratchBuf {
    buf: Vec<u8>,
    len: usize,
    slot: ScratchSlot,
}

impl ScratchBuf {
    fn take(slot: ScratchSlot, len: usize) -> Result<Self, std::collections::TryReserveError> {
        Self::take_with(slot, len, Vec::try_reserve_exact)
    }

    fn take_with(
        slot: ScratchSlot,
        len: usize,
        reserve: impl FnOnce(&mut Vec<u8>, usize) -> Result<(), std::collections::TryReserveError>,
    ) -> Result<Self, std::collections::TryReserveError> {
        let buf = if (1..=SCRATCH_RETAIN_CAP).contains(&len) {
            slot.with(std::mem::take)
        } else {
            Vec::new()
        };
        // Own the taken buffer before growing it so a failed reservation
        // returns the warm allocation through the usual Drop path.
        let mut scratch = Self { buf, len: 0, slot };
        if scratch.buf.len() < len {
            let extra = len - scratch.buf.len();
            reserve(&mut scratch.buf, extra)?;
            scratch.buf.resize(len, 0);
        }
        scratch.len = len;
        Ok(scratch)
    }

    fn take_uninit(slot: ScratchSlot, needed: usize) -> Result<Self, std::collections::TryReserveError> {
        let buf = if (1..=SCRATCH_RETAIN_CAP).contains(&needed) {
            slot.with(std::mem::take)
        } else {
            Vec::new()
        };
        let mut scratch = Self { buf, len: 0, slot };
        scratch.buf.clear();
        if scratch.buf.capacity() < needed {
            scratch.buf.try_reserve_exact(needed)?;
        }
        Ok(scratch)
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.buf[..self.len]
    }

    #[inline]
    fn spare_capacity_mut(&mut self, needed: usize) -> &mut [std::mem::MaybeUninit<u8>] {
        debug_assert!(self.buf.is_empty() && self.buf.capacity() >= needed);
        &mut self.buf.spare_capacity_mut()[..needed]
    }

    /// Marks the first `len` bytes as initialized and live.
    ///
    /// # Safety
    /// `len <= self.buf.capacity()` and the first `len` bytes must have been initialized.
    #[inline]
    unsafe fn assume_init(&mut self, len: usize) {
        debug_assert!(len <= self.buf.capacity());
        // SAFETY: caller guarantees `0..len` are initialized and within capacity.
        unsafe { self.buf.set_len(len) };
        self.len = len;
    }

    fn truncate(&mut self, len: usize) {
        self.len = self.len.min(len);
    }
}

impl Deref for ScratchBuf {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.buf[..self.len]
    }
}

impl Drop for ScratchBuf {
    fn drop(&mut self) {
        let buf = std::mem::take(&mut self.buf);
        if buf.capacity() == 0 {
            return;
        }
        if buffer_pool::is_host_memory_pressure(buffer_pool::current_pressure_sample()) {
            self.slot.with(|cached| {
                *cached = Vec::new();
            });
            return;
        }
        if buf.capacity() <= SCRATCH_RETAIN_CAP {
            self.slot.with(|cached| {
                if cached.capacity() < buf.capacity() {
                    *cached = buf;
                }
            });
        }
    }
}

/// Source data for a compressed request: either borrowed directly from title
/// memory, held in a pooled scratch buffer, held in a bounded thread-local
/// scratch buffer (`XIAOHU_DSTORAGE_TLS_SCRATCH=1`), or sliced out of a
/// coalesced batch read buffer.
enum SourceBytes {
    Borrowed(&'static [u8]),
    Pooled(buffer_pool::PooledBuf),
    Scratch(ScratchBuf),
    Coalesced(CoalescedSlice),
}

impl Deref for SourceBytes {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        match self {
            Self::Borrowed(s) => s,
            Self::Pooled(p) => p,
            Self::Scratch(b) => b,
            Self::Coalesced(c) => c,
        }
    }
}

/// Whether fast zero-alloc strip-streaming BCPack (`xiaohu_formats::bcpack::fast`)
/// is enabled. Enabled by default (`VICTORY_BCPACK_FAST=0` / `XIAOHU_BCPACK_FAST=0`
/// falls back to baseline `bcpack::decode`).
fn bcpack_fast_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::asked_either("XIAOHU_BCPACK_FAST", "VICTORY_BCPACK_FAST").unwrap_or(true);
        tracing::debug!(on, "dstorage: fast zero-alloc BCPack decoder (VICTORY_BCPACK_FAST)");
        on
    })
}

/// Opt-in `fast-bcpack` crate decoder (`XIAOHU_BCPACK_CRATE=1` / `VICTORY_BCPACK_CRATE=1`,
/// default OFF). When enabled, BC1/3/4/5/6/7 requests decode through `fast-bcpack` instead
/// of the in-tree fast decoder (BC2 still uses the in-tree fast decoder).
pub(super) fn bcpack_crate_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("XIAOHU_BCPACK_CRATE")
            .or_else(|_| std::env::var("VICTORY_BCPACK_CRATE"))
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"));
        if on {
            tracing::info!("dstorage: opt-in fast-bcpack crate decoder enabled (XIAOHU_BCPACK_CRATE=1)");
        }
        on
    })
}

/// Optional 2-stage parallel strip handoff for large BCPack textures (`>= 2,048` blocks)
/// under `VICTORY_DSTORAGE_MT=1` (off by default).
fn bcpack_mt_pipeline_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("XIAOHU_DSTORAGE_MT")
            .or_else(|_| std::env::var("VICTORY_DSTORAGE_MT"))
            .ok()
            .is_some_and(|v| v.trim() == "1");
        if on {
            tracing::info!("dstorage: 2-stage parallel BCPack strip pipeline enabled (VICTORY_DSTORAGE_MT=1)");
        }
        on
    })
}

/// Lightweight dedicated helper thread for Stage-B strip reconstruction when
/// `VICTORY_DSTORAGE_MT=1` is enabled (never blocks or deadlocks the main dstorage pool).
fn try_dispatch_strip(task: Box<dyn FnOnce() + Send>) -> Result<(), Box<dyn FnOnce() + Send>> {
    struct Slot {
        busy: AtomicBool,
        tx: std::sync::mpsc::SyncSender<Box<dyn FnOnce() + Send>>,
    }
    static HELPER: OnceLock<Option<Slot>> = OnceLock::new();
    let Some(slot) = HELPER.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Box<dyn FnOnce() + Send>>(1);
        std::thread::Builder::new()
            .name("xiaohu-bcpack-strip".into())
            .spawn(move || {
                xiaohu_core::threads::hint_background();
                #[cfg(windows)]
                {
                    use windows_sys::Win32::System::Threading::{
                        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
                    };
                    // SAFETY: this thread's own priority.
                    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
                }
                while let Ok(job) = rx.recv() {
                    job();
                }
            })
            .ok()
            .map(|_| Slot {
                busy: AtomicBool::new(false),
                tx,
            })
    }) else {
        return Err(task);
    };
    if slot
        .busy
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return Err(task);
    }
    let busy_ptr = &slot.busy as *const AtomicBool as usize;
    let wrapped: Box<dyn FnOnce() + Send> = Box::new(move || {
        struct Clear(usize);
        impl Drop for Clear {
            fn drop(&mut self) {
                // SAFETY: `HELPER` lives for `'static`.
                let flag = unsafe { &*(self.0 as *const AtomicBool) };
                flag.store(false, Ordering::Release);
            }
        }
        let _clear = Clear(busy_ptr);
        task();
    });
    match slot.tx.try_send(wrapped) {
        Ok(()) => Ok(()),
        Err(std::sync::mpsc::TrySendError::Full(job) | std::sync::mpsc::TrySendError::Disconnected(job)) => {
            slot.busy.store(false, Ordering::Release);
            Err(job)
        }
    }
}

/// The title asks for 32 MiB and stops if this fails.
extern "system" fn set_staging_buffer_size(_: Factory, size: u32) -> HRESULT {
    let effective = staging_override().unwrap_or_else(|| {
        let req = u64::from(size);
        staging_cap().map_or(req, |cap| req.min(cap))
    });
    tracing::debug!(requested = size, effective, "dstorage: staging buffer size");
    if let Some(scheduler) = scheduler() {
        scheduler.lock().staging = effective;
    }
    S_OK
}

fn text(name: *const c_char) -> String {
    if name.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated name from the title.
    unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

static FACTORY_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),            // 0x18 (2020: queue creation)
    open_file as *const (),               // 0x20
    create_status_array as *const (),     // 0x28
    missing::<6> as *const (),            // 0x30 (2020: CPU affinity)
    missing::<7> as *const (),            // 0x38 (2020: debug flags)
    set_staging_buffer_size as *const (), // 0x40
    missing::<9> as *const (),
    create_queue as *const (), // 0x50
    missing::<11> as *const (),
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

// Files and per-worker handle pool.

static EXTRA_HANDLES_LIVE: AtomicUsize = AtomicUsize::new(0);
static EXTRA_HANDLES_PEAK: AtomicUsize = AtomicUsize::new(0);
static EXTRA_HANDLES_OPENED: AtomicU64 = AtomicU64::new(0);
static EXTRA_HANDLES_FAILED: AtomicU64 = AtomicU64::new(0);
static OPEN_FILES_LIVE: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
pub(super) struct HandleStats {
    pub(super) live: usize,
    pub(super) peak: usize,
    pub(super) opened: u64,
    pub(super) failed: u64,
    pub(super) files_open: usize,
}

pub(super) fn handle_stats() -> HandleStats {
    HandleStats {
        live: EXTRA_HANDLES_LIVE.load(Ordering::Relaxed),
        peak: EXTRA_HANDLES_PEAK.load(Ordering::Relaxed),
        opened: EXTRA_HANDLES_OPENED.load(Ordering::Relaxed),
        failed: EXTRA_HANDLES_FAILED.load(Ordering::Relaxed),
        files_open: OPEN_FILES_LIVE.load(Ordering::Relaxed),
    }
}

/// Parses `XIAOHU_DSTORAGE_OWN_HANDLES` / `VICTORY_DSTORAGE_OWN_HANDLES`.
/// Default is off (`Ok(false)`); returns `Err(raw)` for unrecognized values.
fn parse_own_handles(raw: Option<&str>) -> Result<bool, &str> {
    let Some(v) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(false);
    };
    if v.eq_ignore_ascii_case("0")
        || v.eq_ignore_ascii_case("off")
        || v.eq_ignore_ascii_case("false")
        || v.eq_ignore_ascii_case("no")
    {
        Ok(false)
    } else if v.eq_ignore_ascii_case("1")
        || v.eq_ignore_ascii_case("on")
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("yes")
    {
        Ok(true)
    } else {
        Err(v)
    }
}

fn log_own_handles_status_once(enabled: bool, seeks: Option<bool>, reason: &str) {
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| {
        if enabled {
            tracing::info!(
                enabled = true,
                seek_penalty = ?seeks,
                cap_per_file = max_readers_per_file(),
                "dstorage: per-worker file handles enabled ({reason}; XIAOHU_DSTORAGE_OWN_HANDLES=1)"
            );
        } else {
            tracing::info!(
                enabled = false,
                seek_penalty = ?seeks,
                reason,
                "dstorage: per-worker file handles disabled ({reason}; XIAOHU_DSTORAGE_OWN_HANDLES=1 enables)"
            );
        }
    });
}

/// Whether workers read archives through their own reopened synchronous handles
/// (`ReOpenFile`) on drives without a seek penalty. Read once at start; default
/// OFF (the single overlapped handle path already reads concurrently). Set
/// `XIAOHU_DSTORAGE_OWN_HANDLES=1` (alias `VICTORY_DSTORAGE_OWN_HANDLES=1`) to
/// opt in.
fn own_handles_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_DSTORAGE_OWN_HANDLES")
            .or_else(|_| std::env::var("VICTORY_DSTORAGE_OWN_HANDLES"))
            .ok();
        let was_set = raw.as_deref().is_some_and(|s| !s.trim().is_empty());
        match parse_own_handles(raw.as_deref()) {
            Ok(on) => {
                if !on {
                    let reason = if was_set { "switched off" } else { "default off" };
                    log_own_handles_status_once(false, None, reason);
                }
                on
            }
            Err(bad) => {
                tracing::warn!(
                    value = bad,
                    "dstorage: unrecognized XIAOHU_DSTORAGE_OWN_HANDLES value; using default off"
                );
                log_own_handles_status_once(false, None, "default off");
                false
            }
        }
    })
}

/// Periodic handle-count line (first at 10 s, then every 30 s) in all builds.
fn maybe_log_handle_stats() {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    static NEXT_MS: AtomicU64 = AtomicU64::new(10_000);
    let now = EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let next = NEXT_MS.load(Ordering::Relaxed);
    if now < next {
        return;
    }
    if NEXT_MS
        .compare_exchange(next, now.saturating_add(30_000), Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let s = handle_stats();
    tracing::info!(
        extra_live = s.live,
        extra_peak = s.peak,
        reopened = s.opened,
        reopen_failed = s.failed,
        files_open = s.files_open,
        cap_per_file = max_readers_per_file(),
        "dstorage: file handles"
    );
}

/// Maximum number of reopened handles a single `File` may hold open at once
/// (equals the configured DirectStorage worker count).
fn max_readers_per_file() -> usize {
    configured_worker_count()
}

/// A reopened read-only synchronous handle owned by a [`File`]'s reader pool.
/// Dropping closes the OS handle and decrements both per-file and process-wide
/// live handle counters.
struct ReaderHandle {
    file: std::fs::File,
    file_live: Arc<AtomicUsize>,
}

impl Drop for ReaderHandle {
    fn drop(&mut self) {
        self.file_live.fetch_sub(1, Ordering::AcqRel);
        EXTRA_HANDLES_LIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

struct File {
    file: std::fs::File,
    /// True when `file` was opened with `FILE_FLAG_OVERLAPPED` (default when
    /// `XIAOHU_DSTORAGE_OWN_HANDLES` is unset or `0`).
    overlapped: bool,
    /// Handles the workers read through, reopened from `file` and given
    /// back after each read. A synchronous handle runs one read at a time,
    /// so workers sharing `file` would wait for each other's reads.
    readers: Mutex<Vec<ReaderHandle>>,
    /// Upper bound on reopened handles alive for this file (worker count).
    max_readers: usize,
    /// Reopened handles currently alive for this file (checked out + pooled).
    live_readers: Arc<AtomicUsize>,
    /// No more handles are opened: switched off, `file` is on a drive that
    /// seeks (or one the host can't tell), or the host refused to reopen it.
    /// Reads that find `readers` empty go through `file`, one at a time.
    no_readers: AtomicBool,
    /// What the decoded-result store knows it by (`None`: its size and
    /// time could not be read; nothing of it is stored).
    id: Option<store::FileId>,
    /// The file's length, seeded from `FileId::size` on open when available or
    /// asked of the host once at the first read ([`File::len`]). Opened with
    /// `GENERIC_READ` + `FILE_SHARE_READ` only (no write sharing), so the
    /// length stays fixed while open.
    len: std::sync::OnceLock<u64>,
}

impl Drop for File {
    fn drop(&mut self) {
        OPEN_FILES_LIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

impl File {
    /// `seeks`: whether the drive under `file` pays for seeks (`None`: the
    /// host can't tell). Reads go side by side only where it's known not to.
    fn new(file: std::fs::File, seeks: Option<bool>, id: Option<store::FileId>) -> Self {
        Self::new_with_cap(file, seeks, id, max_readers_per_file())
    }

    fn new_with_cap(
        file: std::fs::File,
        seeks: Option<bool>,
        id: Option<store::FileId>,
        max_readers: usize,
    ) -> Self {
        OPEN_FILES_LIVE.fetch_add(1, Ordering::Relaxed);
        let len = std::sync::OnceLock::new();
        if let Some(size) = id.as_ref().map(store::FileId::size) {
            let _ = len.set(size);
        }
        File {
            file,
            overlapped: false,
            readers: Mutex::new(Vec::new()),
            max_readers,
            live_readers: Arc::new(AtomicUsize::new(0)),
            no_readers: AtomicBool::new(seeks != Some(false) || max_readers == 0),
            id,
            len,
        }
    }

    fn new_overlapped(file: std::fs::File, id: Option<store::FileId>) -> Self {
        OPEN_FILES_LIVE.fetch_add(1, Ordering::Relaxed);
        let len = std::sync::OnceLock::new();
        if let Some(size) = id.as_ref().map(store::FileId::size) {
            let _ = len.set(size);
        }
        File {
            file,
            overlapped: true,
            readers: Mutex::new(Vec::new()),
            max_readers: 0,
            live_readers: Arc::new(AtomicUsize::new(0)),
            no_readers: AtomicBool::new(true),
            id,
            len,
        }
    }

    /// The file's length: seeded from `FileId` or asked of the host at the
    /// first read and kept. The title's files are read-only archives, the same
    /// length while open; under Wine each metadata call is a wineserver round
    /// trip that storage workers queue on.
    fn len(&self) -> std::io::Result<u64> {
        if let Some(&len) = self.len.get() {
            return Ok(len);
        }
        let len = self.file.metadata()?.len();
        Ok(*self.len.get_or_init(|| len))
    }

    /// A handle of its own for one read: a returned one, else `file`
    /// reopened (`None` if disabled, at cap, or the host refuses; read through
    /// `file` then).
    fn reader(&self) -> Option<ReaderHandle> {
        if self.live_readers.load(Ordering::Relaxed) == 0 && self.no_readers.load(Ordering::Relaxed)
        {
            return None;
        }
        if let Some(reader) = self
            .readers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop()
        {
            return Some(reader);
        }
        if self.no_readers.load(Ordering::Relaxed) {
            return None;
        }
        let mut current = self.live_readers.load(Ordering::Relaxed);
        loop {
            if current >= self.max_readers {
                return None;
            }
            match self.live_readers.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, ReOpenFile};
        const GENERIC_READ: u32 = 0x8000_0000;
        // SAFETY: `file` is an open handle; the new one is ours alone.
        let handle = unsafe {
            ReOpenFile(
                self.file.as_raw_handle(),
                GENERIC_READ,
                FILE_SHARE_READ,
                0,
            )
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            self.live_readers.fetch_sub(1, Ordering::Release);
            EXTRA_HANDLES_FAILED.fetch_add(1, Ordering::Relaxed);
            let error = std::io::Error::last_os_error();
            if !self.no_readers.swap(true, Ordering::Relaxed) {
                tracing::debug!(%error, "dstorage: reopening a file failed");
                static REOPEN_FAILED_LOGGED: std::sync::Once = std::sync::Once::new();
                REOPEN_FAILED_LOGGED.call_once(|| {
                    tracing::info!(
                        enabled = false,
                        reason = "reopen failed",
                        %error,
                        "dstorage: per-worker file handles fell back to primary handle (reopen failed)"
                    );
                });
            }
            return None;
        }
        let live = EXTRA_HANDLES_LIVE.fetch_add(1, Ordering::Relaxed) + 1;
        EXTRA_HANDLES_PEAK.fetch_max(live, Ordering::Relaxed);
        EXTRA_HANDLES_OPENED.fetch_add(1, Ordering::Relaxed);
        // SAFETY: a handle we just opened and nobody else owns.
        let file = unsafe { std::fs::File::from_raw_handle(handle) };
        Some(ReaderHandle {
            file,
            file_live: Arc::clone(&self.live_readers),
        })
    }

    fn return_reader(&self, reader: ReaderHandle) {
        let mut pool = self.readers.lock().unwrap_or_else(|e| e.into_inner());
        if pool.len() < self.max_readers {
            pool.push(reader);
        }
        // Otherwise `reader` drops here, closing the handle and decrementing live counters.
    }
}

/// [`seek_penalty`] of the first file the title opened: its files lie
/// together.
static TITLE_DRIVE: OnceLock<Option<bool>> = OnceLock::new();

/// Whether packed (BCPack) reads that lie close together are read in one piece
/// like the others ([`coalesce_and_sort_segment`]), if the store has not their
/// result. `XIAOHU_DSTORAGE_JOIN_PACKED` (alias `VICTORY_DSTORAGE_JOIN_PACKED`):
/// off until it has been run. Meant for a hard disk, where each read for itself
/// costs a move of the heads (4 to 5 MB/s with 32 KiB a read, 22 to 31 with
/// 256 KiB). On an SSD the gain is not known.
fn joins_packed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let joins = joins_packed_for(xiaohu_core::switch::asked_either(
            "XIAOHU_DSTORAGE_JOIN_PACKED",
            "VICTORY_DSTORAGE_JOIN_PACKED",
        ));
        if joins {
            tracing::info!("dstorage: packed reads that lie close together are joined (XIAOHU_DSTORAGE_JOIN_PACKED)");
        }
        joins
    })
}

/// [`joins_packed`] of what the switch says, on whatever drive.
fn joins_packed_for(asked: Option<bool>) -> bool {
    asked.unwrap_or(false)
}

fn note_title_drive(file: &std::fs::File) {
    TITLE_DRIVE.get_or_init(|| {
        let seeks = seek_penalty(file);
        xiaohu_gpu::storage_drive(seeks);
        seeks
    });
}

/// Whether the drive under `file` pays for seeks (a spinning disk), where
/// reads side by side could cost more seeks than they save. `None` if the
/// host can't tell.
fn seek_penalty(file: &std::fs::File) -> Option<bool> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFinalPathNameByHandleW, OPEN_EXISTING,
        VOLUME_NAME_GUID,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
        STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
    };
    // `\\?\Volume{...}\the\path`: the volume is the part before the 4th `\`.
    let mut path = vec![0u16; 512];
    loop {
        // SAFETY: `path` holds `path.len()` characters.
        let n = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                path.as_mut_ptr(),
                path.len() as u32,
                VOLUME_NAME_GUID,
            )
        } as usize;
        match n {
            0 => return None,
            n if n >= path.len() => path.resize(n + 1, 0),
            n => break path.truncate(n),
        }
    }
    let end = path
        .iter()
        .enumerate()
        .filter(|&(_, &c)| c == u16::from(b'\\'))
        .nth(3)?
        .0;
    path.truncate(end);
    path.push(0);
    // SAFETY: a NUL-terminated path; no access is asked, only queries.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: a handle we just opened and nobody else owns; closed on drop.
    let volume = unsafe { std::fs::File::from_raw_handle(handle) };
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut answer = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut size = 0u32;
    // SAFETY: both buffers are the sizes passed; the call is synchronous.
    let ok = unsafe {
        DeviceIoControl(
            volume.as_raw_handle(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const query).cast(),
            size_of_val(&query) as u32,
            (&raw mut answer).cast(),
            size_of_val(&answer) as u32,
            &mut size,
            std::ptr::null_mut(),
        )
    };
    (ok != 0 && size as usize >= size_of_val(&answer)).then_some(answer.IncursSeekPenalty)
}

static FILE_VTABLE: Methods<8> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<File> as *const (),
    release::<File> as *const (),
    missing::<3> as *const (),
    missing::<4> as *const (),
    missing::<5> as *const (),
    missing::<6> as *const (),
    missing::<7> as *const (),
]);

// Status arrays.

struct StatusArray {
    entries: Box<[AtomicI32]>,
    /// First pending poll timestamps when `XIAOHU_DSTORAGE_BARRIER_PRIO=1`;
    /// empty when off (zero allocation and zero clock reads).
    /// Odd values are unique unpolled generation tokens; even non-zero values
    /// are `clock_us << 1`.
    first_poll: Box<[AtomicU64]>,
}

impl StatusArray {
    fn new(capacity: usize, track_polls: bool) -> Self {
        let poll_len = if track_polls { capacity } else { 0 };
        Self {
            entries: (0..capacity).map(|_| AtomicI32::new(S_OK)).collect(),
            first_poll: (0..poll_len).map(|_| AtomicU64::new(0)).collect(),
        }
    }

    fn begin(&self, index: usize) -> bool {
        let Some(entry) = self.entries.get(index) else {
            return false;
        };
        if let Some(first) = self.first_poll.get(index) {
            static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
            let token = NEXT_TOKEN.fetch_add(2, Ordering::Relaxed) | 1;
            first.store(token, Ordering::Release);
        }
        entry.store(E_PENDING, Ordering::Release);
        true
    }

    fn result_with_clock(&self, index: usize, now: impl FnOnce() -> u64) -> HRESULT {
        let Some(entry) = self.entries.get(index) else {
            return E_INVALIDARG;
        };
        let Some(first) = self.first_poll.get(index) else {
            return entry.load(Ordering::Acquire);
        };
        let token = first.load(Ordering::Acquire);
        let result = entry.load(Ordering::Acquire);
        if result == E_PENDING && (token & 1) != 0 {
            let stamped = now().max(1) << 1;
            if first
                .compare_exchange(token, stamped, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                sched_counters::BARRIER_POLLS_STAMPED.fetch_add(1, Ordering::Relaxed);
            }
        }
        result
    }
}

/// Monotonic microsecond clock (>= 1) shared by `XIAOHU_DSTORAGE_BARRIER_PRIO`
/// and `XIAOHU_DSTORAGE_LAND_PROTECT`. Never called when both switches are off.
fn dstorage_clock_us() -> u64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    1 + ORIGIN.get_or_init(Instant::now).elapsed().as_micros() as u64
}

type Array = *mut Instance<StatusArray>;

/// The result of the requests before entry `index`: pending, the first
/// failure, or success.
extern "system" fn status_result(this: Array, index: u32) -> HRESULT {
    // SAFETY: an array we created and the title still holds.
    unsafe { &*this }
        .state
        .result_with_clock(index as usize, dstorage_clock_us)
}

/// The title polls this (entry 0, a `Sleep(1)` loop) and never
/// reads the result itself.
extern "system" fn is_complete(this: Array, index: u32) -> bool {
    status_result(this, index) != E_PENDING
}

static STATUS_VTABLE: Methods<5> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<StatusArray> as *const (),
    release::<StatusArray> as *const (),
    is_complete as *const (),   // 0x18
    status_result as *const (), // 0x20
]);

// Queues.

/// A queue object: its lane in the scheduler.
struct Queue {
    id: u64,
}

impl Drop for Queue {
    fn drop(&mut self) {
        close_lane(self.id);
    }
}

type QueueRef = *const Instance<Queue>;

/// Every queue's requests, run by a pool of workers.
struct Scheduler {
    lanes: Mutex<Lanes>,
    /// Requests to start, or staging space freed.
    work: Condvar,
    /// A request finished (for full queues and `close`).
    finished: Condvar,
    /// Number of worker threads started in the pool.
    workers: AtomicUsize,
    /// Requests the usual workers have no hands for ([`work_spare`]).
    spare: Condvar,
    /// Number of spare readers started (`XIAOHU_LOAD_BOOST=1`; else none).
    spares: AtomicUsize,
}

/// Priority weights per class (low, normal, high and real-time), as the
/// console's: about 10x per level, counted against request sizes.
const PRIORITY_CLASSES: usize = 4;
const COST: [u64; PRIORITY_CLASSES] = [1000, 100, 10, 1];
/// The console's default staging buffer.
const STAGING: u64 = 32 << 20;
/// Maximum smaller requests that may bypass a blocked minimum-virtual-time
/// winner before `Lanes::start` pauses bypasses so in-flight staging drains.
const MAX_HOL_BYPASS: usize = 4;

/// `XIAOHU_DSTORAGE_BARRIER_PRIO=1`: only preempt among realtime lanes when a
/// barrier has been polled for at least 50 ms and has at most 32 reads left.
/// Yield back to weighted round robin at least every fourth turn.
const BARRIER_POLL_AGE_US: u64 = 50_000;
const BARRIER_TAIL_READS: usize = 32;
const MAX_BARRIER_OVERRIDES: u8 = 3;

/// `XIAOHU_DSTORAGE_LAND_PROTECT=1`: queue-age thresholds before the primary
/// worker raises to `THREAD_PRIORITY_NORMAL` across synchronous `mips::landed`.
const LAND_PROTECT_AGE_US: u64 = 25_000;
const LAND_PROTECT_HIGH_AGE_US: u64 = 8_000;

mod sched_counters {
    use std::sync::atomic::{AtomicBool, AtomicU64};

    pub(super) static BARRIER_POLLS_STAMPED: AtomicU64 = AtomicU64::new(0);
    pub(super) static BARRIER_TAIL_OVERRIDES: AtomicU64 = AtomicU64::new(0);
    pub(super) static BARRIER_FAIRNESS_YIELDS: AtomicU64 = AtomicU64::new(0);
    pub(super) static BARRIER_INFO_LOGGED: AtomicBool = AtomicBool::new(false);

    pub(super) static GROUP_WAITS_SAID: AtomicU64 = AtomicU64::new(0);

    pub(super) static LAND_AGED_CHECKED: AtomicU64 = AtomicU64::new(0);
    pub(super) static LAND_PROTECTED: AtomicU64 = AtomicU64::new(0);
    pub(super) static LAND_MAX_AGE_US: AtomicU64 = AtomicU64::new(0);
    pub(super) static LAND_INFO_LOGGED: AtomicBool = AtomicBool::new(false);
}

/// `XIAOHU_DSTORAGE_LATENESS` (alias `VICTORY_DSTORAGE_LATENESS`, default off):
/// a measurement, how long after the title's Submit its reads are done. That is
/// how late streamed textures and geometry come, which no figure of the frames
/// shows.
fn measures_lateness() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on_either("XIAOHU_DSTORAGE_LATENESS", "VICTORY_DSTORAGE_LATENESS"))
}

/// Of the reads done since the last line.
struct Lateness(Mutex<LatenessTotals>);

#[derive(Default)]
struct LatenessTotals {
    reads: u64,
    sum_us: u64,
    over_100: u64,
    over_500: u64,
    longest: u64,
}

impl Lateness {
    const fn new() -> Self {
        Self(Mutex::new(LatenessTotals { reads: 0, sum_us: 0, over_100: 0, over_500: 0, longest: 0 }))
    }

    fn add(&self, us: u64) {
        let mut totals = self.0.lock().unwrap_or_else(|e| e.into_inner());
        totals.reads += 1;
        totals.sum_us += us;
        totals.over_100 += u64::from(us > 100_000);
        totals.over_500 += u64::from(us > 500_000);
        totals.longest = totals.longest.max(us);
    }

    fn take_totals(&self) -> LatenessTotals {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// The line's words, and a new beginning; `None` where nothing was read.
    fn take(&self) -> Option<String> {
        let LatenessTotals { reads, sum_us: sum, over_100, over_500, longest } = self.take_totals();
        (reads > 0).then(|| {
            format!(
                "{reads} reads, {:.1} ms after their submission on average, {over_100} over 100 ms, {over_500} over 500 ms, the longest {:.0} ms",
                sum as f64 / reads as f64 / 1e3,
                longest as f64 / 1e3
            )
        })
    }
}

static LATENESS: Lateness = Lateness::new();

fn report_scheduling_summaries() {
    use std::sync::atomic::Ordering::Relaxed;
    if measures_lateness()
        && let Some(words) = LATENESS.take()
    {
        tracing::info!("dstorage: done since the last line: {words} (XIAOHU_DSTORAGE_LATENESS)");
    }
    if xiaohu_gpu::dstorage_barrier_prio() {
        let polls_stamped = sched_counters::BARRIER_POLLS_STAMPED.load(Relaxed);
        let tail_overrides = sched_counters::BARRIER_TAIL_OVERRIDES.load(Relaxed);
        let fairness_yields = sched_counters::BARRIER_FAIRNESS_YIELDS.load(Relaxed);
        if (polls_stamped > 0 || tail_overrides > 0)
            && !sched_counters::BARRIER_INFO_LOGGED.swap(true, Relaxed)
        {
            tracing::info!(
                polls_stamped,
                tail_overrides,
                fairness_yields,
                "dstorage (XIAOHU_DSTORAGE_BARRIER_PRIO): polled realtime barrier-tail priority active"
            );
        } else if polls_stamped > 0 || tail_overrides > 0 {
            tracing::debug!(
                polls_stamped,
                tail_overrides,
                fairness_yields,
                "dstorage (XIAOHU_DSTORAGE_BARRIER_PRIO): polled realtime barrier-tail stats"
            );
        }
    }
    if xiaohu_gpu::dstorage_land_protect() {
        let aged_checked = sched_counters::LAND_AGED_CHECKED.load(Relaxed);
        let protected_landings = sched_counters::LAND_PROTECTED.load(Relaxed);
        let max_age_ms = sched_counters::LAND_MAX_AGE_US.load(Relaxed) as f64 / 1000.0;
        if (aged_checked > 0 || protected_landings > 0)
            && !sched_counters::LAND_INFO_LOGGED.swap(true, Relaxed)
        {
            tracing::info!(
                aged_checked,
                protected_landings,
                max_age_ms = format_args!("{max_age_ms:.1}"),
                "dstorage (XIAOHU_DSTORAGE_LAND_PROTECT): aged mip-landing priority protection active"
            );
        } else if aged_checked > 0 || protected_landings > 0 {
            tracing::debug!(
                aged_checked,
                protected_landings,
                max_age_ms = format_args!("{max_age_ms:.1}"),
                "dstorage (XIAOHU_DSTORAGE_LAND_PROTECT): aged mip-landing stats"
            );
        }
    }
    let waits = GROUP_WAITS[0].load(Relaxed);
    if waits > sched_counters::GROUP_WAITS_SAID.swap(waits, Relaxed) {
        tracing::debug!(
            waits,
            waited_ms = GROUP_WAITS[1].load(Relaxed) / 1000,
            spread = group_spread_enabled(),
            "dstorage: readers that waited for another one's read of their group, since the start (XIAOHU_DSTORAGE_GROUP_SPREAD)"
        );
    }
    store::report_zlib_lru_summary();
}

#[derive(Clone, Copy)]
struct BlockedWinner {
    lane: u64,
    seq: u64,
    bypasses: usize,
}

/// Whether submitted batch segments are sorted Longest-Processing-Time first
/// (costliest/largest reads first within each segment between status/fence
/// markers). Enabled by default; `VICTORY_DSTORAGE_LPT=0` or
/// `XIAOHU_DSTORAGE_LPT=0` restores FIFO enqueue order.
fn lpt_batch_sort_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_DSTORAGE_LPT", "VICTORY_DSTORAGE_LPT").unwrap_or(true)
    })
}

/// Estimated relative worker cost of a read request (roughly nanoseconds on a
/// reference core) for LPT batch scheduling. Prioritizes heavy BCPack
/// decompression (especially BC7/BC6H) and larger reads so big textures start
/// immediately instead of tail-stalling batch completion.
fn read_cost(request: &Request) -> u64 {
    let options = request.options;
    let io_cost = if options & MEMORY_SOURCE != 0 {
        0
    } else {
        2 * u64::from(request.source_size) + 50_000
    };
    // Approximate picoseconds per output byte for each decompression path.
    let per_byte_ps = match ((options & BCPACK) >> 1, options & ZLIB != 0) {
        (0, true) => 1_200,
        (0, false) => 100,
        (bc, zlib) => {
            let bc_ps = match bc {
                1 | 4 => 4_100,
                3 | 5 => 4_500,
                _ => 7_400,
            };
            bc_ps + if zlib { 800 } else { 0 }
        }
    };
    io_cost + u64::from(request.destination_size) * per_byte_ps / 1000
}

struct Lanes {
    lanes: HashMap<u64, Lane>,
    destinations: destinations::Destinations,
    next_id: u64,
    /// Submission order over all queues.
    next_seq: u64,
    /// Bytes of staging held by running requests, and the limit.
    staged: u64,
    staging: u64,
    /// A start waited for staging space since the last finish.
    starved: bool,
    /// Threads currently waiting on `Scheduler::finished` (`close_lane` or full queue).
    finished_waiters: usize,
    /// Workers currently sleeping on `Scheduler::work` (tracked under the lanes mutex).
    idle_workers: usize,
    /// Blocked minimum-virtual-time winner and its bypass count for HoL fairness.
    blocked: Option<BlockedWinner>,
    /// Weighted round robin: each class's virtual time (bytes × cost), and
    /// the time of the last start; within a class, the lane clock of the
    /// last start.
    clock: [u64; PRIORITY_CLASSES],
    now: u64,
    lane_now: [u64; PRIORITY_CLASSES],
    /// Sort reads costliest-first within each batch segment between status markers.
    lpt: bool,
    /// Opt-in (`XIAOHU_DSTORAGE_BARRIER_PRIO=1`): prioritize polled realtime barrier tails.
    barrier_prio: bool,
    /// Consecutive barrier-tail overrides taken; capped at [`MAX_BARRIER_OVERRIDES`].
    barrier_overrides: u8,
    /// Opt-in (`XIAOHU_DSTORAGE_LAND_PROTECT=1`): stamp submission time for aged mip landings.
    land_protect: bool,
    /// [`group_spread_enabled`].
    spread: bool,
}

/// A queue's requests in the scheduler.
struct Lane {
    class: usize,
    capacity: usize,
    /// Bytes started, for round robin among the lanes of a class.
    clock: u64,
    /// Enqueued, not yet submitted.
    unsubmitted: Vec<Command>,
    /// Submitted, by sequence number: reads not started (with when they
    /// were submitted, and their destination: [`Command::Read`]), status
    /// entries not written, reads running, and failures not yet reported.
    reads: VecDeque<(u64, QueuedRequest, Stamp, Option<Destination>)>,
    statuses: VecDeque<(u64, Status)>,
    /// Reads running, each with its destination range if it names an
    /// address ([`Request::address_destination`]). Reuses its queue storage
    /// when a lane's last running read finishes.
    running: completion::RunningReads,
    failures: BTreeMap<u64, HRESULT>,
    closed: bool,
}

// SAFETY: requests point into title memory and our own objects; file sources
// and status arrays count their references atomically, and title buffers stay
// valid until the title has seen them complete.
unsafe impl Send for Lane {}

/// A read a worker runs.
struct Job {
    lane: u64,
    seq: u64,
    class: usize,
    request: QueuedRequest,
    /// Its destination ([`Command::Read`]), taken when it has run.
    into: Option<Destination>,
    staging: u64,
    queued: Stamp,
    /// Monotonic submission timestamp (`dstorage_clock_us`) when
    /// `XIAOHU_DSTORAGE_LAND_PROTECT=1`; 0 when off.
    submitted_us: u64,
}

// SAFETY: as for `Lane`.
unsafe impl Send for Job {}

#[cfg(windows)]
fn total_ram_gib() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `dwLength` is initialized to the struct size and Windows fills the buffer.
    (unsafe { GlobalMemoryStatusEx(&mut mem) } != 0).then_some(xiaohu_core::sim_pc::total_ram(mem.ullTotalPhys) >> 30)
}

#[cfg(not(windows))]
fn total_ram_gib() -> Option<u64> {
    None
}

/// Physical-RAM worker tiers matching `xiaohu_gpu::pipeline::make::memory_cap`.
///
/// Unset `XIAOHU_DSTORAGE_WORKERS` shares system RAM with concurrent host
/// D3D12 pipeline compilation (~400–600 MiB working set per compile worker,
/// capped by the same tiers) and DirectStorage staging (`STAGING` = 32 MiB
/// default, plus per-worker decode allocations and thread stacks). Bounding
/// default decompression workers to `memory_cap(ram_gib)` (4 at <=16 GiB,
/// 6 at <=24 GiB, 12 at <=32 GiB, 16 at <=64 GiB, 24 above, 8 if unknown;
/// `GlobalMemoryStatusEx` rounds `ullTotalPhys >> 30` down, so 16/24/32/64 GiB
/// hosts typically report 15/23/31/63 GiB) prevents thread/allocator pressure
/// on high-core-count, 16–32 GiB PCs while workers run at
/// `THREAD_PRIORITY_BELOW_NORMAL`. Explicit `XIAOHU_DSTORAGE_WORKERS` /
/// `DARNER_DSTORAGE_WORKERS` stays uncapped by RAM (`clamp(1, 64)`).
fn memory_cap(ram_gib: Option<u64>) -> usize {
    match ram_gib {
        Some(gb) if gb <= 16 => 4,
        Some(gb) if gb <= 24 => 6,
        Some(gb) if gb <= 32 => 12,
        Some(gb) if gb <= 64 => 16,
        Some(_) => 24,
        None => 8,
    }
}

fn dstorage_workers_for(ram_gib: Option<u64>, parallelism: usize) -> usize {
    parallelism.max(1).min(memory_cap(ram_gib))
}

fn configured_worker_count() -> usize {
    static WORKERS: OnceLock<usize> = OnceLock::new();
    *WORKERS.get_or_init(|| {
        let parallelism = xiaohu_core::sim_pc::logical_processors(4);
        let default_workers = dstorage_workers_for(total_ram_gib(), parallelism);
        worker_count_named().unwrap_or(default_workers)
    })
}

/// The number of readers the environment names.
fn worker_count_named() -> Option<usize> {
    std::env::var("XIAOHU_DSTORAGE_WORKERS")
        .or_else(|_| std::env::var("VICTORY_DSTORAGE_WORKERS"))
        .or_else(|_| std::env::var("DARNER_DSTORAGE_WORKERS"))
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, 64))
}

/// The scheduler, with its workers started on first use; `None` if not
/// even one worker could start.
fn scheduler() -> Option<&'static Scheduler> {
    static SCHEDULER: OnceLock<Option<Scheduler>> = OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let scheduler = SCHEDULER
        .get_or_init(|| {
            Some(Scheduler {
                lanes: Mutex::new(Lanes {
                    lanes: HashMap::new(),
                    destinations: Default::default(),
                    next_id: 0,
                    next_seq: 0,
                    staged: 0,
                    staging: staging_override().unwrap_or_else(|| staging_cap().map_or(STAGING, |c| STAGING.min(c))),
                    starved: false,
                    finished_waiters: 0,
                    idle_workers: 0,
                    blocked: None,
                    clock: [0; PRIORITY_CLASSES],
                    now: 0,
                    lane_now: [0; PRIORITY_CLASSES],
                    lpt: lpt_batch_sort_enabled(),
                    barrier_prio: xiaohu_gpu::dstorage_barrier_prio(),
                    barrier_overrides: 0,
                    land_protect: xiaohu_gpu::dstorage_land_protect(),
                    spread: group_spread_enabled(),
                }),
                work: Condvar::new(),
                finished: Condvar::new(),
                workers: AtomicUsize::new(0),
                spare: Condvar::new(),
                spares: AtomicUsize::new(0),
            })
        })
        .as_ref()?;
    STARTED.call_once(|| {
        let all_workers = configured_worker_count();
        let few = if worker_count_named().is_some() {
            None
        } else {
            xiaohu_core::few_cores::few(xiaohu_core::few_cores::Group::Readers)
        };
        // The others work as spare ones until the world is reached.
        let workers = xiaohu_core::few_cores::readers(few, all_workers);
        let explicit_priority = std::env::var("XIAOHU_DSTORAGE_PRIORITY")
            .or_else(|_| std::env::var("VICTORY_DSTORAGE_PRIORITY"))
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok());
        let priority = explicit_priority.map_or(-1, |p| p.clamp(-2, 2));
        let barrier_prio = xiaohu_gpu::dstorage_barrier_prio();
        let land_protect = xiaohu_gpu::dstorage_land_protect();
        let allow_land_protect = land_protect && explicit_priority.is_none() && priority < 0;
        let level_in_loads = explicit_priority.is_none()
            && xiaohu_core::switch::on_either("XIAOHU_DSTORAGE_LOAD_PRIORITY", "VICTORY_DSTORAGE_LOAD_PRIORITY");
        let priority_of_reader = ReaderPriority::new(priority, level_in_loads);
        let mut first_failure = true;
        let started = (0..workers)
            .filter(|&i| {
                let protect_primary = allow_land_protect && i == 0;
                std::thread::Builder::new()
                    .name(format!("xiaohu-dstorage-{i}"))
                    .spawn(move || work(scheduler, priority_of_reader, protect_primary))
                    .inspect_err(|err| {
                        if first_failure {
                            tracing::error!("dstorage: could not start reader {i}: {err}");
                            first_failure = false;
                        }
                    })
                    .is_ok()
            })
            .count();
        scheduler.workers.store(started, Ordering::Release);
        if started == 0 {
            return;
        }
        let own_handles = own_handles_enabled();
        let staging_warm = staging_warm_enabled();
        tracing::info!(
            workers = started,
            priority,
            level_in_loads,
            low_ram = is_low_ram_host(),
            lpt_sort = lpt_batch_sort_enabled(),
            own_handles,
            staging_warm,
            barrier_prio,
            land_protect,
            "dstorage: workers started"
        );
        xiaohu_gpu::storage_readers(started);
        let cores = xiaohu_core::sim_pc::logical_processors(4);
        let resting = all_workers - workers;
        RESTING.store(resting, Ordering::Release);
        if resting > 0 {
            tracing::info!(
                readers = started,
                resting,
                "dstorage: some readers rest once the world is reached (XIAOHU_FEW_CORES_READERS)"
            );
        }
        // The first of them are the resting ones.
        let spares = (0..spare_readers(xiaohu_gpu::load_boost(), started, cores).max(resting))
            .filter(|&i| {
                std::thread::Builder::new()
                    .name(format!("xiaohu-dstorage-spare-{i}"))
                    .spawn(move || work_spare(scheduler, priority_of_reader, i < resting))
                    .is_ok()
            })
            .count();
        scheduler.spares.store(spares, Ordering::Release);
        if xiaohu_gpu::load_boost() {
            tracing::info!(
                spares,
                "dstorage: spare readers for the time no world is on the screen (XIAOHU_LOAD_BOOST=1)"
            );
        }
        xiaohu_gpu::on_every_report(report_scheduling_summaries);
        #[cfg(feature = "diagnostics")]
        xiaohu_gpu::on_report(stats::report);
    });
    // Prewarm can have run STARTED already. Spare readers may stop in play.
    scheduler.with_readers()
}

impl Scheduler {
    fn with_readers(&self) -> Option<&Self> {
        (self.workers.load(Ordering::Acquire) != 0).then_some(self)
    }

    fn lock(&self) -> MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Selectively wakes up to `added.min(worker_count).min(idle)` sleeping
    /// workers so small batches avoid thundering-herd wakeups.
    fn wake_workers(&self, added: usize, idle: usize) {
        let count = added.min(self.workers.load(Ordering::Acquire)).min(idle);
        for _ in 0..count {
            self.work.notify_one();
        }
        // More than the usual readers can start: the spare ones, if it is
        // their time (none with the switch off).
        let spares = self.spares.load(Ordering::Acquire);
        if spares > 0 && added > count {
            if spare_works_now(false) {
                for _ in 0..(added - count).min(spares) {
                    self.spare.notify_one();
                }
            } else {
                self.wake_resting();
            }
        }
    }

    /// Wakes the readers that rest in play while they still work, and the spare
    /// ones while it is their time: they too went to sleep for want of room
    /// (none without `XIAOHU_FEW_CORES_READERS` or `XIAOHU_LOAD_BOOST`). All that
    /// sleep here: they wait for the same call, and one of the wrong kind alone
    /// would let it go by.
    fn wake_resting(&self) {
        if self.sleepers_work(RESTING.load(Ordering::Acquire), spare_works_now) {
            self.spare.notify_all();
        }
    }

    fn sleepers_work(&self, resting: usize, works: impl Fn(bool) -> bool) -> bool {
        self.spares.load(Ordering::Acquire) > 0 && ((resting > 0 && works(true)) || works(false))
    }

    fn wait_for_work<'a>(
        &'a self,
        mut lanes: MutexGuard<'a, Lanes>,
        idle: std::time::Duration,
    ) -> MutexGuard<'a, Lanes> {
        // Only a worker with large buffers, its own or the pool's, needs a
        // timer. Once trimmed, it goes back to sleeping until notified.
        let timer = idle_timer(has_large_scratch(), buffer_pool::held_bytes(), pool_drain_enabled(), idle);
        lanes.one_idle();
        let Some(idle) = timer else {
            let mut lanes = self.work.wait(lanes).unwrap_or_else(|e| e.into_inner());
            lanes.one_back();
            return lanes;
        };
        let (mut lanes, timeout) = self.work.wait_timeout(lanes, idle).unwrap_or_else(|e| e.into_inner());
        lanes.one_back();
        if !timeout.timed_out() {
            return lanes;
        }
        let empty = lanes.staged == 0;
        // Free memory outside the scheduler lock. The worker retries
        // start() under the lock even if work arrived while trimming.
        drop(lanes);
        visit_scratch(|buf| {
            if buf.capacity() > IDLE_SCRATCH_CAP {
                *buf = Vec::new();
            }
        });
        if empty {
            buffer_pool::drain_idle();
        }
        self.lock()
    }
}

/// Initialize workers and the selected decoder's tables before the title can
/// query streaming allocation overlaps or submit its first texture request.
pub fn prewarm() {
    let _ = scheduler();
    if bcpack_fast_enabled() {
        let _ = fast_bcpack_tables();
    } else {
        let _ = bcpack_tables();
    }
}

/// Keeps BCPack requests' decoded bytes in `dir` (a folder of the cache)
/// across runs ([`store`]).
pub fn use_cache(dir: std::path::PathBuf) {
    let _ = super::files::init_file_read_fast();
    store::open(dir);
}

/// Requests waiting for a worker and running, over every queue.
#[cfg(feature = "diagnostics")]
fn depth_now() -> (usize, usize) {
    let Some(scheduler) = scheduler() else {
        return (0, 0);
    };
    let lanes = scheduler.lock();
    lanes
        .lanes
        .values()
        .fold((0, 0), |(w, r), l| (w + l.reads.len(), r + l.running.len()))
}

/// `XIAOHU_DSTORAGE_WAKE_FAST` (or `VICTORY_DSTORAGE_WAKE_FAST`, default ON):
/// skip `Condvar::notify_all()` when `idle_workers == 0`, avoiding unnecessary
/// wake syscalls and lock contention when all workers are already active.
#[inline]
fn dstorage_wake_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let val = std::env::var("XIAOHU_DSTORAGE_WAKE_FAST")
            .or_else(|_| std::env::var("VICTORY_DSTORAGE_WAKE_FAST"))
            .ok();
        !matches!(
            val.as_deref().map(str::trim),
            Some("0" | "false" | "off" | "no" | "FALSE" | "OFF" | "NO")
        )
    })
}

#[inline]
fn is_aged_mip_landing(class: usize, submitted_us: u64, now_us: u64) -> Option<u64> {
    if submitted_us == 0 {
        return None;
    }
    let age_us = now_us.saturating_sub(submitted_us);
    let threshold = if class >= 2 {
        LAND_PROTECT_HIGH_AGE_US
    } else {
        LAND_PROTECT_AGE_US
    };
    (age_us >= threshold).then_some(age_us)
}

#[cfg(windows)]
fn set_current_thread_priority(priority: i32) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    // SAFETY: pseudo-handle refers to the calling worker thread.
    unsafe { SetThreadPriority(GetCurrentThread(), priority) };
}

#[cfg(not(windows))]
fn set_current_thread_priority(_priority: i32) {}

/// A reader's thread priority. With `XIAOHU_DSTORAGE_LOAD_PRIORITY=1` it is
/// normal until the title has reached its world, and the usual one from then
/// on: the shader workers run at normal priority during the start, so a reader
/// below them, and below every other program, stands in line after each wait
/// for the drive. In play the readers must not take a processor from the frame.
/// An explicit `XIAOHU_DSTORAGE_PRIORITY` stands.
#[derive(Clone, Copy)]
struct ReaderPriority {
    usual: i32,
    level_in_loads: bool,
    now: i32,
}

impl ReaderPriority {
    /// Of a thread not started yet: Windows starts it at normal priority.
    fn new(usual: i32, level_in_loads: bool) -> Self {
        Self { usual, level_in_loads, now: 0 }
    }

    /// What it should have, if that is not what it has.
    fn change(&self, loading: impl FnOnce() -> bool) -> Option<i32> {
        let want = if self.level_in_loads && self.usual < 0 && loading() { 0 } else { self.usual };
        (want != self.now).then_some(want)
    }

    /// Called by the reader, at its start and before each request.
    fn settle(&mut self) {
        let loading = || !xiaohu_gpu::pipeline::world_reached() || xiaohu_gpu::boosting();
        if let Some(want) = self.change(loading) {
            set_current_thread_priority(want);
            self.now = want;
        }
    }
}

/// RAII guard restoring a worker's base thread priority even if `mips::landed`
/// unwinds, ensuring no scheduler lock is ever acquired at elevated priority.
struct PriorityRestoreGuard<F: FnMut(bool)> {
    restore: F,
    armed: bool,
}

impl<F: FnMut(bool)> Drop for PriorityRestoreGuard<F> {
    fn drop(&mut self) {
        if self.armed {
            (self.restore)(false);
        }
    }
}

/// `execute`, counted for the load's line (`xiaohu_gpu::storage_ran`).
fn counted(
    request: &Request,
    into: Option<&Destination>,
    group: Option<&Arc<CoalescedRead>>,
    spare: bool,
) -> Result<Served, HRESULT> {
    let began = std::time::Instant::now();
    let served = execute(request, into, group);
    let from_a_file = request.options & MEMORY_SOURCE == 0;
    let file_bytes = if from_a_file { u64::from(request.source_size) } else { 0 };
    xiaohu_gpu::storage_ran(file_bytes, u64::from(request.destination_size), began.elapsed(), spare);
    served
}

/// The readers a load gets with `XIAOHU_LOAD_BOOST=1`, the usual ones
/// counted in. They wait for the drive nearly nine tenths of the time (0.7
/// of 0.85 ms a request in a world's load), so they are not tied to the
/// processor's cores beyond this; past 12 an NVMe drive gains nothing more.
const LOAD_READERS: usize = 12;
const LOAD_READERS_FEW_CORES: usize = 8;
/// Not with less memory free than this: a spare reader keeps up to 16 MiB while it works.
const LOAD_FREE_BYTES: u64 = 768 << 20;

/// How many spare readers to start beside `workers` with `cores` logical
/// processors.
fn spare_readers(on: bool, workers: usize, cores: usize) -> usize {
    let most = if cores >= 8 { LOAD_READERS } else { LOAD_READERS_FEW_CORES };
    if on { most.saturating_sub(workers) } else { 0 }
}

/// Whether the spare readers may take requests: no world is on the screen,
/// the title's drive has no heads that more readers would only move about,
/// and memory is not short.
fn spares_wanted(boosting: bool, seeks: Option<bool>, free_bytes: u64) -> bool {
    boosting && seeks != Some(true) && free_bytes >= LOAD_FREE_BYTES
}

/// How many of the usual readers were started as spare ones
/// (`XIAOHU_FEW_CORES_READERS` on a PC with few cores).
static RESTING: AtomicUsize = AtomicUsize::new(0);

/// Whether a spare reader works now. One of the usual readers that rests in
/// play (`rests`) works until the player is in the world, on any drive and with
/// any memory, as it would without the switch. The others, and it from then on,
/// work where a load may have more readers (`wanted`, [`spares_wanted`]).
fn spare_works(rests: bool, in_the_world: impl FnOnce() -> bool, wanted: impl FnOnce() -> bool) -> bool {
    (rests && !in_the_world()) || wanted()
}

fn spare_works_now(rests: bool) -> bool {
    spare_works(rests, xiaohu_gpu::pipeline::world_reached, || {
        xiaohu_gpu::boosting()
            && spares_wanted(true, TITLE_DRIVE.get().copied().flatten(), avail_phys_bytes())
    })
}

/// A spare reader (`XIAOHU_LOAD_BOOST=1`, `XIAOHU_FEW_CORES_READERS=1`): works
/// like the others while no world is on the screen, sleeps else. A Submit
/// wakes it; it is not among [`Lanes::idle_workers`], so nothing else counts on
/// it. `rests`: one of the usual readers, which rests in play
/// ([`spare_works`]).
fn work_spare(scheduler: &'static Scheduler, mut priority: ReaderPriority, rests: bool) {
    xiaohu_core::threads::hint_background();
    priority.settle();
    xiaohu_gpu::lands_textures();
    let mut lanes = scheduler.lock();
    loop {
        if spare_works_now(rests)
            && let Some(job) = lanes.start()
        {
            drop(lanes);
            priority.settle();
            lanes = run_job_with_priority(
                scheduler,
                job,
                |request, into, group| counted(request, into, group, true),
                xiaohu_gpu::mips::landed,
                false,
                dstorage_clock_us,
                |_| {},
            );
            continue;
        }
        // Between two batches of a load the buffers stay; after it they go.
        if has_large_scratch() {
            let (held, timeout) =
                scheduler.spare.wait_timeout(lanes, SCRATCH_IDLE).unwrap_or_else(|e| e.into_inner());
            lanes = held;
            if timeout.timed_out() {
                drop(lanes);
                visit_scratch(|buf| *buf = Vec::new());
                lanes = scheduler.lock();
            }
        } else {
            lanes = scheduler.spare.wait(lanes).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// A worker: runs the next read of the most deserving queue.
fn work(scheduler: &'static Scheduler, mut priority: ReaderPriority, protect_primary: bool) {
    xiaohu_core::threads::hint_background();
    priority.settle();
    xiaohu_gpu::lands_textures();
    let mut lanes = scheduler.lock();
    loop {
        let Some(job) = lanes.start() else {
            lanes = scheduler.wait_for_work(lanes, SCRATCH_IDLE);
            continue;
        };
        drop(lanes);
        priority.settle();
        lanes = run_job_with_priority(
            scheduler,
            job,
            |request, into, group| counted(request, into, group, false),
            xiaohu_gpu::mips::landed,
            protect_primary,
            dstorage_clock_us,
            |boost| {
                // Raise at most to THREAD_PRIORITY_NORMAL (0), never above
                // gameplay/render threads, and always restore to its own.
                let target = if boost { 0 } else { priority.now };
                set_current_thread_priority(target);
            },
        );
    }
}

/// Runs one started job to its finish: the request, the early staging
/// release before the mip landing, the landing, then `finish`.
/// A panic in the request or the landing fails the request
/// ([`WORKER_PANICKED`]) instead of killing this worker, after whose
/// death no job of its running ones would finish: their staging would
/// never be freed, their status never written, and their lane never
/// closed. So `finish` runs on every path, and the job's staging is
/// released exactly once on each of them: either the early
/// [`Lanes::release_staged`] takes it (zeroing `job.staging`, so
/// `finish` subtracts nothing), or `finish` subtracts it; `finish`
/// also removes the job from its lane's `running` set, once.
///
/// Returns the lock `finish` left held, which `work` takes its next
/// job under.
#[cfg(test)]
fn run_job<'a>(
    scheduler: &'a Scheduler,
    job: Job,
    execute: fn(&Request, Option<&Destination>) -> Result<Served, HRESULT>,
    landed: fn(Destination, bool),
) -> MutexGuard<'a, Lanes> {
    run_job_with(
        scheduler,
        job,
        |request, into, _| execute(request, into),
        landed,
    )
}

#[cfg(test)]
fn run_job_with<'a>(
    scheduler: &'a Scheduler,
    job: Job,
    execute: impl FnOnce(&Request, Option<&Destination>, Option<&Arc<CoalescedRead>>) -> Result<Served, HRESULT>,
    landed: fn(Destination, bool),
) -> MutexGuard<'a, Lanes> {
    run_job_with_priority(scheduler, job, execute, landed, false, || 0, |_| {})
}

fn run_job_with_priority<'a>(
    scheduler: &'a Scheduler,
    mut job: Job,
    execute: impl FnOnce(&Request, Option<&Destination>, Option<&Arc<CoalescedRead>>) -> Result<Served, HRESULT>,
    landed: impl FnOnce(Destination, bool),
    protect_primary: bool,
    now_us: impl FnOnce() -> u64,
    mut set_boost: impl FnMut(bool),
) -> MutexGuard<'a, Lanes> {
    let wake_fast = dstorage_wake_fast();
    stats::started(job.queued);
    let mut result = execute_guarded(&job, execute);
    // Drop our interest in any coalesced batch read immediately after `execute`
    // (before `mips::landed`) so the shared read buffer is recycled promptly.
    job.request.release_coalesced();
    // Source buffers have been dropped by `execute()`. Release the staging
    // budget BEFORE the landing (`xiaohu_gpu::mips::landed`) so slow texture
    // detiling / GPU upload queuing never starves concurrent DirectStorage
    // disk reads on other workers.
    // A read into a mip handle's transient buffer: its bytes are in
    // (or failed), and the buffer it completes is detiled and its copy
    // queued here, before the status entry after it is written
    // (`Lanes::finish`): a view the title writes after the status never
    // names a level whose copy is not queued. Its hold on the buffer's
    // memory goes with it.
    let landed_panicked = match job.into.take() {
        Some(into) => {
            let is_mip_buffer = matches!(into, Destination::Buffer(_));
            let staging = std::mem::take(&mut job.staging);
            let mut room_again = false;
            let wake_idle = if staging > 0 {
                let mut g = scheduler.lock();
                room_again = g.release_staged(staging);
                if room_again {
                    if wake_fast { g.idle_workers } else { usize::MAX }
                } else {
                    0
                }
            } else {
                0
            };
            if wake_idle > 0 {
                scheduler.work.notify_all();
            }
            if room_again {
                scheduler.wake_resting();
            }
            // Only the designated primary worker may raise to normal priority
            // across synchronous mip landing, and strictly OUTSIDE scheduler
            // locks (after early staging return, restored before `finish`).
            let should_protect = if protect_primary && is_mip_buffer && job.submitted_us != 0 {
                sched_counters::LAND_AGED_CHECKED.fetch_add(1, Ordering::Relaxed);
                if let Some(age_us) = is_aged_mip_landing(job.class, job.submitted_us, now_us()) {
                    sched_counters::LAND_PROTECTED.fetch_add(1, Ordering::Relaxed);
                    sched_counters::LAND_MAX_AGE_US.fetch_max(age_us, Ordering::Relaxed);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if should_protect {
                set_boost(true);
            }
            let _restore = PriorityRestoreGuard {
                restore: set_boost,
                armed: should_protect,
            };
            landed_guarded(&job, into, result.is_ok(), landed)
        }
        None => false,
    };
    if landed_panicked && result.is_ok() {
        result = Err(WORKER_PANICKED);
    }
    stats::finished(&job.request, *result.as_ref().unwrap_or(&Served::Failed));
    if job.submitted_us != 0 && measures_lateness() {
        LATENESS.add(dstorage_clock_us().saturating_sub(job.submitted_us));
    }
    // Release the file handle before taking the scheduler lock and before
    // `Lanes::finish` publishes status completion.
    job.request.release_file();
    let mut lanes = scheduler.lock();
    lanes.finish(&job, result.map(drop));
    if std::mem::take(&mut lanes.starved) {
        if !wake_fast || lanes.idle_workers > 0 {
            scheduler.work.notify_all();
        }
        scheduler.wake_resting();
    }
    if lanes.finished_waiters > 0 {
        scheduler.finished.notify_all();
    }
    lanes
}

/// `execute` with its panic caught: the request fails
/// ([`WORKER_PANICKED`], said here) and this worker lives to its
/// `finish` in [`run_job_with`]. The request runs without the scheduler
/// lock held and the job is only read, so unwinding out of it leaves
/// nothing of the scheduler's locked or borrowed. It costs nothing
/// when the request returns: `catch_unwind` consults the unwind
/// table only on a panic.
fn execute_guarded(
    job: &Job,
    execute: impl FnOnce(&Request, Option<&Destination>, Option<&Arc<CoalescedRead>>) -> Result<Served, HRESULT>,
) -> Result<Served, HRESULT> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        execute(&job.request, job.into.as_ref(), job.request.coalesced.as_ref())
    })) {
        Ok(result) => result,
        Err(payload) => {
            tracing::error!(
                lane = job.lane,
                seq = job.seq,
                options = format_args!("{:#x}", job.request.options),
                offset = job.request.offset,
                source_size = job.request.source_size,
                destination_size = job.request.destination_size,
                intermediate_size = job.request.intermediate_size,
                tag = job.request.tag,
                name = text(job.request.name),
                panic = panic_text(&*payload),
                hr = format_args!("{:#010x}", WORKER_PANICKED as u32),
                "dstorage: request panicked; failing it and keeping the worker"
            );
            Err(WORKER_PANICKED)
        }
    }
}

/// `xiaohu_gpu::mips::landed` with its panic caught (and said): whether
/// it panicked. As in [`execute_guarded`], no scheduler lock is held.
fn landed_guarded(
    job: &Job,
    into: Destination,
    ok: bool,
    landed: impl FnOnce(Destination, bool),
) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| landed(into, ok))) {
        Ok(()) => false,
        Err(payload) => {
            tracing::error!(
                lane = job.lane,
                seq = job.seq,
                ok,
                destination_size = job.request.destination_size,
                name = text(job.request.name),
                panic = panic_text(&*payload),
                hr = format_args!("{:#010x}", WORKER_PANICKED as u32),
                "dstorage: landing a read panicked; failing the request and keeping the worker"
            );
            true
        }
    }
}

/// A caught panic's message, for the log.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown".to_owned()
    }
}

impl Lanes {
    /// Finds the oldest polled realtime lane whose front read fits in staging
    /// and lies within the final [`BARRIER_TAIL_READS`] reads before its first
    /// status barrier, polled for at least [`BARRIER_POLL_AGE_US`].
    fn polled_realtime_tail(
        &self,
        fits: impl Fn(u64) -> bool,
        now: impl FnOnce() -> u64,
    ) -> Option<u64> {
        let (first, _, id) = self
            .lanes
            .iter()
            .filter_map(|(&id, lane)| {
                if lane.class != PRIORITY_CLASSES - 1 {
                    return None;
                }
                let (seq, req, ..) = lane.reads.front()?;
                let (barrier_seq, status) = lane.statuses.front()?;
                if seq >= barrier_seq
                    || lane.reads.get(BARRIER_TAIL_READS).is_some_and(|r| r.0 < *barrier_seq)
                    || !fits(staging_bytes(req))
                {
                    return None;
                }
                Some((status.first_poll()?, *seq, id))
            })
            .min()?;
        (now().saturating_sub(first) >= BARRIER_POLL_AGE_US).then_some(id)
    }

    /// Starts the next read of the class with the least virtual time, from
    /// its lane that has started the fewest bytes, if the staging buffer
    /// has room for it (or nothing else holds any). If the winning lane's
    /// front request exceeds remaining staging, allows up to `MAX_HOL_BYPASS`
    /// smaller front requests from other lanes to bypass, then pauses bypasses
    /// until in-flight staging drains enough for the blocked winner (or
    /// `staged == 0` for oversized requests).
    fn start(&mut self) -> Option<Job> {
        self.start_with_clock(dstorage_clock_us)
    }

    fn start_with_clock(&mut self, now: impl FnOnce() -> u64) -> Option<Job> {
        if let Some(blocked) = self.blocked {
            let still_front = self
                .lanes
                .get(&blocked.lane)
                .and_then(|l| l.reads.front())
                .is_some_and(|(seq, ..)| *seq == blocked.seq);
            if !still_front {
                self.blocked = None;
            }
        }

        let clock = self.clock;
        let staged = self.staged;
        let staging = effective_staging_limit(self.staging);
        let key = |l: &Lane, seq: u64| (clock[l.class], l.class, l.clock, seq);
        let fits = |bytes: u64| staged == 0 || staged.saturating_add(bytes) <= staging;

        let (_, winner_id, winner_seq, winner_staging) = self
            .lanes
            .iter()
            .filter_map(|(&id, l)| {
                let (seq, req, _, _) = l.reads.front()?;
                Some((key(l, *seq), id, *seq, staging_bytes(req)))
            })
            .min_by_key(|&(k, _, _, _)| k)?;

        let ordinary = if fits(winner_staging) {
            if self.blocked.is_some_and(|b| b.seq == winner_seq) {
                self.blocked = None;
            }
            winner_id
        } else {
            // Preserve accumulated bypasses if another blocked leader takes
            // over while `staged > 0` so alternating leaders cannot starve.
            let bypasses = self.blocked.map_or(0, |b| b.bypasses);
            if self.blocked.is_none_or(|b| b.seq != winner_seq) {
                self.blocked = Some(BlockedWinner {
                    lane: winner_id,
                    seq: winner_seq,
                    bypasses,
                });
            }
            if bypasses >= MAX_HOL_BYPASS {
                self.starved = true;
                stats::refused();
                return None;
            }
            let Some(bypass_id) = self
                .lanes
                .iter()
                .filter_map(|(&id, l)| {
                    let (seq, req, _, _) = l.reads.front()?;
                    fits(staging_bytes(req)).then_some((key(l, *seq), id))
                })
                .min_by_key(|&(k, _)| k)
                .map(|(_, id)| id)
            else {
                self.starved = true;
                stats::refused();
                return None;
            };
            if let Some(blocked) = &mut self.blocked {
                blocked.bypasses += 1;
            }
            bypass_id
        };
        // Opt-in (`XIAOHU_DSTORAGE_BARRIER_PRIO=1`): only preempt among
        // realtime lanes when no staging bypass or blocked leader is active,
        // and yield at least every fourth turn back to weighted scheduling.
        let mut id = ordinary;
        let mut arrival_floor = None;
        if self.barrier_prio {
            if ordinary == winner_id
                && self.blocked.is_none()
                && self.lanes[&ordinary].class == PRIORITY_CLASSES - 1
            {
                if self.barrier_overrides >= MAX_BARRIER_OVERRIDES {
                    self.barrier_overrides = 0;
                    if self.polled_realtime_tail(fits, now).is_some_and(|c| c != ordinary) {
                        sched_counters::BARRIER_FAIRNESS_YIELDS.fetch_add(1, Ordering::Relaxed);
                    }
                } else if let Some(candidate) = self.polled_realtime_tail(fits, now)
                    && candidate != ordinary
                {
                    id = candidate;
                    arrival_floor = Some(self.lanes[&ordinary].clock);
                    self.barrier_overrides += 1;
                    sched_counters::BARRIER_TAIL_OVERRIDES.fetch_add(1, Ordering::Relaxed);
                } else {
                    self.barrier_overrides = 0;
                }
            } else {
                self.barrier_overrides = 0;
            }
        }
        let lane = self.lanes.get_mut(&id)?;
        let class = lane.class;
        let spread = self.spread;
        let anothers = |r: &QueuedRequest| if spread { r.is_anothers() } else { r.is_coalesced_reading() };
        let (budget, looks) = if spread { (coalesce_budget(), 256) } else { (u64::MAX, 64) };
        let (seq, mut request, queued, into) = if super::files::file_read_fast()
            && lane
                .reads
                .front()
                .is_some_and(|(_, r, _, _)| anothers(r))
        {
            let seg_limit = lane.statuses.front().map_or(u64::MAX, |&(s, _)| s);
            let pick = lane
                .reads
                .iter()
                .enumerate()
                .skip(1)
                .take(looks)
                .take_while(|(_, (s, ..))| *s < seg_limit)
                .find(|(_, (_, r, _, _))| {
                    !anothers(r) && fits(staging_bytes(r)) && (!spread || r.has_room(budget))
                })
                .map(|(i, _)| i);
            match pick {
                Some(i) => lane.reads.remove(i)?,
                None => lane.reads.pop_front()?,
            }
        } else {
            lane.reads.pop_front()?
        };
        if spread {
            request.pick();
        }
        let staging = staging_bytes(&request);
        let submitted_us = request.submitted_us;
        lane.running.start(seq, request.address_destination());
        self.staged += staging;
        let size = u64::from(request.destination_size.max(request.source_size)).max(1);
        self.now = self.clock[class];
        self.clock[class] += size * COST[class];
        self.lane_now[class] = arrival_floor.unwrap_or(lane.clock);
        lane.clock += size;
        Some(Job {
            lane: id,
            seq,
            class,
            request,
            into,
            staging,
            queued,
            submitted_us,
        })
    }

    /// A worker goes to sleep, or wakes: with the last one awake every
    /// reader is busy (`xiaohu_gpu::storage_full`, for the load's line).
    fn one_idle(&mut self) {
        self.idle_workers += 1;
        if self.idle_workers == 1 {
            xiaohu_gpu::storage_full(false);
        }
        xiaohu_gpu::storage_idle(self.idle_workers);
    }

    fn one_back(&mut self) {
        self.idle_workers -= 1;
        if self.idle_workers == 0 {
            xiaohu_gpu::storage_full(true);
        }
        xiaohu_gpu::storage_idle(self.idle_workers);
    }

    /// Releases `staging` bytes back to the staging budget early (before
    /// `mips::landed`), returning whether waiting workers should be woken.
    fn release_staged(&mut self, staging: u64) -> bool {
        if staging == 0 {
            return false;
        }
        self.staged = self.staged.saturating_sub(staging);
        std::mem::take(&mut self.starved)
    }

    #[cfg(test)]
    fn release_staging(&mut self, job: &mut Job) {
        self.staged = self.staged.saturating_sub(std::mem::take(&mut job.staging));
    }
    fn finish(&mut self, job: &Job, result: Result<(), HRESULT>) {
        self.staged = self.staged.saturating_sub(job.staging);
        if let Some(lane) = self.lanes.get_mut(&job.lane) {
            if let Some(dest) = lane.running.finish(job.seq) { self.destinations.remove(dest); }
            if let Err(hr) = result {
                lane.failures.insert(job.seq, hr);
            }
            lane.flush();
        }
    }

    /// Moves a queue's enqueued commands to the workers (on the title's
    /// Submit, or because the queue fills). Sorts each batch segment between
    /// status/fence markers Longest-Processing-Time first (`read_cost`
    /// descending) without ever reordering across markers.
    ///
    /// Returns the number of read requests newly made runnable.
    fn submit(&mut self, id: u64) -> usize {
        let Some(class) = self.lanes.get(&id).map(|l| l.class) else {
            return 0;
        };
        // A class that had nothing waiting starts from now, not from the
        // credit it left behind.
        if !self
            .lanes
            .values()
            .any(|l| l.class == class && !l.reads.is_empty())
        {
            self.clock[class] = self.clock[class].max(self.now);
        }
        let Some(lane) = self.lanes.get_mut(&id) else {
            return 0;
        };
        if lane.reads.is_empty() {
            lane.clock = lane.clock.max(self.lane_now[class]);
        }
        let now = Stamp::now();
        let submitted_us = if self.land_protect || measures_lateness() { dstorage_clock_us() } else { 0 };
        let lpt = self.lpt;
        let coalesce = super::files::file_read_fast();
        let packed = coalesce && joins_packed();
        let next_seq = &mut self.next_seq;
        let before = lane.reads.len();
        let mut from = before;
        for command in lane.unsubmitted.drain(..) {
            let seq = *next_seq;
            *next_seq += 1;
            match command {
                Command::Read(mut request, into) => {
                    request.submitted_us = submitted_us;
                    xiaohu_gpu::tick_trace::asked_storage(u64::from(request.destination_size));
                    lane.reads.push_back((seq, request, now, into));
                }
                Command::Status(mut status) => {
                    coalesce_and_sort_segment(&mut lane.reads, from, lpt, coalesce, packed);
                    from = lane.reads.len();
                    status.submitted = now;
                    lane.statuses.push_back((seq, status));
                }
            }
        }
        coalesce_and_sort_segment(&mut lane.reads, from, lpt, coalesce, packed);
        let added = lane.reads.len() - before;
        lane.flush();
        stats::depth(self.lanes.values().map(|l| l.reads.len()).sum());
        added
    }
}

/// Groups nearby eligible file reads within `reads[from..]` into shared
/// [`CoalescedRead`] extents (when `coalesce` is enabled) and sorts the segment
/// by cost (when `lpt` is enabled) while keeping members of each coalesced
/// group adjacent in ascending file-offset order so shared buffers release
/// promptly. `packed`: BCPack reads too, but not those the store answers.
fn coalesce_and_sort_segment(
    reads: &mut VecDeque<(u64, QueuedRequest, Stamp, Option<Destination>)>,
    from: usize,
    lpt: bool,
    coalesce: bool,
    packed: bool,
) {
    let count = reads.len().saturating_sub(from);
    if count <= 1 {
        return;
    }
    let slice = &mut reads.make_contiguous()[from..];
    if !coalesce {
        if lpt {
            slice.sort_by_key(|(_, r, _, _)| std::cmp::Reverse(read_cost(r)));
        }
        return;
    }
    let mut eligible: Vec<(usize, u64, u64, usize)> = Vec::new();
    for (idx, (_, req, _, _)) in slice.iter().enumerate() {
        let r = &req.request;
        if (r.options & BCPACK != 0 && !packed)
            || r.source_size == 0
            || (r.source_size as usize) > COALESCE_MAX_SPAN
        {
            continue;
        }
        let Some(file_ptr) = r.file_source() else {
            continue;
        };
        // SAFETY: `QueuedRequest` holds a reference on `file_ptr`.
        let state = &unsafe { &*file_ptr }.state;
        let Ok(file_len) = state.len() else {
            continue;
        };
        let Some(end) = r.offset.checked_add(u64::from(r.source_size)) else {
            continue;
        };
        if end > file_len || (r.options & BCPACK != 0 && store::holds(r, state.id.as_ref())) {
            continue;
        }
        eligible.push((file_ptr as usize, r.offset, end, idx));
    }
    if eligible.len() >= 2 {
        if lpt {
            eligible.sort_unstable_by_key(|&(file_ptr, off, end, _)| (file_ptr, off, end));
        }
        let mut next_group_id: u32 = 0;
        let mut i = 0;
        while i < eligible.len() {
            let (run_file, run_start, mut run_end, first_idx) = eligible[i];
            let mut run_waste: u64 = 0;
            let mut j = i + 1;
            while j < eligible.len() {
                let (file_ptr, off, end, idx) = eligible[j];
                // When FIFO order is requested (`!lpt`), only coalesce entries
                // that are already adjacent in FIFO order so queue order stays
                // exact.
                if !lpt && (idx != eligible[j - 1].3 + 1 || off < run_start) {
                    break;
                }
                if file_ptr != run_file {
                    break;
                }
                let gap = off.saturating_sub(run_end);
                let new_end = run_end.max(end);
                let new_span = new_end - run_start;
                let new_waste = run_waste.saturating_add(gap);
                if gap > COALESCE_MAX_GAP
                    || new_span > COALESCE_MAX_SPAN as u64
                    || new_waste > COALESCE_MAX_WASTE
                {
                    break;
                }
                run_end = new_end;
                run_waste = new_waste;
                j += 1;
            }
            let members = j - i;
            if members >= 2 {
                let span = (run_end - run_start) as usize;
                let max_cost = eligible[i..j]
                    .iter()
                    .map(|&(_, _, _, idx)| read_cost(&slice[idx].1))
                    .max()
                    .unwrap_or_else(|| read_cost(&slice[first_idx].1));
                let group = Arc::new(CoalescedRead::new(
                    run_start,
                    span,
                    members,
                    max_cost,
                    next_group_id,
                ));
                next_group_id = next_group_id.wrapping_add(1);
                for &(_, _, _, idx) in &eligible[i..j] {
                    slice[idx].1.coalesced = Some(Arc::clone(&group));
                }
            }
            i = j;
        }
    }
    if lpt {
        slice.sort_by_key(|(_, r, _, _)| match &r.coalesced {
            Some(g) => (std::cmp::Reverse(g.sort_cost), g.sort_id, r.offset),
            None => (std::cmp::Reverse(read_cost(r)), u32::MAX, r.offset),
        });
    }
}

impl Lane {
    fn new(priority: i8, capacity: u16) -> Lane {
        Lane {
            class: priority.clamp(-1, 2).wrapping_add(1) as usize,
            capacity: usize::from(capacity),
            clock: 0,
            unsubmitted: Vec::new(),
            reads: VecDeque::new(),
            statuses: VecDeque::new(),
            running: completion::RunningReads::default(),
            failures: BTreeMap::new(),
            closed: false,
        }
    }

    /// Requests and status entries held, submitted or not.
    fn entries(&self) -> usize {
        self.unsubmitted.len() + self.reads.len() + self.statuses.len() + self.running.len()
    }

    /// Writes the status entries whose earlier reads have all finished.
    fn flush(&mut self) {
        while let Some(&(seq, _)) = self.statuses.front() {
            let waiting = self.reads.front().map(|r| r.0);
            if waiting.into_iter().chain(self.running.first()).any(|s| s < seq) {
                return;
            }
            let Some((_, status)) = self.statuses.pop_front() else {
                return;
            };
            let first = completion::take_first_failure_before(&mut self.failures, seq);
            let entry = status.entry();
            xiaohu_gpu::hitch_wait_signalled(
                entry as *const AtomicI32 as usize,
                xiaohu_gpu::WaitSignaller::Dstorage,
            );
            entry.store(first.unwrap_or(S_OK), Ordering::Release);
            stats::status_written(status.submitted);
        }
    }
}

/// Staging bytes a request holds while it runs: what it buffers between
/// the source and the destination. File reads (both plain bounce reads and
/// compressed reads) hold `source_size`, and two-stage (`ZLIB` + `BCPACK`)
/// requests additionally hold `intermediate_size`.
fn staging_bytes(request: &Request) -> u64 {
    let mut bytes = if request.options & MEMORY_SOURCE == 0 {
        u64::from(request.source_size)
    } else {
        0
    };
    if request.options & ZLIB != 0 && request.options & BCPACK != 0 {
        bytes += u64::from(request.intermediate_size);
    }
    bytes
}

/// Notifies `xiaohu_gpu::mips` that an unrun read's transient mip buffer failed
/// so its buffer and open mip-change counter are released. Must be called
/// without holding the scheduler lock.
fn drop_unrun(command: Command) {
    if let Command::Read(_, Some(into)) = command {
        xiaohu_gpu::mips::landed(into, false);
    }
}

/// Ends a queue: what was not started is dropped, and this waits for the
/// reads already running (they write title memory).
fn close_lane(id: u64) {
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut dropped = Vec::new();
    let mut dropped_requests = Vec::new();
    let mut lanes = scheduler.lock();
    let Lanes { lanes: queues, destinations, .. } = &mut *lanes;
    let Some(lane) = queues.get_mut(&id) else {
        return;
    };
    lane.closed = true;
    for command in lane.unsubmitted.drain(..) {
        if let Command::Read(r, into) = command {
            destinations.remove(r.address_destination());
            dropped_requests.push(r);
            if let Some(into) = into {
                dropped.push(into);
            }
        }
    }
    for (_, r, _, into) in lane.reads.drain(..) {
        destinations.remove(r.address_destination());
        dropped_requests.push(r);
        if let Some(into) = into {
            dropped.push(into);
        }
    }
    lane.statuses.clear(); // releases their arrays
    while lanes.lanes.get(&id).is_some_and(|l| !l.running.is_empty()) {
        let wait_t0 = xiaohu_gpu::hitch_waits().then(std::time::Instant::now);
        lanes.finished_waiters += 1;
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
        lanes.finished_waiters -= 1;
        if let Some(t0) = wait_t0 {
            xiaohu_gpu::hitch_wait_record(
                xiaohu_gpu::WaitKind::CondVar,
                xiaohu_gpu::WaitSignaller::Dstorage,
                id as usize,
                0,
                t0.elapsed(),
            );
        }
    }
    lanes.lanes.remove(&id);
    if lanes.finished_waiters > 0 {
        scheduler.finished.notify_all();
    }
    drop(lanes);
    drop(dropped_requests);
    for into in dropped {
        xiaohu_gpu::mips::landed(into, false);
    }
}

/// A read request as the title builds it, 0x48 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    options: u64,
    /// An address, or with `PAGE_DESTINATION` an array of 64 KiB page
    /// numbers (such a request fails, [`execute`]).
    destination: *mut c_void,
    /// With `PAGE_DESTINATION`, the low 16 bits are where in the first page
    /// the destination starts.
    _page_offset: u64,
    destination_size: u32,
    /// Our file object, or with `MEMORY_SOURCE` an address.
    source: *const c_void,
    offset: u64,
    source_size: u32,
    /// Compressed size between two decompression stages; unused here.
    intermediate_size: u32,
    /// Matched by cancellation; the title leaves it 0.
    tag: u64,
    name: *const c_char,
}

impl Request {
    /// The range of title memory the read writes, if it names it by address
    /// (not with `PAGE_DESTINATION`).
    fn address_destination(&self) -> Option<(usize, usize)> {
        (self.options & PAGE_DESTINATION == 0).then_some((self.destination as usize, self.destination_size as usize))
    }

    /// Our file object for a file-backed request (`None` for memory sources,
    /// unsupported options that never dereference `source`, or null).
    fn file_source(&self) -> Option<*mut Instance<File>> {
        (self.options & !(ZLIB | BCPACK) == 0 && !self.source.is_null())
            .then(|| self.source.cast_mut().cast())
    }
}

/// A queued read request, holding a reference on its file source (if any) so
/// releasing an `IDStorageFile` after enqueueing cannot free it while the
/// request is still queued or running.
struct QueuedRequest {
    request: Request,
    coalesced: Option<Arc<CoalescedRead>>,
    /// Counted in its group's `picked` ([`QueuedRequest::pick`]).
    picked: bool,
    /// Monotonic submission timestamp (`dstorage_clock_us`) when
    /// `XIAOHU_DSTORAGE_LAND_PROTECT=1`; 0 when off.
    submitted_us: u64,
}

impl QueuedRequest {
    fn new(request: Request) -> Self {
        if let Some(file) = request.file_source() {
            add_ref_instance(file);
        }
        Self {
            request,
            coalesced: None,
            picked: false,
            submitted_us: 0,
        }
    }

    #[inline]
    fn is_coalesced_reading(&self) -> bool {
        self.coalesced.as_deref().is_some_and(CoalescedRead::is_reading)
    }

    /// Whether the workers' next request is better another one, to begin with
    /// different groups ([`group_spread_enabled`]).
    fn is_anothers(&self) -> bool {
        self.coalesced.as_deref().is_some_and(CoalescedRead::is_anothers)
    }

    fn has_room(&self, budget: u64) -> bool {
        self.coalesced.as_deref().is_none_or(|group| group.has_room(budget))
    }

    /// A worker takes the request: its group is that worker's to read
    /// ([`CoalescedRead::pick`]), until [`QueuedRequest::release_coalesced`].
    fn pick(&mut self) {
        if let Some(group) = &self.coalesced {
            group.pick();
            self.picked = true;
        }
    }

    fn release_coalesced(&mut self) {
        if let Some(group) = self.coalesced.take() {
            // One dropped from the queue was never a worker's.
            if std::mem::take(&mut self.picked) {
                group.unpick();
            }
            group.release_member();
        }
    }

    /// Releases the held file reference early (outside the scheduler lock and
    /// before status completion is published).
    fn release_file(&mut self) {
        if let Some(file) = self.request.file_source() {
            self.request.source = std::ptr::null();
            release(file);
        }
    }
}

impl Drop for QueuedRequest {
    fn drop(&mut self) {
        self.release_coalesced();
        self.release_file();
    }
}

impl std::ops::Deref for QueuedRequest {
    type Target = Request;

    fn deref(&self) -> &Request {
        &self.request
    }
}

/// Whether a read the layer serves, enqueued and not finished or dropped,
/// writes title memory in `[at, at + len)` by address: the streaming
/// allocator's question before it hands a released block out again
/// (`xiaohu_gpu::pager` `install`).
pub fn destination_in_flight(at: usize, len: usize) -> bool {
    let Some(scheduler) = scheduler() else {
        return false;
    };
    scheduler.lock().destinations.meets(at, len)
}

// Request options.
/// Inflate zlib (RFC 1950) data.
const ZLIB: u64 = 1;
/// Bits 1-4: decode BCPack data of this BC format number (0: none).
const BCPACK: u64 = 0xf << 1;
/// The destination is physical pages: the title's streaming pager's pool
/// named its pages so, and it does not run (`xiaohu_gpu::pager`), so every
/// read names its destination by address. A request with it fails, said
/// once ([`execute`]).
const PAGE_DESTINATION: u64 = 1 << 21;
const MEMORY_SOURCE: u64 = 1 << 22;
// Bits 5-20 select a further transform, bit 23 a source in physical pages;
// The title's packages need neither, so requests with them fail.

enum Command {
    /// A read, with where its address destination lies, asked at its
    /// enqueue (`xiaohu_gpu::mips::destination`; none for page
    /// destinations): from then on the request names that memory, and one
    /// in a mip handle's transient buffer holds the buffer's memory until
    /// the request has run (`xiaohu_gpu::mips::landed`) or is dropped
    /// unrun (a queue closed).
    Read(QueuedRequest, Option<Destination>),
    Status(Status),
}


/// A status entry to write, holding a reference on its array.
struct Status {
    array: Array,
    index: u32,
    /// When the title submitted it.
    submitted: Stamp,
}

impl Drop for Status {
    fn drop(&mut self) {
        release(self.array);
    }
}

impl Status {
    fn state(&self) -> &StatusArray {
        // SAFETY: we hold a reference; the index was checked when enqueued.
        &unsafe { &*self.array }.state
    }

    fn entry(&self) -> &AtomicI32 {
        &self.state().entries[self.index as usize]
    }

    fn first_poll(&self) -> Option<u64> {
        let stamp = self.state().first_poll.get(self.index as usize)?.load(Ordering::Relaxed);
        (stamp != 0 && (stamp & 1) == 0).then_some(stamp >> 1)
    }
}

extern "system" fn enqueue_request(this: QueueRef, request: *const Request) {
    // SAFETY: the title passes its request (null tolerated).
    let Some(&request) = (unsafe { request.as_ref() }) else {
        return;
    };
    let into = request
        .address_destination()
        .map(|(at, len)| xiaohu_gpu::mips::destination(at, len));
    queue(this, Command::Read(QueuedRequest::new(request), into));
}

extern "system" fn enqueue_status(this: QueueRef, array: Array, index: u32) {
    // SAFETY: the title passes an array we created (null tolerated).
    let Some(state) = (unsafe { array.as_ref() }).map(|a| &a.state) else {
        return;
    };
    if !state.begin(index as usize) {
        tracing::warn!(index, "dstorage: status entry out of range");
        return;
    }
    add_ref_instance(array);
    queue(
        this,
        Command::Status(Status {
            array,
            index,
            submitted: Stamp::now(),
        }),
    );
}

/// Adds a command to the queue; blocks while the queue is full. A queue's
/// requests start at the title's Submit and not before.
///
/// The title fills a batch of up to 4,095 requests into a queue of 4,159
/// (`g_xmem_stream_batch_request_limit` 4095, set by sub_1428CB7D0; the
/// queue line in the log says its capacity) and only at its own Submit
/// (`xmem_pager_submit_vfn` 0x1400E88F0) makes their destinations: first
/// `xmem_pager_flush` 0x140F2C470 maps the batch's pages in its CPU window
/// (`XMemMapPhysicalPagesScatter`) and its GPU window (the page-mapping
/// copies) and writes each mapped page's physical frame into
/// `g_xmem_pager_page_frames` (`xmem_pager_set_page_frame` 0x1455AA6A0,
/// called only there), the array a page-destination request names; then
/// it enqueues the status entry and submits. A request started before
/// that reads the page array of the last mapping of those pages (no code
/// clears an entry when a page is unmapped: `xmem_pager_take_page_frame`
/// 0x14221BA60 leaves it) or zeros (`filled`), and an address destination
/// in the CPU window is written before its pages are mapped there: the
/// bytes go to the pages of the range's previous owner, and the pages the
/// title's resource gets keep what they held. The title sees the request
/// complete all the same and places the resource.
///
/// A queue submits on its own only when it is full and the title could
/// otherwise wait for room forever (never with the title's batches, which
/// fit).
fn queue(this: QueueRef, command: Command) {
    // SAFETY: a queue we created and the title still holds.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        drop_unrun(command);
        return;
    };
    let mut lanes = scheduler.lock();
    loop {
        let Some(lane) = lanes.lanes.get(&id).filter(|l| !l.closed) else {
            drop(lanes);
            drop_unrun(command);
            return; // closed: dropped (a status releases its array; mip reads land failed)
        };
        // One slot stays free, as the console's count of empty slots says.
        if lane.entries() + 1 < lane.capacity.max(2) {
            break;
        }
        // Full with commands the title has not submitted: nothing would
        // ever make room. They go now.
        if !lane.unsubmitted.is_empty() {
            let added = lanes.submit(id);
            scheduler.wake_workers(added, lanes.idle_workers);
            continue;
        }
        let wait_t0 = xiaohu_gpu::hitch_waits().then(std::time::Instant::now);
        lanes.finished_waiters += 1;
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
        lanes.finished_waiters -= 1;
        if let Some(t0) = wait_t0 {
            xiaohu_gpu::hitch_wait_record(
                xiaohu_gpu::WaitKind::CondVar,
                xiaohu_gpu::WaitSignaller::Dstorage,
                id as usize,
                0,
                t0.elapsed(),
            );
        }
    }
    let Lanes { lanes: queues, destinations, .. } = &mut *lanes;
    let Some(lane) = queues.get_mut(&id) else {
        drop(lanes);
        drop_unrun(command);
        return;
    };
    if let Command::Read(r, _) = &command { destinations.add(r.address_destination()); }
    lane.unsubmitted.push(command);
}

extern "system" fn submit(this: QueueRef) {
    let _zone = xiaohu_tracy::zone!("dstorage: the title submits");
    // SAFETY: as above.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    let (added, idle) = {
        let mut lanes = scheduler.lock();
        let pending = lanes.lanes.get(&id).map_or(0, |l| l.unsubmitted.len());
        tracing::trace!(commands = pending, "dstorage: submit");
        let added = lanes.submit(id);
        (added, lanes.idle_workers)
    };
    scheduler.wake_workers(added, idle);
    maybe_log_handle_stats();
    buffer_pool::maybe_log_warm_stats();
}

/// Ends the queue whatever its reference count: what was not started never
/// completes, and this returns once the reads already running have
/// finished. The title calls this, not `Release`.
extern "system" fn close(this: QueueRef) {
    // SAFETY: as above.
    close_lane(unsafe { &*this }.state.id);
}

/// A short actionable hint for common source-data failures.
fn failure_hint(hr: HRESULT) -> Option<&'static str> {
    match hr {
        INVALID_DATA => Some(
            "the compressed source was rejected as invalid; if this repeats for one title, verify its game files",
        ),
        END_OF_FILE => Some(
            "the requested range extends past the source length; check the request offset and file size",
        ),
        _ => None,
    }
}

/// A file's name for a log line: its last path component, with both `/` and
/// `\` taken as separators, trailing separators dropped and a drive-relative
/// `X:` prefix removed. Only a directory prefix is dropped: the component
/// itself is title-supplied data and may be anything. It is logged with `?`,
/// which escapes control characters instead of letting them break the line.
fn file_name(path: &str) -> &str {
    // A drive-relative `X:name` has no separator before its colon, and the
    // drive is not part of the name. Strip it before the last component is
    // taken: a colon later in the path can belong to that component
    // (`C:\dir\a:stream`).
    let path = match path.split_once(':') {
        Some((drive, rest)) if drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic() => {
            rest
        }
        _ => path,
    };
    let path = path.trim_end_matches(['\\', '/']);
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

/// Says why a request failed; its result. `file` is the identity of the file
/// the request reads, when its source is one of ours and has already been
/// used as a file (the title keeps it open until the request completes): the
/// line then names the file and its size, never a directory. A memory source,
/// a plain copy and an early validation error have no identity and get no
/// such fields.
fn fail(request: &Request, file: Option<&store::FileId>, hr: HRESULT, why: &str) -> HRESULT {
    match file {
        Some(file) => tracing::warn!(
            options = format_args!("{:#x}", request.options),
            offset = request.offset,
            source_size = request.source_size,
            destination_size = request.destination_size,
            intermediate_size = request.intermediate_size,
            tag = request.tag,
            name = text(request.name),
            file = ?file_name(file.path()),
            file_size = file.size(),
            hr = format_args!("{:#010x}", hr as u32),
            hint = ?failure_hint(hr),
            "dstorage: request failed: {why}"
        ),
        None => tracing::warn!(
            options = format_args!("{:#x}", request.options),
            offset = request.offset,
            source_size = request.source_size,
            destination_size = request.destination_size,
            intermediate_size = request.intermediate_size,
            tag = request.tag,
            name = text(request.name),
            hr = format_args!("{:#010x}", hr as u32),
            hint = ?failure_hint(hr),
            "dstorage: request failed: {why}"
        ),
    }
    hr
}

/// Reads, inflates and/or unpacks, and writes one request; how it was
/// served.
fn execute(
    request: &Request,
    into: Option<&Destination>,
    coalesced: Option<&Arc<CoalescedRead>>,
) -> Result<Served, HRESULT> {
    let _zone = xiaohu_tracy::zone!("dstorage: request", "{} B", request.destination_size);
    let options = request.options;
    let fail = |hr: HRESULT, why: &str| fail(request, None, hr, why);
    if options & PAGE_DESTINATION != 0 {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::error!(
                options = format_args!("{options:#x}"),
                destination_size = request.destination_size,
                name = text(request.name),
                "dstorage: requests that name their destination by physical pages are not supported: they fail \
                 with their destinations unwritten"
            );
        });
        return Err(E_NOTIMPL);
    }
    if options & !(ZLIB | BCPACK | MEMORY_SOURCE) != 0 {
        return Err(fail(E_NOTIMPL, "unsupported options"));
    }
    if request.source.is_null() || request.destination.is_null() {
        return Err(fail(E_INVALIDARG, "no source or destination"));
    }
    let bc = ((options & BCPACK) >> 1) as u8;
    let size = request.destination_size as usize;
    if options & (ZLIB | BCPACK) == 0 {
        if request.source_size > request.destination_size {
            return Err(fail(E_INVALIDARG, "source larger than destination"));
        }
        let size = request.source_size as usize;
        let dest_size = request.destination_size as usize;
        if !matches!(into, Some(Destination::Title | Destination::Buffer(_))) {
            return Err(fail(E_INVALIDARG, "copying"));
        }
        // A file read into a title address is the kernel's write, and the
        // kernel does not fault into the GPU side's guard: a block guarded
        // again between `kernel_write_begins` and the read (the guard over all
        // the views of a page protects other views from other threads) made
        // the read fail with ERROR_INVALID_USER_BUFFER, and the title stops
        // at the failed request (runs amd-C and amd-C2, seconds after the
        // world's first frame). It is read beside and copied in: our copy
        // faults into the guard like the title's own writes.
        let bounce = options & MEMORY_SOURCE == 0;
        if bounce {
            // Opt-in (`XIAOHU_STREAM_FAST=1`): held mip buffers
            // (`Destination::Buffer`) are owned non-write-watched memory, so
            // plain-file mip reads can read straight into the mip buffer
            // without a bounce allocation or extra memcpy (unless a coalesced
            // extent already read this range). Guarded `Destination::Title`
            // writes always stay on the bounce path.
            if stream_fast_enabled() && matches!(into, Some(Destination::Buffer(_))) {
                // SAFETY: a file object we created; `QueuedRequest` holds a reference on it.
                let state = &unsafe { &*request.source.cast::<Instance<File>>() }.state;
                let coalesced_slice = (size > 0)
                    .then_some(coalesced)
                    .flatten()
                    .and_then(|group| group.get_slice(state, request.offset, size));
                if let Some(slice) = coalesced_slice {
                    return stats::timed(Phase::Write, || {
                        into_destination(request, into, dest_size, |out| {
                            out[..size].copy_from_slice(&slice);
                            if size < dest_size {
                                out[size..].fill(0);
                            }
                            Ok(size)
                        })
                    })
                    .map(|()| Served::Plain)
                    .map_err(|hr| fail(hr, "copying"));
                }
                validate_file_range(state, request.offset, request.source_size)
                    .map_err(|hr| fail(hr, "reading the plain source"))?;
                return into_destination(request, into, dest_size, |out| {
                    if size > 0 {
                        read_into(request, &mut out[..size])?;
                    }
                    if size < dest_size {
                        out[size..].fill(0);
                    }
                    xiaohu_gpu::note_stream_fast_direct_mip_read(size as u64);
                    Ok(size)
                })
                .map(|()| Served::Plain)
                .map_err(|hr| fail(hr, "reading the plain source"));
            }
            // Read into our pooled bounce buffer (or shared coalesced extent)
            // BEFORE opening the title destination so title pages are not
            // opened or marked dirty while waiting on disk I/O or on failed reads.
            let data = read_source_with_group(request, coalesced)
                .map_err(|hr| fail(hr, "reading the plain source"))?;
            return stats::timed(Phase::Write, || {
                into_destination(request, into, size, |out| {
                    out.copy_from_slice(&data);
                    Ok(size)
                })
            })
            .map(|()| Served::Plain)
            .map_err(|hr| fail(hr, "copying"));
        }
        return stats::timed(Phase::Write, || {
            into_destination(request, into, size, |out| {
                read_into(request, out).map(|()| size)
            })
        })
        .map(|()| Served::Plain)
        .map_err(|hr| fail(hr, "copying"));
    }
    let use_crate_bcpack = bc != 0 && bc != 2 && bcpack_crate_enabled();
    let use_fast_bcpack = bc != 0 && !use_crate_bcpack && bcpack_fast_enabled();
    let crate_tables = if use_crate_bcpack {
        Some(crate_bcpack_tables()?)
    } else {
        None
    };
    let tables = if bc != 0 && !use_fast_bcpack && !use_crate_bcpack {
        Some(bcpack_tables()?)
    } else {
        None
    };
    let fast_tables = if use_fast_bcpack {
        Some(fast_bcpack_tables()?)
    } else {
        None
    };
    // The store: a BCPack request from a file it holds is written from
    // there, through the same destination path as a decode.
    let file = file_id(request);
    let wanted = store::wanted(request, file);
    let stored = wanted.as_ref().and_then(|w| stats::timed(Phase::Store, || w.get()));
    if let (Some(wanted), Some(stored)) = (&wanted, stored) {
        let bytes = stored.bytes();
        let mut decoded = Vec::new();
        if store::check() && store::grow_zeroed(&mut decoded, size).is_ok() {
            let n = unpacked_source(request, bc, None, file)
                .and_then(|source| unpack(request, bc, tables, fast_tables, crate_tables, &source, &mut decoded, file))
                .ok();
            wanted.checked(request, bytes, n.map(|n| &decoded[..n]));
        }
        let n = bytes.len().min(size);
        stats::timed(Phase::Write, || {
            into_destination(request, into, size, |out| {
                out[..n].copy_from_slice(&bytes[..n]);
                Ok(n)
            })
        })?;
        return Ok(Served::Stored);
    }
    let source = unpacked_source(request, bc, coalesced, file)?;
    let mut kept = None;
    stats::timed(Phase::Write, || {
        into_destination(request, into, size, |out| {
            let n = unpack(request, bc, tables, fast_tables, crate_tables, &source, out, file)?;
            if let Some(wanted) = &wanted {
                kept = stats::timed(Phase::Store, || wanted.keep(&out[..n]));
            }
            Ok(n)
        })
    })?;
    if let Some(kept) = kept {
        kept.put();
    }
    tracing::trace!(
        options = format_args!("{options:#x}"),
        offset = request.offset,
        size,
        "dstorage: request done"
    );
    Ok(Served::Decoded)
}

/// The store's name for a request's file (none for a memory source).
fn file_id(request: &Request) -> Option<&store::FileId> {
    if request.options & MEMORY_SOURCE != 0 {
        return None;
    }
    // SAFETY: a file object we created; `QueuedRequest` holds a reference on
    // it until the request finishes.
    unsafe { &*request.source.cast::<Instance<File>>() }
        .state
        .id
        .as_ref()
}

/// `XIAOHU_INFLATE_FAST` / `VICTORY_INFLATE_FAST` (default ON; `=0` restores
/// zero-initialized staging buffers and multi-step `NoFlush` loop): uses
/// single-shot `InflateFlush::Finish` and `decompress_uninit` for intermediate
/// buffers so cold bursts skip zero-filling before inflate.
fn inflate_fast_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let is_off = |k: &str| {
            std::env::var(k).is_ok_and(|v| {
                matches!(
                    v.trim(),
                    "0" | "false" | "off" | "no" | "FALSE" | "OFF" | "NO"
                )
            })
        };
        !(is_off("XIAOHU_INFLATE_FAST") || is_off("VICTORY_INFLATE_FAST"))
    })
}

#[inline]
fn stream_fast_enabled() -> bool {
    #[cfg(test)]
    {
        queue_tests::FORCE_STREAM_FAST
            .get()
            .unwrap_or_else(xiaohu_gpu::stream_fast)
    }
    #[cfg(not(test))]
    {
        xiaohu_gpu::stream_fast()
    }
}

/// Validates that `[offset, offset + source_size)` fits within `state.len()`.
/// Shared between staged reads (`read_file_bytes`), direct plain-file mip
/// reads, and unbuffered zlib retries.
fn validate_file_range(state: &File, offset: u64, source_size: u32) -> Result<(), HRESULT> {
    if source_size == 0 {
        return Ok(());
    }
    let file_len = state.len().map_err(|error| from_win32(&error))?;
    if offset
        .checked_add(u64::from(source_size))
        .is_none_or(|end| end > file_len)
    {
        return Err(END_OF_FILE);
    }
    Ok(())
}

/// Private sector-aligned buffer for `FILE_FLAG_NO_BUFFERING` direct reads.
struct AlignedBuf {
    ptr: std::ptr::NonNull<u8>,
    layout: std::alloc::Layout,
}

impl AlignedBuf {
    fn allocate(size: usize, align: usize) -> Result<Self, HRESULT> {
        if size == 0 {
            return Err(E_INVALIDARG);
        }
        let layout = std::alloc::Layout::from_size_align(size, align).map_err(|_| E_INVALIDARG)?;
        // SAFETY: `size > 0` checked above, `layout` is valid; zero-initializing
        // ensures `&[u8]` / `&mut [u8]` slices (including any tail past an
        // unaligned EOF) never observe uninitialized bytes.
        let raw = unsafe { std::alloc::alloc_zeroed(layout) };
        let ptr = std::ptr::NonNull::new(raw).ok_or(E_OUTOFMEMORY)?;
        Ok(Self { ptr, layout })
    }

    fn as_slice(&self) -> &[u8] {
        // SAFETY: `self.ptr` points to `self.layout.size()` initialized bytes.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.layout.size()) }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: exclusive borrow of `self.layout.size()` initialized writable bytes.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.layout.size()) }
    }
}

impl Drop for AlignedBuf {
    fn drop(&mut self) {
        // SAFETY: allocated with `self.layout` via `std::alloc::alloc_zeroed`.
        unsafe { std::alloc::dealloc(self.ptr.as_ptr(), self.layout) };
    }
}

/// Sector alignment for `FILE_FLAG_NO_BUFFERING` I/O on `file`. Uses a 4 KiB
/// floor (covers 512B, 4Kn, and page alignment) and queries `FILE_STORAGE_INFO`
/// for larger physical/logical sector sizes up to 64 KiB.
fn no_buffering_sector_align(file: &std::fs::File) -> usize {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_STORAGE_INFO, FileStorageInfo, GetFileInformationByHandleEx,
    };
    const MIN_ALIGN: usize = 4096;
    const MAX_ALIGN: usize = 65536;
    let mut info = std::mem::MaybeUninit::<FILE_STORAGE_INFO>::zeroed();
    // SAFETY: `file` is an open handle and `info` has exact `FILE_STORAGE_INFO` size.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStorageInfo,
            info.as_mut_ptr().cast(),
            std::mem::size_of::<FILE_STORAGE_INFO>() as u32,
        )
    };
    if ok != 0 {
        // SAFETY: initialized by `GetFileInformationByHandleEx`.
        let info = unsafe { info.assume_init() };
        let logical = info.LogicalBytesPerSector as usize;
        let atomic = info.PhysicalBytesPerSectorForAtomicity as usize;
        let sector = logical.max(atomic);
        if sector.is_power_of_two() && (MIN_ALIGN..=MAX_ALIGN).contains(&sector) {
            return sector;
        }
    }
    MIN_ALIGN
}

/// Reads `[offset, offset + len)` directly from disk by reopening `state.file`
/// with `FILE_FLAG_NO_BUFFERING` (bypassing the Windows file cache). Only called
/// on zlib failure recovery; keeps incomplete reads private.
fn read_file_no_buffering(state: &File, offset: u64, len: usize) -> Result<Vec<u8>, HRESULT> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_NO_BUFFERING, FILE_SHARE_READ, ReOpenFile,
    };
    const GENERIC_READ: u32 = 0x8000_0000;

    if len == 0 {
        return Ok(Vec::new());
    }
    let source_size = u32::try_from(len).map_err(|_| E_INVALIDARG)?;
    validate_file_range(state, offset, source_size)?;

    // SAFETY: `state.file` is an open handle; `ReOpenFile` returns a fresh
    // synchronous unbuffered handle owned exclusively by this call.
    let raw = unsafe {
        ReOpenFile(
            state.file.as_raw_handle(),
            GENERIC_READ,
            FILE_SHARE_READ,
            FILE_FLAG_NO_BUFFERING,
        )
    };
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return Err(from_win32(&std::io::Error::last_os_error()));
    }
    // SAFETY: newly opened handle owned solely by this scope.
    let direct_file = unsafe { std::fs::File::from_raw_handle(raw) };
    let align = no_buffering_sector_align(&direct_file);
    read_unbuffered_aligned(
        offset,
        len,
        align,
        |buf, at| direct_file.seek_read(buf, at),
        std::thread::sleep,
        std::time::Instant::now,
    )
}

/// Core sector-aligned direct read into a private [`AlignedBuf`], returning
/// only the requested `[offset, offset + len)` slice on full completion. The
/// file, the waits and the clock are the caller's, as [`read_whole`]'s.
fn read_unbuffered_aligned(
    offset: u64,
    len: usize,
    align: usize,
    mut read: impl FnMut(&mut [u8], u64) -> std::io::Result<usize>,
    mut wait: impl FnMut(std::time::Duration),
    mut now: impl FnMut() -> std::time::Instant,
) -> Result<Vec<u8>, HRESULT> {
    let align_u64 = align as u64;
    let aligned_offset = offset & !(align_u64 - 1);
    let head_skip = (offset - aligned_offset) as usize;
    let needed = head_skip.checked_add(len).ok_or(END_OF_FILE)?;
    let aligned_len = needed.checked_next_multiple_of(align).ok_or(END_OF_FILE)?;

    const MAX_DIRECT_READ_CHUNK: usize = 64 << 20;
    let mut aligned = AlignedBuf::allocate(aligned_len, align)?;
    let buf = aligned.as_mut_slice();
    let min_chunk = MIN_READ_CHUNK.max(align);
    let mut done = 0usize;
    // Cap each `seek_read` below `u32::MAX` at a sector-aligned 64 MiB chunk
    // so `FileExt::seek_read` never clamps `nNumberOfBytesToRead` to the
    // unaligned `u32::MAX` under `FILE_FLAG_NO_BUFFERING`.
    let mut chunk_cap = aligned_len.min(MAX_DIRECT_READ_CHUNK.max(align));
    let mut backoffs = RESOURCE_RETRY_BACKOFFS.into_iter();
    let mut retry_spent = std::time::Duration::ZERO;
    let mut in_retry = false;
    let guard = sleep_guard();

    while done < needed {
        let Some(at) = u64::try_from(done)
            .ok()
            .and_then(|n| aligned_offset.checked_add(n))
        else {
            return Err(END_OF_FILE);
        };
        let want = (aligned_len - done).min(chunk_cap);
        let attempt_start = in_retry.then(&mut now);
        match read(&mut buf[done..done + want], at) {
            Ok(0) => return Err(END_OF_FILE),
            Ok(n) => {
                if n > want {
                    return Err(E_FAIL);
                }
                done += n;
                in_retry = false;
                if done >= needed {
                    break;
                }
                // Under `FILE_FLAG_NO_BUFFERING`, a non-sector-aligned byte
                // count only occurs at EOF; if we still have fewer than
                // `needed` bytes, the file ended early.
                if n % align != 0 {
                    return Err(END_OF_FILE);
                }
            }
            Err(error) => {
                if !is_transient_resource_error(error.raw_os_error()) {
                    return Err(from_win32(&error));
                }
                if let Some(start) = attempt_start {
                    let took = now().saturating_duration_since(start);
                    retry_spent = retry_spent.saturating_add(counted_time(guard, took, RESOURCE_READ_COUNTED));
                }
                if retry_spent >= RESOURCE_RETRY_DEADLINE {
                    return Err(from_win32(&error));
                }
                in_retry = true;
                if want > min_chunk {
                    let half = (want / 2) & !(align - 1);
                    chunk_cap = half.max(min_chunk);
                    continue;
                }
                let Some(delay) = backoffs.next() else {
                    return Err(from_win32(&error));
                };
                let sleep_for = delay.min(RESOURCE_RETRY_DEADLINE.saturating_sub(retry_spent));
                let sleep_start = now();
                wait(sleep_for);
                let waited = now().saturating_duration_since(sleep_start).max(sleep_for);
                retry_spent = retry_spent.saturating_add(counted_time(guard, waited, sleep_for + RETRY_WAIT_OVER));
            }
        }
    }

    let mut out = Vec::new();
    out.try_reserve_exact(len).map_err(|_| E_OUTOFMEMORY)?;
    out.extend_from_slice(&aligned.as_slice()[head_skip..head_skip + len]);
    Ok(out)
}

/// Re-reads a file request's compressed bytes for zlib failure recovery: first
/// via `FILE_FLAG_NO_BUFFERING` (bypassing the Windows file cache), falling
/// back to a fresh buffered read if unbuffered direct I/O is unavailable.
/// Returns `(bytes, used_direct_io)`.
fn reread_for_zlib_retry(request: &Request) -> Result<(Vec<u8>, bool), HRESULT> {
    // SAFETY: a file object we created; `QueuedRequest` holds a reference on it.
    let state = &unsafe { &*request.source.cast::<Instance<File>>() }.state;
    let size = request.source_size as usize;
    match read_file_no_buffering(state, request.offset, size) {
        Ok(bytes) => Ok((bytes, true)),
        Err(direct_err) => {
            // Said, as the drive's own error may be the reason the stream was
            // bad: the request itself fails with the stream's error only.
            tracing::warn!(
                offset = request.offset,
                source_size = request.source_size,
                hr = format_args!("{:#010x}", direct_err as u32),
                "dstorage: a compressed read that failed could not be read again past the file cache; reading it again through it"
            );
            validate_file_range(state, request.offset, request.source_size)?;
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(size).map_err(|_| E_OUTOFMEMORY)?;
            bytes.resize(size, 0);
            if size > 0 {
                read_file_range(state, request.offset, &mut bytes)?;
            }
            Ok((bytes, false))
        }
    }
}

/// Keeps the original zlib failure if the retry fails too.
fn keep_first_inflate_error(
    first: HRESULT,
    retry: Result<usize, HRESULT>,
) -> Result<usize, HRESULT> {
    retry.map_err(|_| first)
}

/// Retries a failed zlib inflate into a private buffer, re-reading a file
/// source past Windows' file cache first.
///
/// The title stops at a failed request, so a stream that does not inflate is
/// read once more past Windows' file cache (falling back to a fresh buffered
/// read when direct I/O is unavailable) and inflated into private memory:
/// `out` may belong to the title, and the stream was good if another thread
/// wrote there meanwhile. The second try has to fill `out_len`, as the title's
/// chunks do; behind a shorter one would lie what the failed try wrote.
#[cold]
fn retry_zlib_inflate_into_bytes(
    request: &Request,
    file: Option<&store::FileId>,
    source: &[u8],
    out_len: usize,
    first_err: HRESULT,
) -> Result<Vec<u8>, HRESULT> {
    let is_file = request.options & MEMORY_SOURCE == 0;
    let (again, direct_io) = if is_file && !source.is_empty() {
        match reread_for_zlib_retry(request) {
            Ok((fresh, direct)) => (Some(fresh), direct),
            Err(hr) => {
                tracing::warn!(
                    offset = request.offset,
                    source_size = request.source_size,
                    hr = format_args!("{:#010x}", hr as u32),
                    file = ?file.map(|f| file_name(f.path())),
                    "dstorage: a compressed read that failed could not be read again; check the drive"
                );
                (None, false)
            }
        }
    } else {
        (None, false)
    };
    let mut beside = Vec::new();
    if beside.try_reserve_exact(out_len).is_err() {
        if stream_fast_enabled() && is_file {
            xiaohu_gpu::note_stream_fast_zlib_direct_retry(false);
        }
        return Err(first_err);
    }
    beside.resize(out_len, 0);
    let retry_source = again.as_deref().unwrap_or(source);
    match keep_first_inflate_error(first_err, inflate(retry_source, &mut beside)) {
        Ok(n) if n == out_len => {
            if stream_fast_enabled() && again.is_some() {
                xiaohu_gpu::note_stream_fast_zlib_direct_retry(true);
            }
            tracing::warn!(
                offset = request.offset,
                source_size = request.source_size,
                destination_size = request.destination_size,
                direct_io,
                bytes_changed = again.as_deref().is_some_and(|fresh| fresh != source),
                file = ?file.map(|f| file_name(f.path())),
                "dstorage: a compressed read that failed was good at the second try; if this repeats, check the PC's memory and drive"
            );
            Ok(beside)
        }
        Ok(_) | Err(_) => {
            if stream_fast_enabled() && is_file {
                xiaohu_gpu::note_stream_fast_zlib_direct_retry(false);
            }
            Err(first_err)
        }
    }
}

/// [`inflate`] of `source` for `request`, with a second try past Windows' file
/// cache into a private buffer before failing.
fn inflate_source(
    request: &Request,
    file: Option<&store::FileId>,
    source: &[u8],
    out: &mut [u8],
) -> Result<usize, HRESULT> {
    let hr = match inflate(source, out) {
        Ok(n) => return Ok(n),
        Err(hr) => hr,
    };
    match retry_zlib_inflate_into_bytes(request, file, source, out.len(), hr) {
        Ok(beside) => {
            out.copy_from_slice(&beside);
            Ok(beside.len())
        }
        Err(hr) => Err(fail(request, file, hr, "zlib")),
    }
}

/// [`inflate_uninit`] of `source` for `request`, with the same second-try
/// recovery as [`inflate_source`].
fn inflate_source_uninit(
    request: &Request,
    file: Option<&store::FileId>,
    source: &[u8],
    out: &mut [std::mem::MaybeUninit<u8>],
) -> Result<usize, HRESULT> {
    let hr = match inflate_uninit(source, out) {
        Ok(n) => return Ok(n),
        Err(hr) => hr,
    };
    match retry_zlib_inflate_into_bytes(request, file, source, out.len(), hr) {
        Ok(beside) => {
            for (dst, &byte) in out.iter_mut().zip(&beside) {
                dst.write(byte);
            }
            Ok(beside.len())
        }
        Err(hr) => Err(fail(request, file, hr, "zlib")),
    }
}

/// A compressed request's source as the last stage takes it: read, and
/// with zlib before BCPack (the console's order) inflated.
fn unpacked_source(
    request: &Request,
    bc: u8,
    coalesced: Option<&Arc<CoalescedRead>>,
    file: Option<&store::FileId>,
) -> Result<SourceBytes, HRESULT> {
    let source = read_source_with_group(request, coalesced)
        .map_err(|hr| fail(request, file, hr, "reading the source"))?;
    if bc != 0 && request.options & ZLIB != 0 {
        let needed = request.intermediate_size as usize;
        if tls_scratch_active() {
            if inflate_fast_enabled() {
                let mut packed = ScratchBuf::take_uninit(ScratchSlot::Packed, needed)
                    .map_err(|_| fail(request, file, E_OUTOFMEMORY, "allocating packed scratch"))?;
                let n = inflate_source_uninit(
                    request,
                    file,
                    &source,
                    packed.spare_capacity_mut(needed),
                )?;
                // SAFETY: `inflate_source_uninit` wrote exactly `n <= needed` initialized bytes.
                unsafe { packed.assume_init(n) };
                drop(source);
                return Ok(SourceBytes::Scratch(packed));
            }
            let mut packed = ScratchBuf::take(ScratchSlot::Packed, needed)
                .map_err(|_| fail(request, file, E_OUTOFMEMORY, "allocating packed scratch"))?;
            let n = inflate_source(request, file, &source, packed.as_mut_slice())?;
            packed.truncate(n);
            drop(source);
            return Ok(SourceBytes::Scratch(packed));
        }
        if inflate_fast_enabled() {
            let mut packed = buffer_pool::PooledBuf::try_take_uninit(needed)
                .map_err(|hr| fail(request, file, hr, "allocating packed scratch"))?;
            let n = inflate_source_uninit(
                request,
                file,
                &source,
                packed.spare_capacity_mut(needed),
            )?;
            // SAFETY: `inflate_source_uninit` wrote exactly `n <= needed` initialized bytes.
            unsafe { packed.assume_init(n) };
            drop(source);
            return Ok(SourceBytes::Pooled(packed));
        }
        let mut packed = buffer_pool::PooledBuf::try_take(needed)
            .map_err(|hr| fail(request, file, hr, "allocating packed scratch"))?;
        let n = inflate_source(request, file, &source, &mut packed)?;
        packed.truncate(n);
        drop(source);
        return Ok(SourceBytes::Pooled(packed));
    }
    Ok(source)
}

/// The last stage into `out` (the destination's size): BCPack with
/// `tables`/`fast_tables`/`crate_tables`, else zlib. Returns the bytes it produced.
fn unpack(
    request: &Request,
    bc: u8,
    tables: Option<&Tables>,
    fast_tables: Option<&bcpack::fast::Tables>,
    crate_tables: Option<&xiaohu_formats::bcpack_crate::Tables>,
    source: &[u8],
    out: &mut [u8],
    file: Option<&store::FileId>,
) -> Result<usize, HRESULT> {
    if let Some(ct) = crate_tables {
        let _zone = xiaohu_tracy::zone!("dstorage: bcpack");
        return stats::timed(Phase::Unpack, || {
            xiaohu_formats::bcpack_crate::decode(bc, source, out, ct)
        })
        .map(|()| out.len())
        .map_err(|e| fail(request, file, INVALID_DATA, &e.to_string()));
    }
    if let Some(ft) = fast_tables {
        let _zone = xiaohu_tracy::zone!("dstorage: bcpack");
        let block_bytes = if matches!(bc, 1 | 4) { 8 } else { 16 };
        let use_pipeline = bcpack_mt_pipeline_enabled()
            && out.len() / block_bytes >= bcpack::fast::PIPELINE_MIN_BLOCKS;
        let res = stats::timed(Phase::Unpack, || {
            if use_pipeline {
                bcpack::fast::decode_pipelined(
                    bc,
                    source,
                    out,
                    ft,
                    bcpack::fast::PIPELINE_MIN_BLOCKS,
                    try_dispatch_strip,
                )
            } else {
                bcpack::fast::decode(bc, source, out, ft)
            }
        });
        return res
            .map(|()| out.len())
            .map_err(|e| fail(request, file, INVALID_DATA, &e.to_string()));
    }
    match tables {
        Some(tables) => {
            let _zone = xiaohu_tracy::zone!("dstorage: bcpack");
            stats::timed(Phase::Unpack, || bcpack::decode(bc, source, out, tables))
                .map(|()| out.len())
                .map_err(|e| fail(request, file, INVALID_DATA, &e.to_string()))
        }
        None => inflate_source(request, file, source, out),
    }
}

/// Inflates a zlib stream into `out`, returning the bytes written. A stream
/// that ends short of `out` passes: the title's chunks fill it exactly, and
/// nothing says that is required.
fn inflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    let _zone = xiaohu_tracy::zone!("dstorage: inflate");
    stats::timed(Phase::Inflate, || {
        if inflate_fast_enabled() {
            // SAFETY: `[u8]` and `[MaybeUninit<u8>]` have identical layout and
            // `inflate_into_uninit` only writes initialized bytes.
            let uninit = unsafe {
                std::slice::from_raw_parts_mut(
                    out.as_mut_ptr().cast::<std::mem::MaybeUninit<u8>>(),
                    out.len(),
                )
            };
            inflate_into_uninit(source, uninit)
        } else {
            inflate_into(source, out)
        }
    })
}

fn inflate_uninit(source: &[u8], out: &mut [std::mem::MaybeUninit<u8>]) -> Result<usize, HRESULT> {
    let _zone = xiaohu_tracy::zone!("dstorage: inflate");
    stats::timed(Phase::Inflate, || inflate_into_uninit(source, out))
}

thread_local! {
    static DSTORAGE_INFLATE: std::cell::RefCell<zlib_rs::Inflate> =
        std::cell::RefCell::new(zlib_rs::Inflate::new(true, 15));
}

fn inflate_into_uninit(
    source: &[u8],
    out: &mut [std::mem::MaybeUninit<u8>],
) -> Result<usize, HRESULT> {
    DSTORAGE_INFLATE.with_borrow_mut(|state| {
        state.reset(true);
        let out_len = out.len();
        let mut scratch = [std::mem::MaybeUninit::uninit(); 1];
        let dest = if out_len == 0 { &mut scratch[..] } else { out };
        let status = if source.len() <= u32::MAX as usize && dest.len() <= u32::MAX as usize {
            state.decompress_uninit(source, dest, zlib_rs::InflateFlush::Finish)
        } else {
            let (mut in_pos, mut out_pos) = (0usize, 0usize);
            loop {
                match state.decompress_uninit(
                    &source[in_pos..],
                    &mut dest[out_pos..],
                    zlib_rs::InflateFlush::NoFlush,
                ) {
                    Ok(zlib_rs::Status::StreamEnd) => break Ok(zlib_rs::Status::StreamEnd),
                    Ok(zlib_rs::Status::Ok) => {
                        let next_in = state.total_in() as usize;
                        let next_out = state.total_out() as usize;
                        if next_in == in_pos && next_out == out_pos {
                            break Ok(zlib_rs::Status::BufError);
                        }
                        in_pos = next_in;
                        out_pos = next_out;
                    }
                    other => break other,
                }
            }
        };
        let written = state.total_out() as usize;
        match status {
            Ok(zlib_rs::Status::StreamEnd) if written <= out_len => Ok(written),
            other => {
                tracing::debug!(?other, "dstorage: zlib stream");
                Err(INVALID_DATA)
            }
        }
    })
}

fn inflate_into(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    DSTORAGE_INFLATE.with_borrow_mut(|state| {
        state.reset(true);
        // `Inflate::decompress` cannot distinguish a valid empty stream from
        // an insufficient buffer when `avail_out == 0`, so use a 1-byte scratch
        // destination and verify `written <= out_len` afterward.
        let out_len = out.len();
        let mut scratch = [0u8; 1];
        let dest = if out_len == 0 { &mut scratch[..] } else { out };
        let (mut in_pos, mut out_pos) = (0usize, 0usize);
        let status = loop {
            match state.decompress(
                &source[in_pos..],
                &mut dest[out_pos..],
                zlib_rs::InflateFlush::NoFlush,
            ) {
                Ok(zlib_rs::Status::StreamEnd) => break Ok(zlib_rs::Status::StreamEnd),
                Ok(zlib_rs::Status::Ok) => {
                    let next_in = state.total_in() as usize;
                    let next_out = state.total_out() as usize;
                    if next_in == in_pos && next_out == out_pos {
                        break Ok(zlib_rs::Status::BufError);
                    }
                    in_pos = next_in;
                    out_pos = next_out;
                }
                other => break other,
            }
        };
        let written = state.total_out() as usize;
        match status {
            Ok(zlib_rs::Status::StreamEnd) if written <= out_len => Ok(written),
            other => {
                tracing::debug!(?other, "dstorage: zlib stream");
                Err(INVALID_DATA)
            }
        }
    })
}

/// The BCPack format's constant tables, parsed once for the process. If
/// they do not parse every BCPack request fails: one warning, then debug.
fn bcpack_tables() -> Result<&'static Tables, HRESULT> {
    static TABLES: OnceLock<Result<Tables, String>> = OnceLock::new();
    static WARNED: AtomicBool = AtomicBool::new(false);
    match TABLES.get_or_init(load_bcpack_tables) {
        Ok(tables) => Ok(tables),
        Err(why) if !WARNED.swap(true, Ordering::Relaxed) => {
            tracing::warn!("dstorage: BCPack requests fail: {why}");
            Err(E_NOTIMPL)
        }
        Err(_) => {
            tracing::trace!("dstorage: BCPack request failed: no tables");
            Err(E_NOTIMPL)
        }
    }
}

/// The tables xiaohu ships with.
fn load_bcpack_tables() -> Result<Tables, String> {
    Tables::builtin().map_err(|e| format!("the built-in BCPack tables: {e}"))
}

/// Fast zero-alloc BCPack tables, parsed once for the process.
fn fast_bcpack_tables() -> Result<&'static bcpack::fast::Tables, HRESULT> {
    static TABLES: OnceLock<Result<bcpack::fast::Tables, String>> = OnceLock::new();
    static WARNED: AtomicBool = AtomicBool::new(false);
    match TABLES.get_or_init(|| {
        tracing::info!(
            avx2 = bcpack::fast::vector_lanes(),
            "dstorage: fast BCPack tables loaded (XIAOHU_BCPACK_SCALAR=1 / VICTORY_BCPACK_SCALAR=1 forces scalar)"
        );
        bcpack::fast::Tables::builtin().map_err(|e| format!("the built-in fast BCPack tables: {e}"))
    }) {
        Ok(tables) => Ok(tables),
        Err(why) if !WARNED.swap(true, Ordering::Relaxed) => {
            tracing::warn!("dstorage: fast BCPack requests fail: {why}");
            Err(E_NOTIMPL)
        }
        Err(_) => {
            tracing::trace!("dstorage: fast BCPack request failed: no tables");
            Err(E_NOTIMPL)
        }
    }
}

/// Opt-in `fast-bcpack` crate tables, parsed once for the process.
fn crate_bcpack_tables() -> Result<&'static xiaohu_formats::bcpack_crate::Tables, HRESULT> {
    static TABLES: OnceLock<Result<xiaohu_formats::bcpack_crate::Tables, String>> = OnceLock::new();
    static WARNED: AtomicBool = AtomicBool::new(false);
    match TABLES.get_or_init(|| {
        xiaohu_formats::bcpack_crate::Tables::builtin()
            .map_err(|e| format!("the built-in fast-bcpack tables: {e}"))
    }) {
        Ok(tables) => Ok(tables),
        Err(why) if !WARNED.swap(true, Ordering::Relaxed) => {
            tracing::warn!("dstorage: fast-bcpack requests fail: {why}");
            Err(E_NOTIMPL)
        }
        Err(_) => {
            tracing::trace!("dstorage: fast-bcpack request failed: no tables");
            Err(E_NOTIMPL)
        }
    }
}

/// Reads `request.source`'s file for `source_size` bytes at `offset`.
///
/// The range is checked against the file's length first: a request past the
/// end fails with [`END_OF_FILE`] instead of allocating the size it asked for
/// (a title ask can be `u32::MAX`, 4 GiB) on the way to failing. The bytes
/// land in a pooled scratch buffer, as before.
fn read_file_bytes(request: &Request) -> Result<SourceBytes, HRESULT> {
    let size = request.source_size as usize;
    if size == 0 {
        return Ok(if tls_scratch_active() {
            SourceBytes::Scratch(ScratchBuf::take(ScratchSlot::Read, 0).map_err(|_| E_OUTOFMEMORY)?)
        } else {
            SourceBytes::Pooled(buffer_pool::PooledBuf::try_take(0)?)
        });
    }
    // SAFETY: a file object we created; the title keeps it open.
    let state = &unsafe { &*request.source.cast::<Instance<File>>() }.state;
    validate_file_range(state, request.offset, request.source_size)?;
    if tls_scratch_active() {
        let mut bytes = ScratchBuf::take(ScratchSlot::Read, size).map_err(|_| E_OUTOFMEMORY)?;
        // Test-only pause after allocation; the probe retains its lifetime guard
        // in worker TLS until the enclosing execute call has finished.
        #[cfg(test)]
        queue_tests::observe_plain_payload(bytes.len());
        read_into(request, bytes.as_mut_slice())?;
        return Ok(SourceBytes::Scratch(bytes));
    }
    let mut bytes = buffer_pool::PooledBuf::try_take(size)?;
    // Test-only pause after allocation; the probe retains its lifetime guard
    // in worker TLS until the enclosing execute call has finished.
    #[cfg(test)]
    queue_tests::observe_plain_payload(bytes.len());
    read_into(request, &mut bytes)?;
    Ok(SourceBytes::Pooled(bytes))
}

/// A compressed request's source: borrowed from memory, or read from the
/// file into a pooled scratch buffer.
#[cfg(test)]
fn read_source(request: &Request) -> Result<SourceBytes, HRESULT> {
    read_source_with_group(request, None)
}

fn read_source_with_group(
    request: &Request,
    coalesced: Option<&Arc<CoalescedRead>>,
) -> Result<SourceBytes, HRESULT> {
    let _zone = xiaohu_tracy::zone!("dstorage: read the source");
    let size = request.source_size as usize;
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `size` bytes until completion.
        let bytes = unsafe { std::slice::from_raw_parts(request.source.cast(), size) };
        return Ok(SourceBytes::Borrowed(bytes));
    }
    if size > 0 && let Some(group) = coalesced {
        // SAFETY: a file object we created; `QueuedRequest` holds a reference on it.
        let state = &unsafe { &*request.source.cast::<Instance<File>>() }.state;
        if let Some(slice) = group.get_slice(state, request.offset, size) {
            return Ok(SourceBytes::Coalesced(slice));
        }
    }
    read_file_bytes(request)
}

/// Fills `out` (the source size) from the request's file or memory.
fn read_into(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    let _zone = xiaohu_tracy::zone!("dstorage: read");
    stats::timed(Phase::Read, || read_from(request, out))
}

/// Win32 transient memory / kernel-pool exhaustion error codes that can occur
/// on large or concurrent file reads (`ERROR_NOT_ENOUGH_MEMORY`,
/// `ERROR_OUTOFMEMORY`, `ERROR_NO_SYSTEM_RESOURCES`,
/// `ERROR_NONPAGED_SYSTEM_RESOURCES`, `ERROR_PAGED_SYSTEM_RESOURCES`,
/// `ERROR_WORKING_SET_QUOTA`, `ERROR_COMMITMENT_LIMIT`).
const ERROR_NO_SYSTEM_RESOURCES: i32 = 1450;

fn is_transient_resource_error(code: Option<i32>) -> bool {
    matches!(code, Some(8 | 14 | ERROR_NO_SYSTEM_RESOURCES | 1451 | 1452 | 1453 | 1455))
}

/// Win32 codes of a read the drive (or the way to it) did not serve this
/// time: not ready (21), a general failure (31), a part of the file locked by
/// another program (33), a network drive's two (59, 64), a time-out (121),
/// busy (170), a read cancelled from outside (995), and an I/O error of the
/// device (1117), which a USB drive gives while its link is reset and a disk
/// while it spins up. The same read a moment later is served. Not in it: a bad
/// checksum (23), which the driver has tried again itself, and the codes of a
/// handle that is dead for good.
fn is_transient_device_error(code: Option<i32>) -> bool {
    matches!(code, Some(21 | 31 | 33 | 59 | 64 | 121 | 170 | 995 | 1117))
}

/// Waits before the next try of a read refused by [`is_transient_device_error`]:
/// 3.9 s in all, for one request.
const DEVICE_RETRY_BACKOFFS: [std::time::Duration; 6] = [
    std::time::Duration::from_millis(20),
    std::time::Duration::from_millis(100),
    std::time::Duration::from_millis(250),
    std::time::Duration::from_millis(500),
    std::time::Duration::from_millis(1000),
    std::time::Duration::from_millis(2000),
];

/// No further try once this long has gone by since the request's first such
/// refusal: a refusal can itself take a driver's whole time-out. Counted by
/// [`counted_time`].
const DEVICE_RETRY_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// The most one read counts against [`DEVICE_RETRY_DEADLINE`]: half of it, so
/// that a read the PC slept through is always tried once more, and a drive that
/// takes its whole time-out for each refusal is not asked for minutes.
const DEVICE_READ_COUNTED: std::time::Duration = std::time::Duration::from_secs(5);
/// The same for [`RESOURCE_RETRY_DEADLINE`].
const RESOURCE_READ_COUNTED: std::time::Duration = std::time::Duration::from_millis(250);
/// What a wait between two tries counts at most past the time asked for.
const RETRY_WAIT_OVER: std::time::Duration = std::time::Duration::from_millis(100);

/// `XIAOHU_SLEEP_GUARD` (alias `VICTORY_SLEEP_GUARD`), on by default: time the
/// PC slept, or this process stood, does not use up the time for retries, here
/// and for a save's files (`super::xgamesave`). Read once.
pub(super) fn sleep_guard() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_SLEEP_GUARD", "VICTORY_SLEEP_GUARD").unwrap_or(true)
    })
}

/// What a step of a retry that `took` so long counts against its deadline.
/// Windows' clock goes on while the PC sleeps, and a drive refuses reads just
/// then: a wait of 20 ms was over hours later, and the next refusal, while the
/// drive still woke up, was the last. So with `guard` a step counts `most` at
/// most.
fn counted_time(guard: bool, took: std::time::Duration, most: std::time::Duration) -> std::time::Duration {
    if guard { took.min(most) } else { took }
}

/// Smallest chunk `read_whole` splits down to after
/// [`ERROR_NO_SYSTEM_RESOURCES`]: small enough to satisfy fragmented kernel I/O
/// mappings while keeping the syscall count bounded on multi-MiB requests.
const MIN_READ_CHUNK: usize = 64 << 10;

/// Backoff delays between [`ERROR_NO_SYSTEM_RESOURCES`] retries once the read
/// chunk is already at or below [`MIN_READ_CHUNK`] (260 ms total sleep budget).
const RESOURCE_RETRY_BACKOFFS: [std::time::Duration; 3] = [
    std::time::Duration::from_millis(10),
    std::time::Duration::from_millis(50),
    std::time::Duration::from_millis(200),
];

/// Hard ceiling on cumulative retry and backoff time spent recovering from
/// [`ERROR_NO_SYSTEM_RESOURCES`] within one request, counted by [`counted_time`].
const RESOURCE_RETRY_DEADLINE: std::time::Duration = std::time::Duration::from_millis(500);

/// Fills `out` starting at `offset` using `read`.
///
/// A failed DirectStorage request stops the title, so transient
/// `ERROR_NO_SYSTEM_RESOURCES` (1450) errors recover in place from the first
/// unread byte: reads larger than [`MIN_READ_CHUNK`] halve their chunk limit
/// first, and reads already at or below [`MIN_READ_CHUNK`] retry with bounded
/// backoff ([`RESOURCE_RETRY_BACKOFFS`]) capped by [`RESOURCE_RETRY_DEADLINE`].
/// A read the drive did not serve this time ([`is_transient_device_error`]) is
/// made again from the same byte after a wait ([`DEVICE_RETRY_BACKOFFS`],
/// [`DEVICE_RETRY_DEADLINE`]). Any other OS error, premature EOF (`Ok(0)`), or exhausted retry budget fails
/// closed immediately.
fn read_whole(
    out: &mut [u8],
    offset: u64,
    mut read: impl FnMut(&mut [u8], u64) -> std::io::Result<usize>,
    mut wait: impl FnMut(std::time::Duration),
    mut now: impl FnMut() -> std::time::Instant,
) -> Result<(), HRESULT> {
    let mut done = 0usize;
    let mut chunk_cap = out.len();
    let mut backoffs = RESOURCE_RETRY_BACKOFFS.into_iter();
    let mut retry_spent = std::time::Duration::ZERO;
    let mut in_retry = false;
    let mut splits = 0u32;
    let mut retries = 0u32;
    let mut device_waits = DEVICE_RETRY_BACKOFFS.into_iter();
    // Since the first refusal: what is counted, and the end of the last wait.
    let mut device_spent = std::time::Duration::ZERO;
    let mut device_from: Option<std::time::Instant> = None;
    let mut device_retries = 0u32;
    let guard = sleep_guard();

    while done < out.len() {
        let Some(at) = u64::try_from(done).ok().and_then(|n| offset.checked_add(n)) else {
            return Err(END_OF_FILE);
        };
        let want = (out.len() - done).min(chunk_cap);
        let attempt_start = in_retry.then(&mut now);
        match read(&mut out[done..done + want], at) {
            Ok(0) => return Err(END_OF_FILE),
            Ok(n) => {
                if n > want {
                    return Err(E_FAIL);
                }
                done += n;
                in_retry = false;
            }
            Err(error) if is_transient_device_error(error.raw_os_error()) => {
                let at = now();
                if let Some(from) = device_from {
                    let took = at.saturating_duration_since(from);
                    device_spent = device_spent.saturating_add(counted_time(guard, took, DEVICE_READ_COUNTED));
                }
                if device_spent >= DEVICE_RETRY_DEADLINE {
                    return Err(from_win32(&error));
                }
                let Some(delay) = device_waits.next() else {
                    return Err(from_win32(&error));
                };
                if device_retries == 0 {
                    tracing::warn!(offset, size_bytes = out.len(), %error, "dstorage: the drive did not serve a read, trying again");
                }
                device_retries += 1;
                wait(delay);
                let after = now();
                let took = after.saturating_duration_since(at);
                device_spent = device_spent.saturating_add(counted_time(guard, took, delay + RETRY_WAIT_OVER));
                device_from = Some(after);
            }
            Err(error) => {
                if !is_transient_resource_error(error.raw_os_error()) {
                    return Err(from_win32(&error));
                }
                if let Some(start) = attempt_start {
                    let took = now().saturating_duration_since(start);
                    retry_spent = retry_spent.saturating_add(counted_time(guard, took, RESOURCE_READ_COUNTED));
                }
                if retry_spent >= RESOURCE_RETRY_DEADLINE {
                    return Err(from_win32(&error));
                }
                in_retry = true;
                if want > MIN_READ_CHUNK {
                    chunk_cap = (want / 2).max(MIN_READ_CHUNK);
                    splits += 1;
                    continue;
                }
                let Some(delay) = backoffs.next() else {
                    return Err(from_win32(&error));
                };
                let remaining_budget = RESOURCE_RETRY_DEADLINE.saturating_sub(retry_spent);
                let sleep_for = delay.min(remaining_budget);
                let sleep_start = now();
                wait(sleep_for);
                let waited = now().saturating_duration_since(sleep_start).max(sleep_for);
                retry_spent = retry_spent.saturating_add(counted_time(guard, waited, sleep_for + RETRY_WAIT_OVER));
                retries += 1;
            }
        }
    }

    if splits > 0 || retries > 0 {
        tracing::debug!(
            offset,
            size_bytes = out.len(),
            chunk_bytes = chunk_cap,
            splits,
            retries,
            "dstorage: recovered file read after ERROR_NO_SYSTEM_RESOURCES"
        );
    }
    if device_retries > 0 {
        tracing::warn!(offset, size_bytes = out.len(), device_retries, "dstorage: the read was served after all");
    }
    Ok(())
}

struct OverlappedEvent(windows_sys::Win32::Foundation::HANDLE);

impl OverlappedEvent {
    fn new() -> std::io::Result<Self> {
        // SAFETY: manual-reset, initially non-signaled anonymous event.
        let handle = unsafe {
            windows_sys::Win32::System::Threading::CreateEventW(
                std::ptr::null(),
                1,
                0,
                std::ptr::null(),
            )
        };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(handle))
    }
}

impl Drop for OverlappedEvent {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: event handle owned by this thread-local wrapper.
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

/// Reads up to `out.len()` bytes at `offset` from an overlapped `file` handle
/// without serializing across worker threads on Windows' synchronous file lock.
fn read_overlapped(file: &std::fs::File, out: &mut [u8], offset: u64) -> std::io::Result<usize> {
    use windows_sys::Win32::Foundation::{ERROR_HANDLE_EOF, ERROR_IO_PENDING, GetLastError};
    use windows_sys::Win32::Storage::FileSystem::ReadFile;
    use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};

    if out.is_empty() {
        return Ok(0);
    }
    thread_local! {
        static EVENT: std::cell::OnceCell<OverlappedEvent> = const { std::cell::OnceCell::new() };
    }
    let event = EVENT.with(|cell| -> std::io::Result<windows_sys::Win32::Foundation::HANDLE> {
        if let Some(ev) = cell.get() {
            return Ok(ev.0);
        }
        let ev = OverlappedEvent::new()?;
        let raw = ev.0;
        let _ = cell.set(ev);
        Ok(raw)
    })?;

    let to_read = out.len().min(64 << 20) as u32;
    let mut ov = OVERLAPPED {
        Internal: 0,
        InternalHigh: 0,
        Anonymous: OVERLAPPED_0 {
            Anonymous: OVERLAPPED_0_0 {
                Offset: offset as u32,
                OffsetHigh: (offset >> 32) as u32,
            },
        },
        hEvent: event,
    };
    xiaohu_gpu::hitch_wait_signalled(event as usize, xiaohu_gpu::WaitSignaller::Dstorage);
    let handle = file.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
    let mut transferred: u32 = 0;
    // SAFETY: `handle` is a live `FILE_FLAG_OVERLAPPED` file handle, `out` has
    // at least `to_read` writable bytes and remains valid until `GetOverlappedResult`
    // returns, and `ov` stays pinned on the stack until the I/O finishes.
    let ok = unsafe {
        ReadFile(
            handle,
            out.as_mut_ptr(),
            to_read,
            std::ptr::null_mut(),
            &mut ov,
        )
    };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        if err == ERROR_HANDLE_EOF {
            return Ok(0);
        }
        if err != ERROR_IO_PENDING {
            return Err(std::io::Error::from_raw_os_error(err as i32));
        }
    }
    // SAFETY: `ov` was just submitted to `ReadFile` on `handle`; blocking wait
    // ensures `out` and `ov` stay alive until the kernel completes the request.
    let done = unsafe { GetOverlappedResult(handle, &ov, &mut transferred, 1) };
    if done == 0 {
        let err = unsafe { GetLastError() };
        if err == ERROR_HANDLE_EOF {
            return Ok(transferred as usize);
        }
        return Err(std::io::Error::from_raw_os_error(err as i32));
    }
    Ok(transferred as usize)
}

fn read_file_range(state: &File, offset: u64, out: &mut [u8]) -> Result<(), HRESULT> {
    let _hitch = xiaohu_gpu::hitch_file_read_of(xiaohu_gpu::FileReadSource::Dstorage);
    let reader = state.reader();
    let use_overlapped = reader.is_none() && state.overlapped;
    let file = reader.as_ref().map_or(&state.file, |r| &r.file);
    let began = std::time::Instant::now();
    let read = read_whole(
        out,
        offset,
        |buf, at| {
            if use_overlapped {
                read_overlapped(file, buf, at)
            } else {
                file.seek_read(buf, at)
            }
        },
        std::thread::sleep,
        std::time::Instant::now,
    );
    xiaohu_gpu::storage_waited(began.elapsed());
    if let Some(reader) = reader {
        state.return_reader(reader);
    }
    read
}

fn read_from(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `out.len()` bytes until completion.
        out.copy_from_slice(unsafe { std::slice::from_raw_parts(request.source.cast(), out.len()) });
        return Ok(());
    }
    // SAFETY: a file object we created; `QueuedRequest` holds a reference on
    // it until the request finishes.
    let state = &unsafe { &*request.source.cast::<Instance<File>>() }.state;
    read_file_range(state, request.offset, out)
}

/// Runs `fill` on the destination's first `len` bytes; `fill` returns how
/// many it produced. GPU-visible destinations are host memory like the
/// rest (GPU address = CPU address), so the address is written in place.
/// `into` is where the destination lies, asked at the request's enqueue
/// ([`Command::Read`]). One inside a mip handle's transient buffer
/// (`xiaohu_gpu::mips::read_into`) is the layer's own memory: written
/// there, with nothing announced. One that is a handle, or that runs past
/// such a buffer, is no memory to write: the request fails.
fn into_destination(
    request: &Request,
    into: Option<&Destination>,
    len: usize,
    fill: impl FnOnce(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    let _zone = xiaohu_tracy::zone!("dstorage: into the destination");
    match into {
        Some(Destination::Title) => {}
        Some(Destination::Buffer(_)) => {
            // SAFETY: the buffer holds the request's `destination_size`
            // bytes, at least `len`, and the request's hold keeps them until
            // it has run.
            let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
            return fill(out).map(drop);
        }
        // (None: a page destination, which `execute` fails before.)
        Some(Destination::Refused) | None => return Err(E_INVALIDARG),
    }
    // Opens the guarded blocks. `fill` writes from user mode (a file read is
    // read beside first, see `execute`), so a block guarded again meanwhile
    // faults into the guard instead of failing the write.
    let written = xiaohu_gpu::kernel_write_begins(request.destination as usize, len);
    // SAFETY: the title's destination holds `destination_size` bytes, at
    // least `len`, and nothing else writes it until completion.
    let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
    let done = fill(out);
    // The GPU side is told the bytes changed once they are in: `fill` reads
    // the file and decodes, and told before it a submission or a texture
    // drain that began meanwhile took the destination half written, with
    // nothing to tell it again. (After a failure too: part may be written.)
    xiaohu_gpu::kernel_wrote(written);
    done.map(drop)
}

/// Slots by the 2020 order, which the argument shapes at
/// the title's call sites match (0x18, 0x20, 0x30 and 0x40 are called).
/// Spare slots follow, as on the factory: a method a newer interface adds
/// logs its offset instead of jumping into whatever lies past the table.
static QUEUE_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<Queue> as *const (),
    release::<Queue> as *const (),
    enqueue_request as *const (), // 0x18
    enqueue_status as *const (),  // 0x20
    missing::<5> as *const (),    // 0x28 (2020: fence signal)
    submit as *const (),          // 0x30
    missing::<7> as *const (),    // 0x38 (2020: cancel by tag)
    close as *const (),           // 0x40
    missing::<9> as *const (),    // 0x48 (2020: error event)
    missing::<10> as *const (),   // 0x50 (2020: error record)
    missing::<11> as *const (),   // 0x58 (2020: queue info)
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dstorage",
        dlls: &["xcrdapi.dll"],
        exports: vec![hle_export!(DStorageGetFactory)],
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    thread_local! {
        pub(super) static FORCE_STREAM_FAST: std::cell::Cell<Option<bool>> =
            const { std::cell::Cell::new(None) };
    }

    pub(super) struct StreamFastGuard(Option<bool>);

    impl Drop for StreamFastGuard {
        fn drop(&mut self) {
            FORCE_STREAM_FAST.set(self.0);
        }
    }

    pub(super) fn with_stream_fast(on: bool) -> StreamFastGuard {
        StreamFastGuard(FORCE_STREAM_FAST.replace(Some(on)))
    }

    #[test]
    fn invalid_source_errors_include_a_repair_hint() {
        assert!(failure_hint(INVALID_DATA).is_some_and(|hint| {
            hint.contains("compressed source") && hint.contains("verify its game files")
        }));
        assert!(failure_hint(END_OF_FILE).is_some_and(|hint| {
            hint.contains("requested range") && hint.contains("file size")
        }));
        assert_eq!(failure_hint(E_INVALIDARG), None);
    }

    /// The queue's table has spare slots past the 2020 ones, each its own
    /// logging stub, so a newer method never jumps past the table.
    #[test]
    fn the_queue_table_has_room_after_its_last_method() {
        let table = &QUEUE_VTABLE.0;
        assert!(table.len() >= 16, "{} slots", table.len());
        let spares = &table[12..];
        assert!(spares.iter().all(|f| !f.is_null()));
        for (i, f) in spares.iter().enumerate() {
            assert!(!spares[..i].contains(f), "spare slot {} repeats", 12 + i);
        }
    }

    #[test]
    fn the_staging_gate_charges_plain_files_and_the_overlapping_decode_buffers() {
        let base = Request {
            options: 0, destination: std::ptr::null_mut(), _page_offset: 0, destination_size: 64 << 20,
            source: std::ptr::null(), offset: 0, source_size: 8 << 20, intermediate_size: 24 << 20,
            tag: 0, name: std::ptr::null(),
        };
        let size = |options| staging_bytes(&Request { options, ..base });
        assert_eq!(size(0) * 4, STAGING);
        assert_eq!(size(MEMORY_SOURCE), 0);
        assert_eq!(size(ZLIB), 8 << 20);
        assert_eq!(size(ZLIB | 2), STAGING);
        assert_eq!(size(MEMORY_SOURCE | ZLIB | 2), 24 << 20);
    }

    #[test]
    fn staging_mb_is_clamped_to_the_documented_range() {
        assert_eq!(staging_mb(Some("16")), Some(16));
        assert_eq!(staging_mb(Some("512")), Some(512));
        assert_eq!(staging_mb(Some("15")), Some(16));
        assert_eq!(staging_mb(Some("513")), Some(512));
        assert_eq!(staging_mb(Some(" 100 ")), Some(100));
    }

    #[test]
    fn a_staging_size_of_our_own_shrinks_while_memory_is_short() {
        let (mib, gib) = (1u64 << 20, 1u64 << 30);
        assert_eq!(fixed_staging(64 * mib, true, || gib - 1), 32 * mib);
        assert_eq!(fixed_staging(64 * mib, true, || gib), 64 * mib);
        assert_eq!(fixed_staging(16 * mib, true, || 0), 16 * mib, "never larger");
        assert_eq!(fixed_staging(64 * mib, false, || 0), 64 * mib, "a person's size stays");
    }

    #[test]
    fn a_staging_size_past_u64_clamps_like_a_valid_huge_one() {
        // u64::MAX, 2^64, and u128::MAX: past the old parse width a value
        // used to fall through to the title's size instead of clamping.
        assert_eq!(staging_mb(Some("18446744073709551615")), Some(512));
        assert_eq!(staging_mb(Some("18446744073709551616")), Some(512));
        assert_eq!(staging_mb(Some("340282366920938463463374607431768211455")), Some(512));
        assert_eq!(staging_mb(Some("abc")), None);
        assert_eq!(staging_mb(Some("-5")), None);
        assert_eq!(staging_mb(Some("")), None);
        assert_eq!(staging_mb(None), None);
    }

    /// Workers reading one file at once each read through a handle of
    /// their own, which is kept for the next read.
    #[test]
    fn concurrent_reads_of_a_file_take_handles_of_their_own() {
        let path = std::env::temp_dir().join(format!("xiaohu-dstorage-readers-{}", std::process::id()));
        let bytes: Vec<u8> = (0..64u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let state = File::new(std::fs::File::open(&path).unwrap(), Some(false), None);
        let (mut a, mut b) = (state.reader().unwrap(), state.reader().unwrap());
        let handles = [
            state.file.as_raw_handle(),
            a.file.as_raw_handle(),
            b.file.as_raw_handle(),
        ];
        assert!(handles[0] != handles[1] && handles[0] != handles[2] && handles[1] != handles[2]);
        // Each its own file object (a duplicated handle would share one, and
        // its reads would still wait for each other): positions are apart.
        use std::io::Seek;
        a.file.seek(std::io::SeekFrom::Start(9)).unwrap();
        assert_eq!(b.file.stream_position().unwrap(), 0);
        state.return_reader(a);
        state.return_reader(b);

        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
        let request = Request {
            options: 0, destination: std::ptr::null_mut(), _page_offset: 0, destination_size: 16,
            source: file.cast_const(), offset: 40, source_size: 16, intermediate_size: 0, tag: 0,
            name: std::ptr::null(),
        };
        let mut out = [0u8; 16];
        assert_eq!(read_from(&request, &mut out), Ok(()));
        assert_eq!(out[..], bytes[40..56]);
        let mut past = [0u8; 32];
        assert_eq!(read_from(&request, &mut past), Err(END_OF_FILE));
        // SAFETY: created above and not shared.
        assert_eq!(unsafe { &*file.cast::<Instance<File>>() }.state.readers.lock().unwrap().len(), 2);
        release::<File>(file.cast());
        std::fs::remove_file(&path).unwrap();
    }

    /// Only a drive known not to seek reads side by side: one that seeks,
    /// or one the host can't tell, keeps reading through its one handle.
    #[test]
    fn only_a_drive_known_not_to_seek_reads_side_by_side() {
        let path = std::env::temp_dir().join(format!("xiaohu-dstorage-seeks-{}", std::process::id()));
        let bytes: Vec<u8> = (0..64u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        for (seeks, side_by_side) in [(Some(false), true), (Some(true), false), (None, false)] {
            let state = File::new(std::fs::File::open(&path).unwrap(), seeks, None);
            assert_eq!(state.reader().is_some(), side_by_side, "{seeks:?}");
            let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
            let request = Request {
                options: 0, destination: std::ptr::null_mut(), _page_offset: 0, destination_size: 16,
                source: file.cast_const(), offset: 8, source_size: 16, intermediate_size: 0, tag: 0,
                name: std::ptr::null(),
            };
            let mut out = [0u8; 16];
            assert_eq!(read_from(&request, &mut out), Ok(()));
            assert_eq!(out[..], bytes[8..24]);
            // A reopened handle is kept for the next read; none is opened otherwise.
            // SAFETY: created above and not shared.
            let kept = unsafe { &*file.cast::<Instance<File>>() }.state.readers.lock().unwrap().len();
            assert_eq!(kept, usize::from(side_by_side), "{seeks:?}");
            release::<File>(file.cast());
        }

        // The real query, through `open_file`: the file starts the way
        // `File::new` says for whatever this drive answers.
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut raw = std::ptr::null_mut();
        assert_eq!(open_file(std::ptr::null(), wide.as_ptr(), std::ptr::null(), &mut raw), 0);
        // SAFETY: just created and not shared.
        let state = &unsafe { &*raw.cast::<Instance<File>>() }.state;
        assert_eq!(
            state.no_readers.load(Ordering::Relaxed),
            !own_handles_enabled() || seek_penalty(&state.file) != Some(false)
        );
        if own_handles_enabled() {
            assert_eq!(state.max_readers, max_readers_per_file());
        }
        release::<File>(raw.cast());
        std::fs::remove_file(&path).unwrap();
    }

    /// A file the host refuses to reopen (here: held without sharing)
    /// stops trying and reads through its own handle, to the end and past.
    #[test]
    fn a_file_that_cannot_be_reopened_reads_through_its_own_handle() {
        use std::os::windows::fs::OpenOptionsExt;
        let path = std::env::temp_dir().join(format!("xiaohu-dstorage-unshared-{}", std::process::id()));
        let bytes: Vec<u8> = (0..64u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let state = File::new(
            std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap(),
            Some(false),
            None,
        );
        assert!(state.reader().is_none());
        assert!(state.no_readers.load(Ordering::Relaxed));
        assert_eq!(state.live_readers.load(Ordering::Acquire), 0);

        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
        let request = |offset| Request {
            options: 0, destination: std::ptr::null_mut(), _page_offset: 0, destination_size: 16,
            source: file.cast_const(), offset, source_size: 16, intermediate_size: 0, tag: 0,
            name: std::ptr::null(),
        };
        for _ in 0..2 {
            let mut out = [0u8; 16];
            assert_eq!(read_from(&request(48), &mut out), Ok(()));
            assert_eq!(out[..], bytes[48..64]);
            assert_eq!(read_from(&request(56), &mut out), Err(END_OF_FILE));
        }
        // SAFETY: created above and not shared.
        assert!(unsafe { &*file.cast::<Instance<File>>() }.state.readers.lock().unwrap().is_empty());
        release::<File>(file.cast());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn own_handles_switch_parses_values() {
        assert_eq!(parse_own_handles(None), Ok(false));
        assert_eq!(parse_own_handles(Some("")), Ok(false));
        assert_eq!(parse_own_handles(Some("  ")), Ok(false));
        for on in ["1", "on", "ON", "true", "True", "yes", " 1 "] {
            assert_eq!(parse_own_handles(Some(on)), Ok(true), "{on}");
        }
        for off in ["0", "off", "OFF", "false", "False", "no", " 0 "] {
            assert_eq!(parse_own_handles(Some(off)), Ok(false), "{off}");
        }
        assert_eq!(parse_own_handles(Some("maybe")), Err("maybe"));
    }

    /// A file's reader pool never holds more reopened handles than its cap
    /// (= worker count), even when more threads read concurrently.
    #[test]
    fn reader_pool_is_bounded_by_worker_cap_and_reuses_handles() {
        let path = std::env::temp_dir().join(format!(
            "xiaohu-dstorage-cap-{}.bin",
            std::process::id()
        ));
        let len = 64 * 1024usize;
        let expected: Vec<u8> = (0..len).map(|i| ((i.wrapping_mul(17) ^ (i >> 5)) & 0xff) as u8).collect();
        std::fs::write(&path, &expected).unwrap();

        let cap = 3usize;
        let state = File::new_with_cap(std::fs::File::open(&path).unwrap(), Some(false), None, cap);
        // Take `cap` handles at once: all succeed with distinct raw handles.
        let mut held = Vec::new();
        for _ in 0..cap {
            held.push(state.reader().expect("within cap"));
        }
        assert_eq!(state.live_readers.load(Ordering::Acquire), cap);
        // Next request beyond the cap returns None rather than opening a 4th handle.
        assert!(state.reader().is_none());
        assert_eq!(state.live_readers.load(Ordering::Acquire), cap);

        // Return handles and verify reuse does not grow live_readers.
        let first_raw = held[0].file.as_raw_handle();
        for r in held {
            state.return_reader(r);
        }
        assert_eq!(state.readers.lock().unwrap().len(), cap);
        let reused = state.reader().expect("reused handle");
        assert_eq!(state.live_readers.load(Ordering::Acquire), cap);
        state.return_reader(reused);
        // Popping all `cap` handles recovers the original raw handles.
        let mut again = Vec::new();
        for _ in 0..cap {
            again.push(state.reader().unwrap());
        }
        assert!(again.iter().any(|r| r.file.as_raw_handle() == first_raw));
        for r in again {
            state.return_reader(r);
        }

        // Hammer the same cap-3 file from 8 concurrent threads: every read matches
        // and live_readers never exceeds `cap`.
        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
        let file_addr = file as usize;
        let expected = Arc::new(expected);
        let max_seen = Arc::new(AtomicUsize::new(0));
        let threads: Vec<_> = (0..8usize)
            .map(|tid| {
                let expected = Arc::clone(&expected);
                let max_seen = Arc::clone(&max_seen);
                std::thread::spawn(move || {
                    let mut buf = vec![0u8; 1024];
                    for iter in 0..200usize {
                        let off = (tid * 4099 + iter * 257) % (expected.len() - 1024);
                        let want = 1 + ((tid * 31 + iter * 19) % 1024);
                        let req = Request {
                            options: 0,
                            destination: std::ptr::null_mut(),
                            _page_offset: 0,
                            destination_size: want as u32,
                            source: file_addr as *const c_void,
                            offset: off as u64,
                            source_size: want as u32,
                            intermediate_size: 0,
                            tag: 0,
                            name: std::ptr::null(),
                        };
                        assert_eq!(read_from(&req, &mut buf[..want]), Ok(()));
                        assert_eq!(&buf[..want], &expected[off..off + want]);
                        // SAFETY: `file` stays alive until all threads join below.
                        let live = unsafe { &*(file_addr as *const Instance<File>) }
                            .state
                            .live_readers
                            .load(Ordering::Relaxed);
                        max_seen.fetch_max(live, Ordering::Relaxed);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().expect("worker panicked");
        }
        assert!(max_seen.load(Ordering::Acquire) <= cap);
        // SAFETY: all threads joined above.
        let inst = unsafe { &*file.cast::<Instance<File>>() };
        assert!(inst.state.live_readers.load(Ordering::Acquire) <= cap);
        assert!(inst.state.readers.lock().unwrap().len() <= cap);
        let live_arc = Arc::clone(&inst.state.live_readers);
        release::<File>(file.cast());
        assert_eq!(live_arc.load(Ordering::Acquire), 0);
        std::fs::remove_file(&path).unwrap();
    }

    /// Opening, reopening pooled readers, and closing many files must close
    /// every reopened handle without leaking OS handles.
    #[test]
    fn opening_and_closing_many_files_does_not_leak_handles() {
        // GetProcessHandleCount includes every test thread. Run the measurement
        // alone so unrelated workers cannot change its baseline.
        const CHILD: &str = "XIAOHU_TEST_DSTORAGE_HANDLE_COUNT";
        if std::env::var_os(CHILD).is_none() {
            let name = std::thread::current().name().unwrap().to_owned();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name])
                .env(CHILD, "1")
                .output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains("1 passed"),
                "{stdout}{}", String::from_utf8_lossy(&output.stderr));
            return;
        }
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
        let handle_count = || -> u32 {
            let mut count = 0u32;
            // SAFETY: querying this process's own handle count.
            let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
            assert_ne!(ok, 0, "GetProcessHandleCount failed");
            count
        };

        let path = std::env::temp_dir().join(format!(
            "xiaohu-dstorage-leak-{}.bin",
            std::process::id()
        ));
        let bytes: Vec<u8> = (0..128u8).collect();
        std::fs::write(&path, &bytes).unwrap();

        let files_n = 400usize;
        let cap = 4usize;
        let before = handle_count();
        for i in 0..files_n {
            let state = File::new_with_cap(std::fs::File::open(&path).unwrap(), Some(false), None, cap);
            let live_arc = Arc::clone(&state.live_readers);
            let held: Vec<_> = (0..cap).map(|_| state.reader().expect("reopen")).collect();
            assert_eq!(live_arc.load(Ordering::Acquire), cap);
            for r in held {
                state.return_reader(r);
            }
            let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
            let off = (i % 64) as u64;
            let req = Request {
                options: 0,
                destination: std::ptr::null_mut(),
                _page_offset: 0,
                destination_size: 16,
                source: file.cast_const(),
                offset: off,
                source_size: 16,
                intermediate_size: 0,
                tag: 0,
                name: std::ptr::null(),
            };
            let mut out = [0u8; 16];
            assert_eq!(read_from(&req, &mut out), Ok(()));
            assert_eq!(&out[..], &bytes[off as usize..off as usize + 16]);
            release::<File>(file.cast());
            assert_eq!(
                live_arc.load(Ordering::Acquire),
                0,
                "file {i}: reopened handles not closed on release"
            );
        }
        let after = handle_count();
        // 400 primary + 1600 reopened = 2000 handles created and closed;
        // allow small runtime fluctuations but catch cumulative leaks.
        let delta = after.saturating_sub(before);
        assert!(
            delta < 64,
            "possible handle leak across {files_n} files x {cap} readers: before={before} after={after} delta={delta}"
        );
        // On Windows, deleting the file also proves no unclosed handle remains on it.
        std::fs::remove_file(&path).unwrap();
    }

    fn test_pattern_byte(at: u64) -> u8 {
        (at.wrapping_mul(31) ^ (at >> 8)) as u8
    }

    const NO_SYSTEM_RESOURCES_HR: HRESULT = 0x8007_05AA_u32 as i32;

    #[test]
    fn transient_no_system_resources_retries_and_resumes_at_unread_offset() {
        let run = |refused: std::ops::Range<usize>, out: &mut [u8]| {
            let clock = std::cell::Cell::new(std::time::Instant::now());
            let mut calls = 0usize;
            let mut retry_offsets = Vec::new();
            let mut sleeps = Vec::new();
            let result = read_whole(
                out,
                40,
                |buf, at| {
                    let index = calls;
                    calls += 1;
                    if refused.contains(&index) {
                        retry_offsets.push(at);
                        return Err(std::io::Error::from_raw_os_error(ERROR_NO_SYSTEM_RESOURCES));
                    }
                    buf[0] = at as u8;
                    buf[1] = at.wrapping_add(1) as u8;
                    Ok(2)
                },
                |d| {
                    sleeps.push(d);
                    clock.set(clock.get() + d);
                },
                || clock.get(),
            );
            (result, calls, retry_offsets, sleeps)
        };

        let mut clean = [0u8; 6];
        assert_eq!(run(0..0, &mut clean), (Ok(()), 3, Vec::new(), Vec::new()));
        assert_eq!(clean, [40, 41, 42, 43, 44, 45]);

        let mut recovered = [0u8; 6];
        assert_eq!(
            run(1..4, &mut recovered),
            (
                Ok(()),
                6,
                vec![42, 42, 42],
                RESOURCE_RETRY_BACKOFFS.to_vec(),
            )
        );
        assert_eq!(recovered, [40, 41, 42, 43, 44, 45]);

        let mut empty = [];
        assert_eq!(run(0..0, &mut empty), (Ok(()), 0, Vec::new(), Vec::new()));
    }

    #[test]
    fn large_no_system_resources_splits_chunk_size_and_preserves_offsets() {
        // Subcase A: splits 512 KiB -> 256 KiB -> 128 KiB and reads all four chunks without sleeping.
        let mut out = vec![0u8; 512 << 10];
        let clock = std::cell::Cell::new(std::time::Instant::now());
        let mut calls = Vec::new();
        let mut sleeps = Vec::new();
        let result = read_whole(
            &mut out,
            0x10_0000,
            |buf, at| {
                calls.push((at, buf.len()));
                if buf.len() > (128 << 10) {
                    return Err(std::io::Error::from_raw_os_error(ERROR_NO_SYSTEM_RESOURCES));
                }
                for (i, byte) in buf.iter_mut().enumerate() {
                    *byte = test_pattern_byte(at + i as u64);
                }
                Ok(buf.len())
            },
            |d| {
                sleeps.push(d);
                clock.set(clock.get() + d);
            },
            || clock.get(),
        );
        assert_eq!(result, Ok(()));
        assert!(sleeps.is_empty());
        assert_eq!(
            calls,
            vec![
                (0x10_0000, 512 << 10),
                (0x10_0000, 256 << 10),
                (0x10_0000, 128 << 10),
                (0x12_0000, 128 << 10),
                (0x14_0000, 128 << 10),
                (0x16_0000, 128 << 10),
            ]
        );
        assert!(
            out.iter()
                .enumerate()
                .all(|(i, &b)| b == test_pattern_byte(0x10_0000 + i as u64))
        );

        // Subcase B: short read + unaligned remainder + split down to MIN_READ_CHUNK + transient floor retry.
        let total = 204_837usize;
        let base_offset = 777u64;
        let mut out = vec![0u8; total];
        let clock = std::cell::Cell::new(std::time::Instant::now());
        let mut calls = Vec::new();
        let mut sleeps = Vec::new();
        let mut step = 0usize;
        let result = read_whole(
            &mut out,
            base_offset,
            |buf, at| {
                let idx = step;
                step += 1;
                calls.push((at, buf.len()));
                match idx {
                    0 => {
                        let partial = 30_000;
                        for (i, byte) in buf[..partial].iter_mut().enumerate() {
                            *byte = test_pattern_byte(at + i as u64);
                        }
                        Ok(partial)
                    }
                    1..=3 => Err(std::io::Error::from_raw_os_error(ERROR_NO_SYSTEM_RESOURCES)),
                    _ => {
                        for (i, byte) in buf.iter_mut().enumerate() {
                            *byte = test_pattern_byte(at + i as u64);
                        }
                        Ok(buf.len())
                    }
                }
            },
            |d| {
                sleeps.push(d);
                clock.set(clock.get() + d);
            },
            || clock.get(),
        );
        assert_eq!(result, Ok(()));
        assert_eq!(sleeps, vec![std::time::Duration::from_millis(10)]);
        assert_eq!(
            calls,
            vec![
                (777, 204_837),
                (30_777, 174_837),
                (30_777, 87_418),
                (30_777, MIN_READ_CHUNK),
                (30_777, MIN_READ_CHUNK),
                (96_313, MIN_READ_CHUNK),
                (161_849, 43_765),
            ]
        );
        assert!(
            out.iter()
                .enumerate()
                .all(|(i, &b)| b == test_pattern_byte(base_offset + i as u64))
        );
    }

    #[test]
    fn persistent_no_system_resources_fails_closed_on_attempt_and_deadline_bounds() {
        // Subcase A: small read exhausts retry backoffs and fails closed.
        let mut small = [0u8; 16];
        let clock = std::cell::Cell::new(std::time::Instant::now());
        let mut calls = 0usize;
        let mut sleeps = Vec::new();
        let result = read_whole(
            &mut small,
            0,
            |_, _| {
                calls += 1;
                Err(std::io::Error::from_raw_os_error(ERROR_NO_SYSTEM_RESOURCES))
            },
            |d| {
                sleeps.push(d);
                clock.set(clock.get() + d);
            },
            || clock.get(),
        );
        assert_eq!(result, Err(NO_SYSTEM_RESOURCES_HR));
        assert_eq!(calls, 4);
        assert_eq!(sleeps, RESOURCE_RETRY_BACKOFFS);

        // Subcase B: large read splits down to MIN_READ_CHUNK, then exhausts retry backoffs.
        let mut large = vec![0u8; 256 << 10];
        let clock = std::cell::Cell::new(std::time::Instant::now());
        let mut lengths = Vec::new();
        let mut sleeps = Vec::new();
        let result = read_whole(
            &mut large,
            0,
            |buf, _| {
                lengths.push(buf.len());
                Err(std::io::Error::from_raw_os_error(ERROR_NO_SYSTEM_RESOURCES))
            },
            |d| {
                sleeps.push(d);
                clock.set(clock.get() + d);
            },
            || clock.get(),
        );
        assert_eq!(result, Err(NO_SYSTEM_RESOURCES_HR));
        assert_eq!(
            lengths,
            vec![
                256 << 10,
                128 << 10,
                MIN_READ_CHUNK,
                MIN_READ_CHUNK,
                MIN_READ_CHUNK,
                MIN_READ_CHUNK,
            ]
        );
        assert_eq!(sleeps, RESOURCE_RETRY_BACKOFFS);

        // Subcase C: slow failing reads hit RESOURCE_RETRY_DEADLINE before exhausting backoffs.
        let mut slow = vec![0u8; 256 << 10];
        let clock = std::cell::Cell::new(std::time::Instant::now());
        let mut calls = 0usize;
        let mut sleeps = Vec::new();
        let result = read_whole(
            &mut slow,
            0,
            |_, _| {
                calls += 1;
                clock.set(clock.get() + std::time::Duration::from_millis(200));
                Err(std::io::Error::from_raw_os_error(ERROR_NO_SYSTEM_RESOURCES))
            },
            |d| {
                sleeps.push(d);
                clock.set(clock.get() + d);
            },
            || clock.get(),
        );
        assert_eq!(result, Err(NO_SYSTEM_RESOURCES_HR));
        assert_eq!(calls, 4);
        assert_eq!(sleeps, vec![std::time::Duration::from_millis(10)]);
    }

    #[test]
    fn non_1450_io_error_and_eof_fail_immediately_without_retry_or_split() {
        // ERROR_ACCESS_DENIED (5) after a 2-byte partial read fails immediately.
        let mut out = vec![0u8; 256 << 10];
        let clock = std::cell::Cell::new(std::time::Instant::now());
        let mut calls = 0usize;
        let mut sleeps = Vec::new();
        let result = read_whole(
            &mut out,
            10,
            |buf, at| {
                calls += 1;
                if calls == 1 {
                    buf[..2].copy_from_slice(&[at as u8, (at + 1) as u8]);
                    return Ok(2);
                }
                Err(std::io::Error::from_raw_os_error(5))
            },
            |d| sleeps.push(d),
            || clock.get(),
        );
        assert_eq!(result, Err(0x8007_0005_u32 as i32));
        assert_eq!(calls, 2);
        assert!(sleeps.is_empty());
        assert_eq!(&out[..2], &[10, 11]);

        // Initial 1450 splits, then ERROR_CRC (23) fails immediately without sleeping.
        let mut out = vec![0u8; 256 << 10];
        let mut calls = 0usize;
        let mut sleeps = Vec::new();
        let result = read_whole(
            &mut out,
            0,
            |_, _| {
                calls += 1;
                let code = if calls == 1 { ERROR_NO_SYSTEM_RESOURCES } else { 23 };
                Err(std::io::Error::from_raw_os_error(code))
            },
            |d| sleeps.push(d),
            || clock.get(),
        );
        assert_eq!(result, Err(0x8007_0017_u32 as i32));
        assert_eq!(calls, 2);
        assert!(sleeps.is_empty());

        // Error without a raw OS code maps to E_INVALIDARG immediately.
        let mut small = [0u8; 4];
        let mut calls = 0usize;
        let mut sleeps = Vec::new();
        let result = read_whole(
            &mut small,
            0,
            |_, _| {
                calls += 1;
                Err(std::io::Error::other("synthetic"))
            },
            |d| sleeps.push(d),
            || clock.get(),
        );
        assert_eq!(result, Err(E_INVALIDARG));
        assert_eq!(calls, 1);
        assert!(sleeps.is_empty());

        // Premature EOF (Ok(0)) fails immediately.
        let mut calls = 0usize;
        let mut sleeps = Vec::new();
        let result = read_whole(
            &mut small,
            0,
            |_, _| {
                calls += 1;
                Ok(0)
            },
            |d| sleeps.push(d),
            || clock.get(),
        );
        assert_eq!(result, Err(END_OF_FILE));
        assert_eq!(calls, 1);
        assert!(sleeps.is_empty());
    }

    #[test]
    fn offset_overflow_and_oversized_read_count_fail_closed() {
        let clock = std::cell::Cell::new(std::time::Instant::now());
        let mut out = [0u8; 8];
        let mut calls = 0usize;
        let result = read_whole(
            &mut out,
            u64::MAX - 3,
            |_, _| {
                calls += 1;
                Ok(4)
            },
            |_| {},
            || clock.get(),
        );
        assert_eq!(result, Err(END_OF_FILE));
        assert_eq!(calls, 1);

        let result = read_whole(
            &mut out,
            0,
            |buf, _| Ok(buf.len() + 1),
            |_| {},
            || clock.get(),
        );
        assert_eq!(result, Err(E_FAIL));
    }

    fn queue_for_test() -> *mut Instance<Queue> {
        let desc = QueueDesc { source_type: 0, capacity: 8, priority: 0, name: std::ptr::null(), unknown: 1 };
        let mut raw = std::ptr::null_mut();
        assert_eq!(create_queue(std::ptr::null(), &desc, std::ptr::null(), &mut raw), S_OK);
        raw.cast()
    }

    #[test]
    fn cancelling_a_queue_leaves_an_overlapping_running_read_protected() {
        // It starts `a`'s read itself, as a worker would: no other test may
        // have a read waiting in the scheduler then.
        let _one = one_at_a_time();
        let (a, b) = (queue_for_test(), queue_for_test());
        let mut bytes = [0u8; 96];
        let source = [1u8; 32];
        let at = bytes.as_ptr() as usize;
        let r = Request {
            options: MEMORY_SOURCE, destination: bytes.as_mut_ptr().cast(), _page_offset: 0, destination_size: 32,
            source: source.as_ptr().cast(), offset: 0, source_size: 32, intermediate_size: 0, tag: 0, name: std::ptr::null(),
        };
        enqueue_request(a, &r);
        enqueue_request(b, &r);
        enqueue_request(b, &Request { destination: bytes[64..].as_mut_ptr().cast(), ..r });
        assert!(destination_in_flight(at + 64, 32));

        let scheduler = scheduler().unwrap();
        let job = {
            let mut lanes = scheduler.lock();
            // SAFETY: the test holds its newly created queue until `release`.
            let id = unsafe { (*a).state.id };
            lanes.submit(id);
            assert!(lanes.destinations.meets(at, 32));
            let job = lanes.start().expect("the submitted read");
            assert_eq!(job.lane, id);
            job
        };
        close(b);
        assert!(!destination_in_flight(at + 64, 32));
        assert!(destination_in_flight(at + 31, 1));
        scheduler.lock().finish(&job, Err(E_INVALIDARG));
        assert!(!destination_in_flight(at, 32));
        release(a);
        release(b);
    }

    #[test]
    fn overlapped_concurrent_reads_match_bytes_and_eof() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::sync::Arc;

        let path = std::env::temp_dir().join(format!(
            "xiaohu-dstorage-ov-test-{}-{}.bin",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let len = 256 * 1024usize;
        let expected: Vec<u8> = (0..len).map(|i| ((i.wrapping_mul(31) ^ (i >> 7)) & 0xff) as u8).collect();
        std::fs::write(&path, &expected).expect("write test file");

        const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
        const FILE_FLAG_RANDOM_ACCESS: u32 = 0x1000_0000;
        let file = Arc::new(
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_OVERLAPPED | FILE_FLAG_RANDOM_ACCESS)
                .open(&path)
                .expect("open overlapped"),
        );

        let expected = Arc::new(expected);
        let handles: Vec<_> = (0..12usize)
            .map(|tid| {
                let file = Arc::clone(&file);
                let expected = Arc::clone(&expected);
                std::thread::spawn(move || {
                    let mut buf = vec![0u8; 4096];
                    for iter in 0..300usize {
                        let off = (tid * 13_337 + iter * 971) % (expected.len() - 4096);
                        let want = 1 + ((tid * 17 + iter * 53) % 4096);
                        let mut got = 0usize;
                        while got < want {
                            let n = read_overlapped(&file, &mut buf[got..want], (off + got) as u64)
                                .expect("overlapped read");
                            assert!(n > 0, "unexpected EOF at off={} got={}", off, got);
                            got += n;
                        }
                        assert_eq!(&buf[..want], &expected[off..off + want]);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("worker panicked");
        }

        // EOF past end of file returns 0 cleanly.
        let mut tail = [0u8; 64];
        assert_eq!(read_overlapped(&file, &mut tail, expected.len() as u64).unwrap(), 0);
        // Partial read across EOF returns remaining bytes then 0.
        let rem = read_overlapped(&file, &mut tail, (expected.len() - 17) as u64).unwrap();
        assert_eq!(rem, 17);
        assert_eq!(&tail[..17], &expected[expected.len() - 17..]);

        drop(file);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn staging_bytes_accounts_for_plain_bounce_and_two_stage_intermediate() {
        let base = Request {
            options: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: 8192,
            source: std::ptr::null(),
            offset: 0,
            source_size: 4096,
            intermediate_size: 6144,
            tag: 0,
            name: std::ptr::null(),
        };
        // Plain file read allocates a source_size bounce buffer.
        assert_eq!(staging_bytes(&base), 4096);
        // Plain memory read allocates nothing.
        assert_eq!(staging_bytes(&Request { options: MEMORY_SOURCE, ..base }), 0);
        // Single-stage compressed file reads buffer source_size.
        assert_eq!(staging_bytes(&Request { options: ZLIB, ..base }), 4096);
        assert_eq!(staging_bytes(&Request { options: 7u64 << 1, ..base }), 4096);
        // Two-stage compressed file read buffers source_size + intermediate_size.
        assert_eq!(
            staging_bytes(&Request { options: ZLIB | (7u64 << 1), ..base }),
            4096 + 6144
        );
        // Two-stage memory read still allocates intermediate_size.
        assert_eq!(
            staging_bytes(&Request { options: MEMORY_SOURCE | ZLIB | (7u64 << 1), ..base }),
            6144
        );
    }

    struct StatusArrayGuard(Array);

    impl StatusArrayGuard {
        fn new(capacity: u32) -> Self {
            let mut raw = std::ptr::null_mut();
            assert_eq!(
                create_status_array(
                    std::ptr::null(),
                    capacity,
                    std::ptr::null(),
                    std::ptr::null(),
                    &mut raw,
                ),
                S_OK
            );
            Self(raw.cast())
        }
    }

    impl Drop for StatusArrayGuard {
        fn drop(&mut self) {
            release(self.0);
        }
    }

    fn test_lanes(lpt: bool) -> Lanes {
        Lanes {
            lanes: HashMap::new(),
            destinations: Default::default(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging: STAGING,
            starved: false,
            finished_waiters: 0,
            idle_workers: 0,
            blocked: None,
            clock: [0; PRIORITY_CLASSES],
            now: 0,
            lane_now: [0; PRIORITY_CLASSES],
            lpt,
            barrier_prio: false,
            barrier_overrides: 0,
            land_protect: false,
            spread: false,
        }
    }

    fn test_request(tag: u64, options: u64, source_size: u32, destination_size: u32) -> QueuedRequest {
        QueuedRequest::new(Request {
            options,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size,
            source: std::ptr::null(),
            offset: 0,
            source_size,
            intermediate_size: 0,
            tag,
            name: std::ptr::null(),
        })
    }

    fn push_status(lane: &mut Lane, array: Array, index: u32) {
        // SAFETY: `array` is a valid test `StatusArray` with `index < capacity`.
        unsafe { &*array }.state.entries[index as usize].store(E_PENDING, Ordering::Release);
        add_ref_instance(array);
        lane.unsubmitted.push(Command::Status(Status {
            array,
            index,
            submitted: Stamp::now(),
        }));
    }

    #[test]
    fn lpt_sorts_costliest_first_within_segment_and_respects_status_boundaries() {
        let statuses = StatusArrayGuard::new(3);
        let mut lanes = test_lanes(true);
        let mut lane = Lane::new(0, 64);

        // Segment 1 (before status 0): mixed costs; BC7 should run first, plain 4 KiB last.
        lane.unsubmitted.push(Command::Read(test_request(1, 0, 4096, 4096), None));
        lane.unsubmitted.push(Command::Read(test_request(2, ZLIB, 32_768, 65_536), None));
        lane.unsubmitted.push(Command::Read(test_request(3, 7u64 << 1, 262_144, 524_288), None));
        lane.unsubmitted.push(Command::Read(test_request(4, 1u64 << 1, 65_536, 131_072), None));
        push_status(&mut lane, statuses.0, 0);

        // Segment 2 (between status 0 and status 1): contains a huge BC7+zlib read (tag 6)
        // that is costlier than every read in Segment 1, yet MUST NOT cross status 0.
        lane.unsubmitted.push(Command::Read(test_request(5, MEMORY_SOURCE, 1024, 1024), None));
        lane.unsubmitted.push(Command::Read(
            test_request(6, ZLIB | (7u64 << 1), 524_288, 2_097_152),
            None,
        ));
        lane.unsubmitted.push(Command::Read(test_request(7, 5u64 << 1, 65_536, 131_072), None));
        push_status(&mut lane, statuses.0, 1);

        // Segment 3 (trailing reads after status 1): sorted independently after status 1.
        lane.unsubmitted.push(Command::Read(test_request(8, 0, 4096, 4096), None));
        lane.unsubmitted.push(Command::Read(test_request(9, 7u64 << 1, 131_072, 262_144), None));

        lanes.lanes.insert(1, lane);
        let added = lanes.submit(1);
        assert_eq!(added, 9);

        let queued_tags: Vec<u64> = lanes.lanes[&1]
            .reads
            .iter()
            .map(|(_, req, _, _)| req.tag)
            .collect();
        assert_eq!(queued_tags, vec![3, 4, 2, 1, 6, 7, 5, 9, 8]);

        // Status 0 must remain pending until all 4 reads of Segment 1 complete.
        for expected_tag in [3u64, 4, 2] {
            let job = lanes.start().expect("segment 1 read");
            assert_eq!(job.request.tag, expected_tag);
            lanes.finish(&job, Ok(()));
            assert_eq!(status_result(statuses.0, 0), E_PENDING);
            assert_eq!(status_result(statuses.0, 1), E_PENDING);
        }
        let last_seg1 = lanes.start().expect("final segment 1 read");
        assert_eq!(last_seg1.request.tag, 1);
        lanes.finish(&last_seg1, Ok(()));
        assert_eq!(status_result(statuses.0, 0), S_OK);
        assert_eq!(status_result(statuses.0, 1), E_PENDING);

        // Status 1 completes once all 3 reads of Segment 2 finish, before Segment 3 runs.
        for expected_tag in [6u64, 7] {
            let job = lanes.start().expect("segment 2 read");
            assert_eq!(job.request.tag, expected_tag);
            lanes.finish(&job, Ok(()));
            assert_eq!(status_result(statuses.0, 1), E_PENDING);
        }
        let last_seg2 = lanes.start().expect("final segment 2 read");
        assert_eq!(last_seg2.request.tag, 5);
        lanes.finish(&last_seg2, Ok(()));
        assert_eq!(status_result(statuses.0, 1), S_OK);

        // Segment 3 starts in LPT order: BC7 (tag 9) before plain (tag 8).
        let seg3_first = lanes.start().expect("segment 3 first");
        let seg3_second = lanes.start().expect("segment 3 second");
        assert_eq!([seg3_first.request.tag, seg3_second.request.tag], [9, 8]);
        lanes.finish(&seg3_first, Ok(()));
        lanes.finish(&seg3_second, Ok(()));
    }

    #[test]
    fn lpt_preserves_first_enqueue_error_order_within_segment() {
        let statuses = StatusArrayGuard::new(1);
        let mut lanes = test_lanes(true);
        let mut lane = Lane::new(0, 16);

        // Enqueue small read (tag 10) first, large BC7 read (tag 20) second, then status 0.
        lane.unsubmitted.push(Command::Read(test_request(10, 0, 4096, 4096), None));
        lane.unsubmitted.push(Command::Read(test_request(20, 7u64 << 1, 262_144, 524_288), None));
        push_status(&mut lane, statuses.0, 0);

        lanes.lanes.insert(1, lane);
        assert_eq!(lanes.submit(1), 2);

        // LPT starts the larger BC7 read first, then the smaller read.
        let big = lanes.start().expect("big BC7 read");
        let small = lanes.start().expect("small plain read");
        assert_eq!(big.request.tag, 20);
        assert_eq!(small.request.tag, 10);

        // Even though `big` fails first, status 0 must stay pending until `small` finishes,
        // and then report `small`'s error (first failure in original enqueue order).
        lanes.finish(&big, Err(INVALID_DATA));
        assert_eq!(status_result(statuses.0, 0), E_PENDING);
        lanes.finish(&small, Err(END_OF_FILE));
        assert_eq!(status_result(statuses.0, 0), END_OF_FILE);
    }

    #[test]
    fn lpt_disabled_keeps_fifo_and_status_only_submit_returns_zero() {
        let statuses = StatusArrayGuard::new(2);
        let mut lanes = test_lanes(false);
        let mut lane = Lane::new(0, 16);

        lane.unsubmitted.push(Command::Read(test_request(1, 0, 4096, 4096), None));
        lane.unsubmitted.push(Command::Read(test_request(2, 7u64 << 1, 262_144, 524_288), None));
        push_status(&mut lane, statuses.0, 0);

        lanes.lanes.insert(1, lane);
        assert_eq!(lanes.submit(1), 2);
        let tags: Vec<u64> = lanes.lanes[&1].reads.iter().map(|(_, r, _, _)| r.tag).collect();
        assert_eq!(tags, vec![1, 2]);

        for _ in 0..2 {
            let job = lanes.start().unwrap();
            lanes.finish(&job, Ok(()));
        }
        assert_eq!(status_result(statuses.0, 0), S_OK);

        // Status-only submission adds 0 reads (so selective wakeup wakes 0 workers)
        // and flushes immediately.
        push_status(lanes.lanes.get_mut(&1).unwrap(), statuses.0, 1);
        assert_eq!(lanes.submit(1), 0);
        assert_eq!(status_result(statuses.0, 1), S_OK);

        // Monotonic cost hierarchy across decompression modes at equal payload sizes.
        let mem_small = read_cost(&test_request(0, MEMORY_SOURCE, 4096, 4096));
        let mem_large = read_cost(&test_request(0, MEMORY_SOURCE, 65_536, 65_536));
        let file_plain = read_cost(&test_request(0, 0, 65_536, 65_536));
        let file_zlib = read_cost(&test_request(0, ZLIB, 65_536, 65_536));
        let file_bc1 = read_cost(&test_request(0, 1u64 << 1, 65_536, 65_536));
        let file_bc5 = read_cost(&test_request(0, 5u64 << 1, 65_536, 65_536));
        let file_bc7 = read_cost(&test_request(0, 7u64 << 1, 65_536, 65_536));
        let file_bc7_zlib = read_cost(&test_request(0, ZLIB | (7u64 << 1), 65_536, 65_536));
        assert!(mem_small < mem_large);
        assert!(mem_large < file_plain);
        assert!(file_plain < file_zlib);
        assert!(file_zlib < file_bc1);
        assert!(file_bc1 < file_bc5);
        assert!(file_bc5 < file_bc7);
        assert!(file_bc7 < file_bc7_zlib);
    }

    #[test]
    fn a_scheduler_without_regular_readers_cannot_accept_queues() {
        let scheduler = Scheduler {
            lanes: Mutex::new(test_lanes_with_staging(32 << 20)),
            work: Condvar::new(),
            finished: Condvar::new(),
            spare: Condvar::new(),
            spares: AtomicUsize::new(1),
            workers: AtomicUsize::new(0),
        };
        assert!(scheduler.with_readers().is_none());
        assert!(scheduler.with_readers().is_none(), "still unavailable after prewarm");
        scheduler.workers.store(1, Ordering::Release);
        assert!(scheduler.with_readers().is_some());
    }

    #[test]
    fn spare_readers_wake_when_there_is_room_again() {
        let scheduler = |spares| Scheduler {
            lanes: Mutex::new(test_lanes_with_staging(32 << 20)),
            work: Condvar::new(),
            finished: Condvar::new(),
            spare: Condvar::new(),
            spares: AtomicUsize::new(spares),
            workers: AtomicUsize::new(1),
        };
        // `XIAOHU_LOAD_BOOST` alone: no usual reader rests.
        assert!(scheduler(2).sleepers_work(0, |rests| !rests));
        assert!(!scheduler(2).sleepers_work(0, |_| false), "a world is on the screen");
        assert!(!scheduler(2).sleepers_work(0, |rests| rests), "none that rests");
        assert!(scheduler(2).sleepers_work(1, |rests| rests));
        assert!(!scheduler(0).sleepers_work(0, |_| panic!("not asked without the switches")));
    }

    #[test]
    fn dstorage_workers_are_capped_by_installed_memory() {
        assert_eq!(dstorage_workers_for(Some(15), 16), 4);
        assert_eq!(dstorage_workers_for(Some(16), 16), 4);
        assert_eq!(dstorage_workers_for(Some(17), 16), 6);
        assert_eq!(dstorage_workers_for(Some(23), 16), 6);
        assert_eq!(dstorage_workers_for(Some(24), 16), 6);
        assert_eq!(dstorage_workers_for(Some(25), 16), 12);
        assert_eq!(dstorage_workers_for(Some(31), 24), 12);
        assert_eq!(dstorage_workers_for(Some(32), 16), 12);
        assert_eq!(dstorage_workers_for(Some(33), 32), 16);
        assert_eq!(dstorage_workers_for(Some(63), 32), 16);
        assert_eq!(dstorage_workers_for(Some(64), 32), 16);
        assert_eq!(dstorage_workers_for(Some(65), 32), 24);
        assert_eq!(dstorage_workers_for(Some(128), 32), 24);
        assert_eq!(dstorage_workers_for(None, 12), 8);
        assert_eq!(dstorage_workers_for(Some(32), 4), 4);
        assert_eq!(dstorage_workers_for(Some(16), 0), 1);
    }

    fn test_lanes_with_staging(staging: u64) -> Lanes {
        Lanes {
            lanes: HashMap::new(),
            destinations: Default::default(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging,
            starved: false,
            finished_waiters: 0,
            idle_workers: 0,
            blocked: None,
            clock: [0; PRIORITY_CLASSES],
            now: 0,
            lane_now: [0; PRIORITY_CLASSES],
            lpt: false,
            barrier_prio: false,
            barrier_overrides: 0,
            land_protect: false,
            spread: false,
        }
    }

    fn test_req(source_size: u32, options: u64) -> Request {
        Request {
            options,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: source_size,
            source: std::ptr::null(),
            offset: 0,
            source_size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }

    #[test]
    fn submit_keeps_command_capacity_and_global_read_order_across_batches() {
        let mut lanes = test_lanes_with_staging(32 << 20);
        lanes.lanes.insert(1, Lane::new(0, 8));
        lanes.lanes.insert(2, Lane::new(0, 8));
        let mut capacity = None;
        let mut address = None;
        for (batch, id) in [1, 2, 1].into_iter().enumerate() {
            let lane = lanes.lanes.get_mut(&id).unwrap();
            for item in 0..4 {
                let mut request = test_req(16, 0);
                request.tag = (batch * 4 + item) as u64;
                lane.unsubmitted.push(Command::Read(QueuedRequest::new(request), None));
            }
            if id == 1 {
                let held = *capacity.get_or_insert(lane.unsubmitted.capacity());
                let at = *address.get_or_insert(lane.unsubmitted.as_ptr());
                assert_eq!(lane.unsubmitted.capacity(), held);
                assert_eq!(lane.unsubmitted.as_ptr(), at);
            }
            lanes.submit(id);
            let lane = &lanes.lanes[&id];
            assert!(lane.unsubmitted.is_empty());
            if id == 1 {
                assert_eq!(lane.unsubmitted.capacity(), capacity.unwrap());
                assert_eq!(lane.unsubmitted.as_ptr(), address.unwrap());
            }
        }
        assert_eq!(lanes.next_seq, 12);
        let mut reads: Vec<_> = lanes.lanes.values().flat_map(|lane| {
            lane.reads.iter().map(|(seq, request, _, _)| (*seq, request.tag))
        }).collect();
        reads.sort_unstable();
        assert_eq!(reads, (0..12).map(|n| (n, n)).collect::<Vec<_>>());
        lanes.submit(1);
        assert_eq!(lanes.next_seq, 12);
        assert_eq!(lanes.lanes[&1].unsubmitted.capacity(), capacity.unwrap());
    }

    fn status_array_for_test(count: u32) -> Array {
        let mut raw = std::ptr::null_mut();
        assert_eq!(create_status_array(std::ptr::null(), count, std::ptr::null(), std::ptr::null(), &mut raw), S_OK);
        raw.cast()
    }

    fn test_status(array: Array, index: u32) -> Command {
        add_ref_instance(array);
        unsafe { &*array }.state.entries[index as usize].store(E_PENDING, Ordering::Release);
        Command::Status(Status { array, index, submitted: Stamp::now() })
    }

    #[test]
    fn repeated_submit_preserves_status_boundaries_and_releases_status_ownership() {
        let array = status_array_for_test(2);
        let mut lanes = test_lanes_with_staging(32 << 20);
        lanes.lanes.insert(1, Lane::new(0, 8));
        for _ in 0..3 {
            let lane = lanes.lanes.get_mut(&1).unwrap();
            lane.unsubmitted.push(Command::Read(QueuedRequest::new(test_req(16, 0)), None));
            lane.unsubmitted.push(test_status(array, 0));
            lane.unsubmitted.push(Command::Read(QueuedRequest::new(test_req(16, 0)), None));
            lane.unsubmitted.push(test_status(array, 1));
            lanes.submit(1);
            assert_eq!(unsafe { &*array }.refs.load(Ordering::Acquire), 3);
            let first = lanes.start().unwrap();
            let second = lanes.start().unwrap();
            lanes.finish(&second, Err(E_INVALIDARG));
            assert_eq!(status_result(array, 0), E_PENDING);
            assert_eq!(status_result(array, 1), E_PENDING);
            lanes.finish(&first, Ok(()));
            assert_eq!(status_result(array, 0), S_OK);
            assert_eq!(status_result(array, 1), E_INVALIDARG);
            assert_eq!(unsafe { &*array }.refs.load(Ordering::Acquire), 1);
            assert!(lanes.lanes[&1].statuses.is_empty());
            assert!(lanes.lanes[&1].running.is_empty());
        }
        release(array);
    }

    #[test]
    fn out_of_order_read_completions_release_exact_ranges_and_oldest_status_failure() {
        let array = status_array_for_test(3);
        let mut lanes = test_lanes_with_staging(STAGING);
        lanes.lanes.insert(1, Lane::new(0, 8));
        let source = [7u8; 16];
        let mut bytes = [0u8; 48];
        let base = bytes.as_ptr() as usize;
        for i in 0..3 {
            let request = Request {
                source: source.as_ptr().cast(),
                destination: bytes[i * 16..].as_mut_ptr().cast(),
                ..test_req(16, MEMORY_SOURCE)
            };
            // Same address registration as queue(), but isolated Lane state.
            lanes.destinations.add(request.address_destination());
            lanes.lanes.get_mut(&1).unwrap().unsubmitted.push(
                Command::Read(QueuedRequest::new(request), None),
            );
            if i == 1 || i == 2 {
                lanes.lanes.get_mut(&1).unwrap().unsubmitted.push(test_status(array, (i - 1) as u32));
            }
        }
        lanes.lanes.get_mut(&1).unwrap().unsubmitted.push(test_status(array, 2));
        assert!(lanes.submit(1) > 0);
        let first = lanes.start().expect("first submitted read");
        let second = lanes.start().expect("second submitted read");
        let later = lanes.start().expect("later submitted read");
        assert!(lanes.start().is_none());
        assert_eq!(lanes.lanes[&1].running.first(), Some(first.seq));

        lanes.finish(&later, Err(E_FAIL));
        assert!(!lanes.destinations.meets(base + 32, 16));
        assert!(lanes.destinations.meets(base, 16));
        assert!(lanes.destinations.meets(base + 16, 16));
        assert_eq!(status_result(array, 0), E_PENDING);
        assert_eq!(status_result(array, 1), E_PENDING);
        lanes.finish(&second, Err(E_INVALIDARG));
        assert!(!lanes.destinations.meets(base + 16, 16));
        assert!(lanes.destinations.meets(base, 16));
        assert_eq!(lanes.lanes[&1].running.first(), Some(first.seq));
        assert_eq!(status_result(array, 0), E_PENDING);

        lanes.finish(&first, Err(END_OF_FILE));
        assert!(!lanes.destinations.meets(base, 48));
        assert_eq!(status_result(array, 0), END_OF_FILE, "earliest submitted failure, not earliest completion");
        assert_eq!(status_result(array, 1), E_FAIL, "later error belongs to later status");
        assert_eq!(status_result(array, 2), S_OK, "failures were consumed once");
        assert!(lanes.lanes[&1].running.is_empty());
        assert!(lanes.lanes[&1].failures.is_empty());
        assert_eq!(lanes.staged, 0);
        release(array);
    }

    #[test]
    fn closing_unsubmitted_status_releases_ownership_without_completing_it() {
        let queue = queue_for_test();
        let array = status_array_for_test(1);
        enqueue_status(queue, array, 0);
        assert_eq!(unsafe { &*array }.refs.load(Ordering::Acquire), 2);
        close(queue);
        assert_eq!(status_result(array, 0), E_PENDING);
        assert_eq!(unsafe { &*array }.refs.load(Ordering::Acquire), 1);
        release(queue);
        release(array);
    }

    fn panicking_execute(_request: &Request, _into: Option<&Destination>) -> Result<Served, HRESULT> {
        panic!("injected execute panic");
    }

    fn succeeding_execute(_request: &Request, _into: Option<&Destination>) -> Result<Served, HRESULT> {
        Ok(Served::Plain)
    }

    fn panicking_landed(_into: Destination, _ok: bool) {
        panic!("injected landed panic");
    }

    fn quiet_landed(_into: Destination, _ok: bool) {}

    /// A scheduler of one lane, its one plain read started (16 staging
    /// bytes held, the job in `running`), for `run_job`.
    fn scheduler_with_started_read(into: Option<Destination>) -> (Scheduler, Job, Array) {
        let array = status_array_for_test(1);
        let mut lanes = test_lanes_with_staging(32 << 20);
        lanes.lanes.insert(1, Lane::new(0, 8));
        lanes.lanes.get_mut(&1).unwrap().unsubmitted.push(Command::Read(QueuedRequest::new(test_req(16, 0)), into));
        lanes.lanes.get_mut(&1).unwrap().unsubmitted.push(test_status(array, 0));
        lanes.submit(1);
        let scheduler = Scheduler {
            lanes: Mutex::new(lanes),
            work: Condvar::new(),
            finished: Condvar::new(),
            spare: Condvar::new(),
            spares: AtomicUsize::new(0),
            workers: AtomicUsize::new(1),
        };
        let mut lanes = scheduler.lock();
        let job = lanes.start().expect("the submitted read");
        assert_eq!(lanes.staged, 16);
        assert_eq!(lanes.lanes[&1].running.len(), 1);
        drop(lanes);
        (scheduler, job, array)
    }

    /// What `run_job` must leave behind on every path: no staging held,
    /// nothing running (the set `close_lane` waits on), the status
    /// written.
    fn assert_lane_freed(scheduler: &Scheduler, array: Array, hr: HRESULT) {
        let lanes = scheduler.lock();
        assert_eq!(lanes.staged, 0, "the job's staging is released exactly once");
        assert!(lanes.lanes[&1].running.is_empty(), "close_lane would not wait");
        assert!(lanes.lanes[&1].statuses.is_empty(), "the status entry was written");
        assert_eq!(status_result(array, 0), hr);
    }

    #[test]
    fn a_panicking_execute_fails_the_request_and_frees_its_lane() {
        let (scheduler, job, array) = scheduler_with_started_read(None);
        drop(run_job(&scheduler, job, panicking_execute, quiet_landed));
        assert_lane_freed(&scheduler, array, WORKER_PANICKED);
        release(array);
    }

    #[test]
    fn a_panicking_landing_fails_the_request_and_frees_its_lane() {
        let (scheduler, job, array) = scheduler_with_started_read(Some(Destination::Title));
        drop(run_job(&scheduler, job, succeeding_execute, panicking_landed));
        assert_lane_freed(&scheduler, array, WORKER_PANICKED);
        release(array);
    }

    #[test]
    fn a_job_that_runs_and_lands_reports_success() {
        let (scheduler, job, array) = scheduler_with_started_read(Some(Destination::Title));
        drop(run_job(&scheduler, job, succeeding_execute, quiet_landed));
        assert_lane_freed(&scheduler, array, S_OK);
        release(array);
    }

    include!("dstorage/submit_bench.rs");

    fn push_read(lanes: &mut Lanes, id: u64, source_size: u32) {
        lanes
            .lanes
            .get_mut(&id)
            .unwrap()
            .unsubmitted
            .push(Command::Read(QueuedRequest::new(test_req(source_size, 0)), None));
        lanes.submit(id);
    }

    #[test]
    fn spare_readers_fill_up_to_what_a_load_can_use() {
        // 16 GB PCs have 4 or 6 readers, 24 GB PCs 6, 32 GB PCs 12.
        assert_eq!(spare_readers(true, 4, 6), 4);
        assert_eq!(spare_readers(true, 6, 12), 6);
        assert_eq!(spare_readers(true, 12, 16), 0);
        assert_eq!(spare_readers(true, 24, 32), 0);
        assert_eq!(spare_readers(false, 4, 16), 0);
    }

    #[test]
    fn a_pc_with_few_cores_reads_with_all_readers_until_the_world_and_with_fewer_in_it() {
        use xiaohu_core::few_cores::readers;
        let of = |few, ram_gib, processors| {
            let all = dstorage_workers_for(Some(ram_gib), processors);
            let usual = readers(few, all);
            (usual, spare_readers(false, usual, processors).max(all - usual))
        };
        assert_eq!(of(None, 31, 12), (12, 0), "off");
        assert_eq!(of(None, 31, 16), (12, 0), "sixteen processors: the switch does nothing");
        assert_eq!(of(Some(12), 31, 12), (8, 4));
        assert_eq!(of(Some(6), 31, 6), (4, 2));
        assert_eq!(of(Some(6), 15, 6), (4, 0), "16 GB has four as it is");
    }

    #[test]
    fn a_slow_read_cannot_be_split_between_reports() {
        let late = Lateness::new();
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                for _ in 0..10_000 {
                    late.add(600_000);
                }
            });
            let mut total = 0;
            loop {
                let done = worker.is_finished();
                let t = late.take_totals();
                assert_eq!((t.over_100, t.over_500), (t.reads, t.reads));
                assert_eq!(t.sum_us, t.reads * 600_000);
                assert_eq!(t.longest, if t.reads == 0 { 0 } else { 600_000 });
                total += t.reads;
                if done {
                    break;
                }
                std::thread::yield_now();
            }
            assert_eq!(total, 10_000);
        });
    }

    #[test]
    fn late_reads_are_counted_from_one_line_to_the_next() {
        let late = Lateness::new();
        assert_eq!(late.take(), None);
        for ms in [10, 100, 101, 500, 1_289] {
            late.add(ms * 1000);
        }
        assert_eq!(
            late.take().as_deref(),
            Some(
                "5 reads, 400.0 ms after their submission on average, 3 over 100 ms, 1 over 500 ms, the longest 1289 ms"
            )
        );
        assert_eq!(late.take(), None, "said once");
    }

    #[test]
    fn a_resting_reader_works_before_the_world_and_a_loads_spare_one_keeps_to_its_guards() {
        let free = 4 << 30;
        // Of a load's spare ones, on a hard disk or short of memory: none, in the world or not.
        for in_the_world in [false, true] {
            for (seeks, free) in [(Some(true), free), (Some(false), LOAD_FREE_BYTES - 1)] {
                assert!(!spare_works(false, || in_the_world, || spares_wanted(true, seeks, free)));
            }
            assert!(spare_works(false, || in_the_world, || spares_wanted(true, Some(false), free)));
        }
        // One of the usual ones: before the world on any drive, as without the switch.
        assert!(spare_works(true, || false, || unreachable!("no guard is asked")));
        assert!(!spare_works(true, || true, || spares_wanted(false, Some(false), free)), "in play");
        // In a later load it is a spare one like the others.
        assert!(spare_works(true, || true, || spares_wanted(true, Some(false), free)));
        assert!(!spare_works(true, || true, || spares_wanted(true, Some(true), free)));
    }

    #[test]
    fn spare_readers_rest_in_play_on_a_hard_disk_and_when_memory_is_short() {
        let free = 4 << 30;
        assert!(spares_wanted(true, Some(false), free));
        assert!(spares_wanted(true, None, free));
        assert!(!spares_wanted(false, Some(false), free));
        assert!(!spares_wanted(true, Some(true), free));
        assert!(!spares_wanted(true, Some(false), LOAD_FREE_BYTES - 1));
    }

    #[test]
    fn readers_stand_level_in_a_load_only_with_the_switch_and_below_in_play() {
        let after = |usual, level, now, loading| {
            ReaderPriority { usual, level_in_loads: level, now }.change(|| loading)
        };
        // Off: below normal from the start on, whatever is on the screen.
        assert_eq!(after(-1, false, 0, true), Some(-1));
        assert_eq!(after(-1, false, -1, true), None);
        assert_eq!(after(-1, false, -1, false), None);
        // On: normal in a load, below from the world on, and back in the next.
        assert_eq!(after(-1, true, 0, true), None);
        assert_eq!(after(-1, true, 0, false), Some(-1));
        assert_eq!(after(-1, true, -1, true), Some(0));
        // Never lowered.
        assert_eq!(after(1, true, 1, true), None);
    }

    #[test]
    fn queue_priority_preserves_all_four_console_classes() {
        let classes = [-1, 0, 1, 2].map(|priority| Lane::new(priority, 8).class);
        assert_eq!(classes, [0, 1, 2, 3]);
        assert_eq!(Lane::new(i8::MIN, 8).class, 0);
        assert_eq!(Lane::new(i8::MAX, 8).class, 3);
    }

    #[test]
    fn realtime_lane_has_its_own_virtual_clock_after_high_starts() {
        let mut lanes = test_lanes_with_staging(32 << 20);
        lanes.lanes.insert(1, Lane::new(1, 8));
        lanes.lanes.insert(2, Lane::new(1, 8));
        lanes.lanes.insert(3, Lane::new(2, 8));
        push_read(&mut lanes, 1, 1 << 20);
        push_read(&mut lanes, 2, 1 << 20);
        push_read(&mut lanes, 3, 1 << 20);

        // The first high-priority request ties at virtual time zero and starts
        // before real-time. Once high advances its class clock, real-time must
        // win before another high lane; the old three-class clamp merged them.
        let high = lanes.start().expect("high-priority request starts");
        assert_eq!(high.lane, 1);
        lanes.finish(&high, Ok(()));

        let realtime = lanes.start().expect("real-time request starts next");
        assert_eq!(realtime.lane, 3);
        lanes.finish(&realtime, Ok(()));
    }

    #[test]
    fn start_bypasses_head_of_line_blocking_across_lanes_and_allows_first_large_request() {
        let mut lanes = test_lanes_with_staging(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 8));
        lanes.lanes.insert(2, Lane::new(0, 8));

        // First large request (> staging) is still allowed when staged == 0.
        push_read(&mut lanes, 1, 20 << 20);
        let mut large = lanes.start().expect("first large request allowed");
        assert_eq!(large.lane, 1);
        assert_eq!(lanes.staged, 20 << 20);
        lanes.release_staging(&mut large);
        assert_eq!(lanes.staged, 0);
        assert_eq!(large.staging, 0);
        lanes.finish(&large, Ok(()));
        assert_eq!(lanes.staged, 0);

        // Hold 10 MiB in flight; high-priority lane 1 wants 12 MiB (doesn't fit),
        // normal-priority lane 2 wants 4 MiB (fits) -> lane 2 starts instead of HoL blocking.
        push_read(&mut lanes, 2, 10 << 20);
        let hold = lanes.start().expect("10 MiB request fits");
        assert_eq!(lanes.staged, 10 << 20);

        push_read(&mut lanes, 1, 12 << 20);
        push_read(&mut lanes, 2, 4 << 20);

        let small = lanes.start().expect("smaller lane 2 request bypasses HoL");
        assert_eq!(small.lane, 2);
        assert_eq!(lanes.staged, 14 << 20);
        assert!(!lanes.starved);

        // Now only lane 1's 12 MiB remains and doesn't fit -> starved.
        assert!(lanes.start().is_none());
        assert!(lanes.starved);

        lanes.finish(&hold, Ok(()));
        lanes.finish(&small, Ok(()));
        assert_eq!(lanes.staged, 0);
        let now_fits = lanes.start().expect("lane 1 fits once staging freed");
        assert_eq!(now_fits.lane, 1);
        lanes.finish(&now_fits, Ok(()));
    }

    #[test]
    fn start_prevents_hol_starvation_under_sustained_small_requests() {
        // 1. Sustained stream of small requests while a holding job keeps staging > 0.
        let mut lanes = test_lanes_with_staging(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 32));
        lanes.lanes.insert(2, Lane::new(0, 64));

        push_read(&mut lanes, 2, 10 << 20);
        let hold = lanes.start().expect("10 MiB hold starts");
        assert_eq!(lanes.staged, 10 << 20);

        push_read(&mut lanes, 1, 12 << 20);
        for _ in 0..8 {
            push_read(&mut lanes, 2, 2 << 20);
        }

        let mut bypasses = 0usize;
        for _ in 0..(MAX_HOL_BYPASS + 4) {
            if let Some(job) = lanes.start() {
                assert_eq!(job.lane, 2, "only small fitting requests may bypass hold");
                bypasses += 1;
                lanes.finish(&job, Ok(()));
                push_read(&mut lanes, 2, 2 << 20);
            } else {
                assert!(lanes.starved);
                break;
            }
        }
        assert_eq!(bypasses, MAX_HOL_BYPASS);

        lanes.finish(&hold, Ok(()));
        assert_eq!(lanes.staged, 0);
        let large = lanes
            .start()
            .expect("blocked large winner starts immediately after drain");
        assert_eq!(large.lane, 1);
        assert_eq!(large.staging, 12 << 20);
        lanes.finish(&large, Ok(()));

        // 2. Partial drain where hold finishes while a 6 MiB bypass stays in flight:
        //    subsequent 6 MiB requests cannot keep staged >= 6 MiB forever.
        let mut lanes = test_lanes_with_staging(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 32));
        lanes.lanes.insert(2, Lane::new(0, 64));

        push_read(&mut lanes, 2, 8 << 20);
        let hold = lanes.start().expect("8 MiB hold starts");
        push_read(&mut lanes, 1, 12 << 20);
        push_read(&mut lanes, 2, 6 << 20);
        push_read(&mut lanes, 2, 6 << 20);

        let mut in_flight = lanes.start().expect("first 6 MiB bypasses hold");
        assert_eq!(in_flight.lane, 2);
        lanes.finish(&hold, Ok(()));
        assert_eq!(lanes.staged, 6 << 20);

        let mut total_bypasses = 1usize;
        for _ in 0..MAX_HOL_BYPASS {
            push_read(&mut lanes, 2, 6 << 20);
            if let Some(next) = lanes.start() {
                assert_eq!(next.lane, 2);
                total_bypasses += 1;
                lanes.finish(&in_flight, Ok(()));
                in_flight = next;
            } else {
                assert!(lanes.starved);
                break;
            }
        }
        assert_eq!(total_bypasses, MAX_HOL_BYPASS);
        assert!(lanes.start().is_none());
        assert!(lanes.starved);

        lanes.finish(&in_flight, Ok(()));
        assert_eq!(lanes.staged, 0);
        let large = lanes
            .start()
            .expect("12 MiB winner starts once remaining bypass drains");
        assert_eq!(large.lane, 1);
        lanes.finish(&large, Ok(()));

        // 3. Oversized winner (> staging) still starts at staged == 0 even with small stream.
        let mut lanes = test_lanes_with_staging(16 << 20);
        lanes.lanes.insert(1, Lane::new(1, 32));
        lanes.lanes.insert(2, Lane::new(0, 64));

        push_read(&mut lanes, 2, 10 << 20);
        let hold = lanes.start().expect("10 MiB hold starts");
        push_read(&mut lanes, 1, 20 << 20);
        for _ in 0..8 {
            push_read(&mut lanes, 2, 2 << 20);
        }

        for _ in 0..MAX_HOL_BYPASS {
            let job = lanes.start().expect("bypass within budget");
            assert_eq!(job.lane, 2);
            lanes.finish(&job, Ok(()));
            push_read(&mut lanes, 2, 2 << 20);
        }
        assert!(lanes.start().is_none());
        assert!(lanes.starved);

        lanes.finish(&hold, Ok(()));
        assert_eq!(lanes.staged, 0);
        let oversized = lanes
            .start()
            .expect("oversized request starts when staged == 0");
        assert_eq!(oversized.lane, 1);
        assert_eq!(lanes.staged, 20 << 20);
        lanes.finish(&oversized, Ok(()));

        let resumed = lanes
            .start()
            .expect("small stream resumes once oversized finishes");
        assert_eq!(resumed.lane, 2);
        lanes.finish(&resumed, Ok(()));
    }

    /// One at a time for the tests that use the process's own tables: the
    /// mip buffers and the scheduler.
    ///
    /// The tests that hand out a mip buffer ask `xiaohu_gpu::mips` what lies
    /// at their buffer's address after it is freed: run together, one
    /// test's new buffer can be given the address another's has just left,
    /// which then reads as a buffer where the test expects the title's own
    /// memory.
    ///
    /// The tests that submit reads to [`scheduler`], or change its staging
    /// count, share its lanes with each other. `Lanes::start` takes the
    /// most deserving read of every lane, not of one queue: a test that
    /// starts a read itself, standing in for a worker, can take another
    /// test's read before a worker wakes for it, and that read then never
    /// finishes and its status entry is never written.
    fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        ONE.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn mip_handle_with_buffer(len: u64) -> (u64, *mut u8) {
        let handle = xiaohu_gpu::mips::hand_out(&xiaohu_gpu::mips::Range {
            kind: xiaohu_gpu::mips::Kind::Whole,
            texinfo: 0x1000,
            class: 0,
            desc: [0; 14],
            first: 0,
            size: len,
            cpu_read: true,
            shifted: false,
            content: None,
        });
        let ptr = xiaohu_gpu::mips::read_into(handle, 0, len);
        xiaohu_gpu::mips::issued(handle);
        assert!(xiaohu_gpu::mips::reads_pending(handle));
        assert!(matches!(
            xiaohu_gpu::mips::destination(ptr as usize, len as usize),
            Destination::Buffer(_)
        ));
        (handle, ptr)
    }

    #[test]
    fn close_lane_releases_unsubmitted_mip_destinations() {
        let _one = one_at_a_time();
        let q = queue_for_test();
        let (handle, ptr) = mip_handle_with_buffer(64);
        let req = Request {
            options: MEMORY_SOURCE,
            destination: ptr.cast(),
            _page_offset: 0,
            destination_size: 64,
            source: std::ptr::null(),
            offset: 0,
            source_size: 64,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        enqueue_request(q, &req);
        close(q);

        assert!(
            !xiaohu_gpu::mips::reads_pending(handle),
            "closing a queue with an unsubmitted mip read must land it failed"
        );
        assert!(
            matches!(xiaohu_gpu::mips::destination(ptr as usize, 64), Destination::Title),
            "transient mip buffer must be removed after unsubmitted read is dropped"
        );
        xiaohu_gpu::mips::release(handle);
        release(q);
    }

    #[test]
    fn close_lane_releases_submitted_unstarted_mip_destinations() {
        let _one = one_at_a_time();
        let q = queue_for_test();
        let (handle, ptr) = mip_handle_with_buffer(64);
        let scheduler = scheduler().unwrap();

        // Reserve 1 byte of staging while submitting a read whose staging size
        // equals `lanes.staging`, so workers cannot start it before `close(q)`
        // drains `lane.reads` (without blocking other tests' 0-staging reads).
        let source_size = {
            let mut lanes = scheduler.lock();
            lanes.staged += 1;
            let limit = effective_staging_limit(lanes.staging).max(lanes.staging).max(1);
            u32::try_from(limit).unwrap_or(u32::MAX)
        };

        let req = Request {
            options: 0,
            destination: ptr.cast(),
            _page_offset: 0,
            destination_size: 64,
            source: std::ptr::null(),
            offset: 0,
            source_size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        enqueue_request(q, &req);
        {
            let mut lanes = scheduler.lock();
            // SAFETY: test holds `q` until `release(q)`.
            let q_id = unsafe { (*q).state.id };
            lanes.submit(q_id);
            assert_eq!(lanes.lanes[&q_id].reads.len(), 1);
        }

        close(q);
        {
            let mut lanes = scheduler.lock();
            lanes.staged -= 1;
            scheduler.work.notify_all();
        }

        assert!(
            !xiaohu_gpu::mips::reads_pending(handle),
            "closing a queue with a submitted unstarted mip read must land it failed"
        );
        assert!(
            matches!(xiaohu_gpu::mips::destination(ptr as usize, 64), Destination::Title),
            "transient mip buffer must be removed after queued read is dropped"
        );
        xiaohu_gpu::mips::release(handle);
        release(q);
    }

    #[test]
    fn enqueue_on_closed_queue_releases_mip_destination() {
        let _one = one_at_a_time();
        let q = queue_for_test();
        close(q);

        let (handle, ptr) = mip_handle_with_buffer(64);
        let req = Request {
            options: MEMORY_SOURCE,
            destination: ptr.cast(),
            _page_offset: 0,
            destination_size: 64,
            source: std::ptr::null(),
            offset: 0,
            source_size: 64,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        enqueue_request(q, &req);

        assert!(
            !xiaohu_gpu::mips::reads_pending(handle),
            "enqueueing onto an already-closed queue must land the mip destination failed"
        );
        assert!(
            matches!(xiaohu_gpu::mips::destination(ptr as usize, 64), Destination::Title),
            "transient mip buffer must be removed when enqueue drops a read on a closed queue"
        );
        xiaohu_gpu::mips::release(handle);
        release(q);
    }

    #[test]
    fn inflate_fast_matches_legacy_and_validates_errors() {
        let compress = |raw: &[u8]| -> Vec<u8> {
            let mut out = vec![0u8; zlib_rs::compress_bound(raw.len())];
            let (packed, rc) = zlib_rs::compress_slice(&mut out, raw, zlib_rs::DeflateConfig::new(6));
            assert_eq!(rc, zlib_rs::ReturnCode::Ok);
            packed.to_vec()
        };
        for len in [0usize, 1, 17, 4096, 65536, 512 * 1024] {
            let raw: Vec<u8> = (0..len)
                .map(|i| ((i.wrapping_mul(31) ^ (i >> 5)) & 0xff) as u8)
                .collect();
            let packed = compress(&raw);
            // Exact size
            let mut leg = vec![0xCCu8; len];
            let mut fast = buffer_pool::PooledBuf::take_uninit(len);
            let n_leg = inflate_into(&packed, &mut leg).unwrap();
            let n_fast = inflate_into_uninit(&packed, fast.spare_capacity_mut(len)).unwrap();
            unsafe { fast.assume_init(n_fast) };
            assert_eq!(n_leg, len);
            assert_eq!(n_fast, len);
            assert_eq!(&leg[..], &raw[..]);
            assert_eq!(&fast[..], &raw[..]);
            // Oversized destination (under-filled)
            let mut leg_big = vec![0xCCu8; len + 64];
            let mut fast_big = buffer_pool::PooledBuf::take_uninit(len + 64);
            assert_eq!(inflate_into(&packed, &mut leg_big).unwrap(), len);
            let n_fb = inflate_into_uninit(&packed, fast_big.spare_capacity_mut(len + 64)).unwrap();
            unsafe { fast_big.assume_init(n_fb) };
            assert_eq!(n_fb, len);
            assert_eq!(&fast_big[..], &raw[..]);
            // Undersized destination must fail identically
            if len > 0 {
                let mut leg_small = vec![0u8; len - 1];
                let mut fast_small = buffer_pool::PooledBuf::take_uninit(len - 1);
                assert_eq!(inflate_into(&packed, &mut leg_small), Err(INVALID_DATA));
                assert_eq!(
                    inflate_into_uninit(&packed, fast_small.spare_capacity_mut(len - 1)),
                    Err(INVALID_DATA)
                );
            }
            // Corrupt Adler-32 trailer must fail identically
            let mut corrupt = packed.clone();
            if let Some(last) = corrupt.last_mut() {
                *last ^= 0xFF;
            }
            let mut leg_c = vec![0u8; len];
            let mut fast_c = buffer_pool::PooledBuf::take_uninit(len);
            assert_eq!(inflate_into(&corrupt, &mut leg_c), Err(INVALID_DATA));
            assert_eq!(
                inflate_into_uninit(&corrupt, fast_c.spare_capacity_mut(len)),
                Err(INVALID_DATA)
            );
            // Truncated stream must fail identically
            let trunc = &packed[..packed.len() - 1];
            assert_eq!(inflate_into(trunc, &mut leg_c), Err(INVALID_DATA));
            assert_eq!(
                inflate_into_uninit(trunc, fast_c.spare_capacity_mut(len)),
                Err(INVALID_DATA)
            );
        }
    }

    #[test]
    fn pooled_buf_try_take_returns_oom_without_aborting() {
        let huge = usize::MAX / 2;
        assert_eq!(buffer_pool::PooledBuf::try_take(huge).err(), Some(E_OUTOFMEMORY));
        assert_eq!(buffer_pool::PooledBuf::try_take_uninit(huge).err(), Some(E_OUTOFMEMORY));
        // Normal allocation still works after an OOM refusal.
        let ok = buffer_pool::PooledBuf::try_take(4096).expect("small alloc succeeds");
        assert_eq!(ok.len(), 4096);
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_dstorage_inflate_before_after_ns_per_mb() {
        use std::hint::black_box;
        const REPEATS: usize = 15;
        for &(label, size, iters) in &[
            ("dstorage inflate 64 KiB", 64usize << 10, 500usize),
            ("dstorage inflate 1 MiB", 1usize << 20, 40usize),
            ("dstorage inflate 4 MiB", 4usize << 20, 12usize),
        ] {
            let mut raw = vec![0u8; size];
            for (i, b) in raw.iter_mut().enumerate() {
                // Mix of repetitive texture-like runs and entropy (~2.5x compression).
                *b = if (i & 63) < 40 {
                    ((i >> 6) & 0xff) as u8
                } else {
                    (i.wrapping_mul(1664525).wrapping_add(1013904223) >> 24) as u8
                };
            }
            let mut comp_buf = vec![0u8; zlib_rs::compress_bound(raw.len())];
            let (packed, rc) =
                zlib_rs::compress_slice(&mut comp_buf, &raw, zlib_rs::DeflateConfig::new(6));
            assert_eq!(rc, zlib_rs::ReturnCode::Ok);
            let packed = packed.to_vec();
            let mb = size as f64 / (1024.0 * 1024.0);

            // Warm destination (streams directly into pre-allocated buffer)
            let mut out = vec![0u8; size];
            let mut run_warm = |fast: bool| -> f64 {
                let mut v = [0f64; REPEATS];
                for s in v.iter_mut() {
                    let t = Instant::now();
                    for _ in 0..iters {
                        if fast {
                            let uninit = unsafe {
                                std::slice::from_raw_parts_mut(
                                    out.as_mut_ptr().cast::<std::mem::MaybeUninit<u8>>(),
                                    out.len(),
                                )
                            };
                            let n = inflate_into_uninit(black_box(&packed), black_box(uninit)).unwrap();
                            black_box(n);
                        } else {
                            let n = inflate_into(black_box(&packed), black_box(&mut out)).unwrap();
                            black_box(n);
                        }
                    }
                    *s = (t.elapsed().as_secs_f64() * 1e9 / iters as f64) / mb;
                }
                v.sort_by(f64::total_cmp);
                v[REPEATS / 2]
            };
            let old_warm = run_warm(false);
            let new_warm = run_warm(true);

            // Cold buffer alloc + inflate (models fresh intermediate buffer burst)
            let run_cold = |fast: bool| -> f64 {
                let mut v = [0f64; REPEATS];
                for s in v.iter_mut() {
                    let t = Instant::now();
                    for _ in 0..iters {
                        if fast {
                            let mut buf: Vec<u8> = Vec::with_capacity(size);
                            let n = inflate_into_uninit(
                                black_box(&packed),
                                &mut buf.spare_capacity_mut()[..size],
                            )
                            .unwrap();
                            unsafe { buf.set_len(n) };
                            black_box(buf);
                        } else {
                            let mut buf = vec![0u8; size];
                            let n = inflate_into(black_box(&packed), black_box(&mut buf)).unwrap();
                            buf.truncate(n);
                            black_box(buf);
                        }
                    }
                    *s = (t.elapsed().as_secs_f64() * 1e9 / iters as f64) / mb;
                }
                v.sort_by(f64::total_cmp);
                v[REPEATS / 2]
            };
            let old_cold = run_cold(false);
            let new_cold = run_cold(true);
            eprintln!(
                "{label:<26} warm: {old_warm:9.0} -> {new_warm:9.0} ns/MB ({:.2}x) | cold: {old_cold:9.0} -> {new_cold:9.0} ns/MB ({:.2}x)",
                old_warm / new_warm,
                old_cold / new_cold
            );
        }
    }

    fn open_file_for_test(path: &std::path::Path) -> *mut Instance<File> {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut raw = std::ptr::null_mut();
        assert_eq!(open_file(std::ptr::null(), wide.as_ptr(), std::ptr::null(), &mut raw), S_OK);
        raw.cast()
    }

    #[test]
    fn file_read_completes_after_title_releases_file_handle() {
        let _one = one_at_a_time();
        let path = std::env::temp_dir().join(format!("xiaohu-dstorage-file-addref-{}", std::process::id()));
        let expected: Vec<u8> = (0..64u8).map(|b| b.wrapping_mul(3).wrapping_add(7)).collect();
        std::fs::write(&path, &expected).unwrap();

        let file = open_file_for_test(&path);
        // SAFETY: newly created file with refcount 1.
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 1);

        let q = queue_for_test();
        let array = status_array_for_test(1);
        let mut out = [0u8; 32];
        let req = Request {
            options: 0,
            destination: out.as_mut_ptr().cast(),
            _page_offset: 0,
            destination_size: out.len() as u32,
            source: file.cast(),
            offset: 16,
            source_size: out.len() as u32,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        enqueue_request(q, &req);
        // SAFETY: queue now holds a second reference on `file`.
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 2);

        // Title drops its own reference immediately after enqueueing, before Submit.
        assert_eq!(release::<File>(file), 1);

        enqueue_status(q, array, 0);
        submit(q);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !is_complete(array, 0) {
            assert!(std::time::Instant::now() < deadline, "file read did not complete in time");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }

        assert_eq!(status_result(array, 0), S_OK);
        assert_eq!(&out[..], &expected[16..48]);
        // `open_file` opens without `FILE_SHARE_DELETE`; immediate removal proves
        // the worker released the last `IDStorageFile` reference and closed its
        // OS handles before publishing status completion.
        std::fs::remove_file(&path).unwrap();

        release(array);
        release(q);
    }

    #[test]
    fn closing_queue_and_closed_enqueue_release_file_reference() {
        let _one = one_at_a_time();
        let path = std::env::temp_dir().join(format!("xiaohu-dstorage-file-close-{}", std::process::id()));
        std::fs::write(&path, [0x5Au8; 64]).unwrap();
        let file = open_file_for_test(&path);

        let make_req = |options: u64, source_size: u32| Request {
            options,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: source_size,
            source: file.cast(),
            offset: 0,
            source_size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };

        // 1. Unsubmitted file read dropped by `close(q)` releases its reference.
        let q1 = queue_for_test();
        enqueue_request(q1, &make_req(0, 16));
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 2);
        close(q1);
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 1);
        release(q1);

        // 2. Submitted-but-unstarted file read dropped by `close(q)` releases its reference.
        let q2 = queue_for_test();
        let scheduler = scheduler().unwrap();
        let source_size = {
            let mut lanes = scheduler.lock();
            lanes.staged += 1;
            u32::try_from(lanes.staging.max(1)).unwrap_or(u32::MAX)
        };
        enqueue_request(q2, &make_req(0, source_size));
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 2);
        {
            let mut lanes = scheduler.lock();
            // SAFETY: test holds `q2` until `release(q2)`.
            let q_id = unsafe { (*q2).state.id };
            lanes.submit(q_id);
            assert_eq!(lanes.lanes[&q_id].reads.len(), 1);
        }
        close(q2);
        {
            let mut lanes = scheduler.lock();
            lanes.staged -= 1;
            scheduler.work.notify_all();
        }
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 1);
        release(q2);

        // 3. Enqueueing onto an already-closed queue releases its reference immediately.
        let q3 = queue_for_test();
        close(q3);
        enqueue_request(q3, &make_req(0, 16));
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 1);

        // 4. Memory-source and unsupported-option requests do not touch `file`'s refcount.
        let q4 = queue_for_test();
        enqueue_request(q4, &make_req(MEMORY_SOURCE, 16));
        enqueue_request(q4, &make_req(PAGE_DESTINATION, 16));
        enqueue_request(q4, &make_req(1 << 23, 16));
        assert_eq!(unsafe { &*file }.refs.load(Ordering::Acquire), 1);
        close(q4);
        release(q3);
        release(q4);

        assert_eq!(release::<File>(file), 0);
        std::fs::remove_file(&path).unwrap();
    }

    /// A file read whose range runs past the file's end fails with
    /// `END_OF_FILE` before the request's size is allocated.
    #[test]
    fn a_past_eof_file_read_fails_without_allocating_source_size() {
        let path = std::env::temp_dir().join(format!("xiaohu-dstorage-eof-{}.bin", std::process::id()));
        std::fs::write(&path, b"hello").unwrap();
        let state = File::new(std::fs::File::open(&path).unwrap(), None, None);
        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
        let request = Request {
            options: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: u32::MAX,
            source: file.cast_const(),
            offset: 2,
            source_size: u32::MAX,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        assert_eq!(read_file_bytes(&request).err(), Some(END_OF_FILE));
        assert_eq!(read_source(&request).err(), Some(END_OF_FILE));
        // A range that fits is still read, and its bytes still come back.
        let in_range = Request { offset: 1, source_size: 4, ..request };
        assert_eq!(&*read_file_bytes(&in_range).unwrap(), b"ello");
        // The length was asked once and kept for the reads after.
        // SAFETY: the file object made above, still alive.
        assert_eq!(unsafe { &*file.cast_const().cast::<Instance<File>>() }.state.len.get(), Some(&5));
        release::<File>(file.cast());
        std::fs::remove_file(&path).unwrap();
    }

    /// Two groups of four in one batch, and workers that all ask before the
    /// first one's read has begun.
    #[test]
    fn workers_woken_together_begin_with_different_groups_if_asked() {
        // The groups' bytes are the process's: alone with the other tests of them.
        let _one = one_at_a_time();
        let before = COALESCED_PICKED_BYTES.load(Ordering::Relaxed);
        let group = |id: u32| Arc::new(CoalescedRead::new(0, 64 << 10, 4, 100, id));
        for spread in [false, true] {
            let (a, b) = (group(0), group(1));
            let mut lanes = test_lanes_with_staging(32 << 20);
            lanes.spread = spread;
            let mut lane = Lane::new(0, 16);
            for seq in 0..8u64 {
                let mut request = QueuedRequest::new(test_req(16 << 10, 0));
                request.coalesced = Some(Arc::clone(if seq < 4 { &a } else { &b }));
                lane.reads.push_back((seq, request, Stamp::now(), None));
            }
            lanes.lanes.insert(1, lane);
            let of = |job: &Job, g: &Arc<CoalescedRead>| {
                job.request.coalesced.as_ref().is_some_and(|c| Arc::ptr_eq(c, g))
            };
            let first = lanes.start().expect("a read");
            let second = lanes.start().expect("a read");
            assert!(of(&first, &a));
            assert_eq!(of(&second, &b), spread, "the second worker's group");
            if !spread {
                continue;
            }
            assert_eq!(COALESCED_PICKED_BYTES.load(Ordering::Relaxed), before + (128 << 10));
            // No third group: a member of the first, whose read it waits for.
            let third = lanes.start().expect("a read");
            assert!(of(&third, &a));
            // A read that has begun counts as before; one that never came to
            // it leaves its group to the next worker, once nobody has it.
            drop(first);
            assert!(a.is_anothers(), "the third worker is still about to read it");
            drop(third);
            assert!(!a.is_anothers() && b.is_anothers());
            let fourth = lanes.start().expect("a read");
            assert!(of(&fourth, &a) && a.is_anothers());
            // Without room for another group's buffer no new one is begun.
            assert!(!group(2).has_room(64 << 10));
            drop((second, fourth));
            assert_eq!(COALESCED_PICKED_BYTES.load(Ordering::Relaxed), before);
        }
    }

    /// A group's bytes count once, from the first worker given a member until
    /// the read begins or the last such worker is done, in whatever order.
    #[test]
    fn a_groups_bytes_count_once_while_any_worker_has_a_member() {
        let _one = one_at_a_time();
        let before = COALESCED_PICKED_BYTES.load(Ordering::Relaxed);
        let counted = || COALESCED_PICKED_BYTES.load(Ordering::Relaxed) - before;
        let len = 64u64 << 10;
        let group = || Arc::new(CoalescedRead::new(0, len as usize, 4, 100, 0));

        // The first of two is done without a read (its bytes were kept).
        let g = group();
        g.pick();
        g.pick();
        assert_eq!(counted(), len);
        g.unpick();
        assert!(g.is_anothers());
        assert_eq!(counted(), len);
        g.unpick();
        assert!(!g.is_anothers());
        assert_eq!(counted(), 0);

        // Given out as the read begins, before and after the count is taken back.
        let g = group();
        g.pick();
        g.state.store(GROUP_READING, Ordering::Release);
        g.pick();
        g.begun();
        assert_eq!(counted(), 0);
        g.pick();
        assert_eq!(counted(), 0, "a read that has begun is not counted again");
        for _ in 0..3 {
            g.unpick();
        }
        assert_eq!(counted(), 0);

        // A member dropped from the queue does not end another one's pick.
        let g = group();
        let request = || {
            let mut request = QueuedRequest::new(Request {
                options: 0,
                destination: std::ptr::null_mut(),
                _page_offset: 0,
                destination_size: 16 << 10,
                source: std::ptr::null(),
                offset: 0,
                source_size: 16 << 10,
                intermediate_size: 0,
                tag: 0,
                name: std::ptr::null(),
            });
            request.coalesced = Some(Arc::clone(&g));
            request
        };
        let (mut taken, queued) = (request(), request());
        taken.pick();
        drop(queued);
        assert!(g.is_anothers());
        assert_eq!(counted(), len);
        drop(taken);
        assert!(!g.is_anothers());
        assert_eq!(counted(), 0);
    }

    /// Workers that take members of one group while another begins its read:
    /// nothing stays counted.
    #[test]
    fn a_group_picked_while_its_read_begins_leaves_no_bytes_counted() {
        let _one = one_at_a_time();
        let before = COALESCED_PICKED_BYTES.load(Ordering::Relaxed);
        for _ in 0..200 {
            let g = CoalescedRead::new(0, 64 << 10, 4, 100, 0);
            let start = std::sync::Barrier::new(3);
            std::thread::scope(|s| {
                s.spawn(|| {
                    g.pick();
                    start.wait();
                    g.state.store(GROUP_READING, Ordering::Release);
                    g.begun();
                    g.unpick();
                });
                for _ in 0..2 {
                    s.spawn(|| {
                        start.wait();
                        g.pick();
                        g.unpick();
                    });
                }
            });
            assert_eq!(COALESCED_PICKED_BYTES.load(Ordering::Relaxed), before);
        }
    }

    #[test]
    fn coalesced_segment_groups_nearby_reads_and_respects_bounds() {
        // Its joined read counts among the live groups' bytes, the process's.
        let _one = one_at_a_time();
        let path_a = std::env::temp_dir().join(format!(
            "xiaohu-dstorage-coal-a-{}.bin",
            std::process::id()
        ));
        let path_b = std::env::temp_dir().join(format!(
            "xiaohu-dstorage-coal-b-{}.bin",
            std::process::id()
        ));
        let size = 128usize << 10;
        std::fs::write(&path_a, (0..size).map(|i| (i * 73 + i / 251) as u8).collect::<Vec<u8>>()).unwrap();
        std::fs::write(&path_b, vec![0x22u8; size]).unwrap();

        use std::os::windows::fs::OpenOptionsExt;
        let raw_a = std::fs::OpenOptions::new().read(true).custom_flags(0x4000_0000).open(&path_a).unwrap();
        let sa = File::new_overlapped(raw_a, None);
        let _ = sa.len.set(size as u64);
        let file_a = Instance::create(Object::new("dstorage file", &FILE_VTABLE), sa);

        let sb = File::new_overlapped(std::fs::File::open(&path_b).unwrap(), None);
        let _ = sb.len.set(size as u64);
        let file_b = Instance::create(Object::new("dstorage file", &FILE_VTABLE), sb);

        let make = |source: *const c_void, options: u64, offset: u64, source_size: u32, tag: u64| {
            QueuedRequest::new(Request {
                options,
                destination: std::ptr::null_mut(),
                _page_offset: 0,
                destination_size: source_size,
                source,
                offset,
                source_size,
                intermediate_size: 0,
                tag,
                name: std::ptr::null(),
            })
        };

        let now = Stamp::now();
        // When coalesce=false, no groups are formed.
        let mut off_reads = VecDeque::new();
        off_reads.push_back((1, make(file_a.cast_const(), 0, 0, 4096, 1), now, None));
        off_reads.push_back((2, make(file_a.cast_const(), 0, 4096, 4096, 2), now, None));
        coalesce_and_sort_segment(&mut off_reads, 0, true, false, true);
        assert!(off_reads.iter().all(|(_, r, _, _)| r.coalesced.is_none()));
        drop(off_reads);

        // When coalesce=true:
        // - tag 1 (0..4K) and tag 2 (8K..12K, gap 4K <= 32K) merge into one group [0..12K]
        // - tag 3 (96K..100K, gap 84K > 32K) stays ungrouped on file_a
        // - tag 4 (file_b 0..4K) never merges with file_a
        // - tag 5 (BCPACK on file_a 4K..8K) is excluded from coalescing
        // - tag 6 (past EOF on file_a) is excluded from coalescing
        let mut reads = VecDeque::new();
        reads.push_back((1, make(file_a.cast_const(), 0, 8192, 4096, 2), now, None));
        reads.push_back((2, make(file_b.cast_const(), 0, 0, 4096, 4), now, None));
        reads.push_back((3, make(file_a.cast_const(), 0, 98304, 4096, 3), now, None));
        reads.push_back((4, make(file_a.cast_const(), 0, 0, 4096, 1), now, None));
        reads.push_back((5, make(file_a.cast_const(), 2, 4096, 4096, 5), now, None));
        reads.push_back((
            6,
            make(file_a.cast_const(), 0, size as u64, 4096, 6),
            now,
            None,
        ));

        coalesce_and_sort_segment(&mut reads, 0, true, true, false);

        let find = |tag: u64| reads.iter().position(|(_, r, _, _)| r.tag == tag).unwrap();
        let p1 = find(1);
        let p2 = find(2);
        // Group members stay adjacent after LPT sort and share one CoalescedRead [0..12K].
        assert_eq!(p1.abs_diff(p2), 1, "coalesced members must be adjacent");
        let g1 = reads[p1].1.coalesced.as_ref().expect("tag 1 grouped");
        let g2 = reads[p2].1.coalesced.as_ref().expect("tag 2 grouped");
        assert!(Arc::ptr_eq(g1, g2));
        assert_eq!(g1.offset, 0);
        assert_eq!(g1.len, 12288);
        assert_eq!(g1.remaining.load(Ordering::Acquire), 2);
        assert!(reads[find(3)].1.coalesced.is_none());
        assert!(reads[find(4)].1.coalesced.is_none());
        assert!(reads[find(5)].1.coalesced.is_none());
        assert!(reads[find(6)].1.coalesced.is_none());

        // Packed reads too: tag 5 fills the gap, and the three are one read of
        // the same bytes; the rest as before.
        for (_, r, _, _) in &mut reads {
            r.release_coalesced();
        }
        coalesce_and_sort_segment(&mut reads, 0, true, true, true);
        let find = |tag: u64| reads.iter().position(|(_, r, _, _)| r.tag == tag).unwrap();
        let group = reads[find(5)].1.coalesced.as_ref().expect("tag 5 grouped");
        assert_eq!((group.offset, group.len), (0, 12288));
        assert_eq!(group.remaining.load(Ordering::Acquire), 3);
        for tag in [1, 2] {
            assert!(Arc::ptr_eq(group, reads[find(tag)].1.coalesced.as_ref().expect("grouped")));
        }
        for tag in [3, 4, 6] {
            assert!(reads[find(tag)].1.coalesced.is_none(), "tag {tag}");
        }
        // Its source comes out of the joined read, byte for byte its own.
        let packed = &reads[find(5)].1;
        let source = unpacked_source(&packed.request, 1, packed.coalesced.as_ref(), None).unwrap();
        assert!(matches!(source, SourceBytes::Coalesced(_)), "read alone");
        assert_eq!(&source[..], &std::fs::read(&path_a).unwrap()[4096..8192]);
        drop(source);

        drop(reads);
        release::<File>(file_a.cast());
        release::<File>(file_b.cast());
        std::fs::remove_file(&path_a).unwrap();
        std::fs::remove_file(&path_b).unwrap();
    }

    #[test]
    fn packed_reads_are_joined_only_when_asked() {
        assert!(!joins_packed_for(None), "until it has been run");
        assert!(joins_packed_for(Some(true)));
        assert!(!joins_packed_for(Some(false)));
    }

    #[test]
    fn coalesced_read_serves_exact_bytes_concurrently_and_releases_budget() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;

        // It compares the live groups' bytes, which are the process's.
        let _one = one_at_a_time();
        let path = std::env::temp_dir().join(format!(
            "xiaohu-dstorage-coal-exec-{}.bin",
            std::process::id()
        ));
        let payload: Vec<u8> = (0..16384usize).map(|i| ((i * 73 + 19) & 0xff) as u8).collect();
        std::fs::write(&path, &payload).unwrap();

        let raw_file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OVERLAPPED)
            .open(&path)
            .unwrap();
        let state = File::new_overlapped(raw_file, None);
        assert!(state.len.get().is_none());
        assert_eq!(state.len().unwrap(), payload.len() as u64);
        assert_eq!(state.len.get(), Some(&(payload.len() as u64)));
        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);

        // Four non-contiguous ranges within [0..16 KiB] coalesced into one group.
        let ranges: [(u64, usize); 4] = [(0, 1024), (2048, 2048), (6144, 3072), (12288, 4096)];
        let group = Arc::new(CoalescedRead::new(0, 16384, ranges.len(), 100, 0));
        let before_live = COALESCED_LIVE_BYTES.load(Ordering::Relaxed);

        let file_addr = file as usize;
        let outputs: Vec<Vec<u8>> = std::thread::scope(|s| {
            let handles: Vec<_> = ranges
                .iter()
                .map(|&(off, len)| {
                    let g = Arc::clone(&group);
                    s.spawn(move || {
                        let mut dst = vec![0u8; len];
                        let req = Request {
                            options: 0,
                            destination: dst.as_mut_ptr().cast(),
                            _page_offset: 0,
                            destination_size: len as u32,
                            source: (file_addr as *const c_void),
                            offset: off,
                            source_size: len as u32,
                            intermediate_size: 0,
                            tag: 0,
                            name: std::ptr::null(),
                        };
                        let res = execute(
                            &req,
                            Some(&Destination::Title),
                            Some(&g),
                        );
                        g.release_member();
                        assert!(matches!(res, Ok(Served::Plain)));
                        dst
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });

        for ((off, len), out) in ranges.iter().zip(outputs.iter()) {
            let start = *off as usize;
            assert_eq!(&out[..], &payload[start..start + *len]);
        }
        assert_eq!(group.state.load(Ordering::Acquire), GROUP_READY);
        assert_eq!(
            COALESCED_LIVE_BYTES.load(Ordering::Relaxed),
            before_live,
            "coalesced buffer budget must be fully released after last member finishes"
        );

        // Over-budget group cleanly transitions to fallback without leaking budget.
        let tiny_group = CoalescedRead::new(0, 4096, 1, 10, 1);
        // SAFETY: `file` is still live.
        let file_state = &unsafe { &*file.cast::<Instance<File>>() }.state;
        assert!(tiny_group.get_slice_with_budget(file_state, 0, 1024, 0).is_none());
        assert_eq!(tiny_group.state.load(Ordering::Acquire), GROUP_FALLBACK);
        assert_eq!(COALESCED_LIVE_BYTES.load(Ordering::Relaxed), before_live);

        release::<File>(file.cast());
        std::fs::remove_file(&path).unwrap();
    }

    // --- #6477: scheduler-level staging-budget coverage. ---
    // The probe pauses a plain read after `read_file_bytes` has cached the
    // file length and allocated its bounce buffer, so a test can inspect
    // the scheduler (and, for the truncation case, cut the file) while the
    // payload is genuinely live.
    use std::cell::Cell;
    use std::sync::mpsc;

    struct PayloadProbe {
        live: Arc<AtomicUsize>,
        hold: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    }

    thread_local! {
        static PAYLOAD_PROBE: Cell<Option<PayloadProbe>> = const { Cell::new(None) };
        // Keep the accounting guard alive until execute has finished using
        // the returned bounce-buffer buffer, not merely until read_file_bytes returns.
        static LIVE_PAYLOAD: Cell<Option<LivePayload>> = const { Cell::new(None) };
    }

    struct LivePayload {
        live: Arc<AtomicUsize>,
        len: usize,
    }

    impl Drop for LivePayload {
        fn drop(&mut self) {
            self.live.fetch_sub(self.len, Ordering::Relaxed);
        }
    }

    pub(super) fn observe_plain_payload(len: usize) {
        let Some(probe) = PAYLOAD_PROBE.take() else { return; };
        let payload = LivePayload { live: Arc::clone(&probe.live), len };
        payload.live.fetch_add(len, Ordering::Relaxed);
        if let Some((allocated, resume)) = probe.hold {
            // Dropping the controller on a failed assertion also releases
            // the worker: `resume.recv()` then errs instead of blocking.
            let _ = allocated.send(());
            let _ = resume.recv();
        }
        LIVE_PAYLOAD.set(Some(payload));
    }

    fn run_with_probe(job: Job, probe: PayloadProbe) -> (Job, Result<(), HRESULT>) {
        LIVE_PAYLOAD.set(None);
        PAYLOAD_PROBE.set(Some(probe));
        let result = execute(&job.request, job.into.as_ref(), job.request.coalesced.as_ref()).map(drop);
        PAYLOAD_PROBE.set(None);
        LIVE_PAYLOAD.set(None);
        (job, result)
    }

    fn patterned_file(sizes: &[usize], patterns: &[u8]) -> (*mut Instance<File>, std::path::PathBuf) {
        static NEXT_FILE: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("xiaohu-dstorage-6477-{}-{id}", std::process::id()));
        let mut content = Vec::new();
        for (&size, &pattern) in sizes.iter().zip(patterns) {
            content.extend(std::iter::repeat_n(pattern, size));
        }
        std::fs::write(&path, &content).unwrap();
        let handle = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        // `Some(true)`: this drive is taken to seek, so reads go through the
        // one handle (no reopened readers) -- the truncation test relies on it.
        let state = File::new(handle, Some(true), None);
        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state);
        (file.cast::<Instance<File>>(), path)
    }

    fn staging_request(source: *const c_void, offset: u64, destination: &mut [u8], options: u64) -> Request {
        let size = u32::try_from(destination.len()).unwrap();
        Request {
            options,
            destination: destination.as_mut_ptr().cast(),
            _page_offset: 0,
            destination_size: size,
            source,
            offset,
            source_size: size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }

    fn submit_staging_read(lanes: &mut Lanes, id: u64, array: Array, index: u32, request: Request) {
        lanes.lanes.insert(id, Lane::new(0, 8));
        let lane = lanes.lanes.get_mut(&id).unwrap();
        lane.unsubmitted.push(Command::Read(QueuedRequest::new(request), Some(Destination::Title)));
        lane.unsubmitted.push(test_status(array, index));
        lanes.submit(id);
    }

    fn check_file_batch(sizes: &[usize], scenario: &str) {
        let patterns = [0x13u8, 0xa9, 0x53];
        let (file, path) = patterned_file(sizes, &patterns);
        let source = file.cast_const().cast::<c_void>();
        let mut destinations: Vec<Vec<u8>> = sizes.iter().map(|&size| vec![0xcc; size]).collect();
        let array = status_array_for_test(sizes.len() as u32);
        let mut lanes = test_lanes_with_staging(8 << 20);
        let mut offset = 0u64;
        for (index, bytes) in destinations.iter_mut().enumerate() {
            let request = staging_request(source, offset, bytes, 0);
            offset += u64::from(request.source_size);
            submit_staging_read(&mut lanes, index as u64 + 1, array, index as u32, request);
        }

        let live = Arc::new(AtomicUsize::new(0));
        let (job, result) = std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for _ in sizes {
                let Some(job) = lanes.start() else { break };
                let (allocated, observed) = mpsc::channel();
                let (release, resume) = mpsc::channel();
                let probe = PayloadProbe { live: Arc::clone(&live), hold: Some((allocated, resume)) };
                let worker = scope.spawn(move || run_with_probe(job, probe));
                observed
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap_or_else(|e| panic!("{scenario}: the worker allocated its file bounce buffer: {e}"));
                workers.push((release, worker));
            }
            let running: usize = lanes.lanes.values().map(|lane| lane.running.len()).sum();
            let waiting: usize = lanes.lanes.values().map(|lane| lane.reads.len()).sum();
            assert_eq!(
                (running, waiting, lanes.staged, live.load(Ordering::Relaxed)),
                (1, sizes.len() - 1, sizes[0] as u64, sizes[0]),
                "{scenario}: one plain read holds its live bounce buffer and staging reservation while later reads wait"
            );
            for index in 0..sizes.len() as u32 {
                assert_eq!(status_result(array, index), E_PENDING, "{scenario}: status {index} still pending");
            }
            let (release, worker) = workers.pop().expect("the first worker");
            release.send(()).expect("resume the first worker");
            let (job, result) = worker.join().expect("the first worker panicked");
            (job, result)
        });
        assert_eq!(result, Ok(()), "{scenario}: the first plain read succeeds");
        assert_eq!(live.load(Ordering::Relaxed), 0, "{scenario}: live payload released");
        assert_eq!(lanes.staged, sizes[0] as u64, "{scenario}: reservation held until finish");
        lanes.finish(&job, result);
        drop(job);
        assert_eq!(lanes.staged, 0, "{scenario}: reservation returned by finish");

        for index in 1..sizes.len() {
            let job = lanes
                .start()
                .unwrap_or_else(|| panic!("{scenario}: read {index} starts once staging is returned"));
            assert_eq!(job.staging, sizes[index] as u64, "{scenario}: read {index} staging charge");
            let (job, result) = run_with_probe(job, PayloadProbe { live: Arc::clone(&live), hold: None });
            assert_eq!(result, Ok(()), "{scenario}: read {index} succeeds");
            assert_eq!(live.load(Ordering::Relaxed), 0, "{scenario}: read {index} payload released");
            lanes.finish(&job, result);
            drop(job);
            assert_eq!(lanes.staged, 0, "{scenario}: read {index} reservation returned");
        }
        for (index, bytes) in destinations.iter().enumerate() {
            assert_eq!(status_result(array, index as u32), S_OK, "{scenario}: status {index}");
            assert!(bytes.iter().all(|&b| b == patterns[index]), "{scenario}: destination {index} pattern");
        }
        release(array);
        release::<File>(file);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn plain_file_bounce_buffer_holds_staging_while_later_reads_wait() {
        check_file_batch(&[6 << 20, 6 << 20, 6 << 20], "plain-file-bounce-buffer");
    }

    #[test]
    fn idle_worker_releases_large_scratch_and_keeps_small_buffers() {
        let scheduler = Scheduler {
            lanes: Mutex::new(test_lanes_with_staging(32 << 20)),
            work: Condvar::new(),
            finished: Condvar::new(),
            spare: Condvar::new(),
            spares: AtomicUsize::new(0),
            workers: AtomicUsize::new(1),
        };
        let large = 1 << 20;
        drop(ScratchBuf::take(ScratchSlot::Read, large).unwrap());
        drop(ScratchBuf::take(ScratchSlot::Packed, large).unwrap());
        store::with_reader_scratch(|buf| *buf = vec![0; large]);
        assert!(has_large_scratch());
        drop(scheduler.wait_for_work(scheduler.lock(), std::time::Duration::ZERO));
        assert!(!has_large_scratch());
        visit_scratch(|buf| assert_eq!(buf.capacity(), 0));

        let small = ScratchBuf::take(ScratchSlot::Read, 4096).unwrap();
        let ptr = small.as_ptr();
        drop(small);
        assert!(!has_large_scratch());
        drop(ScratchBuf::take(ScratchSlot::Packed, large).unwrap());
        assert!(has_large_scratch());
        drop(scheduler.wait_for_work(scheduler.lock(), std::time::Duration::ZERO));
        assert_eq!(ScratchBuf::take(ScratchSlot::Read, 4096).unwrap().as_ptr(), ptr);
        assert!(!has_large_scratch());

        assert_eq!(SCRATCH_IDLE, Duration::from_secs(5));
        ScratchSlot::Read.with(|buf| *buf = vec![0; 256 << 10]);
        ScratchSlot::Packed.with(|buf| *buf = vec![0; 257 << 10]);
        drop(scheduler.wait_for_work(scheduler.lock(), Duration::ZERO));
        ScratchSlot::Read.with(|buf| assert_eq!(buf.capacity(), 256 << 10));
        ScratchSlot::Packed.with(|buf| assert_eq!(buf.capacity(), 0));
        assert_eq!(idle_timer(has_large_scratch(), 0, true, SCRATCH_IDLE), None);
    }

    #[test]
    fn a_sleeping_worker_looks_at_the_pool_while_it_holds_memory() {
        let idle = Duration::from_secs(5);
        assert_eq!(idle_timer(true, 0, true, idle), Some(idle));
        assert_eq!(idle_timer(true, 1 << 20, true, idle), Some(idle), "its own buffers first");
        assert_eq!(idle_timer(false, 1 << 20, true, idle), Some(buffer_pool::IDLE_DRAIN));
        assert_eq!(idle_timer(false, 0, true, idle), None, "nothing held: no wake-ups");
        assert_eq!(idle_timer(false, 1 << 20, false, idle), None, "off: as before");
    }

    #[test]
    fn one_oversized_plain_file_read_is_admitted_from_idle_and_blocks_later_reads() {
        check_file_batch(&[9 << 20, 6 << 20], "oversized-plain-file");
    }

    #[test]
    fn a_plain_read_truncated_after_its_bounce_buffer_is_allocated_releases_payload_and_staging() {
        let scenario = "truncated-after-bounce-allocation";
        let (file, path) = patterned_file(&[6 << 20, 6 << 20], &[0x13, 0xa9]);
        let source = file.cast_const().cast::<c_void>();
        let mut destinations = vec![vec![0xcc; 6 << 20], vec![0xcc; 6 << 20]];
        let array = status_array_for_test(2);
        let mut lanes = test_lanes_with_staging(8 << 20);
        // Read 0 takes the second half; read 1 takes the first half, which
        // survives the truncation below and so can still succeed afterwards.
        let first = staging_request(source, 6 << 20, &mut destinations[0], 0);
        let second = staging_request(source, 0, &mut destinations[1], 0);
        submit_staging_read(&mut lanes, 1, array, 0, first);
        submit_staging_read(&mut lanes, 2, array, 1, second);

        let live = Arc::new(AtomicUsize::new(0));
        let (job, result) = std::thread::scope(|scope| {
            let job = lanes.start().expect("the first read starts");
            let (allocated, observed) = mpsc::channel();
            let (release, resume) = mpsc::channel();
            let probe = PayloadProbe { live: Arc::clone(&live), hold: Some((allocated, resume)) };
            let worker = scope.spawn(move || run_with_probe(job, probe));
            observed
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap_or_else(|e| panic!("{scenario}: the worker allocated its bounce buffer: {e}"));
            // Length already cached (that is what let the 6 MiB range past
            // the coming truncation pass the up-front check) and bounce
            // buffer already allocated (the payload is live).
            // SAFETY: the file created above, still held by this test.
            let state = &unsafe { &*file }.state;
            assert_eq!(state.len.get(), Some(&(12u64 << 20)), "{scenario}: length cached");
            assert_eq!(
                (lanes.lanes.values().map(|l| l.running.len()).sum::<usize>(),
                 lanes.lanes.values().map(|l| l.reads.len()).sum::<usize>(),
                 lanes.staged,
                 live.load(Ordering::Relaxed)),
                (1, 1, 6u64 << 20, 6 << 20),
                "{scenario}: running, waiting, staged, live payload"
            );
            state.file.set_len(6u64 << 20).expect("truncate the second half away");
            release.send(()).expect("resume the worker");
            worker.join().expect("the worker panicked")
        });
        assert_eq!(result, Err(END_OF_FILE), "{scenario}: the truncated read fails with END_OF_FILE");
        assert_eq!(live.load(Ordering::Relaxed), 0, "{scenario}: live payload released on the error path");
        assert_eq!(lanes.staged, 6u64 << 20, "{scenario}: reservation held until finish");
        lanes.finish(&job, result);
        drop(job);
        assert_eq!(lanes.staged, 0, "{scenario}: staged reservation released");
        assert_eq!(status_result(array, 0), END_OF_FILE, "{scenario}: status reports END_OF_FILE");
        assert!(destinations[0].iter().all(|&b| b == 0xcc), "{scenario}: destination unchanged");

        let job = lanes.start().expect("the surviving read starts after the release");
        let (job, result) = run_with_probe(job, PayloadProbe { live: Arc::clone(&live), hold: None });
        assert_eq!(result, Ok(()), "{scenario}: the surviving read succeeds");
        lanes.finish(&job, result);
        drop(job);
        assert_eq!(lanes.staged, 0, "{scenario}: no staging held at the end");
        assert_eq!(status_result(array, 1), S_OK, "{scenario}: surviving status");
        assert!(destinations[1].iter().all(|&b| b == 0x13), "{scenario}: surviving destination pattern");
        release(array);
        release::<File>(file);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_memory_source_read_is_not_charged_against_file_staging() {
        let scenario = "memory-source-uncharged";
        let (file, path) = patterned_file(&[6 << 20, 6 << 20], &[0x13, 0xa9]);
        let source = file.cast_const().cast::<c_void>();
        let mut destinations = vec![vec![0xcc; 6 << 20], vec![0xcc; 6 << 20]];
        let memory_source = vec![0x5au8; 6 << 20];
        let mut memory_destination = vec![0u8; 6 << 20];
        let array = status_array_for_test(3);
        let mut lanes = test_lanes_with_staging(8 << 20);
        let first = staging_request(source, 0, &mut destinations[0], 0);
        let second = staging_request(source, 6 << 20, &mut destinations[1], 0);
        let memory = staging_request(memory_source.as_ptr().cast(), 0, &mut memory_destination, MEMORY_SOURCE);
        submit_staging_read(&mut lanes, 1, array, 0, first);
        submit_staging_read(&mut lanes, 2, array, 1, second);
        submit_staging_read(&mut lanes, 3, array, 2, memory);

        let live = Arc::new(AtomicUsize::new(0));
        let (job, result) = std::thread::scope(|scope| {
            let job = lanes.start().expect("the first file read starts");
            let (allocated, observed) = mpsc::channel();
            let (release, resume) = mpsc::channel();
            let probe = PayloadProbe { live: Arc::clone(&live), hold: Some((allocated, resume)) };
            let worker = scope.spawn(move || run_with_probe(job, probe));
            observed
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap_or_else(|e| panic!("{scenario}: the worker allocated its bounce buffer: {e}"));
            assert_eq!(lanes.staged, 6u64 << 20, "{scenario}: file read holds staging");

            // The waiting second file read (6 MiB into a 2 MiB remainder)
            // cannot start, but the memory read is charged nothing for file
            // staging, so it starts ahead of it.
            let memory_job = lanes.start().expect("the memory read starts while the file read waits");
            assert_eq!(memory_job.lane, 3, "{scenario}: the memory lane bypasses the waiting file lane");
            assert_eq!(memory_job.staging, 0, "{scenario}: memory source charged no staging");
            assert_eq!(lanes.staged, 6u64 << 20, "{scenario}: starting it charges nothing");
            let memory_result = execute(&memory_job.request, memory_job.into.as_ref(), memory_job.request.coalesced.as_ref()).map(drop);
            assert_eq!(memory_result, Ok(()), "{scenario}: the memory copy succeeds");
            lanes.finish(&memory_job, memory_result);
            drop(memory_job);
            assert_eq!(lanes.staged, 6u64 << 20, "{scenario}: the file reservation is untouched");
            assert_eq!(status_result(array, 2), S_OK, "{scenario}: memory status");
            assert_eq!(status_result(array, 0), E_PENDING, "{scenario}: first file status pending");
            assert_eq!(status_result(array, 1), E_PENDING, "{scenario}: second file status pending");
            assert!(memory_destination.iter().all(|&b| b == 0x5a), "{scenario}: memory destination copied");

            release.send(()).expect("resume the file worker");
            worker.join().expect("the file worker panicked")
        });
        assert_eq!(result, Ok(()), "{scenario}: the first file read succeeds");
        assert_eq!(live.load(Ordering::Relaxed), 0, "{scenario}: file payload released");
        lanes.finish(&job, result);
        drop(job);
        assert_eq!(lanes.staged, 0, "{scenario}: staging returned");
        assert_eq!(status_result(array, 0), S_OK, "{scenario}: first file status");
        assert!(destinations[0].iter().all(|&b| b == 0x13), "{scenario}: first file destination");

        let job = lanes.start().expect("the second file read starts afterwards");
        let (job, result) = run_with_probe(job, PayloadProbe { live: Arc::clone(&live), hold: None });
        assert_eq!(result, Ok(()), "{scenario}: the second file read succeeds");
        lanes.finish(&job, result);
        drop(job);
        assert_eq!(lanes.staged, 0, "{scenario}: no staging held at the end");
        assert_eq!(status_result(array, 1), S_OK, "{scenario}: second file status");
        assert!(destinations[1].iter().all(|&b| b == 0xa9), "{scenario}: second file destination");
        release(array);
        release::<File>(file);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn staging_warm_switch_parses_values() {
        assert_eq!(parse_staging_warm(None), Ok(false));
        assert_eq!(parse_staging_warm(Some("")), Ok(false));
        assert_eq!(parse_staging_warm(Some("   ")), Ok(false));
        for off in ["0", "off", "OFF", "false", "False", "no", "NO", " 0 "] {
            assert_eq!(parse_staging_warm(Some(off)), Ok(false), "{off}");
        }
        for on in ["1", "on", "ON", "true", "True", "yes", "YES", " 1 "] {
            assert_eq!(parse_staging_warm(Some(on)), Ok(true), "{on}");
        }
        for bad in ["2", "auto", "maybe", "64"] {
            assert_eq!(parse_staging_warm(Some(bad)), Err(bad), "{bad}");
        }
    }

    #[test]
    fn staging_warm_cap_scales_by_installed_ram() {
        const GIB: u64 = 1 << 30;
        const MIB: usize = 1 << 20;

        // Under 16 GiB installed (including unknown 0): nothing extra.
        assert_eq!(warm_cap_bytes_for_ram(0), 0);
        assert_eq!(warm_cap_bytes_for_ram(8 * GIB), 0);
        assert_eq!(warm_cap_bytes_for_ram(12 * GIB), 0);
        assert_eq!(warm_cap_bytes_for_ram(16 * GIB - 1), 0);

        // From 16 GiB up to <24 GiB: 64 MiB hard cap.
        assert_eq!(warm_cap_bytes_for_ram(16 * GIB), 64 * MIB);
        assert_eq!(warm_cap_bytes_for_ram(20 * GIB), 64 * MIB);
        assert_eq!(warm_cap_bytes_for_ram(24 * GIB - 1), 64 * MIB);

        // From 24 GiB upward: 128 MiB hard cap.
        assert_eq!(warm_cap_bytes_for_ram(24 * GIB), 128 * MIB);
        assert_eq!(warm_cap_bytes_for_ram(32 * GIB), 128 * MIB);
        assert_eq!(warm_cap_bytes_for_ram(64 * GIB), 128 * MIB);

        // Verify per-class warm schedules match each tier's hard cap exactly.
        let sum_64: usize = buffer_pool::WARM_SIZES
            .iter()
            .zip(buffer_pool::WARM_QUOTA_64)
            .map(|(&sz, n)| sz * n)
            .sum();
        assert_eq!(sum_64, 64 * MIB);
        let sum_128: usize = buffer_pool::WARM_SIZES
            .iter()
            .zip(buffer_pool::WARM_QUOTA_128)
            .map(|(&sz, n)| sz * n)
            .sum();
        assert_eq!(sum_128, 128 * MIB);
        assert_eq!(buffer_pool::warm_quotas_for_cap(0), [0; 6]);
        assert_eq!(buffer_pool::warm_quotas_for_cap(64 * MIB), buffer_pool::WARM_QUOTA_64);
        assert_eq!(buffer_pool::warm_quotas_for_cap(128 * MIB), buffer_pool::WARM_QUOTA_128);
    }

    #[test]
    fn staging_warm_keeps_and_reuses_touched_buffers_across_idle() {
        const MIB: usize = 1 << 20;
        let calm = buffer_pool::PressureSample {
            avail_phys: 8 << 30,
            avail_commit: 8 << 30,
            pager_pressure_level: 0,
        };
        let t0 = Instant::now();
        let t_idle = t0 + buffer_pool::IDLE_DRAIN + Duration::from_secs(5);

        // 1. Default OFF: idle drain drops every buffer.
        let off_cfg = buffer_pool::WarmConfig {
            enabled: false,
            warm_cap: 0,
            active_budget: 64 * MIB,
            max_single: buffer_pool::SPARE_MAX,
        };
        let off_counters = buffer_pool::WarmCounters::new();
        let mut off_pool = buffer_pool::Pool::new();
        let _ = off_pool.return_raw(
            buffer_pool::Spare {
                buf: vec![0u8; MIB],
                touched: false,
            },
            t0,
            off_cfg,
            calm,
            &off_counters,
        );
        assert_eq!(off_pool.spares.len(), 1);
        off_pool.drain_idle_at(t_idle, off_cfg, calm, &off_counters);
        assert!(off_pool.spares.is_empty(), "default OFF must drain all idle spares");
        assert_eq!(off_pool.bytes, 0);

        // 2. Warm ON (64 MiB tier): buffers stay committed, faulted, and reusable across idle.
        let warm_cfg = buffer_pool::WarmConfig {
            enabled: true,
            warm_cap: 64 * MIB,
            active_budget: 64 * MIB,
            max_single: buffer_pool::SPARE_MAX,
        };
        let counters = buffer_pool::WarmCounters::new();
        let mut pool = buffer_pool::Pool::new();

        // Populate a representative set of buffers and record their backing pointers.
        let requests = [64 << 10, 512 << 10, 1536 << 10, 3 * MIB];
        let mut ptrs = Vec::new();
        for &needed in &requests {
            assert!(pool.take_raw(needed, t0, warm_cfg, calm, &counters).is_none());
            let alloc = buffer_pool::round_cap_for(needed, true);
            let mut buf = Vec::with_capacity(alloc);
            let mut touched = false;
            buffer_pool::prepare_warm_buf(&mut buf, &mut touched);
            assert!(touched);
            assert_eq!(buf.len(), buf.capacity());
            ptrs.push(buf.as_ptr() as usize);
            let _ = pool.return_raw(
                buffer_pool::Spare { buf, touched },
                t0,
                warm_cfg,
                calm,
                &counters,
            );
        }
        let held_before_idle = pool.spares.len();
        let bytes_before_idle = pool.bytes;
        assert_eq!(held_before_idle, requests.len());
        assert!(bytes_before_idle <= warm_cfg.warm_cap);

        // Simulate a 35-second idle period; warm buffers survive and stay touched.
        pool.drain_idle_at(t_idle, warm_cfg, calm, &counters);
        assert_eq!(pool.spares.len(), held_before_idle);
        assert_eq!(pool.bytes, bytes_before_idle);
        assert!(pool.spares.iter().all(|s| s.touched && s.buf.len() == s.buf.capacity()));

        // Next batch after idle hits every buffer and reuses the exact same allocations.
        let t_next = t_idle + Duration::from_secs(1);
        for (&needed, &expected_ptr) in requests.iter().zip(&ptrs) {
            let spare = pool
                .take_raw(needed, t_next, warm_cfg, calm, &counters)
                .expect("post-idle request must hit warm buffer");
            assert!(spare.touched);
            assert!(spare.buf.len() >= needed);
            assert_eq!(
                spare.buf.as_ptr() as usize,
                expected_ptr,
                "post-idle take must reuse the existing warm allocation"
            );
        }
        assert_eq!(counters.hits.load(Ordering::Relaxed), requests.len() as u64);
        assert_eq!(counters.pressure_releases.load(Ordering::Relaxed), 0);

        // 3. Hard byte cap enforcement when warm_cap is tighter than active_budget.
        let tight_cfg = buffer_pool::WarmConfig {
            enabled: true,
            warm_cap: 4 * MIB,
            active_budget: 16 * MIB,
            max_single: buffer_pool::SPARE_MAX,
        };
        let mut capped_pool = buffer_pool::Pool::new();
        for _ in 0..8 {
            let mut buf = Vec::with_capacity(MIB);
            let mut touched = false;
            buffer_pool::prepare_warm_buf(&mut buf, &mut touched);
            let _ = capped_pool.return_raw(
                buffer_pool::Spare { buf, touched },
                t0,
                tight_cfg,
                calm,
                &counters,
            );
        }
        assert_eq!(capped_pool.bytes, 8 * MIB);
        capped_pool.drain_idle_at(t_idle, tight_cfg, calm, &counters);
        assert!(capped_pool.bytes <= tight_cfg.warm_cap);
        assert_eq!(capped_pool.spares.len(), 4);
    }

    /// What leaves the pool for good is freed by whoever let it go, and only
    /// after the pool's lock.
    #[test]
    fn staging_buffers_are_freed_with_the_pools_lock_free() {
        let counters = buffer_pool::WarmCounters::new();
        let mut pool = buffer_pool::Pool::new();
        for _ in 0..3 {
            pool.spares.push(buffer_pool::Spare { buf: vec![1u8; 1 << 20], touched: true });
        }
        pool.bytes = 3 << 20;
        assert_eq!(pool.release_for_pressure(&counters), 3);
        assert_eq!((pool.bytes, pool.spares.len(), pool.gone.len()), (0, 0, 3), "gone, and not freed under the lock");
        let cfg = buffer_pool::WarmConfig {
            enabled: false,
            warm_cap: 0,
            active_budget: 1 << 20,
            max_single: 1 << 20,
        };
        let calm = buffer_pool::PressureSample {
            avail_phys: 8 << 30,
            avail_commit: 8 << 30,
            pager_pressure_level: 0,
        };
        // One fits, the second has no room, the third is larger than any kept.
        let gone_capacity = pool.gone.capacity();
        for size in [1 << 20, 1 << 19, 1 << 21] {
            let spare = buffer_pool::Spare { buf: vec![1u8; size], touched: true };
            let rejected = pool.return_raw(spare, Instant::now(), cfg, calm, &counters);
            assert_eq!(rejected.is_some(), size != 1 << 20);
        }
        assert_eq!((pool.spares.len(), pool.gone.len()), (1, 3));
        assert_eq!(pool.gone.capacity(), gone_capacity);
        // No discard storage after a budget cut: swap the list out whole.
        pool.gone = Vec::new();
        let old = pool.spares.as_ptr();
        let cut = buffer_pool::WarmConfig { active_budget: 1 << 19, ..cfg };
        assert!(pool.take_raw(1, Instant::now(), cut, calm, &counters).is_none());
        assert_eq!(pool.gone.as_ptr(), old);
        assert_eq!(pool.bytes, 0);

        // The shipped way in: the lock is to be had while they are freed.
        let seen = std::rc::Rc::new(std::cell::Cell::new(None));
        for _ in 0..1000 {
            let told = seen.clone();
            buffer_pool::AT_FREE.with(|at| at.set(Some(Box::new(move |free| told.set(Some(free))))));
            buffer_pool::with_pool(|pool| {
                pool.gone.push(buffer_pool::Spare { buf: vec![1u8; 1 << 16], touched: true });
            });
            // (Another test can have the real pool at this moment.)
            if seen.get() == Some(true) {
                break;
            }
            std::thread::yield_now();
        }
        assert_eq!(seen.get(), Some(true));
        assert!(buffer_pool::with_pool(|pool| pool.gone.is_empty()));
    }

    #[test]
    fn staging_warm_releases_immediately_under_memory_pressure() {
        const MIB: usize = 1 << 20;
        let warm_cfg = buffer_pool::WarmConfig {
            enabled: true,
            warm_cap: 64 * MIB,
            active_budget: 64 * MIB,
            max_single: buffer_pool::SPARE_MAX,
        };
        let calm = buffer_pool::PressureSample {
            avail_phys: 8 << 30,
            avail_commit: 8 << 30,
            pager_pressure_level: 0,
        };
        let pressure_cases = [
            (
                "low physical RAM (<2 GiB)",
                buffer_pool::PressureSample {
                    avail_phys: (2 << 30) - 1,
                    avail_commit: 8 << 30,
                    pager_pressure_level: 0,
                },
            ),
            (
                "low OS commit (<2 GiB)",
                buffer_pool::PressureSample {
                    avail_phys: 8 << 30,
                    avail_commit: (2 << 30) - 1,
                    pager_pressure_level: 0,
                },
            ),
            (
                "pager streaming pressure (>0)",
                buffer_pool::PressureSample {
                    avail_phys: 8 << 30,
                    avail_commit: 8 << 30,
                    pager_pressure_level: 1,
                },
            ),
        ];

        assert!(!buffer_pool::is_memory_pressure(calm));
        let t0 = Instant::now();
        for (label, pressed) in pressure_cases {
            assert!(buffer_pool::is_memory_pressure(pressed), "{label}");
            let counters = buffer_pool::WarmCounters::new();
            let mut pool = buffer_pool::Pool::new();
            for _ in 0..3 {
                let mut buf = Vec::with_capacity(MIB);
                let mut touched = false;
                buffer_pool::prepare_warm_buf(&mut buf, &mut touched);
                let _ = pool.return_raw(
                    buffer_pool::Spare { buf, touched },
                    t0,
                    warm_cfg,
                    calm,
                    &counters,
                );
            }
            assert_eq!(pool.spares.len(), 3, "{label}: populated before pressure");

            // Pressure releases immediately even before the 30 s idle timeout.
            pool.drain_idle_at(t0 + Duration::from_secs(1), warm_cfg, pressed, &counters);
            assert!(pool.spares.is_empty(), "{label}: warm set released");
            assert_eq!(pool.bytes, 0, "{label}: bytes zeroed");
            assert_eq!(counters.pressure_releases.load(Ordering::Relaxed), 1, "{label}: counted once");
            assert_eq!(
                counters.pressure_released_bufs.load(Ordering::Relaxed),
                3,
                "{label}: released buffer count"
            );

            // Repeated pressure checks while empty do not double-count.
            pool.drain_idle_at(t0 + Duration::from_secs(2), warm_cfg, pressed, &counters);
            assert_eq!(counters.pressure_releases.load(Ordering::Relaxed), 1, "{label}: no double-count");

            // Returning a buffer while still under pressure does not re-populate the warm pool.
            let mut extra = Vec::with_capacity(MIB);
            let mut touched = false;
            buffer_pool::prepare_warm_buf(&mut extra, &mut touched);
            let _ = pool.return_raw(
                buffer_pool::Spare { buf: extra, touched },
                t0 + Duration::from_secs(3),
                warm_cfg,
                pressed,
                &counters,
            );
            assert!(pool.spares.is_empty(), "{label}: stays empty while pressed");
            assert_eq!(pool.bytes, 0);

            // Once pressure clears, returning buffers warms the pool again.
            let mut recovered = Vec::with_capacity(MIB);
            let mut recovered_touched = false;
            buffer_pool::prepare_warm_buf(&mut recovered, &mut recovered_touched);
            let _ = pool.return_raw(
                buffer_pool::Spare {
                    buf: recovered,
                    touched: recovered_touched,
                },
                t0 + Duration::from_secs(4),
                warm_cfg,
                calm,
                &counters,
            );
            assert_eq!(pool.spares.len(), 1, "{label}: warms again after recovery");
        }
    }

    #[test]
    fn staging_warm_read_output_is_byte_identical_on_and_off() {
        struct WarmTestGuard {
            prev_on: Option<bool>,
            prev_cap: Option<usize>,
        }
        impl WarmTestGuard {
            fn set(on: bool, cap: usize) -> Self {
                let prev_on = TEST_WARM_OVERRIDE.with(|c| c.replace(Some(on)));
                let prev_cap = TEST_WARM_CAP_OVERRIDE.with(|c| c.replace(Some(cap)));
                Self { prev_on, prev_cap }
            }
        }
        impl Drop for WarmTestGuard {
            fn drop(&mut self) {
                TEST_WARM_OVERRIDE.with(|c| c.set(self.prev_on));
                TEST_WARM_CAP_OVERRIDE.with(|c| c.set(self.prev_cap));
            }
        }

        // Build a file holding a plain payload followed by a zlib-compressed payload.
        let plain_len: usize = 300 * 1024;
        let plain_raw: Vec<u8> = (0..plain_len)
            .map(|i| ((i.wrapping_mul(37) ^ (i >> 3) ^ 0x5a) & 0xff) as u8)
            .collect();
        let zlib_unpacked_len: usize = 512 * 1024;
        let zlib_raw: Vec<u8> = (0..zlib_unpacked_len)
            .map(|i| ((i.wrapping_mul(17) + (i >> 7)) & 0xff) as u8)
            .collect();
        let mut zlib_packed_buf = vec![0u8; zlib_rs::compress_bound(zlib_raw.len())];
        let (zlib_packed, rc) = zlib_rs::compress_slice(
            &mut zlib_packed_buf,
            &zlib_raw,
            zlib_rs::DeflateConfig::new(6),
        );
        assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        let zlib_offset = plain_raw.len() as u64;
        let zlib_packed_len = zlib_packed.len();

        let mut file_bytes = Vec::with_capacity(plain_raw.len() + zlib_packed_len);
        file_bytes.extend_from_slice(&plain_raw);
        file_bytes.extend_from_slice(zlib_packed);

        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "xiaohu-dstorage-warm-parity-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, &file_bytes).unwrap();
        let handle = std::fs::File::open(&path).unwrap();
        let state = File::new(handle, Some(true), None);
        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state)
            .cast::<Instance<File>>();
        let source = file.cast_const().cast::<c_void>();

        let run_pair = |on: bool| -> (Vec<u8>, Vec<u8>) {
            let _guard = WarmTestGuard::set(on, if on { 64 << 20 } else { 0 });
            let mut plain_out = vec![0xCCu8; plain_len];
            let plain_req = Request {
                options: 0,
                destination: plain_out.as_mut_ptr().cast(),
                _page_offset: 0,
                destination_size: plain_len as u32,
                source,
                offset: 0,
                source_size: plain_len as u32,
                intermediate_size: 0,
                tag: 0,
                name: std::ptr::null(),
            };
            assert!(execute(&plain_req, Some(&Destination::Title), None).is_ok());

            let mut zlib_out = vec![0xDDu8; zlib_unpacked_len];
            let zlib_req = Request {
                options: ZLIB,
                destination: zlib_out.as_mut_ptr().cast(),
                _page_offset: 0,
                destination_size: zlib_unpacked_len as u32,
                source,
                offset: zlib_offset,
                source_size: zlib_packed_len as u32,
                intermediate_size: 0,
                tag: 0,
                name: std::ptr::null(),
            };
            assert!(execute(&zlib_req, Some(&Destination::Title), None).is_ok());
            (plain_out, zlib_out)
        };

        let (plain_off, zlib_off) = run_pair(false);
        let (plain_on_cold, zlib_on_cold) = run_pair(true);
        let (plain_on_warm, zlib_on_warm) = run_pair(true);

        assert_eq!(plain_off, plain_raw);
        assert_eq!(plain_on_cold, plain_off, "plain read cold ON must be byte-identical to OFF");
        assert_eq!(plain_on_warm, plain_off, "plain read warm-reused ON must be byte-identical to OFF");
        assert_eq!(zlib_off, zlib_raw);
        assert_eq!(zlib_on_cold, zlib_off, "zlib read cold ON must be byte-identical to OFF");
        assert_eq!(zlib_on_warm, zlib_off, "zlib read warm-reused ON must be byte-identical to OFF");

        release::<File>(file);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn tls_scratch_reuses_bounded_allocation_and_hides_stale_tail() {
        ScratchSlot::clear_current_thread();

        let mut first = ScratchBuf::take(ScratchSlot::Read, 4096).unwrap();
        let first_ptr = first.as_ptr();
        first.as_mut_slice().fill(0x5A);
        drop(first);

        let mut second = ScratchBuf::take(ScratchSlot::Read, 1024).unwrap();
        assert_eq!(second.as_ptr(), first_ptr, "steady read should reuse TLS buffer");
        assert_eq!(second.len(), 1024);
        second.truncate(128);
        assert_eq!(second.len(), 128);
        drop(second);

        // Concurrent distinct slots must never collide on RefCell borrow.
        let mut read_slot = ScratchBuf::take(ScratchSlot::Read, 256).unwrap();
        let mut packed_slot = ScratchBuf::take(ScratchSlot::Packed, 512).unwrap();
        read_slot.as_mut_slice().fill(1);
        packed_slot.as_mut_slice().fill(2);
        assert_eq!(read_slot.len(), 256);
        assert_eq!(packed_slot.len(), 512);
        drop(read_slot);
        drop(packed_slot);

        // Oversized outliers above SCRATCH_RETAIN_CAP must drop instead of pinning TLS memory.
        let outlier = ScratchBuf::take(ScratchSlot::Read, SCRATCH_RETAIN_CAP + 4096).unwrap();
        assert!(outlier.buf.capacity() > SCRATCH_RETAIN_CAP);
        drop(outlier);

        let reused = ScratchBuf::take(ScratchSlot::Read, 256).unwrap();
        assert_eq!(
            reused.as_ptr(),
            first_ptr,
            "retained bounded buffer must remain after outlier drop"
        );
        assert!(reused.buf.capacity() <= SCRATCH_RETAIN_CAP);
        drop(reused);

        // Reservation failure preserves the warm read buffer via Drop.
        let slot = ScratchSlot::Read;
        slot.with(|cached| *cached = Vec::new());
        let scratch = ScratchBuf::take(slot, 16).unwrap();
        let pointer = scratch.as_ptr();
        drop(scratch);
        let failed = ScratchBuf::take_with(slot, 32, |buf, extra| {
            assert_eq!(buf.len(), 16);
            assert_eq!(extra, 16);
            Vec::<u8>::new().try_reserve_exact(usize::MAX)
        });
        assert!(failed.is_err());
        let reused = ScratchBuf::take(slot, 16).unwrap();
        assert_eq!(reused.as_ptr(), pointer);
        assert_eq!(&*reused, &[0; 16]);
        drop(reused);

        // Idle cleanup releases both TLS slots on this thread.
        ScratchSlot::clear_current_thread();
        assert_eq!(ScratchSlot::Read.with(|b| b.capacity()), 0);
        assert_eq!(ScratchSlot::Packed.with(|b| b.capacity()), 0);
    }

    /// On an 8 GB card the streaming pressure stands through loads and dense
    /// streets: each read gave its reader's buffer away and asked for a new one.
    #[test]
    fn a_card_short_of_memory_leaves_the_readers_their_scratch() {
        const GIB: u64 = 1 << 30;
        let slot = ScratchSlot::Read;
        let kept_after = |avail_phys, avail_commit, pager_pressure_level| {
            ScratchSlot::clear_current_thread();
            let sample = buffer_pool::PressureSample { avail_phys, avail_commit, pager_pressure_level };
            buffer_pool::TEST_PRESSURE.with(|c| c.set(Some(sample)));
            drop(ScratchBuf::take(slot, 4096).unwrap());
            buffer_pool::TEST_PRESSURE.with(|c| c.set(None));
            slot.with(|cached| cached.capacity())
        };
        for level in 0..=4 {
            assert!(kept_after(8 * GIB, 8 * GIB, level) >= 4096, "level {level}");
        }
        assert_eq!(kept_after(GIB, 8 * GIB, 0), 0, "RAM short");
        assert_eq!(kept_after(8 * GIB, GIB, 0), 0, "commit short");
        ScratchSlot::clear_current_thread();
    }

    #[test]
    fn tls_scratch_switch_defaults_on_and_yields_to_staging_warm() {
        use std::ffi::OsStr;

        assert!(tls_scratch_enabled_from(None, None));
        assert!(tls_scratch_enabled_from(Some(OsStr::new("")), None));
        assert!(!tls_scratch_enabled_from(Some(OsStr::new("0")), Some(OsStr::new("1"))));
        assert!(tls_scratch_enabled_from(Some(OsStr::new("1")), Some(OsStr::new("0"))));
        assert!(tls_scratch_enabled_from(None, Some(OsStr::new("on"))));
        assert!(!tls_scratch_enabled_from(Some(OsStr::new("off")), None));

        let prev_tls = TEST_TLS_SCRATCH_OVERRIDE.with(|c| c.replace(Some(true)));
        let prev_warm = TEST_WARM_OVERRIDE.with(|c| c.replace(Some(true)));
        assert!(!tls_scratch_active(), "XIAOHU_DSTORAGE_STAGING_WARM=1 must take precedence");
        TEST_WARM_OVERRIDE.with(|c| c.set(Some(false)));
        assert!(tls_scratch_active(), "TLS scratch active when on and staging warm off");
        TEST_TLS_SCRATCH_OVERRIDE.with(|c| c.set(Some(false)));
        assert!(!tls_scratch_active(), "TLS scratch inactive when off");
        TEST_WARM_OVERRIDE.with(|c| c.set(prev_warm));
        TEST_TLS_SCRATCH_OVERRIDE.with(|c| c.set(prev_tls));
    }

    #[test]
    fn tls_scratch_read_and_zlib_unpack_match_pooled_output() {
        let plain_raw: Vec<u8> = (0usize..(128 * 1024))
            .map(|i| ((i.wrapping_mul(29) ^ (i >> 4)) & 0xFF) as u8)
            .collect();
        let zlib_unpacked_len: usize = 256 * 1024;
        let zlib_raw: Vec<u8> = (0..zlib_unpacked_len)
            .map(|i| (((i / 5).wrapping_mul(11) ^ (i >> 6)) & 0xFF) as u8)
            .collect();
        let mut zlib_packed_buf = vec![0u8; zlib_rs::compress_bound(zlib_raw.len())];
        let (zlib_packed, rc) = zlib_rs::compress_slice(
            &mut zlib_packed_buf,
            &zlib_raw,
            zlib_rs::DeflateConfig::new(6),
        );
        assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        let zlib_offset = plain_raw.len() as u64;
        let zlib_packed_len = zlib_packed.len();

        let mut file_bytes = Vec::with_capacity(plain_raw.len() + zlib_packed_len);
        file_bytes.extend_from_slice(&plain_raw);
        file_bytes.extend_from_slice(zlib_packed);

        let path = std::env::temp_dir().join(format!(
            "xiaohu-dstorage-tls-scratch-{}-{}.bin",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::write(&path, &file_bytes).unwrap();
        let handle = std::fs::File::open(&path).unwrap();
        let state = File::new(handle, Some(true), None);
        let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), state)
            .cast::<Instance<File>>();
        let source = file.cast_const().cast::<c_void>();

        let prev_tls = TEST_TLS_SCRATCH_OVERRIDE.with(|c| c.replace(Some(true)));
        let prev_warm = TEST_WARM_OVERRIDE.with(|c| c.replace(Some(false)));
        ScratchSlot::clear_current_thread();

        let mut plain_out = vec![0xAAu8; plain_raw.len()];
        let plain_req = Request {
            options: 0,
            destination: plain_out.as_mut_ptr().cast(),
            _page_offset: 0,
            destination_size: plain_raw.len() as u32,
            source,
            offset: 0,
            source_size: plain_raw.len() as u32,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        assert!(execute(&plain_req, Some(&Destination::Title), None).is_ok());

        let mut zlib_out = vec![0xBBu8; zlib_unpacked_len];
        let zlib_req = Request {
            options: ZLIB,
            destination: zlib_out.as_mut_ptr().cast(),
            _page_offset: 0,
            destination_size: zlib_unpacked_len as u32,
            source,
            offset: zlib_offset,
            source_size: zlib_packed_len as u32,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        assert!(execute(&zlib_req, Some(&Destination::Title), None).is_ok());

        ScratchSlot::clear_current_thread();
        TEST_WARM_OVERRIDE.with(|c| c.set(prev_warm));
        TEST_TLS_SCRATCH_OVERRIDE.with(|c| c.set(prev_tls));

        assert_eq!(plain_out, plain_raw);
        assert_eq!(zlib_out, zlib_raw);
        release::<File>(file);
        std::fs::remove_file(&path).unwrap();
    }
}

#[cfg(test)]
mod failure_tests {
    use std::sync::{Arc, Mutex};

    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Metadata, Subscriber};

    use super::*;

    /// Every WARN (and above) event, with its fields formatted.
    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<(tracing::Level, Vec<(String, String)>)>>>);

    impl Subscriber for Lines {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::WARN
        }
        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn event(&self, event: &Event<'_>) {
            struct Fields(Vec<(String, String)>);
            impl Visit for Fields {
                fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                    self.0.push((field.name().to_owned(), format!("{value:?}")));
                }
            }
            let mut fields = Fields(Vec::new());
            event.record(&mut fields);
            self.0
                .lock()
                .unwrap()
                .push((*event.metadata().level(), fields.0));
        }
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    }

    impl Lines {
        fn events(&self) -> Vec<(tracing::Level, Vec<(String, String)>)> {
            self.0.lock().unwrap().clone()
        }

        fn field(&self, event: usize, name: &str) -> Option<String> {
            self.events()[event]
                .1
                .iter()
                .find(|(field, _)| field == name)
                .map(|(_, value)| value.clone())
        }
    }

    /// Runs `f` with `lines` as this thread's subscriber.
    ///
    /// For every log line tracing keeps whether anybody listens, one answer for all
    /// threads. While there is one subscriber alone it asks the thread that comes to the
    /// line first for its own: a test without one on another thread, and the line was
    /// left out here too. With two more that are there for good all are asked each time.
    fn listening<R>(lines: &Lines, f: impl FnOnce() -> R) -> R {
        static THERE: std::sync::OnceLock<[tracing::Dispatch; 2]> = std::sync::OnceLock::new();
        THERE.get_or_init(|| std::array::from_fn(|_| tracing::Dispatch::new(Lines::default())));
        tracing::subscriber::with_default(lines.clone(), f)
    }

    /// Runs one request with `lines` as the subscriber.
    fn run(lines: &Lines, request: &Request) -> Result<Served, HRESULT> {
        listening(lines, || execute(request, Some(&Destination::Title), None))
    }

    /// A dstorage file over a temp file of `bytes`, known as `path`.
    fn file_at(bytes: &[u8], path: &str) -> (*mut c_void, std::path::PathBuf) {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let at = std::env::temp_dir().join(format!(
            "xiaohu-dstorage-diag-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            bytes.len()
        ));
        std::fs::write(&at, bytes).unwrap();
        let file = std::fs::File::open(&at).unwrap();
        let id = store::FileId::of(path, &file);
        let state = File::new(file, Some(false), id);
        (
            Instance::create(Object::new("dstorage file", &FILE_VTABLE), state),
            at,
        )
    }

    fn read_request(
        source: *const c_void,
        options: u64,
        offset: u64,
        source_size: u32,
        destination: *mut c_void,
        destination_size: u32,
    ) -> Request {
        Request {
            options,
            destination,
            _page_offset: 0,
            destination_size,
            source,
            offset,
            source_size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }

    /// A zlib stream of `b"hello world "` x20, from CPython's zlib (zlib-ng),
    /// not from zlib-rs.
    const HELLO: &[u8] = &[
        0x78, 0xda, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0x28, 0xcf, 0x2f, 0xca, 0x49, 0x51, 0xc8,
        0x18, 0x01, 0x6c, 0x00, 0x55, 0x76, 0x59, 0xb1,
    ];
    /// A valid empty stream.
    const EMPTY: &[u8] = &[0x78, 0xda, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01];

    #[test]
    fn reference_streams_still_decode() {
        let hello = b"hello world ".repeat(20);
        let mut out = vec![0u8; hello.len()];
        assert_eq!(inflate_into(HELLO, &mut out), Ok(hello.len()));
        assert_eq!(out, hello);
        let mut none = [];
        assert_eq!(inflate_into(EMPTY, &mut none), Ok(0));
        // A destination one byte short is refused, as before.
        let mut short = vec![0u8; hello.len() - 1];
        assert_eq!(inflate_into(HELLO, &mut short), Err(INVALID_DATA));
    }

    #[test]
    fn a_failed_retry_keeps_the_first_zlib_error() {
        assert_eq!(
            keep_first_inflate_error(E_OUTOFMEMORY, Err(INVALID_DATA)),
            Err(E_OUTOFMEMORY)
        );
        assert_eq!(keep_first_inflate_error(E_OUTOFMEMORY, Ok(12)), Ok(12));
    }

    /// A source spoiled on its way in is read from the file again and inflates
    /// even in the default configuration (`XIAOHU_STREAM_FAST` off).
    /// The stream crosses a sector's end, and ends the file.
    #[test]
    fn a_spoiled_read_is_read_again_from_the_file() {
        const OFFSET: usize = 4096 * 3 - 7;
        let _off = queue_tests::with_stream_fast(false);
        let mut content = vec![0xEE; OFFSET];
        content.extend_from_slice(HELLO);
        let (file, at) = file_at(&content, "world.rpf");
        // SAFETY: valid test `File`.
        let state = &unsafe { &*file.cast::<Instance<File>>() }.state;
        let hello = b"hello world ".repeat(20);
        let mut out = vec![0u8; hello.len()];
        let r = read_request(
            file.cast_const(),
            ZLIB,
            OFFSET as u64,
            HELLO.len() as u32,
            out.as_mut_ptr().cast(),
            hello.len() as u32,
        );
        assert_eq!(
            read_file_no_buffering(state, OFFSET as u64, HELLO.len())
                .ok()
                .as_deref(),
            Some(HELLO)
        );
        assert_eq!(
            read_file_no_buffering(state, OFFSET as u64, HELLO.len() + 1),
            Err(END_OF_FILE),
            "past the file's end"
        );
        let mut spoiled = HELLO.to_vec();
        spoiled[9] ^= 0x10;
        let mut into = vec![0u8; hello.len()];
        let lines = Lines::default();
        let result = listening(&lines, || {
            inflate_source(&r, file_id(&r), &spoiled, &mut into)
        });
        assert_eq!(result, Ok(hello.len()));
        assert_eq!(into, hello);
        assert_eq!(lines.events().len(), 1);
        assert_eq!(lines.field(0, "bytes_changed").as_deref(), Some("true"));
        // The same for the stage before BCPack, into memory not written yet.
        let mut packed: Vec<u8> = Vec::with_capacity(hello.len());
        let n = inflate_source_uninit(
            &r,
            file_id(&r),
            &spoiled,
            &mut packed.spare_capacity_mut()[..hello.len()],
        );
        assert_eq!(n, Ok(hello.len()));
        // SAFETY: `n` bytes were written.
        unsafe { packed.set_len(hello.len()) };
        assert_eq!(packed, hello);
        // Good again but short of the buffer: the failed try may have written past its end.
        let mut longer = vec![0xAA; hello.len() + 16];
        assert_eq!(
            inflate_source(&r, file_id(&r), HELLO, &mut longer),
            Ok(hello.len()),
            "short at the first try"
        );
        assert_eq!(longer[hello.len()..], [0xAA; 16]);
        assert_eq!(
            inflate_source(&r, file_id(&r), &spoiled, &mut longer),
            Err(INVALID_DATA)
        );
        // A second read the file refuses is said with its own error, and the
        // request still fails with the stream's.
        let lines = Lines::default();
        let past = Request {
            offset: OFFSET as u64 + 1,
            ..r
        };
        let result = listening(&lines, || {
            inflate_source(&past, file_id(&past), &spoiled, &mut into)
        });
        assert_eq!(result, Err(INVALID_DATA));
        let refused = format!("{:#010x}", END_OF_FILE as u32);
        let events = lines.events();
        assert_eq!(events.len(), 3, "both reads and the request: {events:?}");
        assert_eq!(lines.field(0, "hr"), Some(refused.clone()));
        assert_eq!(lines.field(1, "hr"), Some(refused));
        assert_eq!(
            lines.field(2, "hr"),
            Some(format!("{:#010x}", INVALID_DATA as u32))
        );
        // Memory has no file to read again: it fails as before.
        let memory = Request {
            options: ZLIB | MEMORY_SOURCE,
            source: spoiled.as_ptr().cast(),
            ..r
        };
        assert_eq!(
            inflate_source(&memory, None, &spoiled, &mut into),
            Err(INVALID_DATA)
        );
        release::<File>(file.cast());
        let _ = std::fs::remove_file(at);
    }

    #[test]
    fn a_failed_inflate_names_the_file_and_its_size_without_directories() {
        let (file, at) = file_at(&[0u8; 4096], r"C:\Users\alice\games\anim.rpf");
        let mut out = [0u8; 64];
        let r = read_request(
            file.cast_const(),
            ZLIB,
            1234,
            64,
            out.as_mut_ptr().cast(),
            64,
        );
        let lines = Lines::default();
        let result = run(&lines, &r);
        assert!(matches!(result, Err(hr) if hr == INVALID_DATA));
        let events = lines.events();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].0, tracing::Level::WARN);
        assert_eq!(lines.field(0, "file").as_deref(), Some("\"anim.rpf\""));
        assert_eq!(lines.field(0, "file_size").as_deref(), Some("4096"));
        assert_eq!(lines.field(0, "offset").as_deref(), Some("1234"));
        assert_eq!(lines.field(0, "source_size").as_deref(), Some("64"));
        assert_eq!(lines.field(0, "destination_size").as_deref(), Some("64"));
        assert_eq!(lines.field(0, "options").as_deref(), Some("0x1"));
        assert_eq!(lines.field(0, "hr").as_deref(), Some("0x8007000d"));
        assert!(
            lines
                .field(0, "hint")
                .unwrap()
                .contains("verify its game files")
        );
        for (_, value) in &events[0].1 {
            assert!(!value.contains("alice"), "{value}");
            assert!(!value.contains("Users"), "{value}");
            assert!(!value.contains('\\') && !value.contains('/'), "{value}");
        }
        release::<File>(file.cast());
        std::fs::remove_file(&at).unwrap();
    }

    #[test]
    fn a_failure_names_the_requests_file_not_another_open_one() {
        let (first, at_first) = file_at(&[0u8; 4096], "g:\\data\\anim.rpf");
        let (second, at_second) = file_at(&[0u8; 2048], "g:\\data\\levels.rpf");
        let mut out = [0u8; 64];
        let r = read_request(
            second.cast_const(),
            ZLIB,
            0,
            64,
            out.as_mut_ptr().cast(),
            64,
        );
        let lines = Lines::default();
        let result = run(&lines, &r);
        assert!(matches!(result, Err(hr) if hr == INVALID_DATA));
        assert_eq!(lines.field(0, "file").as_deref(), Some("\"levels.rpf\""));
        assert_eq!(lines.field(0, "file_size").as_deref(), Some("2048"));
        release::<File>(first.cast());
        release::<File>(second.cast());
        std::fs::remove_file(&at_first).unwrap();
        std::fs::remove_file(&at_second).unwrap();
    }

    #[test]
    fn a_memory_source_failure_has_no_file_fields() {
        let source = [0u8; 64];
        let mut out = [0u8; 64];
        let r = read_request(
            source.as_ptr().cast(),
            ZLIB | MEMORY_SOURCE,
            0,
            64,
            out.as_mut_ptr().cast(),
            64,
        );
        let lines = Lines::default();
        let result = run(&lines, &r);
        assert!(matches!(result, Err(hr) if hr == INVALID_DATA));
        let events = lines.events();
        assert_eq!(events.len(), 1);
        let fields: Vec<&str> = events[0].1.iter().map(|(name, _)| name.as_str()).collect();
        assert!(!fields.contains(&"file"), "{fields:?}");
        assert!(!fields.contains(&"file_size"), "{fields:?}");
        // #4668's hint stays on a line that has no file identity.
        assert!(
            lines
                .field(0, "hint")
                .unwrap()
                .contains("verify its game files")
        );
    }

    #[test]
    fn each_failed_request_logs_exactly_once() {
        let (file, at) = file_at(&[0u8; 4096], "g:\\data\\anim.rpf");
        let lines = Lines::default();
        for _ in 0..3 {
            let mut out = [0u8; 64];
            let r = read_request(file.cast_const(), ZLIB, 0, 64, out.as_mut_ptr().cast(), 64);
            let result = run(&lines, &r);
            assert!(matches!(result, Err(hr) if hr == INVALID_DATA));
        }
        assert_eq!(lines.events().len(), 3);
        release::<File>(file.cast());
        std::fs::remove_file(&at).unwrap();
    }

    #[test]
    fn a_successful_request_logs_nothing() {
        let hello = b"hello world ".repeat(20);
        let mut out = vec![0u8; hello.len()];
        let r = read_request(
            HELLO.as_ptr().cast(),
            ZLIB | MEMORY_SOURCE,
            0,
            HELLO.len() as u32,
            out.as_mut_ptr().cast(),
            out.len() as u32,
        );
        let lines = Lines::default();
        let result = run(&lines, &r);
        assert!(result.is_ok());
        assert_eq!(out, hello);
        assert!(lines.events().is_empty());
    }

    #[test]
    fn a_failed_inflate_fails_its_status_entry_with_invalid_data() {
        let mut raw = std::ptr::null_mut();
        assert_eq!(
            create_status_array(
                std::ptr::null(),
                1,
                std::ptr::null(),
                std::ptr::null(),
                &mut raw
            ),
            S_OK
        );
        let array: Array = raw.cast();
        let source = [0u8; 64]; // not a zlib stream
        let mut dest = [0u8; 64];
        let r = read_request(
            source.as_ptr().cast(),
            ZLIB | MEMORY_SOURCE,
            0,
            64,
            dest.as_mut_ptr().cast(),
            64,
        );
        let mut lanes = Lanes {
            lanes: HashMap::new(),
            destinations: Default::default(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging: 32 << 20,
            starved: false,
            finished_waiters: 0,
            idle_workers: 0,
            blocked: None,
            clock: [0; PRIORITY_CLASSES],
            now: 0,
            lane_now: [0; PRIORITY_CLASSES],
            lpt: false,
            barrier_prio: false,
            barrier_overrides: 0,
            land_protect: false,
            spread: false,
        };
        lanes.lanes.insert(1, Lane::new(0, 8));
        add_ref_instance(array);
        // SAFETY: an array created above, held by this test and the status.
        unsafe { &*array }.state.entries[0].store(E_PENDING, Ordering::Release);
        let lane = lanes.lanes.get_mut(&1).unwrap();
        lane.unsubmitted.push(Command::Read(QueuedRequest::new(r), None));
        lane.unsubmitted.push(Command::Status(Status {
            array,
            index: 0,
            submitted: Stamp::now(),
        }));
        lanes.submit(1);
        let job = lanes.start().expect("the submitted read");
        let result = execute(&job.request, Some(&Destination::Title), None);
        assert!(matches!(result, Err(hr) if hr == INVALID_DATA));
        lanes.finish(&job, result.map(drop));
        assert_eq!(status_result(array, 0), INVALID_DATA);
        release(array);
    }

    #[test]
    fn a_file_name_drops_every_directory_form() {
        for (path, name) in [
            ("anim.rpf", "anim.rpf"),
            (r"C:\Users\alice\anim.rpf", "anim.rpf"),
            ("C:/Users/alice/anim.rpf", "anim.rpf"),
            (r"C:\Users\alice/sub\anim.rpf", "anim.rpf"),
            (r"C:\Users\alice\", "alice"),
            ("X:name.rpf", "name.rpf"),
            ("C:anim.rpf", "anim.rpf"),
            ("x:", ""),
            // A colon in the last component is not a drive prefix.
            (r"C:\dir\a:stream", "a:stream"),
            (r"C:\dir\a:b\c.rpf", "c.rpf"),
            (r"\\?\C:\dir\file.rpf", "file.rpf"),
            // Only a one-letter drive prefix is a drive: this keeps its text.
            ("data:file.rpf", "data:file.rpf"),
            ("", ""),
            ("动画.rpf", "动画.rpf"),
        ] {
            assert_eq!(file_name(path), name, "{path}");
        }
    }

    #[test]
    fn a_control_character_in_a_name_cannot_add_a_log_line() {
        let (file, at) = file_at(&[0u8; 4096], "g:\\tmp\\bad\nna\"me.rpf");
        let mut out = [0u8; 64];
        let r = read_request(file.cast_const(), ZLIB, 0, 64, out.as_mut_ptr().cast(), 64);
        let lines = Lines::default();
        let result = run(&lines, &r);
        assert!(matches!(result, Err(hr) if hr == INVALID_DATA));
        let value = lines.field(0, "file").unwrap();
        assert!(!value.contains('\n'), "{value}");
        assert!(value.contains("\\n"), "{value}");
        assert!(value.contains("\\\""), "{value}");
        release::<File>(file.cast());
        std::fs::remove_file(&at).unwrap();
    }

    #[test]
    fn direct_plain_file_mip_read_fills_buffer_zeroes_tail_and_checks_eof() {
        let _fast = queue_tests::with_stream_fast(true);
        let payload: Vec<u8> = (0..10_000u32).map(|i| ((i * 31) & 0xFF) as u8).collect();
        let (file, at) = file_at(&payload, "stream_fast_direct_mip.bin");

        // Allocate a real held mip buffer (Destination::Buffer) larger than source_size
        // and pre-fill with 0xCC to verify tail zeroing.
        let dest_len = 8192usize;
        let read_len = 5000usize;
        let offset = 1234u64;
        let buf_ptr = xiaohu_gpu::mips::read_into(0, 0, dest_len as u64);
        // SAFETY: `buf_ptr` holds `dest_len` writable bytes until landed.
        unsafe { std::slice::from_raw_parts_mut(buf_ptr, dest_len) }.fill(0xCC);
        let dest = xiaohu_gpu::mips::destination(buf_ptr as usize, dest_len);
        assert!(matches!(dest, Destination::Buffer(_)));

        // Out-of-range request fails with END_OF_FILE before touching the buffer.
        let bad = read_request(
            file.cast_const(),
            0,
            payload.len() as u64 - 10,
            64,
            buf_ptr.cast(),
            dest_len as u32,
        );
        assert!(matches!(execute(&bad, Some(&dest), None), Err(hr) if hr == END_OF_FILE));
        // SAFETY: buffer still held by `dest`.
        assert!(unsafe { std::slice::from_raw_parts(buf_ptr, dest_len) }.iter().all(|&b| b == 0xCC));

        // Valid direct plain-file mip read populates [0..read_len] and zeroes [read_len..dest_len].
        let req = read_request(
            file.cast_const(),
            0,
            offset,
            read_len as u32,
            buf_ptr.cast(),
            dest_len as u32,
        );
        assert!(matches!(execute(&req, Some(&dest), None), Ok(Served::Plain)));
        // SAFETY: buffer still held by `dest`.
        let got = unsafe { std::slice::from_raw_parts(buf_ptr, dest_len) };
        assert_eq!(&got[..read_len], &payload[offset as usize..offset as usize + read_len]);
        assert!(got[read_len..].iter().all(|&b| b == 0), "mip tail must be zeroed");

        xiaohu_gpu::mips::landed(dest, true);
        release::<File>(file.cast());
        std::fs::remove_file(&at).unwrap();
    }

    #[test]
    fn unbuffered_zlib_retry_reads_unaligned_slices_and_recovers_corrupt_initial_read() {
        let _fast = queue_tests::with_stream_fast(true);

        // Compress a recognizable payload into RFC 1950 zlib format.
        let plain: Vec<u8> = (0..6000u32).map(|i| ((i * 17 + (i >> 4)) & 0xFF) as u8).collect();
        let mut compressed = vec![0u8; plain.len() + 256];
        let mut deflater = zlib_rs::Deflate::new(6, true, 15);
        let status = deflater
            .compress(&plain, &mut compressed, zlib_rs::DeflateFlush::Finish)
            .expect("zlib compress");
        assert_eq!(status, zlib_rs::Status::StreamEnd);
        compressed.truncate(deflater.total_out() as usize);

        // Place the compressed stream at an unaligned offset crossing a 4 KiB
        // sector boundary, plus a second copy near an unaligned EOF.
        let mut image = vec![0xA5u8; 4096 + 1037];
        let cross_offset = image.len() as u64;
        image.extend_from_slice(&compressed);
        image.extend_from_slice(&[0x5Au8; 311]);
        let eof_offset = image.len() as u64;
        image.extend_from_slice(&compressed);
        image.extend_from_slice(&[0x33u8; 19]); // non-sector-aligned EOF

        let (file, at) = file_at(&image, "stream_fast_no_buffering_zlib.bin");
        // SAFETY: valid test `File`.
        let state = &unsafe { &*file.cast::<Instance<File>>() }.state;

        // Direct `FILE_FLAG_NO_BUFFERING` reads match exact bytes across sector
        // boundaries and near unaligned EOF, and reject out-of-range reads.
        let got_cross = read_file_no_buffering(state, cross_offset, compressed.len())
            .expect("unbuffered read across sector boundary");
        assert_eq!(got_cross, compressed);
        let got_eof = read_file_no_buffering(state, eof_offset, compressed.len())
            .expect("unbuffered read near unaligned EOF");
        assert_eq!(got_eof, compressed);
        assert_eq!(
            read_file_no_buffering(state, image.len() as u64 - 4, 16),
            Err(END_OF_FILE)
        );

        // Simulate a corrupted initial buffered read passed into `unpack` (zlib
        // single-stage): `retry_zlib_inflate_into_bytes` must re-read via
        // `FILE_FLAG_NO_BUFFERING` and inflate cleanly to `plain`.
        let mut bad_source = compressed.clone();
        let mid = bad_source.len() / 2;
        bad_source[mid] ^= 0xFF;
        let mut out = vec![0u8; plain.len()];
        let req = read_request(
            file.cast_const(),
            ZLIB,
            cross_offset,
            compressed.len() as u32,
            out.as_mut_ptr().cast(),
            plain.len() as u32,
        );
        let n = unpack(&req, 0, None, None, None, &bad_source, &mut out, None)
            .expect("zlib retry should recover valid stream from disk");
        assert_eq!(n, plain.len());
        assert_eq!(out, plain);

        // With `XIAOHU_STREAM_FAST` off (the default), the unbuffered retry
        // still recovers a corrupted buffered read from disk.
        {
            let _off = queue_tests::with_stream_fast(false);
            let mut out_off = vec![0u8; plain.len()];
            let n_off = unpack(&req, 0, None, None, None, &bad_source, &mut out_off, None)
                .expect("zlib retry recovers even when XIAOHU_STREAM_FAST is off");
            assert_eq!(n_off, plain.len());
            assert_eq!(out_off, plain);
        }

        // Genuinely corrupt bytes on disk still fail with INVALID_DATA even with retry on.
        let corrupt_req = read_request(
            file.cast_const(),
            ZLIB,
            0,
            64,
            out.as_mut_ptr().cast(),
            plain.len() as u32,
        );
        assert_eq!(
            unpack(&corrupt_req, 0, None, None, None, &image[..64], &mut out, None),
            Err(INVALID_DATA)
        );

        release::<File>(file.cast());
        std::fs::remove_file(&at).unwrap();
    }

    #[test]
    fn a_read_the_drive_refuses_for_a_moment_is_made_again() {
        let run = |refusals: usize, takes: std::time::Duration, code: i32| {
            let clock = std::cell::Cell::new(std::time::Instant::now());
            let mut out = vec![0u8; 8];
            let (mut calls, mut waited) = (0usize, Vec::new());
            let res = read_whole(
                &mut out,
                40,
                |buf, at| {
                    calls += 1;
                    // The first half is served, then the drive refuses.
                    if calls == 1 {
                        buf[..4].fill(1);
                        return Ok(4);
                    }
                    assert_eq!(at, 44, "goes on at the first unread byte");
                    if calls <= 1 + refusals {
                        clock.set(clock.get() + takes);
                        return Err(std::io::Error::from_raw_os_error(code));
                    }
                    buf.fill(2);
                    Ok(buf.len())
                },
                |d| {
                    waited.push(d);
                    clock.set(clock.get() + d);
                },
                || clock.get(),
            );
            (res, out, waited)
        };
        let quick = std::time::Duration::from_millis(1);
        for code in [21, 31, 33, 59, 64, 121, 170, 995, 1117] {
            let (res, out, waited) = run(3, quick, code);
            assert_eq!(res, Ok(()), "code {code}");
            assert_eq!(out, [1, 1, 1, 1, 2, 2, 2, 2]);
            assert_eq!(waited, DEVICE_RETRY_BACKOFFS[..3]);
        }
        // A drive that is gone: the request fails with its code in the end.
        let (res, _, waited) = run(usize::MAX - 1, quick, 1117);
        assert_eq!(res, Err(0x8007_045D_u32 as i32));
        assert_eq!(waited, DEVICE_RETRY_BACKOFFS);
        // One whose every refusal takes 6 s is not asked for minutes.
        let (res, _, waited) = run(usize::MAX - 1, std::time::Duration::from_secs(6), 121);
        assert_eq!(res, Err(0x8007_0079_u32 as i32));
        assert_eq!(waited.len(), 2);
    }

    /// Eight bytes, refused with `code` `refusals` times; the step `slept` (0 the
    /// first read, 1 the first wait, 2 the second read, ...) takes `jump` longer.
    fn read_across_a_sleep(
        code: i32,
        refusals: usize,
        slept: usize,
        jump: std::time::Duration,
    ) -> (Result<(), HRESULT>, Vec<std::time::Duration>) {
        let clock = std::cell::Cell::new(std::time::Instant::now());
        let step = std::cell::Cell::new(0usize);
        let pass = |d: std::time::Duration| {
            let over = if step.get() == slept { jump } else { std::time::Duration::ZERO };
            step.set(step.get() + 1);
            clock.set(clock.get() + d + over);
        };
        let mut out = [0u8; 8];
        let (mut calls, mut waited) = (0usize, Vec::new());
        let res = read_whole(
            &mut out,
            0,
            |buf, _| {
                calls += 1;
                pass(std::time::Duration::from_millis(1));
                if calls <= refusals {
                    return Err(std::io::Error::from_raw_os_error(code));
                }
                buf.fill(7);
                Ok(buf.len())
            },
            |d| {
                waited.push(d);
                pass(d);
            },
            || clock.get(),
        );
        (res, waited)
    }

    #[test]
    fn a_pc_that_slept_between_two_tries_of_a_read_still_gets_its_tries() {
        let night = std::time::Duration::from_secs(8 * 3600);
        // The drive refuses as the PC goes to sleep, and again while it wakes up:
        // asleep in a read or in the wait after it.
        for slept in 0..6 {
            let (res, waited) = read_across_a_sleep(1117, 3, slept, night);
            assert_eq!(res, Ok(()), "asleep in step {slept}");
            assert_eq!(waited, DEVICE_RETRY_BACKOFFS[..3]);
        }
        // A thread of low priority that got no turn for 600 ms, short of memory.
        let stall = std::time::Duration::from_millis(600);
        for slept in 1..6 {
            let (res, waited) = read_across_a_sleep(1450, 3, slept, stall);
            assert_eq!(res, Ok(()), "stood in step {slept}");
            assert_eq!(waited.len(), 3);
        }
        // A drive that is gone is still given up.
        let (res, waited) = read_across_a_sleep(1117, usize::MAX, 1, night);
        assert_eq!(res, Err(0x8007_045D_u32 as i32));
        assert_eq!(waited, DEVICE_RETRY_BACKOFFS);
    }

    /// The same for the read past Windows' file cache: eight bytes at an odd
    /// place of a file whose bytes are their own place, refused with 1450.
    fn unbuffered_read_across_a_sleep(
        refusals: usize,
        slept: usize,
        jump: std::time::Duration,
    ) -> (Result<Vec<u8>, HRESULT>, Vec<std::time::Duration>) {
        let clock = std::cell::Cell::new(std::time::Instant::now());
        let step = std::cell::Cell::new(0usize);
        let pass = |d: std::time::Duration| {
            let over = if step.get() == slept { jump } else { std::time::Duration::ZERO };
            step.set(step.get() + 1);
            clock.set(clock.get() + d + over);
        };
        let (mut calls, mut waited) = (0usize, Vec::new());
        let res = read_unbuffered_aligned(
            4096 + 100,
            8,
            4096,
            |buf, at| {
                assert_eq!((at, buf.len()), (4096, 4096), "whole sectors only");
                calls += 1;
                pass(std::time::Duration::from_millis(1));
                if calls <= refusals {
                    return Err(std::io::Error::from_raw_os_error(1450));
                }
                for (i, b) in buf.iter_mut().enumerate() {
                    *b = i as u8;
                }
                Ok(buf.len())
            },
            |d| {
                waited.push(d);
                pass(d);
            },
            || clock.get(),
        );
        (res, waited)
    }

    #[test]
    fn a_pc_that_slept_in_an_unbuffered_read_still_gets_its_tries() {
        let (stall, night) = (std::time::Duration::from_millis(600), std::time::Duration::from_secs(8 * 3600));
        let bytes: Vec<u8> = (100..108).collect();
        for jump in [stall, night] {
            // Asleep in a read (even steps) or in the wait after it.
            for slept in 0..6 {
                let (res, waited) = unbuffered_read_across_a_sleep(3, slept, jump);
                assert_eq!(res.as_ref(), Ok(&bytes), "asleep in step {slept} for {jump:?}");
                assert_eq!(waited.len(), 3);
                assert_eq!(waited[..2], RESOURCE_RETRY_BACKOFFS[..2]);
            }
        }
        // Refused for good, it still ends.
        let (res, waited) = unbuffered_read_across_a_sleep(usize::MAX, 1, night);
        assert_eq!(res, Err(0x8007_05AA_u32 as i32));
        assert_eq!(waited.len(), 3);
    }

    #[test]
    fn a_step_counts_whole_without_the_sleep_guard() {
        let s = std::time::Duration::from_secs;
        assert_eq!(counted_time(false, s(3600), s(5)), s(3600));
        assert_eq!(counted_time(true, s(3600), s(5)), s(5));
        assert_eq!(counted_time(true, s(2), s(5)), s(2));
    }

    #[test]
    fn read_whole_retries_all_transient_resource_errors() {
        for code in [8, 14, 1450, 1451, 1452, 1453, 1455] {
            let mut out = vec![0u8; 16];
            let mut attempts = 0usize;
            let res = read_whole(
                &mut out,
                0,
                |buf, _| {
                    attempts += 1;
                    if attempts == 1 {
                        Err(std::io::Error::from_raw_os_error(code))
                    } else {
                        buf.fill(0x5A);
                        Ok(buf.len())
                    }
                },
                |_| {},
                std::time::Instant::now,
            );
            assert!(res.is_ok(), "transient error {code} should retry and recover");
            assert_eq!(attempts, 2);
            assert!(out.iter().all(|&b| b == 0x5A));
        }
        // Non-transient errors still fail closed immediately.
        let mut out = vec![0u8; 16];
        let mut attempts = 0usize;
        let res = read_whole(
            &mut out,
            0,
            |_, _| {
                attempts += 1;
                Err(std::io::Error::from_raw_os_error(5))
            },
            |_| {},
            std::time::Instant::now,
        );
        assert!(res.is_err());
        assert_eq!(attempts, 1);
    }
}

#[cfg(test)]
mod barrier_and_land_protect_tests {
    use super::*;
    use std::cell::RefCell;

    fn make_status_array(track_polls: bool) -> Array {
        let state = StatusArray::new(1, track_polls);
        assert!(state.begin(0));
        Instance::create(Object::new("dstorage status array", &STATUS_VTABLE), state).cast()
    }

    fn push_read(lanes: &mut Lanes, id: u64, size: u32) {
        let req = Request {
            options: ZLIB,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: size,
            source: std::ptr::null(),
            offset: 0,
            source_size: size,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        lanes
            .lanes
            .get_mut(&id)
            .unwrap()
            .unsubmitted
            .push(Command::Read(QueuedRequest::new(req), None));
        lanes.submit(id);
    }

    fn push_status(lanes: &mut Lanes, id: u64) -> Status {
        let array = make_status_array(lanes.barrier_prio);
        let observer = Status {
            array,
            index: 0,
            submitted: Stamp::now(),
        };
        add_ref_instance(array);
        lanes
            .lanes
            .get_mut(&id)
            .unwrap()
            .unsubmitted
            .push(Command::Status(Status {
                array,
                index: 0,
                submitted: Stamp::now(),
            }));
        lanes.submit(id);
        observer
    }

    fn test_rt_lanes(barrier_prio: bool, staging: u64) -> Lanes {
        Lanes {
            lanes: HashMap::new(),
            destinations: Default::default(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging,
            starved: false,
            finished_waiters: 0,
            idle_workers: 0,
            blocked: None,
            clock: [0; PRIORITY_CLASSES],
            now: 0,
            lane_now: [0; PRIORITY_CLASSES],
            lpt: false,
            barrier_prio,
            barrier_overrides: 0,
            land_protect: false,
            spread: false,
        }
    }

    #[test]
    fn status_poll_stamps_once_per_generation_and_allocates_nothing_when_off() {
        let off = StatusArray::new(2, false);
        assert!(off.first_poll.is_empty());
        assert!(off.begin(0));
        assert_eq!(off.result_with_clock(0, || unreachable!()), E_PENDING);

        let on = StatusArray::new(1, true);
        assert_eq!(on.result_with_clock(0, || unreachable!()), S_OK);
        assert_eq!(on.result_with_clock(1, || unreachable!()), E_INVALIDARG);
        assert!(!on.begin(1));
        assert!(on.begin(0));
        // Delayed poll across completion and reuse must lose its CAS.
        assert_eq!(
            on.result_with_clock(0, || {
                on.entries[0].store(S_OK, Ordering::Release);
                assert!(on.begin(0));
                100
            }),
            E_PENDING
        );
        assert_eq!(on.first_poll[0].load(Ordering::Relaxed) & 1, 1);
        assert_eq!(on.result_with_clock(0, || 250), E_PENDING);
        assert_eq!(on.first_poll[0].load(Ordering::Relaxed), 250 << 1);
        assert_eq!(on.result_with_clock(0, || unreachable!()), E_PENDING);
    }

    #[test]
    fn barrier_tail_overrides_only_stale_polled_realtime_tails_within_32_reads() {
        for (enabled, polled, reads, age, expected) in [
            (false, true, 1, BARRIER_POLL_AGE_US, 1),
            (true, false, 1, BARRIER_POLL_AGE_US, 1),
            (true, true, BARRIER_TAIL_READS, BARRIER_POLL_AGE_US - 1, 1),
            (true, true, BARRIER_TAIL_READS, BARRIER_POLL_AGE_US, 2),
            (true, true, BARRIER_TAIL_READS + 1, BARRIER_POLL_AGE_US, 1),
        ] {
            let mut lanes = test_rt_lanes(enabled, STAGING);
            lanes.lanes.insert(1, Lane::new(2, 128));
            lanes.lanes.insert(2, Lane::new(2, 128));
            push_read(&mut lanes, 1, 64);
            for _ in 0..reads {
                push_read(&mut lanes, 2, 64);
            }
            let status = push_status(&mut lanes, 2);
            // Extra read behind the barrier must not count toward the tail.
            push_read(&mut lanes, 2, 64);
            if polled {
                assert_eq!(status.state().result_with_clock(0, || 1_000), E_PENDING);
            }
            let job = lanes.start_with_clock(|| 1_000 + age).unwrap();
            assert_eq!(
                job.lane, expected,
                "enabled={enabled} polled={polled} reads={reads} age={age}"
            );
        }
    }

    #[test]
    fn barrier_tail_yields_every_fourth_turn_and_preserves_arrival_floor() {
        let mut lanes = test_rt_lanes(true, STAGING);
        lanes.lanes.insert(1, Lane::new(2, 128));
        lanes.lanes.insert(2, Lane::new(2, 128));
        // Give lane 2 higher clock so lane 1 is the weighted winner.
        lanes.lanes.get_mut(&1).unwrap().clock = 100;
        lanes.lanes.get_mut(&2).unwrap().clock = 500;
        for _ in 0..6 {
            push_read(&mut lanes, 1, 64);
            push_read(&mut lanes, 2, 64);
        }
        let status = push_status(&mut lanes, 2);
        assert_eq!(status.state().result_with_clock(0, || 10_000), E_PENDING);

        let mut picked = Vec::new();
        for _ in 0..4 {
            let job = lanes.start_with_clock(|| 10_000 + BARRIER_POLL_AGE_US).unwrap();
            picked.push(job.lane);
            lanes.finish(&job, Ok(()));
        }
        assert_eq!(picked, vec![2, 2, 2, 1], "every fourth turn must yield back to weighted winner");
        // Arrival floor stayed anchored at lane 1's clock (100), not lane 2's (500+).
        assert_eq!(lanes.lane_now[PRIORITY_CLASSES - 1], 100);
    }

    #[test]
    fn aged_mip_landing_protects_primary_only_outside_locks_including_panic() {
        let mut lanes = test_rt_lanes(false, STAGING);
        lanes.land_protect = true;
        lanes.lanes.insert(1, Lane::new(2, 16));
        let req = Request {
            options: ZLIB,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            destination_size: 4096,
            source: std::ptr::null(),
            offset: 0,
            source_size: 1024,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        let buf_ptr = xiaohu_gpu::mips::read_into(0, 0, 4096);
        let buf = xiaohu_gpu::mips::destination(buf_ptr as usize, 4096);
        assert!(matches!(buf, Destination::Buffer(_)));
        lanes
            .lanes
            .get_mut(&1)
            .unwrap()
            .unsubmitted
            .push(Command::Read(QueuedRequest::new(req), Some(buf)));
        lanes.submit(1);
        let mut job = lanes.start().unwrap();
        job.submitted_us = 1_000;
        let scheduler = Scheduler {
            lanes: Mutex::new(lanes),
            work: Condvar::new(),
            finished: Condvar::new(),
            spare: Condvar::new(),
            spares: AtomicUsize::new(0),
            workers: AtomicUsize::new(1),
        };
        let events: RefCell<Vec<&'static str>> = RefCell::new(Vec::new());
        let g = run_job_with_priority(
            &scheduler,
            job,
            |_, _, _| Ok(Served::Decoded),
            |into, _ok| {
                // Staging must already be released before `landed`.
                assert_eq!(scheduler.lanes.try_lock().unwrap().staged, 0);
                xiaohu_gpu::mips::landed(into, false);
                panic!("simulated mip landing panic");
            },
            true,
            || 1_000 + LAND_PROTECT_HIGH_AGE_US,
            |boost| {
                // Must NEVER change priority while holding `scheduler.lanes`.
                let l = scheduler.lanes.try_lock().expect("priority change outside lanes lock");
                assert_eq!(l.staged, 0, "staging already released before priority change");
                events.borrow_mut().push(if boost { "boost" } else { "restore" });
            },
        );
        assert_eq!(g.staged, 0);
        assert_eq!(
            *events.borrow(),
            vec!["boost", "restore"],
            "priority must be raised for aged mip landing and restored even on panic"
        );
        drop(g);

        // Title destination and helper workers must never boost.
        let mut lanes2 = test_rt_lanes(false, STAGING);
        lanes2.lanes.insert(1, Lane::new(2, 16));
        lanes2
            .lanes
            .get_mut(&1)
            .unwrap()
            .unsubmitted
            .push(Command::Read(QueuedRequest::new(req), Some(Destination::Title)));
        lanes2.submit(1);
        let mut job2 = lanes2.start().unwrap();
        job2.submitted_us = 1_000;
        let scheduler2 = Scheduler {
            lanes: Mutex::new(lanes2),
            work: Condvar::new(),
            finished: Condvar::new(),
            spare: Condvar::new(),
            spares: AtomicUsize::new(0),
            workers: AtomicUsize::new(2),
        };
        let g2 = run_job_with_priority(
            &scheduler2,
            job2,
            |_, _, _| Ok(Served::Decoded),
            |_, _| {},
            true,
            || 1_000 + LAND_PROTECT_AGE_US * 10,
            |_| panic!("Destination::Title must not boost priority"),
        );
        assert_eq!(g2.staged, 0);
    }
}
