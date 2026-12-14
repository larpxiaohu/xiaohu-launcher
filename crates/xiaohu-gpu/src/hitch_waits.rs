//! Per-hitch guest wait attribution for `XIAOHU_HITCH_WAITS` (alias
//! `VICTORY_HITCH_WAITS`, default OFF; active only when
//! `XIAOHU_HITCH_EXPLAIN` is also on).
//!
//! Accumulates per title present interval, for the title threads we can label
//! (`update`, `render`, `submit`, and `other`), the time spent blocked in
//! title-imported wait/sleep entry points and layer-visible fence/relay waits,
//! split by object kind (`event`, `fence_event`, `semaphore`, `mutant`,
//! `timer`, `condvar`, `address`, `sleep`, `other`), and retains the single
//! longest wait of the frame (plus the longest foreground wait when the
//! overall longest wait came from an `other` guest thread) with its kind,
//! duration, handle or address, caller RVA into the title image, and which
//! subsystem signalled it (`dstorage`, `file`, `fence`, `relay`, `unknown`).
//!
//! Cost rules:
//! - Off (default): wait hooks are not installed in `waits::module()`, and
//!   every non-hooked call site pays at most one relaxed atomic load.
//! - On: two timestamps per blocking call plus a few relaxed/atomic updates,
//!   zero heap allocations per call, and no OS mutex shared with the frame
//!   path (lock-free flat atomic counters + double-buffered longest-wait bank
//!   + fixed 256-slot lock-free signaller and handle-kind caches).
use std::cell::Cell;
use std::ffi::c_void;
use std::fmt::Write as _;
use std::hint::spin_loop;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::hitch_more::Role;

/// Labelled guest thread bucket for per-frame wait accumulation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum WaitThread {
    /// Title main / update thread (`Role::Update`).
    Update = 0,
    /// Title render thread (`Role::Render`).
    Render = 1,
    /// Title submit / present thread (`Role::Submit`).
    Submit = 2,
    /// Any other guest thread.
    Other = 3,
}

pub const WAIT_THREADS: usize = 4;

impl WaitThread {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Update => "update",
            Self::Render => "render",
            Self::Submit => "submit",
            Self::Other => "other",
        }
    }

    #[inline]
    pub const fn is_foreground(self) -> bool {
        !matches!(self, Self::Other)
    }

    #[inline]
    const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Update,
            1 => Self::Render,
            2 => Self::Submit,
            _ => Self::Other,
        }
    }

    #[inline]
    const fn from_role(role: Option<Role>) -> Self {
        match role {
            Some(Role::Update) => Self::Update,
            Some(Role::Render) => Self::Render,
            Some(Role::Submit) => Self::Submit,
            None => Self::Other,
        }
    }
}

/// Object kind for a blocked wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum WaitKind {
    Event = 0,
    FenceEvent = 1,
    Semaphore = 2,
    Mutant = 3,
    Timer = 4,
    CondVar = 5,
    Address = 6,
    Sleep = 7,
    Other = 8,
}

pub const WAIT_KINDS: usize = 9;

const ALL_WAIT_KINDS: [WaitKind; WAIT_KINDS] = [
    WaitKind::Event,
    WaitKind::FenceEvent,
    WaitKind::Semaphore,
    WaitKind::Mutant,
    WaitKind::Timer,
    WaitKind::CondVar,
    WaitKind::Address,
    WaitKind::Sleep,
    WaitKind::Other,
];

impl WaitKind {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Event => "event",
            Self::FenceEvent => "fence_event",
            Self::Semaphore => "semaphore",
            Self::Mutant => "mutant",
            Self::Timer => "timer",
            Self::CondVar => "condvar",
            Self::Address => "address",
            Self::Sleep => "sleep",
            Self::Other => "other",
        }
    }

    #[inline]
    const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Event,
            1 => Self::FenceEvent,
            2 => Self::Semaphore,
            3 => Self::Mutant,
            4 => Self::Timer,
            5 => Self::CondVar,
            6 => Self::Address,
            7 => Self::Sleep,
            _ => Self::Other,
        }
    }
}

/// Layer subsystem recorded as having signalled a waited handle or address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum WaitSignaller {
    Unknown = 0,
    Dstorage = 1,
    File = 2,
    Fence = 3,
    Relay = 4,
}

impl WaitSignaller {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Dstorage => "dstorage",
            Self::File => "file",
            Self::Fence => "fence",
            Self::Relay => "relay",
        }
    }

    #[inline]
    const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Dstorage,
            2 => Self::File,
            3 => Self::Fence,
            4 => Self::Relay,
            _ => Self::Unknown,
        }
    }
}

// ============================================================================
// Fixed lock-free handle/address -> signaller table & handle -> kind cache
// ============================================================================

const TABLE_SLOTS: usize = 256;
const TABLE_MASK: usize = TABLE_SLOTS - 1;
const TABLE_PROBE: usize = 4;

const SIGNALLER_TAG_SHIFT: u32 = 61;
const SIGNALLER_KEY_MASK: u64 = (1u64 << SIGNALLER_TAG_SHIFT) - 1;

