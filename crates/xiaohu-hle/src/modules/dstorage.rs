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
    let entries = (0..capacity).map(|_| AtomicI32::new(S_OK)).collect();
    let array = Instance::create(
        Object::new("dstorage status array", &STATUS_VTABLE),
        StatusArray { entries },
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
}

/// Queries `(total_phys_bytes, avail_phys_bytes)` via `GlobalMemoryStatusEx`.
fn query_host_memory() -> Option<(u64, u64)> {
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
        Some((ms.ull_total_phys, ms.ull_avail_phys))
    } else {
        None
    }
}

/// Total host physical RAM in bytes (0 if unavailable).
fn total_phys_bytes() -> u64 {
    static TOTAL: OnceLock<u64> = OnceLock::new();
    *TOTAL.get_or_init(|| query_host_memory().map_or(0, |(t, _)| t))
}

/// True on systems with less than 20 GiB total physical RAM (e.g., 16 GB PCs).
fn is_low_ram_host() -> bool {
    let total = total_phys_bytes();
    total > 0 && total < (20 << 30)
}

/// Cached available physical RAM (refreshed at most every 250 ms) so hot paths
/// never spam `GlobalMemoryStatusEx`.
fn avail_phys_bytes() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    static LAST_MS: AtomicU64 = AtomicU64::new(0);
    static CACHED: AtomicU64 = AtomicU64::new(u64::MAX);
    let now = EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let last = LAST_MS.load(Ordering::Relaxed);
    let cached = CACHED.load(Ordering::Relaxed);
    if cached != u64::MAX && now.saturating_sub(last) < 250 {
        return cached;
    }
    if let Some((_, avail)) = query_host_memory() {
        CACHED.store(avail, Ordering::Relaxed);
        LAST_MS.store(now, Ordering::Relaxed);
        avail
    } else {
        cached
    }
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
        let value = std::env::var("VICTORY_DSTORAGE_STAGING_MB")
            .or_else(|_| std::env::var("XIAOHU_DSTORAGE_STAGING_MB"))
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
        let explicit = std::env::var("VICTORY_DSTORAGE_STAGING_CAP_MB")
            .or_else(|_| std::env::var("XIAOHU_DSTORAGE_STAGING_CAP_MB"))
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