const KIND_TAG_SHIFT: u32 = 60;
const KIND_KEY_MASK: u64 = (1u64 << KIND_TAG_SHIFT) - 1;

/// Minimum wait duration before an uncached kernel handle is queried once via
/// `NtQueryObject` to populate the handle-kind cache (10 us).
const CACHE_FILL_MIN_NS: u64 = 10_000;
/// Waits at or above this threshold always re-verify handle type via
/// `NtQueryObject` so recycled OS handles never misreport a long hitch (500 us).
const LONG_HANDLE_REQUERY_NS: u64 = 500_000;

#[inline]
fn hash_key(key: u64) -> usize {
    // Win32 handles are multiples of 4 and addresses are 4/8-byte aligned.
    let mut x = key >> 2;
    x ^= x >> 16;
    x = x.wrapping_mul(0x45d9_f3b5_u64);
    x ^= x >> 16;
    (x as usize) & TABLE_MASK
}

/// Fixed-size, lock-free table mapping a handle or address to the layer
/// subsystem that signalled it. Packs `(tag: 3 bits) | (key: 61 bits)` into
/// one `AtomicU64` so reads and writes are tear-free with zero locks.
struct SignallerTable {
    slots: [AtomicU64; TABLE_SLOTS],
}

impl SignallerTable {
    const fn new() -> Self {
        Self {
            slots: [const { AtomicU64::new(0) }; TABLE_SLOTS],
        }
    }

    #[inline]
    fn insert(&self, key: usize, by: WaitSignaller) {
        let raw = key as u64;
        if raw == 0 || by == WaitSignaller::Unknown || (raw & !SIGNALLER_KEY_MASK) != 0 {
            return;
        }
        let packed = (u64::from(by as u8) << SIGNALLER_TAG_SHIFT) | raw;
        let base = hash_key(raw);
        let mut first_empty = None;
        for p in 0..TABLE_PROBE {
            let idx = (base + p) & TABLE_MASK;
            let cur = self.slots[idx].load(Ordering::Relaxed);
            if cur == 0 {
                if first_empty.is_none() {
                    first_empty = Some(idx);
                }
            } else if (cur & SIGNALLER_KEY_MASK) == raw {
                self.slots[idx].store(packed, Ordering::Relaxed);
                return;
            }
        }
        let dst = first_empty.unwrap_or(base);
        self.slots[dst].store(packed, Ordering::Relaxed);
    }

    #[inline]
    fn lookup(&self, key: usize) -> WaitSignaller {
        let raw = key as u64;
        if raw == 0 || (raw & !SIGNALLER_KEY_MASK) != 0 {
            return WaitSignaller::Unknown;
        }
        let base = hash_key(raw);
        for p in 0..TABLE_PROBE {
            let idx = (base + p) & TABLE_MASK;
            let cur = self.slots[idx].load(Ordering::Relaxed);
            if cur != 0 && (cur & SIGNALLER_KEY_MASK) == raw {
                return WaitSignaller::from_u8((cur >> SIGNALLER_TAG_SHIFT) as u8);
            }
        }
        WaitSignaller::Unknown
    }
}

/// Fixed-size, lock-free cache of `NtQueryObject` handle classifications so
/// repeated waits on the same Win32 handle pay zero extra syscalls.
struct HandleKindCache {
    slots: [AtomicU64; TABLE_SLOTS],
}

impl HandleKindCache {
    const fn new() -> Self {
        Self {
            slots: [const { AtomicU64::new(0) }; TABLE_SLOTS],
        }
    }

    #[inline]
    fn insert(&self, handle: usize, kind: WaitKind) {
        let raw = handle as u64;
        if raw == 0 || (raw & !KIND_KEY_MASK) != 0 {
            return;
        }
        let tag = u64::from(kind as u8) + 1;
        let packed = (tag << KIND_TAG_SHIFT) | raw;
        let base = hash_key(raw);
        let mut first_empty = None;
        for p in 0..TABLE_PROBE {
            let idx = (base + p) & TABLE_MASK;
            let cur = self.slots[idx].load(Ordering::Relaxed);
            if cur == 0 {
                if first_empty.is_none() {
                    first_empty = Some(idx);
                }
            } else if (cur & KIND_KEY_MASK) == raw {
                self.slots[idx].store(packed, Ordering::Relaxed);
                return;
            }
        }
        let dst = first_empty.unwrap_or(base);
        self.slots[dst].store(packed, Ordering::Relaxed);
    }

    #[inline]
    fn lookup(&self, handle: usize) -> Option<WaitKind> {
        let raw = handle as u64;
        if raw == 0 || (raw & !KIND_KEY_MASK) != 0 {
            return None;
        }
        let base = hash_key(raw);
        for p in 0..TABLE_PROBE {
            let idx = (base + p) & TABLE_MASK;
            let cur = self.slots[idx].load(Ordering::Relaxed);
            if cur != 0 && (cur & KIND_KEY_MASK) == raw {
                let tag = (cur >> KIND_TAG_SHIFT) as u8;
                return tag.checked_sub(1).map(WaitKind::from_u8);
            }
        }
        None
    }
}

static SIGNALLERS: SignallerTable = SignallerTable::new();
static HANDLE_KINDS: HandleKindCache = HandleKindCache::new();