/// Effective staging limit at request start: honors explicit override, applies
/// `staging_cap()` ceiling, and steps down dynamically under `<2 GiB` / `<1 GiB`
/// free physical RAM when a cap is active.
fn effective_staging_limit(configured: u64) -> u64 {
    if let Some(fixed) = staging_override() {
        return fixed;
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

/// Reusable scratch buffer pool (`VICTORY_DSTORAGE_BUFFER_BUDGET` / `XIAOHU_DSTORAGE_BUFFER_BUDGET`
/// in MiB; default 48 MiB on `<20 GB` RAM hosts, 64 MiB otherwise; `0` disables pooling).
/// Eliminates per-read VirtualAlloc/page-fault churn while strictly bounding spare RAM
/// under memory pressure and draining idle spares back to the OS after 30 s.
mod buffer_pool {
    use super::*;

    const ONE_MIB: usize = 1 << 20;
    const SPARE_MAX: usize = 16 << 20;
    const IDLE_DRAIN: Duration = Duration::from_secs(30);

    fn configured_budget() -> usize {
        static BUDGET: OnceLock<usize> = OnceLock::new();
        *BUDGET.get_or_init(|| {
            let env = std::env::var("VICTORY_DSTORAGE_BUFFER_BUDGET")
                .or_else(|_| std::env::var("XIAOHU_DSTORAGE_BUFFER_BUDGET"))
                .ok();
            let mb = match env.as_deref().and_then(|s| s.trim().parse::<usize>().ok()) {
                Some(0) => return 0,
                Some(v) => v.clamp(8, 256),
                None => {
                    if is_low_ram_host() {
                        48
                    } else {
                        64
                    }
                }
            };
            tracing::debug!(budget_mb = mb, "dstorage: scratch buffer pool budget");
            mb << 20
        })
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

    #[inline]
    fn round_cap(needed: usize) -> usize {
        if needed == 0 {
            0
        } else if needed >= ONE_MIB {
            needed.next_multiple_of(ONE_MIB)
        } else {
            needed.next_power_of_two().max(4096)
        }
    }

    struct Pool {
        spares: Vec<Vec<u8>>,
        bytes: usize,
        last_used: Option<Instant>,
    }

    impl Pool {
        const fn new() -> Self {
            Self {
                spares: Vec::new(),
                bytes: 0,
                last_used: None,
            }
        }

        fn trim(&mut self, budget: usize, max_single: usize) {
            if budget == 0 {
                self.spares.clear();
                self.bytes = 0;
                return;
            }
            let mut i = 0;
            while i < self.spares.len() {
                if self.spares[i].capacity() > max_single {
                    let v = self.spares.swap_remove(i);
                    self.bytes = self.bytes.saturating_sub(v.capacity());
                } else {
                    i += 1;
                }
            }
            while self.bytes > budget {
                let Some(v) = self.spares.pop() else {
                    self.bytes = 0;
                    break;
                };
                self.bytes = self.bytes.saturating_sub(v.capacity());
            }
        }
    }

    static POOL: Mutex<Pool> = Mutex::new(Pool::new());

    pub(super) struct PooledBuf {
        buf: Vec<u8>,
        used: usize,
    }

    impl PooledBuf {
        /// Acquires a buffer of `needed` initialized bytes for callers that
        /// immediately overwrite `[0..needed]`: reuses warm pooled buffers
        /// without re-zeroing already-initialized bytes and avoids zero-filling
        /// unused capacity slack `[needed..alloc]`.
        pub(super) fn take(needed: usize) -> Self {
            let (budget, max_single) = pressure_limits();
            if budget > 0 && needed > 0 && needed <= max_single {
                let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
                pool.trim(budget, max_single);
                pool.last_used = Some(Instant::now());
                let max_fit = needed.saturating_mul(2).max(ONE_MIB);
                let best = pool
                    .spares
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| v.capacity() >= needed && v.capacity() <= max_fit)
                    .min_by_key(|(_, v)| v.capacity())
                    .map(|(i, _)| i);
                if let Some(idx) = best {
                    let mut buf = pool.spares.swap_remove(idx);
                    pool.bytes = pool.bytes.saturating_sub(buf.capacity());
                    drop(pool);
                    // Only zero-initialize any newly exposed tail beyond previous `len`.
                    if buf.len() < needed {
                        buf.resize(needed, 0);
                    }
                    return Self { buf, used: needed };
                }
            }
            let alloc = if budget > 0 && needed <= max_single {
                round_cap(needed)
            } else {
                needed
            };
            let buf = if alloc == needed {
                // `alloc_zeroed` avoids a redundant CPU memset on large OS VirtualAlloc pages.
                vec![0u8; needed]
            } else {
                // Reserve rounded capacity for reuse while initializing only `[0..needed]`.
                let mut v = Vec::with_capacity(alloc);
                v.resize(needed, 0);
                v
            };
            Self { buf, used: needed }
        }

        /// Acquires a buffer with at least `needed` bytes of uninitialized capacity
        /// (`len == 0`) so callers like `zlib_rs::Inflate::decompress_uninit` can
        /// populate it without zero-filling freshly allocated or grown buffers.
        pub(super) fn take_uninit(needed: usize) -> Self {
            let (budget, max_single) = pressure_limits();
            if budget > 0 && needed > 0 && needed <= max_single {
                let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
                pool.trim(budget, max_single);
                pool.last_used = Some(Instant::now());
                let max_fit = needed.saturating_mul(2).max(ONE_MIB);
                let best = pool
                    .spares
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| v.capacity() >= needed && v.capacity() <= max_fit)
                    .min_by_key(|(_, v)| v.capacity())
                    .map(|(i, _)| i);
                if let Some(idx) = best {
                    let mut buf = pool.spares.swap_remove(idx);
                    pool.bytes = pool.bytes.saturating_sub(buf.capacity());
                    drop(pool);
                    buf.clear();
                    return Self { buf, used: 0 };
                }
            }
            let alloc = if budget > 0 && needed <= max_single {
                round_cap(needed)
            } else {
                needed
            };
            Self {
                buf: Vec::with_capacity(alloc),
                used: 0,
            }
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
            let buf = std::mem::take(&mut self.buf);
            let cap = buf.capacity();
            if cap == 0 {
                return;
            }
            let (budget, max_single) = pressure_limits();
            if budget == 0 || cap > max_single {
                return;
            }
            let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
            pool.trim(budget, max_single);
            pool.last_used = Some(Instant::now());
            if pool.bytes + cap <= budget {
                pool.bytes += cap;
                pool.spares.push(buf);
            }
        }
    }

    /// Returns idle pooled buffers back to the OS once the pool has been
    /// unused for at least 30 seconds.
    pub(super) fn drain_idle() {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        if !pool.spares.is_empty()
            && pool.last_used.is_none_or(|t| t.elapsed() >= IDLE_DRAIN)
        {
            pool.spares.clear();
            pool.bytes = 0;
        }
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

/// Total bytes currently held by live coalesced batch read buffers.
static COALESCED_LIVE_BYTES: AtomicU64 = AtomicU64::new(0);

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
            remaining: AtomicUsize::new(members),
            inner: Mutex::new(None),
            done: Condvar::new(),
        }
    }

    #[inline]
    fn is_reading(&self) -> bool {
        self.state.load(Ordering::Acquire) == GROUP_READING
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
                    if !try_reserve_coalesced_bytes(self.len as u64, budget) {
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
                    let mut buf = buffer_pool::PooledBuf::take(self.len);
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
        while self.state.load(Ordering::Acquire) == GROUP_READING {
            inner = self.done.wait(inner).unwrap_or_else(|e| e.into_inner());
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

/// Source data for a compressed request: either borrowed directly from title
/// memory, held in a pooled scratch buffer, or sliced out of a coalesced batch
/// read buffer.
enum SourceBytes {
    Borrowed(&'static [u8]),
    Pooled(buffer_pool::PooledBuf),
    Coalesced(CoalescedSlice),
}

impl Deref for SourceBytes {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        match self {
            Self::Borrowed(s) => s,
            Self::Pooled(p) => p,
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
        let v = std::env::var("VICTORY_BCPACK_FAST")
            .or_else(|_| std::env::var("XIAOHU_BCPACK_FAST"))
            .ok();
        let on = !matches!(v.as_deref().map(str::trim), Some("0"));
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
        let on = std::env::var("VICTORY_DSTORAGE_MT")
            .or_else(|_| std::env::var("XIAOHU_DSTORAGE_MT"))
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
}

type Array = *mut Instance<StatusArray>;

/// The result of the requests before entry `index`: pending, the first
/// failure, or success.
extern "system" fn status_result(this: Array, index: u32) -> HRESULT {
    // SAFETY: an array we created and the title still holds.
    let entries = &unsafe { &*this }.state.entries;
    entries
        .get(index as usize)
        .map_or(E_INVALIDARG, |e| e.load(Ordering::Acquire))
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
        let off = ["VICTORY_DSTORAGE_LPT", "XIAOHU_DSTORAGE_LPT"]
            .iter()
            .any(|k| std::env::var(k).ok().is_some_and(|v| v.trim() == "0"));
        !off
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
    /// address ([`Request::address_destination`]).
    running: BTreeMap<u64, Option<(usize, usize)>>,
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
    request: QueuedRequest,
    /// Its destination ([`Command::Read`]), taken when it has run.
    into: Option<Destination>,
    staging: u64,
    queued: Stamp,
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
    (unsafe { GlobalMemoryStatusEx(&mut mem) } != 0).then_some(mem.ullTotalPhys >> 30)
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
        let parallelism = std::thread::available_parallelism().map_or(4, |n| n.get());
        let default_workers = dstorage_workers_for(total_ram_gib(), parallelism);
        std::env::var("VICTORY_DSTORAGE_WORKERS")
            .or_else(|_| std::env::var("XIAOHU_DSTORAGE_WORKERS"))
            .or_else(|_| std::env::var("DARNER_DSTORAGE_WORKERS"))
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .map(|n| n.clamp(1, 64))
            .unwrap_or(default_workers)
    })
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
                }),
                work: Condvar::new(),
                finished: Condvar::new(),
                workers: AtomicUsize::new(0),
            })
        })
        .as_ref()?;
    STARTED.call_once(|| {
        let workers = configured_worker_count();
        let priority = std::env::var("VICTORY_DSTORAGE_PRIORITY")
            .or_else(|_| std::env::var("XIAOHU_DSTORAGE_PRIORITY"))
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
            .map_or(-1, |p| p.clamp(-2, 2));
        let started = (0..workers)
            .filter(|i| {
                std::thread::Builder::new()
                    .name(format!("xiaohu-dstorage-{i}"))
                    .spawn(move || work(scheduler, priority))
                    .is_ok()
            })
            .count();
        scheduler.workers.store(started, Ordering::Release);
        let own_handles = own_handles_enabled();
        tracing::info!(
            workers = started,
            priority,
            low_ram = is_low_ram_host(),
            lpt_sort = lpt_batch_sort_enabled(),
            own_handles,
            "dstorage: workers started"
        );
        #[cfg(feature = "diagnostics")]
        xiaohu_gpu::on_report(stats::report);
    });
    Some(scheduler)
}