/// Records at signal time that `by` signalled `handle_or_addr`.
/// One relaxed atomic load when `XIAOHU_HITCH_WAITS` is off.
#[inline]
pub fn note_signalled(handle_or_addr: usize, by: WaitSignaller) {
    if !crate::perf_flags::hitch_waits() {
        return;
    }
    SIGNALLERS.insert(handle_or_addr, by);
}

/// Looks up which layer subsystem most recently signalled `handle_or_addr`.
#[inline]
pub fn lookup_signaller(handle_or_addr: usize) -> WaitSignaller {
    SIGNALLERS.lookup(handle_or_addr)
}

// ============================================================================
// NtQueryObject handle classification (stack-only, zero heap allocation)
// ============================================================================

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<UnicodeString>() == 16);

type NtQueryObjectFn =
    unsafe extern "system" fn(*mut c_void, u32, *mut c_void, u32, *mut u32) -> i32;

fn nt_query_object() -> Option<NtQueryObjectFn> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};

    static FN: OnceLock<Option<NtQueryObjectFn>> = OnceLock::new();
    *FN.get_or_init(|| {
        // SAFETY: `ntdll.dll` is permanently mapped in every Windows process.
        unsafe {
            let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
            if ntdll.is_null() {
                return None;
            }
            type Procedure = unsafe extern "system" fn() -> isize;
            GetProcAddress(ntdll, c"NtQueryObject".as_ptr().cast())
                .map(|p| std::mem::transmute::<Procedure, NtQueryObjectFn>(p))
        }
    })
}

fn eq_ascii_ignore_case_utf16(utf16: &[u16], ascii: &[u8]) -> bool {
    utf16.len() == ascii.len()
        && utf16
            .iter()
            .zip(ascii.iter())
            .all(|(&w, &b)| w <= 0x7F && (w as u8).eq_ignore_ascii_case(&b))
}

/// Maps a Windows kernel object type name (`OBJECT_TYPE_INFORMATION.TypeName`)
/// to our [`WaitKind`] without heap allocation.
pub(crate) fn parse_object_type_name(utf16: &[u16]) -> WaitKind {
    if eq_ascii_ignore_case_utf16(utf16, b"Event") {
        WaitKind::Event
    } else if eq_ascii_ignore_case_utf16(utf16, b"Semaphore") {
        WaitKind::Semaphore
    } else if eq_ascii_ignore_case_utf16(utf16, b"Mutant") {
        WaitKind::Mutant
    } else if eq_ascii_ignore_case_utf16(utf16, b"Timer")
        || eq_ascii_ignore_case_utf16(utf16, b"IRTimer")
    {
        WaitKind::Timer
    } else {
        WaitKind::Other
    }
}

fn query_handle_kind(handle: usize) -> WaitKind {
    const OBJECT_TYPE_INFORMATION: u32 = 2;
    if handle == 0 {
        return WaitKind::Other;
    }
    let Some(query) = nt_query_object() else {
        return WaitKind::Other;
    };
    // SAFETY: plain TEB last-error preservation.
    let saved_err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
    let mut buf = [0u64; 64]; // 512 bytes, 8-byte aligned stack buffer.
    let mut ret_len: u32 = 0;
    // SAFETY: valid aligned stack buffer; invalid handles cleanly return error NTSTATUS.
    let status = unsafe {
        query(
            handle as *mut c_void,
            OBJECT_TYPE_INFORMATION,
            buf.as_mut_ptr().cast(),
            std::mem::size_of_val(&buf) as u32,
            &mut ret_len,
        )
    };
    // SAFETY: restore caller's Win32 last-error.
    unsafe { windows_sys::Win32::Foundation::SetLastError(saved_err) };
    if status < 0 {
        return WaitKind::Other;
    }
    // SAFETY: first field of `PUBLIC_OBJECT_TYPE_INFORMATION` is `UNICODE_STRING TypeName`.
    let name = unsafe { &*buf.as_ptr().cast::<UnicodeString>() };
    let byte_len = usize::from(name.length);
    if name.buffer.is_null() || byte_len == 0 || !byte_len.is_multiple_of(2) {
        return WaitKind::Other;
    }
    let buf_start = buf.as_ptr() as usize;
    let buf_end = buf_start + std::mem::size_of_val(&buf);
    let ptr = name.buffer as usize;
    if ptr < buf_start || !ptr.is_multiple_of(2) || ptr.saturating_add(byte_len) > buf_end {
        return WaitKind::Other;
    }
    // SAFETY: `ptr..ptr+byte_len` is verified aligned and within `buf`.
    let utf16 = unsafe { std::slice::from_raw_parts(name.buffer, byte_len / 2) };
    parse_object_type_name(utf16)
}