impl Scheduler {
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

/// A worker: runs the next read of the most deserving queue.
fn work(scheduler: &'static Scheduler, priority: i32) {
    xiaohu_core::threads::hint_background();
    #[cfg(windows)]
    if priority != 0 {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
        // SAFETY: lowering our own background I/O worker priority so asset
        // decompression does not starve gameplay/render threads.
        unsafe { SetThreadPriority(GetCurrentThread(), priority) };
    }
    let mut lanes = scheduler.lock();
    loop {
        let Some(job) = lanes.start() else {
            lanes.idle_workers += 1;
            let (guard, timeout) = scheduler
                .work
                .wait_timeout(lanes, Duration::from_secs(30))
                .unwrap_or_else(|e| e.into_inner());
            lanes = guard;
            lanes.idle_workers -= 1;
            if timeout.timed_out() && lanes.staged == 0 {
                drop(lanes);
                buffer_pool::drain_idle();
                lanes = scheduler.lock();
            }
            continue;
        };
        drop(lanes);
        lanes = run_job_with(scheduler, job, execute, xiaohu_gpu::mips::landed);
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

fn run_job_with<'a>(
    scheduler: &'a Scheduler,
    mut job: Job,
    execute: impl FnOnce(&Request, Option<&Destination>, Option<&Arc<CoalescedRead>>) -> Result<Served, HRESULT>,
    landed: fn(Destination, bool),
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
            let staging = std::mem::take(&mut job.staging);
            let wake_idle = if staging > 0 {
                let mut g = scheduler.lock();
                if g.release_staged(staging) {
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
            landed_guarded(&job, into, result.is_ok(), landed)
        }
        None => false,
    };
    if landed_panicked && result.is_ok() {
        result = Err(WORKER_PANICKED);
    }
    stats::finished(&job.request, *result.as_ref().unwrap_or(&Served::Failed));
    // Release the file handle before taking the scheduler lock and before
    // `Lanes::finish` publishes status completion.
    job.request.release_file();
    let mut lanes = scheduler.lock();
    lanes.finish(&job, result.map(drop));
    if std::mem::take(&mut lanes.starved) && (!wake_fast || lanes.idle_workers > 0) {
        scheduler.work.notify_all();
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
fn landed_guarded(job: &Job, into: Destination, ok: bool, landed: fn(Destination, bool)) -> bool {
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
    /// Starts the next read of the class with the least virtual time, from
    /// its lane that has started the fewest bytes, if the staging buffer
    /// has room for it (or nothing else holds any). If the winning lane's
    /// front request exceeds remaining staging, allows up to `MAX_HOL_BYPASS`
    /// smaller front requests from other lanes to bypass, then pauses bypasses
    /// until in-flight staging drains enough for the blocked winner (or
    /// `staged == 0` for oversized requests).
    fn start(&mut self) -> Option<Job> {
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

        let id = if fits(winner_staging) {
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
        let lane = self.lanes.get_mut(&id)?;
        let class = lane.class;
        let (seq, request, queued, into) = if super::files::file_read_fast()
            && lane
                .reads
                .front()
                .is_some_and(|(_, r, _, _)| r.is_coalesced_reading())
        {
            let seg_limit = lane.statuses.front().map_or(u64::MAX, |&(s, _)| s);
            let pick = lane
                .reads
                .iter()
                .enumerate()
                .skip(1)
                .take(64)
                .take_while(|(_, (s, ..))| *s < seg_limit)
                .find(|(_, (_, r, _, _))| !r.is_coalesced_reading() && fits(staging_bytes(r)))
                .map(|(i, _)| i);
            match pick {
                Some(i) => lane.reads.remove(i)?,
                None => lane.reads.pop_front()?,
            }
        } else {
            lane.reads.pop_front()?
        };
        let staging = staging_bytes(&request);
        lane.running.insert(seq, request.address_destination());
        self.staged += staging;
        let size = u64::from(request.destination_size.max(request.source_size)).max(1);
        self.now = self.clock[class];
        self.clock[class] += size * COST[class];
        self.lane_now[class] = lane.clock;
        lane.clock += size;
        Some(Job {
            lane: id,
            seq,
            request,
            into,
            staging,
            queued,
        })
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
            if let Some(dest) = lane.running.remove(&job.seq) { self.destinations.remove(dest); }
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
        let lpt = self.lpt;
        let coalesce = super::files::file_read_fast();
        let next_seq = &mut self.next_seq;
        let before = lane.reads.len();
        let mut from = before;
        for command in lane.unsubmitted.drain(..) {
            let seq = *next_seq;
            *next_seq += 1;
            match command {
                Command::Read(request, into) => lane.reads.push_back((seq, request, now, into)),
                Command::Status(mut status) => {
                    coalesce_and_sort_segment(&mut lane.reads, from, lpt, coalesce);
                    from = lane.reads.len();
                    status.submitted = now;
                    lane.statuses.push_back((seq, status));
                }
            }
        }
        coalesce_and_sort_segment(&mut lane.reads, from, lpt, coalesce);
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
/// promptly.
fn coalesce_and_sort_segment(
    reads: &mut VecDeque<(u64, QueuedRequest, Stamp, Option<Destination>)>,
    from: usize,
    lpt: bool,
    coalesce: bool,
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
        if r.options & BCPACK != 0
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
        if end > file_len {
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
            running: BTreeMap::new(),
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
            if waiting.into_iter().chain(self.running.first_key_value().map(|r| *r.0)).any(|s| s < seq) {
                return;
            }
            let Some((_, status)) = self.statuses.pop_front() else {
                return;
            };
            let later = self.failures.split_off(&seq);
            let first = std::mem::replace(&mut self.failures, later)
                .into_values()
                .next();
            status
                .entry()
                .store(first.unwrap_or(S_OK), Ordering::Release);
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
        lanes.finished_waiters += 1;
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
        lanes.finished_waiters -= 1;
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
}

impl QueuedRequest {
    fn new(request: Request) -> Self {
        if let Some(file) = request.file_source() {
            add_ref_instance(file);
        }
        Self {
            request,
            coalesced: None,
        }
    }

    #[inline]
    fn is_coalesced_reading(&self) -> bool {
        self.coalesced.as_deref().is_some_and(CoalescedRead::is_reading)
    }

    fn release_coalesced(&mut self) {
        if let Some(group) = self.coalesced.take() {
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
    fn entry(&self) -> &AtomicI32 {
        // SAFETY: we hold a reference; the index was checked when enqueued.
        &unsafe { &*self.array }.state.entries[self.index as usize]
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
    let Some(entries) = (unsafe { array.as_ref() }).map(|a| &a.state.entries) else {
        return;
    };
    let Some(entry) = entries.get(index as usize) else {
        tracing::warn!(index, "dstorage: status entry out of range");
        return;
    };
    entry.store(E_PENDING, Ordering::Release);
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
        lanes.finished_waiters += 1;
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
        lanes.finished_waiters -= 1;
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
        if store::check() {
            let mut decoded = vec![0; size];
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
    if let (Some(wanted), Some(kept)) = (wanted, kept) {
        wanted.put(kept);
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
        if inflate_fast_enabled() {
            let mut packed = buffer_pool::PooledBuf::take_uninit(needed);
            let n = inflate_uninit(&source, packed.spare_capacity_mut(needed))
                .map_err(|hr| fail(request, file, hr, "zlib"))?;
            // SAFETY: `inflate_uninit` wrote exactly `n <= needed` initialized bytes.
            unsafe { packed.assume_init(n) };
            return Ok(SourceBytes::Pooled(packed));
        }
        let mut packed = buffer_pool::PooledBuf::take(needed);
        let n = inflate(&source, &mut packed).map_err(|hr| fail(request, file, hr, "zlib"))?;
        packed.truncate(n);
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
        None => inflate(source, out).map_err(|hr| fail(request, file, hr, "zlib")),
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
fn read_file_bytes(request: &Request) -> Result<buffer_pool::PooledBuf, HRESULT> {
    let size = request.source_size as usize;
    if size == 0 {
        return Ok(buffer_pool::PooledBuf::take(0));
    }
    // SAFETY: a file object we created; the title keeps it open.
    let state = &unsafe { &*request.source.cast::<Instance<File>>() }.state;
    let file_len = state.len().map_err(|error| from_win32(&error))?;
    if request
        .offset
        .checked_add(u64::from(request.source_size))
        .is_none_or(|end| end > file_len)
    {
        return Err(END_OF_FILE);
    }
    let mut bytes = buffer_pool::PooledBuf::take(size);
    read_into(request, &mut bytes)?;
    Ok(bytes)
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
    Ok(SourceBytes::Pooled(read_file_bytes(request)?))
}

/// Fills `out` (the source size) from the request's file or memory.
fn read_into(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    let _zone = xiaohu_tracy::zone!("dstorage: read");
    stats::timed(Phase::Read, || read_from(request, out))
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
    let mut done = 0;
    let read = loop {
        if done == out.len() {
            break Ok(());
        }
        let res = if use_overlapped {
            read_overlapped(file, &mut out[done..], offset + done as u64)
        } else {
            file.seek_read(&mut out[done..], offset + done as u64)
        };
        match res {
            Ok(0) => break Err(END_OF_FILE),
            Ok(n) => done += n,
            Err(error) => break Err(from_win32(&error)),
        }
    };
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
    xiaohu_gpu::kernel_write_begins(request.destination as usize, len);
    // SAFETY: the title's destination holds `destination_size` bytes, at
    // least `len`, and nothing else writes it until completion.
    let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
    let done = fill(out);
    // The GPU side is told the bytes changed once they are in: `fill` reads
    // the file and decodes, and told before it a submission or a texture
    // drain that began meanwhile took the destination half written, with
    // nothing to tell it again. (After a failure too: part may be written.)
    xiaohu_gpu::kernel_wrote(request.destination as usize, len);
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

    fn queue_for_test() -> *mut Instance<Queue> {
        let desc = QueueDesc { source_type: 0, capacity: 8, priority: 0, name: std::ptr::null(), unknown: 1 };
        let mut raw = std::ptr::null_mut();
        assert_eq!(create_queue(std::ptr::null(), &desc, std::ptr::null(), &mut raw), S_OK);
        raw.cast()
    }

    #[test]
    fn cancelling_a_queue_leaves_an_overlapping_running_read_protected() {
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

    /// One at a time for the tests that hand out a mip buffer. They ask
    /// `xiaohu_gpu::mips` what lies at their buffer's address after it is
    /// freed, and that table is the process's: run together, one test's new
    /// buffer can be given the address another's has just left, which then
    /// reads as a buffer where the test expects the title's own memory.
    fn mip_buffers() -> std::sync::MutexGuard<'static, ()> {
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
        let _one = mip_buffers();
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
        let _one = mip_buffers();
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
        let _one = mip_buffers();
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

    #[test]
    fn coalesced_segment_groups_nearby_reads_and_respects_bounds() {
        let path_a = std::env::temp_dir().join(format!(
            "xiaohu-dstorage-coal-a-{}.bin",
            std::process::id()
        ));
        let path_b = std::env::temp_dir().join(format!(
            "xiaohu-dstorage-coal-b-{}.bin",
            std::process::id()
        ));
        let size = 128usize << 10;
        std::fs::write(&path_a, vec![0x11u8; size]).unwrap();
        std::fs::write(&path_b, vec![0x22u8; size]).unwrap();

        let sa = File::new_overlapped(std::fs::File::open(&path_a).unwrap(), None);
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
        coalesce_and_sort_segment(&mut off_reads, 0, true, false);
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

        coalesce_and_sort_segment(&mut reads, 0, true, true);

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

        drop(reads);
        release::<File>(file_a.cast());
        release::<File>(file_b.cast());
        std::fs::remove_file(&path_a).unwrap();
        std::fs::remove_file(&path_b).unwrap();
    }

    #[test]
    fn coalesced_read_serves_exact_bytes_concurrently_and_releases_budget() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;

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

    /// Runs one request with `lines` as the subscriber.
    fn run(lines: &Lines, request: &Request) -> Result<Served, HRESULT> {
        tracing::subscriber::with_default(lines.clone(), || {
            execute(request, Some(&Destination::Title), None)
        })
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
}