/// Classifies a waited kernel `handle` into `(WaitKind, WaitSignaller)`.
/// Fence events are recognized from the lock-free signaller table with zero
/// syscalls; other handles hit the lock-free kind cache and only invoke
/// `NtQueryObject` once on cache miss (`>= 10 us`) or on long waits
/// (`>= 500 us`) to stay immune to OS handle reuse.
pub fn classify_handle(handle: usize, duration_ns: u64) -> (WaitKind, WaitSignaller) {
    let signaller = SIGNALLERS.lookup(handle);
    if signaller == WaitSignaller::Fence {
        return (WaitKind::FenceEvent, WaitSignaller::Fence);
    }
    if duration_ns >= LONG_HANDLE_REQUERY_NS {
        let kind = query_handle_kind(handle);
        HANDLE_KINDS.insert(handle, kind);
        return (kind, signaller);
    }
    if let Some(kind) = HANDLE_KINDS.lookup(handle) {
        return (kind, signaller);
    }
    if duration_ns >= CACHE_FILL_MIN_NS {
        let kind = query_handle_kind(handle);
        HANDLE_KINDS.insert(handle, kind);
        return (kind, signaller);
    }
    (WaitKind::Other, signaller)
}

// ============================================================================
// Per-thread cached role lookup (zero syscalls after first call on a thread)
// ============================================================================

thread_local! {
    static TLS_THREAD: Cell<(u32, u32, WaitThread)> = const { Cell::new((0, 0, WaitThread::Other)) };
}

#[inline]
fn current_tid_and_thread() -> (u32, WaitThread) {
    let epoch = crate::hitch_more::role_epoch();
    TLS_THREAD.with(|cell| {
        let (mut tid, cached_epoch, mut bucket) = cell.get();
        if tid == 0 {
            // SAFETY: no preconditions.
            tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        }
        if cached_epoch != epoch {
            bucket = WaitThread::from_role(crate::hitch_more::role_of_tid(tid));
            cell.set((tid, epoch, bucket));
        }
        (tid, bucket)
    })
}

// ============================================================================
// Lock-free per-frame accumulator and double-buffered longest-wait selector
// ============================================================================

/// Snapshot of the single longest wait in a frame (overall or foreground).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LongestWait {
    pub duration_ns: u64,
    pub handle_or_addr: u64,
    pub caller_rva: u64,
    pub tid: u32,
    pub thread: WaitThread,
    pub kind: WaitKind,
    pub signalled_by: WaitSignaller,
}

impl LongestWait {
    pub const EMPTY: Self = Self {
        duration_ns: 0,
        handle_or_addr: 0,
        caller_rva: 0,
        tid: 0,
        thread: WaitThread::Other,
        kind: WaitKind::Other,
        signalled_by: WaitSignaller::Unknown,
    };

    #[inline]
    pub const fn duration_us(self) -> u64 {
        self.duration_ns / 1_000
    }

    #[inline]
    pub const fn is_present(self) -> bool {
        self.duration_ns > 0
    }
}

#[inline]
const fn pack_meta(tid: u32, thread: WaitThread, kind: WaitKind, signalled_by: WaitSignaller) -> u64 {
    (tid as u64)
        | ((thread as u64) << 32)
        | ((kind as u64) << 40)
        | ((signalled_by as u64) << 48)
}

#[inline]
const fn unpack_meta(meta: u64) -> (u32, WaitThread, WaitKind, WaitSignaller) {
    (
        meta as u32,
        WaitThread::from_u8(((meta >> 32) & 0xFF) as u8),
        WaitKind::from_u8(((meta >> 40) & 0xFF) as u8),
        WaitSignaller::from_u8(((meta >> 48) & 0xFF) as u8),
    )
}

struct LongestSlot {
    max_ns: AtomicU64,
    handle_or_addr: AtomicU64,
    caller_rva: AtomicU64,
    meta: AtomicU64,
}

impl LongestSlot {
    const fn new() -> Self {
        Self {
            max_ns: AtomicU64::new(0),
            handle_or_addr: AtomicU64::new(0),
            caller_rva: AtomicU64::new(0),
            meta: AtomicU64::new(0),
        }
    }

    #[inline]
    fn write(&self, duration_ns: u64, handle_or_addr: u64, caller_rva: u64, meta: u64) {
        self.handle_or_addr.store(handle_or_addr, Ordering::Relaxed);
        self.caller_rva.store(caller_rva, Ordering::Relaxed);
        self.meta.store(meta, Ordering::Relaxed);
        self.max_ns.store(duration_ns, Ordering::Release);
    }

    fn read_and_clear(&self) -> LongestWait {
        let duration_ns = self.max_ns.swap(0, Ordering::Acquire);
        if duration_ns == 0 {
            return LongestWait::EMPTY;
        }
        let handle_or_addr = self.handle_or_addr.swap(0, Ordering::Relaxed);
        let caller_rva = self.caller_rva.swap(0, Ordering::Relaxed);
        let meta = self.meta.swap(0, Ordering::Relaxed);
        let (tid, thread, kind, signalled_by) = unpack_meta(meta);
        LongestWait {
            duration_ns,
            handle_or_addr,
            caller_rva,
            tid,
            thread,
            kind,
            signalled_by,
        }
    }
}

struct LongestBank {
    writing: AtomicBool,
    overall: LongestSlot,
    foreground: LongestSlot,
}

impl LongestBank {
    const fn new() -> Self {
        Self {
            writing: AtomicBool::new(false),
            overall: LongestSlot::new(),
            foreground: LongestSlot::new(),
        }
    }
}

/// Per-frame snapshot produced and cleared on each `present()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameSnapshot {
    pub(crate) us: [[u64; WAIT_KINDS]; WAIT_THREADS],
    pub(crate) longest: LongestWait,
    pub(crate) longest_fg: LongestWait,
}

/// Lock-free per-frame wait accumulator.
///
/// - Per-(thread, kind) blocked nanoseconds are flat `AtomicU64` counters
///   incremented with `fetch_add(Relaxed)` and cleared via `swap(0, Relaxed)`
///   on present.
/// - Longest-wait tracking uses two alternating banks indexed by a monotonic
///   `epoch` counter with Dekker-ordered handoff (`SeqCst` only on the rare
///   new-maximum path and once per present), so `present()` never shares an OS
///   mutex with guest threads and common non-record-breaking waits only do a
///   single relaxed max check.
pub(crate) struct WaitAccumulator {
    ns: [[AtomicU64; WAIT_KINDS]; WAIT_THREADS],
    epoch: AtomicU64,
    banks: [LongestBank; 2],
}

impl WaitAccumulator {
    pub(crate) const fn new() -> Self {
        Self {
            ns: [const { [const { AtomicU64::new(0) }; WAIT_KINDS] }; WAIT_THREADS],
            epoch: AtomicU64::new(0),
            banks: [LongestBank::new(), LongestBank::new()],
        }
    }

    #[inline]
    pub(crate) fn might_be_longest(&self, thread: WaitThread, duration_ns: u64) -> bool {
        if duration_ns == 0 {
            return false;
        }
        let e = self.epoch.load(Ordering::Acquire);
        let bank = &self.banks[(e & 1) as usize];
        duration_ns > bank.overall.max_ns.load(Ordering::Relaxed)
            || (thread.is_foreground()
                && duration_ns > bank.foreground.max_ns.load(Ordering::Relaxed))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record(
        &self,
        thread: WaitThread,
        tid: u32,
        kind: WaitKind,
        signalled_by: WaitSignaller,
        handle_or_addr: u64,
        caller_rva: u64,
        duration_ns: u64,
    ) {
        if duration_ns == 0 {
            return;
        }
        self.ns[thread as usize][kind as usize].fetch_add(duration_ns, Ordering::Relaxed);

        let is_fg = thread.is_foreground();
        for _ in 0..2 {
            let e = self.epoch.load(Ordering::Acquire);
            let bank = &self.banks[(e & 1) as usize];
            let beats_overall = duration_ns > bank.overall.max_ns.load(Ordering::Relaxed);
            let beats_fg =
                is_fg && duration_ns > bank.foreground.max_ns.load(Ordering::Relaxed);
            if !beats_overall && !beats_fg {
                return;
            }
            while bank
                .writing
                .compare_exchange_weak(false, true, Ordering::SeqCst, Ordering::Relaxed)
                .is_err()
            {
                spin_loop();
            }
            if self.epoch.load(Ordering::SeqCst) != e {
                bank.writing.store(false, Ordering::Release);
                continue;
            }
            let meta = pack_meta(tid, thread, kind, signalled_by);
            if duration_ns > bank.overall.max_ns.load(Ordering::Relaxed) {
                bank.overall
                    .write(duration_ns, handle_or_addr, caller_rva, meta);
            }
            if is_fg && duration_ns > bank.foreground.max_ns.load(Ordering::Relaxed) {
                bank.foreground
                    .write(duration_ns, handle_or_addr, caller_rva, meta);
            }
            bank.writing.store(false, Ordering::Release);
            return;
        }
    }

    pub(crate) fn take_frame(&self) -> FrameSnapshot {
        let us: [[u64; WAIT_KINDS]; WAIT_THREADS] = std::array::from_fn(|t| {
            std::array::from_fn(|k| self.ns[t][k].swap(0, Ordering::Relaxed) / 1_000)
        });
        let old_epoch = self.epoch.fetch_add(1, Ordering::SeqCst);
        let bank = &self.banks[(old_epoch & 1) as usize];
        while bank.writing.load(Ordering::SeqCst) {
            spin_loop();
        }
        let longest = bank.overall.read_and_clear();
        let longest_fg = bank.foreground.read_and_clear();
        FrameSnapshot {
            us,
            longest,
            longest_fg,
        }
    }
}

static ACCUM: WaitAccumulator = WaitAccumulator::new();

/// Fast check used by 4/5-argument wait hooks before capturing a caller RVA
/// via `RtlCaptureStackBackTrace`. Returns `false` immediately for non-record-
/// breaking waits (zero stack walk).
#[inline]
pub fn might_be_longest(duration_ns: u64) -> bool {
    if !crate::perf_flags::hitch_waits() {
        return false;
    }
    let (_, thread) = current_tid_and_thread();
    ACCUM.might_be_longest(thread, duration_ns)
}

/// Records a completed blocking wait of known `kind` and `signalled_by`.
/// One relaxed atomic load when `XIAOHU_HITCH_WAITS` is off.
#[inline]
pub fn record_wait(
    kind: WaitKind,
    signalled_by: WaitSignaller,
    handle_or_addr: usize,
    caller_rva: usize,
    elapsed: Duration,
) {
    if !crate::perf_flags::hitch_waits() {
        return;
    }
    let ns = elapsed.as_nanos().min(u64::MAX as u128) as u64;
    if ns == 0 {
        return;
    }
    let (tid, thread) = current_tid_and_thread();
    ACCUM.record(
        thread,
        tid,
        kind,
        signalled_by,
        handle_or_addr as u64,
        caller_rva as u64,
        ns,
    );
}

/// Records a completed kernel-handle wait, classifying `handle` into its
/// [`WaitKind`] and [`WaitSignaller`].
#[inline]
pub fn record_handle_wait(handle: usize, caller_rva: usize, elapsed: Duration) {
    if !crate::perf_flags::hitch_waits() {
        return;
    }
    let ns = elapsed.as_nanos().min(u64::MAX as u128) as u64;
    if ns == 0 {
        return;
    }
    let (kind, signalled_by) = classify_handle(handle, ns);
    let (tid, thread) = current_tid_and_thread();
    ACCUM.record(
        thread,
        tid,
        kind,
        signalled_by,
        handle as u64,
        caller_rva as u64,
        ns,
    );
}

/// RAII guard for timing a blocking wait inside layer code (e.g. null-event
/// fence waits and `fence_wait_detour`). One relaxed atomic load when off.
struct WaitScope {
    started: Instant,
    kind: WaitKind,
    signalled_by: WaitSignaller,
    handle_or_addr: usize,
    caller_rva: usize,
}

impl Drop for WaitScope {
    fn drop(&mut self) {
        record_wait(
            self.kind,
            self.signalled_by,
            self.handle_or_addr,
            self.caller_rva,
            self.started.elapsed(),
        );
    }
}

/// Enters a timed wait scope when `XIAOHU_HITCH_WAITS` is active; does
/// nothing after one relaxed atomic load when off.
#[inline]
#[must_use]
pub fn scope(
    kind: WaitKind,
    signalled_by: WaitSignaller,
    handle_or_addr: usize,
    caller_rva: usize,
) -> impl Sized {
    crate::perf_flags::hitch_waits().then(|| WaitScope {
        started: Instant::now(),
        kind,
        signalled_by,
        handle_or_addr,
        caller_rva,
    })
}

// ============================================================================
// Formatting and per-present logging
// ============================================================================

/// Formats non-zero per-kind blocked microseconds for one thread bucket, or
/// `"none"` when all kinds are zero.
pub(crate) fn format_thread_kinds(kind_us: &[u64; WAIT_KINDS]) -> String {
    let mut out = String::new();
    for kind in ALL_WAIT_KINDS {
        let us = kind_us[kind as usize];
        if us == 0 {
            continue;
        }
        if !out.is_empty() {
            out.push(',');
        }
        let _ = write!(out, "{}={us}", kind.as_str());
    }
    if out.is_empty() {
        out.push_str("none");
    }
    out
}

/// Formats the foreground longest-wait summary when the overall longest wait
/// belonged to an `other` guest thread.
pub(crate) fn format_fg_longest(overall: &LongestWait, fg: &LongestWait) -> String {
    if !fg.is_present() {
        return "none".to_owned();
    }
    if overall.is_present() && overall.thread.is_foreground() {
        return "same".to_owned();
    }
    format!(
        "{}(tid={}) {} {}us handle={:#x} rva={:#x} signalled_by={}",
        fg.thread.as_str(),
        fg.tid,
        fg.kind.as_str(),
        fg.duration_us(),
        fg.handle_or_addr,
        fg.caller_rva,
        fg.signalled_by.as_str(),
    )
}

/// Called once from [`crate::hitch::init`] when both `XIAOHU_HITCH_EXPLAIN`
/// and `XIAOHU_HITCH_WAITS` are enabled.
pub(crate) fn init() {
    tracing::info!(
        "hitch explainer waits: logging per-hitch blocked guest wait microseconds by thread and object kind (XIAOHU_HITCH_WAITS)"
    );
}

/// Called once per title present from [`crate::hitch::present`].
/// Off (default): one relaxed atomic load and immediate return.
pub(crate) fn present(frame: u64, _now: Instant, hitch: Option<Duration>) {
    if !crate::perf_flags::hitch_waits() {
        return;
    }
    let snap = ACCUM.take_frame();
    let Some(elapsed) = hitch else {
        return;
    };

    let update = format_thread_kinds(&snap.us[WaitThread::Update as usize]);
    let render = format_thread_kinds(&snap.us[WaitThread::Render as usize]);
    let submit = format_thread_kinds(&snap.us[WaitThread::Submit as usize]);
    let other_guest = format_thread_kinds(&snap.us[WaitThread::Other as usize]);
    let (longest_thread, longest_kind) = if snap.longest.is_present() {
        (snap.longest.thread.as_str(), snap.longest.kind.as_str())
    } else {
        ("none", "none")
    };
    let fg_longest = format_fg_longest(&snap.longest, &snap.longest_fg);

    tracing::info!(
        frame,
        frame_us = elapsed.as_micros() as u64,
        update = %update,
        render = %render,
        submit = %submit,
        other_guest = %other_guest,
        longest_us = snap.longest.duration_us(),
        longest_thread,
        longest_tid = snap.longest.tid,
        longest_kind,
        longest_handle = format_args!("{:#x}", snap.longest.handle_or_addr),
        longest_rva = format_args!("{:#x}", snap.longest.caller_rva),
        signalled_by = snap.longest.signalled_by.as_str(),
        fg_longest = %fg_longest,
        "hitch explainer waits: blocked guest wait microseconds by thread and object kind"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_frame_accumulation_splits_threads_and_kinds_and_resets() {
        let acc = WaitAccumulator::new();

        acc.record(
            WaitThread::Update,
            101,
            WaitKind::Semaphore,
            WaitSignaller::Unknown,
            0x104,
            0x12340,
            12_500_000, // 12,500 us
        );
        acc.record(
            WaitThread::Update,
            101,
            WaitKind::Sleep,
            WaitSignaller::Unknown,
            1,
            0x20000,
            2_000_000, // 2,000 us
        );
        acc.record(
            WaitThread::Render,
            202,
            WaitKind::FenceEvent,
            WaitSignaller::Fence,
            0x208,
            0x34560,
            25_000_000, // 25,000 us
        );
        acc.record(
            WaitThread::Render,
            202,
            WaitKind::FenceEvent,
            WaitSignaller::Fence,
            0x208,
            0x34560,
            5_000_000, // +5,000 us -> 30,000 us total
        );
        acc.record(
            WaitThread::Submit,
            303,
            WaitKind::CondVar,
            WaitSignaller::Relay,
            0x7fff_1000,
            0,
            3_400_000, // 3,400 us
        );
        acc.record(
            WaitThread::Other,
            404,
            WaitKind::Address,
            WaitSignaller::Dstorage,
            0x7fff_2000,
            0x44440,
            4_100_000, // 4,100 us
        );

        let snap = acc.take_frame();
        assert_eq!(snap.us[WaitThread::Update as usize][WaitKind::Semaphore as usize], 12_500);
        assert_eq!(snap.us[WaitThread::Update as usize][WaitKind::Sleep as usize], 2_000);
        assert_eq!(snap.us[WaitThread::Update as usize][WaitKind::Event as usize], 0);
        assert_eq!(snap.us[WaitThread::Render as usize][WaitKind::FenceEvent as usize], 30_000);
        assert_eq!(snap.us[WaitThread::Submit as usize][WaitKind::CondVar as usize], 3_400);
        assert_eq!(snap.us[WaitThread::Other as usize][WaitKind::Address as usize], 4_100);

        // Non-zero-only formatting omits zero kinds and prints "none" for empty threads.
        assert_eq!(
            format_thread_kinds(&snap.us[WaitThread::Update as usize]),
            "semaphore=12500,sleep=2000"
        );
        assert_eq!(
            format_thread_kinds(&snap.us[WaitThread::Render as usize]),
            "fence_event=30000"
        );
        assert_eq!(
            format_thread_kinds(&[0; WAIT_KINDS]),
            "none"
        );

        // Next frame starts completely clean.
        let empty = acc.take_frame();
        assert_eq!(empty.us, [[0; WAIT_KINDS]; WAIT_THREADS]);
        assert!(!empty.longest.is_present());
        assert!(!empty.longest_fg.is_present());
    }

    #[test]
    fn longest_wait_selects_strict_maximum_and_tracks_foreground_separately() {
        let acc = WaitAccumulator::new();

        // Shorter foreground wait first.
        acc.record(
            WaitThread::Update,
            10,
            WaitKind::Event,
            WaitSignaller::File,
            0x110,
            0x1000,
            15_000_000,
        );
        // Longer foreground wait beats it.
        acc.record(
            WaitThread::Render,
            20,
            WaitKind::FenceEvent,
            WaitSignaller::Fence,
            0x220,
            0x2000,
            42_000_000,
        );
        // Equal-duration wait does NOT overwrite existing longest.
        acc.record(
            WaitThread::Submit,
            30,
            WaitKind::Mutant,
            WaitSignaller::Unknown,
            0x330,
            0x3000,
            42_000_000,
        );
        // Even longer wait on an "other" guest thread becomes overall longest,
        // while foreground longest preserves the 42 ms Render wait.
        acc.record(
            WaitThread::Other,
            40,
            WaitKind::Timer,
            WaitSignaller::Unknown,
            0x440,
            0x4000,
            90_000_000,
        );

        let snap = acc.take_frame();
        assert_eq!(snap.longest.duration_us(), 90_000);
        assert_eq!(snap.longest.thread, WaitThread::Other);
        assert_eq!(snap.longest.tid, 40);
        assert_eq!(snap.longest.kind, WaitKind::Timer);
        assert_eq!(snap.longest.handle_or_addr, 0x440);
        assert_eq!(snap.longest.caller_rva, 0x4000);
        assert_eq!(snap.longest.signalled_by, WaitSignaller::Unknown);

        assert_eq!(snap.longest_fg.duration_us(), 42_000);
        assert_eq!(snap.longest_fg.thread, WaitThread::Render);
        assert_eq!(snap.longest_fg.tid, 20);
        assert_eq!(snap.longest_fg.kind, WaitKind::FenceEvent);
        assert_eq!(snap.longest_fg.handle_or_addr, 0x220);
        assert_eq!(snap.longest_fg.caller_rva, 0x2000);
        assert_eq!(snap.longest_fg.signalled_by, WaitSignaller::Fence);

        let fg_line = format_fg_longest(&snap.longest, &snap.longest_fg);
        assert!(fg_line.contains("render(tid=20)"));
        assert!(fg_line.contains("fence_event 42000us"));
        assert!(fg_line.contains("handle=0x220"));
        assert!(fg_line.contains("rva=0x2000"));
        assert!(fg_line.contains("signalled_by=fence"));

        // Second frame with a foreground longest reports "same" for fg_longest.
        acc.record(
            WaitThread::Submit,
            30,
            WaitKind::Sleep,
            WaitSignaller::Unknown,
            1,
            0x5555,
            8_000_000,
        );
        let snap2 = acc.take_frame();
        assert_eq!(snap2.longest.duration_us(), 8_000);
        assert_eq!(snap2.longest.thread, WaitThread::Submit);
        assert_eq!(snap2.longest_fg, snap2.longest);
        assert_eq!(format_fg_longest(&snap2.longest, &snap2.longest_fg), "same");
    }

    #[test]
    fn signaller_table_records_updates_and_ignores_invalid_keys() {
        let table = SignallerTable::new();
        assert_eq!(table.lookup(0), WaitSignaller::Unknown);
        assert_eq!(table.lookup(0x104), WaitSignaller::Unknown);

        table.insert(0x104, WaitSignaller::Fence);
        table.insert(0x208, WaitSignaller::File);
        table.insert(0x30c, WaitSignaller::Dstorage);
        table.insert(0x410, WaitSignaller::Relay);

        assert_eq!(table.lookup(0x104), WaitSignaller::Fence);
        assert_eq!(table.lookup(0x208), WaitSignaller::File);
        assert_eq!(table.lookup(0x30c), WaitSignaller::Dstorage);
        assert_eq!(table.lookup(0x410), WaitSignaller::Relay);

        // Recycled handle gets updated cleanly in place.
        table.insert(0x104, WaitSignaller::File);
        assert_eq!(table.lookup(0x104), WaitSignaller::File);

        // Pseudo-handles (top bits set) and zero are ignored safely.
        table.insert(usize::MAX, WaitSignaller::Fence);
        assert_eq!(table.lookup(usize::MAX), WaitSignaller::Unknown);
        table.insert(0, WaitSignaller::Fence);
        assert_eq!(table.lookup(0), WaitSignaller::Unknown);
    }

    #[test]
    fn handle_kind_cache_and_type_name_parser() {
        let cache = HandleKindCache::new();
        assert_eq!(cache.lookup(0x140), None);
        cache.insert(0x140, WaitKind::Semaphore);
        assert_eq!(cache.lookup(0x140), Some(WaitKind::Semaphore));
        cache.insert(0x140, WaitKind::Event);
        assert_eq!(cache.lookup(0x140), Some(WaitKind::Event));

        let to_u16 = |s: &str| -> Vec<u16> { s.encode_utf16().collect() };
        assert_eq!(parse_object_type_name(&to_u16("Event")), WaitKind::Event);
        assert_eq!(parse_object_type_name(&to_u16("Semaphore")), WaitKind::Semaphore);
        assert_eq!(parse_object_type_name(&to_u16("Mutant")), WaitKind::Mutant);
        assert_eq!(parse_object_type_name(&to_u16("Timer")), WaitKind::Timer);
        assert_eq!(parse_object_type_name(&to_u16("IRTimer")), WaitKind::Timer);
        assert_eq!(parse_object_type_name(&to_u16("Thread")), WaitKind::Other);
        assert_eq!(parse_object_type_name(&[]), WaitKind::Other);
    }

    #[test]
    fn nt_query_object_classifies_real_win32_sync_handles() {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::System::Threading::{
            CreateEventW, CreateMutexW, CreateWaitableTimerExW, TIMER_ALL_ACCESS,
        };

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn CreateSemaphoreW(
                attrs: *const c_void,
                initial: i32,
                max: i32,
                name: *const u16,
            ) -> HANDLE;
        }

        // SAFETY: create and immediately close test-owned sync handles.
        unsafe {
            let ev = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
            assert!(!ev.is_null());
            assert_eq!(query_handle_kind(ev as usize), WaitKind::Event);
            CloseHandle(ev);

            let sem = CreateSemaphoreW(std::ptr::null(), 0, 1, std::ptr::null());
            assert!(!sem.is_null());
            assert_eq!(query_handle_kind(sem as usize), WaitKind::Semaphore);
            CloseHandle(sem);

            let mutx = CreateMutexW(std::ptr::null(), 0, std::ptr::null());
            assert!(!mutx.is_null());
            assert_eq!(query_handle_kind(mutx as usize), WaitKind::Mutant);
            CloseHandle(mutx);

            let tmr = CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                0,
                TIMER_ALL_ACCESS,
            );
            assert!(!tmr.is_null());
            assert_eq!(query_handle_kind(tmr as usize), WaitKind::Timer);
            CloseHandle(tmr);
        }
    }
}
