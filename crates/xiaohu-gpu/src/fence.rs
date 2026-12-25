//! Fences: a 64-bit value and the events waiting for it. Nothing runs on a
//! GPU yet, so only signals (the title's, later our queues') move one.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock, RwLockWriteGuard};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::object::{self, FENCE, HRESULT, Iid, Object, S_OK, Table, This, guid};
use crate::resource::PAGEABLE_IIDS;

mod diag;

pub(crate) const FENCE_IIDS: [Iid; 4] = [
    guid(
        0x0a753dcf,
        0xc4d8,
        0x4b91,
        [0xad, 0xf6, 0xbe, 0x5a, 0x60, 0xd9, 0x5a, 0x76],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Fence {
    object: Object,
    /// Titles also read it straight from memory, at the fence's GPU
    /// address.
    value: AtomicU64,
    flags: u32,
    /// Registration and publication of each signal share this lock.
    waiters: Mutex<Vec<(u64, Completion)>>,
    /// Signalled whenever [`set`] publishes a new fence value so null-event
    /// blocking callers of `SetEventOnCompletion` wake without lost signals.
    changed: Condvar,
    diagnostic: Option<Box<diag::Publication>>,
    /// Null-event callers inside the wait on `changed`, so tests can tell
    /// when a waiter has blocked. Changed only while holding `waiters`.
    #[cfg(test)]
    blocked: std::sync::atomic::AtomicUsize,
}

enum Completion {
    Event(usize),
    // The relay can publish several signals before the helper or a sleeping
    // thread runs. A rewind must not undo an earlier signal for this wait.
    Threshold(Arc<OnceLock<()>>),
}

/// One pending queue or null-event wait, retaining its fence until consumed.
pub(crate) struct FenceWait {
    /// The fence whose value can also be written directly by a list.
    pub(crate) fence: FenceRef,
    /// The value requested by this wait.
    pub(crate) target: u64,
    reached: Arc<OnceLock<()>>,
}

impl FenceWait {
    /// Register before settling or draining. A wait behind queued work must
    /// still take its place in line even if the current value is high enough.
    pub(crate) fn register(this: This, target: u64, behind_work: bool) -> Option<Self> {
        let fence = fence(this);
        let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
        // Acquire pairs with the Release in set, including the immediate case.
        if !behind_work && fence.value.load(Ordering::Acquire) >= target {
            return None;
        }
        let reached = Arc::new(OnceLock::new());
        waiters.push((target, Completion::Threshold(Arc::clone(&reached))));
        Some(Self {
            fence: FenceRef::retain(this),
            target,
            reached,
        })
    }

    /// A signal reached the target, or a bottom-of-pipe write meets it now.
    pub(crate) fn met(&self) -> bool {
        value(self.fence.as_this()) >= self.target || self.reached.get().is_some()
    }
}

impl Drop for FenceWait {
    fn drop(&mut self) {
        // A signal removes its own registrations. A direct write, forced
        // present or queue destruction can finish a wait without a signal.
        if self.reached.get().is_none() {
            let fence = fence(self.fence.as_this());
            let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
            waiters.retain(|(_, w)| {
                !matches!(w, Completion::Threshold(r) if Arc::ptr_eq(r, &self.reached))
            });
        }
    }
}

fn fence<'a>(this: This) -> &'a Fence {
    // SAFETY: called from fence methods only.
    unsafe { &*this.cast::<Fence>() }
}

pub(crate) extern "system" fn create(
    _: This,
    initial: u64,
    flags: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    tracing::debug!(initial, flags, "fence: made");
    let fence = Box::new(Fence {
        object: Object::new(&FUNCTIONS),
        value: AtomicU64::new(initial),
        flags,
        waiters: Mutex::new(Vec::new()),
        changed: Condvar::new(),
        diagnostic: diag::enabled().then(Box::default),
        #[cfg(test)]
        blocked: std::sync::atomic::AtomicUsize::new(0),
    });
    let hr = object::hand_out(FENCE, fence, iid, &FENCE_IIDS, out);
    if hr == S_OK && crate::perf_flags::fence_wake_direct() {
        // SAFETY: `hand_out` wrote the live `Fence` pointer to `out` on `S_OK`.
        register_live_fence(unsafe { *out });
    }
    hr
}

/// Live `Fence` registry mapping `(&fence.value as usize) -> fence_ptr`, populated
/// when `XIAOHU_FENCE_WAKE_DIRECT` is enabled so bottom-of-pipe GPU memory writes
/// into a fence's GPU address wake `WaitOnAddress`, `Condvar`, and event waiters.
static LIVE_FENCES: OnceLock<RwLock<HashMap<usize, usize>>> = OnceLock::new();
static LIVE_FENCE_COUNT: AtomicUsize = AtomicUsize::new(0);
static FENCE_ADDR_LO: AtomicUsize = AtomicUsize::new(usize::MAX);
static FENCE_ADDR_HI: AtomicUsize = AtomicUsize::new(0);
static WRITE_WAKES: AtomicU64 = AtomicU64::new(0);

/// Lock-free table of aligned 8-byte addresses currently awaited in
/// `fence_wait_detour` (`WaitOnAddress`), ensuring `Written::write` wakes
/// active waiters even for addresses not backed by a registered `Fence`.
const ACTIVE_WAITER_SLOTS: usize = 32;
static ACTIVE_WAITERS: [AtomicUsize; ACTIVE_WAITER_SLOTS] =
    [const { AtomicUsize::new(0) }; ACTIVE_WAITER_SLOTS];
static ACTIVE_WAITER_COUNT: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_WAITER_OVERFLOW: AtomicUsize = AtomicUsize::new(0);

fn live_fences() -> &'static RwLock<HashMap<usize, usize>> {
    LIVE_FENCES.get_or_init(|| RwLock::new(HashMap::new()))
}

fn register_live_fence(this: This) {
    let addr = (&raw const fence(this).value) as usize;
    let mut map = live_fences().write().unwrap_or_else(|e| e.into_inner());
    if map.insert(addr, this as usize).is_none() {
        FENCE_ADDR_LO.fetch_min(addr, Ordering::Release);
        FENCE_ADDR_HI.fetch_max(addr, Ordering::Release);
        LIVE_FENCE_COUNT.fetch_add(1, Ordering::Release);
    }
}

fn unregister_live_fence(this: This) -> Option<RwLockWriteGuard<'static, HashMap<usize, usize>>> {
    if LIVE_FENCE_COUNT.load(Ordering::Acquire) == 0 {
        return None;
    }
    let mut map = live_fences().write().unwrap_or_else(|e| e.into_inner());
    let addr = (&raw const fence(this).value) as usize;
    if map.remove(&addr).is_some() {
        LIVE_FENCE_COUNT.fetch_sub(1, Ordering::Release);
    }
    Some(map)
}

/// RAII guard registering an aligned address currently blocked in `WaitOnAddress`.
pub struct AddressWaiterGuard {
    slot: Option<usize>,
}

impl Drop for AddressWaiterGuard {
    fn drop(&mut self) {
        if let Some(slot) = self.slot {
            ACTIVE_WAITERS[slot].store(0, Ordering::Release);
        } else {
            ACTIVE_WAITER_OVERFLOW.fetch_sub(1, Ordering::Release);
        }
        ACTIVE_WAITER_COUNT.fetch_sub(1, Ordering::Release);
    }
}

/// Registers `addr` as actively awaited in `WaitOnAddress` until the returned
/// guard is dropped. Call with `SeqCst` ordering before re-reading `*addr`.
pub fn register_address_waiter(addr: usize) -> AddressWaiterGuard {
    ACTIVE_WAITER_COUNT.fetch_add(1, Ordering::SeqCst);
    let mut claimed = None;
    for (idx, entry) in ACTIVE_WAITERS.iter().enumerate() {
        if entry
            .compare_exchange(0, addr, Ordering::SeqCst, Ordering::Relaxed)
            .is_ok()
        {
            claimed = Some(idx);
            break;
        }
    }
    if claimed.is_none() {
        ACTIVE_WAITER_OVERFLOW.fetch_add(1, Ordering::SeqCst);
    }
    AddressWaiterGuard { slot: claimed }
}

/// Total bottom-of-pipe GPU memory writes that woke a registered live fence.
pub fn write_wakes() -> u64 {
    WRITE_WAKES.load(Ordering::Relaxed)
}

/// Whether both `WaitOnAddress` and `WakeByAddressAll` are resolved on this OS.
pub fn has_wait_on_address() -> bool {
    let api = address_wait();
    api.wait.is_some() && api.wake.is_some()
}

/// Wakes any live `Fence` or active `WaitOnAddress` waiter overlapping `[at..at+bytes)`
/// after a bottom-of-pipe memory write has stored its value with `SeqCst` visibility.
pub(crate) fn notify_memory_write(at: usize, bytes: usize) {
    if bytes == 0 {
        return;
    }
    let end = at.saturating_add(bytes);
    if LIVE_FENCE_COUNT.load(Ordering::Acquire) != 0 {
        let lo = FENCE_ADDR_LO.load(Ordering::Acquire);
        let hi = FENCE_ADDR_HI.load(Ordering::Acquire).saturating_add(8);
        if end > lo && at < hi {
            let mut ready_events: Vec<usize> = Vec::new();
            let mut reached_fences: Vec<(usize, u64)> = Vec::new();
            {
                let map = live_fences().read().unwrap_or_else(|e| e.into_inner());
                let first = at & !7;
                let last = end.saturating_sub(1) & !7;
                let mut slot = first;
                loop {
                    if let Some(&ptr) = map.get(&slot) {
                        let f = fence(ptr as This);
                        let current = {
                            let mut waiters = f.waiters.lock().unwrap_or_else(|e| e.into_inner());
                            let current = f.value.load(Ordering::SeqCst);
                            wake_address((&raw const f.value).cast());
                            waiters.retain(|(wanted, completion)| {
                                if *wanted > current {
                                    return true;
                                }
                                match completion {
                                    Completion::Event(event) => ready_events.push(*event),
                                    Completion::Threshold(reached) => {
                                        let _ = reached.set(());
                                    }
                                }
                                false
                            });
                            current
                        };
                        f.changed.notify_all();
                        reached_fences.push((ptr, current));
                        WRITE_WAKES.fetch_add(1, Ordering::Relaxed);
                    }
                    if slot == last {
                        break;
                    }
                    slot = slot.wrapping_add(8);
                }
            }
            for event in ready_events {
                set_event(event);
                #[cfg(feature = "diagnostics")]
                crate::copystat::fence_set(event);
            }
            for (ptr, current) in reached_fences {
                crate::framewaits::reached(ptr, current);
            }
        }
    }
    if ACTIVE_WAITER_COUNT.load(Ordering::SeqCst) != 0 {
        if ACTIVE_WAITER_OVERFLOW.load(Ordering::SeqCst) != 0 {
            let first = at & !7;
            let last = end.saturating_sub(1) & !7;
            let mut slot = first;
            loop {
                wake_address(slot as *const c_void);
                if slot == last {
                    break;
                }
                slot = slot.wrapping_add(8);
            }
        } else {
            for entry in &ACTIVE_WAITERS {
                let w = entry.load(Ordering::SeqCst);
                if w != 0 && at < w.saturating_add(8) && end > w {
                    wake_address(w as *const c_void);
                }
            }
        }
    }
}

fn set_event(event: usize) {
    crate::hitch_waits::note_signalled(event, crate::hitch_waits::WaitSignaller::Fence);
    // SAFETY: the title passed an event handle.
    unsafe { windows_sys::Win32::System::Threading::SetEvent(event as *mut c_void) };
}

type WakeAddress = unsafe extern "system" fn(*const c_void);
type WaitAddress = unsafe extern "system" fn(*const c_void, *const c_void, usize, u32) -> i32;

struct AddressWait {
    wake: Option<WakeAddress>,
    wait: Option<WaitAddress>,
}

fn address_wait() -> &'static AddressWait {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};

    static API: OnceLock<AddressWait> = OnceLock::new();
    API.get_or_init(|| {
        let name = windows::core::w!("api-ms-win-core-synch-l1-2-0.dll");
        // SAFETY: NUL-terminated library and procedure names. A loaded
        // API set remains available for the life of the process.
        unsafe {
            let mut module = GetModuleHandleW(name.as_ptr());
            if module.is_null() {
                module = LoadLibraryW(name.as_ptr());
            }
            if module.is_null() {
                return AddressWait { wake: None, wait: None };
            }
            type Procedure = unsafe extern "system" fn() -> isize;
            AddressWait {
                wake: GetProcAddress(module, c"WakeByAddressAll".as_ptr().cast())
                    .map(|proc| std::mem::transmute::<Procedure, WakeAddress>(proc)),
                wait: GetProcAddress(module, c"WaitOnAddress".as_ptr().cast())
                    .map(|proc| std::mem::transmute::<Procedure, WaitAddress>(proc)),
            }
        }
    })
}

pub(crate) fn wake_address(addr: *const c_void) {
    crate::hitch_waits::note_signalled(addr as usize, crate::hitch_waits::WaitSignaller::Fence);
    if let Some(wake) = address_wait().wake {
        // SAFETY: the live address is a key for waking blocked threads.
        unsafe { wake(addr) };
    }
}

fn address_wait_result(woken: i32, error: impl FnOnce() -> u32) -> Result<bool, u32> {
    if woken != 0 {
        return Ok(true);
    }
    match error() {
        windows_sys::Win32::Foundation::ERROR_TIMEOUT => Ok(false),
        code => Err(code),
    }
}

/// Returns true on a wake, false on timeout, or the Win32 error if waiting
/// failed. Callers must recheck the value even after a successful wake.
///
/// # Safety
///
/// `addr` and `cmp` must be valid, readable, and properly aligned for `size`
/// bytes for the full duration of the call, and `size` must be one of the
/// widths accepted by `WaitOnAddress` (1, 2, 4, or 8 bytes).
pub unsafe fn wait_on_address(addr: *const c_void, cmp: *const c_void, size: usize, timeout_ms: u32) -> Result<bool, u32> {
    use windows_sys::Win32::Foundation::{ERROR_PROC_NOT_FOUND, GetLastError};
    let wait = address_wait().wait.ok_or(ERROR_PROC_NOT_FOUND)?;
    // SAFETY: the caller passes live equally sized values. Read this thread's
    // last error immediately on failure, before making any other OS call.
    unsafe { address_wait_result(wait(addr, cmp, size, timeout_ms), || GetLastError()) }
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(
        FENCE,
        iid,
        object::is(iid, &FENCE_IIDS).then_some(this),
        out,
    )
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed_held::<Fence, _>(this, || unregister_live_fence(this))
}
/// Retains a COM reference to a live [`Fence`] while held by a queue or wait.
pub(crate) struct FenceRef(usize);

impl FenceRef {
    /// Retains an additional COM reference to `this` (a live [`Fence`]).
    pub(crate) fn retain(this: This) -> Self {
        object::add_ref(this);
        Self(this as usize)
    }

    pub(crate) fn as_this(&self) -> This {
        self.0 as This
    }

    pub(crate) fn addr(&self) -> usize {
        self.0
    }
}

impl Drop for FenceRef {
    fn drop(&mut self) {
        release(self.as_this());
    }
}

/// `XIAOHU_SIGNAL_FENCE_REF` (alias `VICTORY_SIGNAL_FENCE_REF`; default ON,
/// `0` turns it off): a queue signal held behind a wait ([`crate::queue`]'s
/// `Held::Signal`) or behind submissions not waited for (`crate::host`'s
/// `Late::Signal`) keeps a reference to its fence until it is set, as a
/// D3D12 queue does. Without it the signal named the fence by address only:
/// a title that released the fence before the signal landed (legal, and
/// what a world's teardown at a reload may do) had the signal written into
/// freed memory (heap corruption, a crash some time later).
pub(crate) fn signal_fence_ref() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_alias(
        &ON,
        "XIAOHU_SIGNAL_FENCE_REF",
        "VICTORY_SIGNAL_FENCE_REF",
        "pending queue signals hold their fence",
    )
}

/// Signals that took a reference ([`SignalFence::retain`]): the first says so.
static SIGNAL_REFS: AtomicU64 = AtomicU64::new(0);

/// The fence a pending queue signal sets: its address, and (with
/// [`signal_fence_ref`]) a COM reference held until the signal is dropped,
/// after it was set or with the queue that held it.
#[derive(Debug)]
pub(crate) struct SignalFence {
    addr: usize,
    owned: bool,
}

impl SignalFence {
    /// Names `this` (a live [`Fence`]) and, with [`signal_fence_ref`],
    /// retains it.
    pub(crate) fn retain(this: usize) -> Self {
        let owned = this != 0 && signal_fence_ref();
        if owned {
            object::add_ref(this as This);
            if SIGNAL_REFS.fetch_add(1, Ordering::Relaxed) == 0 {
                tracing::info!(
                    "fences: pending queue signals hold a reference to their fence until set (XIAOHU_SIGNAL_FENCE_REF)"
                );
            }
        }
        Self { addr: this, owned }
    }

    /// A signal naming an address only (tests: no fence object there).
    #[cfg(test)]
    pub(crate) fn unowned(addr: usize) -> Self {
        Self { addr, owned: false }
    }

    /// The fence's address.
    pub(crate) fn addr(&self) -> usize {
        self.addr
    }
}

/// Pending signals that held the LAST reference to their fence: the title
/// had released it before the signal was set. Each was a write into freed
/// memory before `XIAOHU_SIGNAL_FENCE_REF`.
static SIGNAL_LAST_HOLDER: AtomicU64 = AtomicU64::new(0);

impl Drop for SignalFence {
    fn drop(&mut self) {
        if self.owned && release(self.addr as This) == 0 {
            let n = SIGNAL_LAST_HOLDER.fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 4 || n.is_power_of_two() {
                tracing::warn!(
                    count = n,
                    fence = format_args!("{:#x}", self.addr),
                    "fences: the title released a fence while a queue signal of it was pending; the signal kept it \
                     alive until set (XIAOHU_SIGNAL_FENCE_REF; before 3.4.1 a write into freed memory)"
                );
            }
        }
    }
}

/// The title's call: the value.
extern "system" fn completed(this: This) -> u64 {
    let _zone = xiaohu_tracy::zone_fine!("fence: completed value");
    fence(this).observe(0, "poll")
}
/// The value, for the layer's own looks.
pub(crate) fn value(this: This) -> u64 {
    fence(this).value.load(Ordering::Acquire)
}
pub(crate) fn queue_observation(this: This, target: u64) -> u64 {
    fence(this).observe(target, "queue_wait")
}

pub(crate) use diag::{clock_ns, enabled as diagnostics_enabled, report};

impl Fence {
    fn observe(&self, target: u64, consumer: &'static str) -> u64 {
        let Some(publication) = &self.diagnostic else {
            return self.value.load(Ordering::Acquire);
        };
        publication.observe(&self.value, target, consumer, self as *const Fence as usize)
    }
}

/// Blocks until `this`'s value reaches at least `target` (`SetEventOnCompletion`
/// with a null event handle). Registers a `FenceWait` before `settle` so a
/// settle that reaches and rewinds the fence still satisfies this wait; a true
/// result from `settle` means it already observed the target.
fn wait_null_event_with(this: This, target: u64, settle: impl FnOnce() -> bool) -> HRESULT {
    let fence = fence(this);
    if fence.observe(target, "null_wait") >= target {
        return S_OK;
    }
    let Some(wait) = FenceWait::register(this, target, false) else {
        return S_OK;
    };
    let _trace = crate::slowtrace::Kind::Fence.enter();
    let _hitch = crate::hitch::Kind::FenceWait.enter();
    let _wait_hitch = crate::hitch_waits::scope(
        crate::hitch_waits::WaitKind::FenceEvent,
        crate::hitch_waits::WaitSignaller::Fence,
        (&raw const fence.value) as usize,
        0,
    );
    if settle() {
        return S_OK;
    }
    let waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(test)]
    fence.blocked.fetch_add(1, Ordering::Relaxed);
    let waiters = fence
        .changed
        .wait_while(waiters, |_| !(fence.observe(target, "null_wait") >= target || wait.met()))
        .unwrap_or_else(|e| e.into_inner());
    #[cfg(test)]
    fence.blocked.fetch_sub(1, Ordering::Relaxed);
    drop(waiters);
    S_OK
}

/// `XIAOHU_TARGETED_FENCE_WAIT` (default on; `0` turns it off): a fence wait
/// whose signal is already queued behind the flights waits for that signal
/// instead of settling every late submission first.
pub(crate) fn targeted_wait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool(&ON, "XIAOHU_TARGETED_FENCE_WAIT", "wait for the queued title fence signal")
}

/// `XIAOHU_FENCE_WAIT_IN_HAND` (alias `VICTORY_FENCE_WAIT_IN_HAND`, default
/// on): a wait whose signal the relay already holds in hand waits for that
/// signal too, instead of settling every newer flight with the submission lock
/// held. A signal is in hand only until just before it is published
/// (`crate::host::land_signal`).
pub(crate) fn wait_in_hand() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_alias(
        &ON,
        "XIAOHU_FENCE_WAIT_IN_HAND",
        "VICTORY_FENCE_WAIT_IN_HAND",
        "wait for the title fence signal the relay holds in hand",
    )
}

pub(crate) fn fence_settle_recheck() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off(
        &ON, "XIAOHU_FENCE_SETTLE_RECHECK", "recheck title fence before draining flights",
    )
}

extern "system" fn set_event_on_completion(this: This, value: u64, event: *mut c_void) -> HRESULT {
    let _zone = xiaohu_tracy::zone!("fence: SetEventOnCompletion");
    if event.is_null() {
        let fence = fence(this);
        let direct = crate::perf_flags::fence_wake_direct();
        return wait_null_event_with(this, value, || {
            // With submissions sent to the card and not waited for
            // (`crate::host::late`) the signal may be behind them: settle
            // them without holding `fence.waiters` before blocking.
            if direct {
                if !crate::host::late() {
                    return false;
                }
                if targeted_wait()
                    && crate::host::signal_pending_direct(
                        this as usize,
                        (&raw const fence.value) as usize,
                        value,
                    )
                {
                    return false;
                }
                if fence.value.load(Ordering::Acquire) >= value {
                    return true;
                }
                return crate::host::settle_unless_fence_reached(|| {
                    fence.value.load(Ordering::Acquire) >= value
                });
            }
            if crate::host::late() && !(targeted_wait() && crate::host::signal_pending(this as usize, value, wait_in_hand())) {
                if fence_settle_recheck() {
                    return crate::host::settle_unless_fence_reached(|| fence.value.load(Ordering::Acquire) >= value);
                }
                crate::host::settle_for_fence();
            }
            false
        });
    }
    let fence = fence(this);
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    crate::hitch_waits::note_signalled(event as usize, crate::hitch_waits::WaitSignaller::Fence);
    if fence.observe(value, "event_request") >= value {
        set_event(event as usize);
        return S_OK;
    }
    waiters.push((value, Completion::Event(event as usize)));
    #[cfg(feature = "diagnostics")]
    crate::copystat::fence_asked(event as usize);
    S_OK
}
/// Moves the fence to `value` and sets the events that waited for it.
pub(crate) fn set(this: This, value: u64) {
    publish(this, value, None);
}

pub(crate) fn publish(this: This, value: u64, observed: Option<u64>) {
    publish_with(this, value, observed, crate::perf_flags::fence_wake_direct());
}

fn publish_with(this: This, value: u64, observed: Option<u64>, direct: bool) {
    let fence = fence(this);
    if direct {
        let mut ready_events: Vec<usize> = Vec::new();
        {
            let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(publication) = &fence.diagnostic {
                publication.publish_ordered(&fence.value, value, observed, Ordering::SeqCst);
            } else {
                fence.value.store(value, Ordering::SeqCst);
            }
            wake_address((&raw const fence.value).cast());
            waiters.retain(|(wanted, completion)| {
                if *wanted > value {
                    return true;
                }
                match completion {
                    Completion::Event(event) => ready_events.push(*event),
                    Completion::Threshold(reached) => {
                        let _ = reached.set(());
                    }
                }
                false
            });
        }
        fence.changed.notify_all();
        for event in ready_events {
            set_event(event);
            #[cfg(feature = "diagnostics")]
            crate::copystat::fence_set(event);
        }
        crate::framewaits::reached(this as usize, value);
        return;
    }
    let mut waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
    publish_locked(this, value, observed, &mut waiters);
    drop(waiters);
    fence.changed.notify_all();
}

// The caller holds this fence's waiters lock until publication is complete.
fn publish_locked(this: This, value: u64, observed: Option<u64>, waiters: &mut Vec<(u64, Completion)>) {
    let fence = fence(this);
    // Release publishes work preceding this signal to Acquire readers of value.
    if let Some(publication) = &fence.diagnostic {
        publication.publish(&fence.value, value, observed);
    } else {
        fence.value.store(value, Ordering::Release);
    }
    wake_address((&raw const fence.value).cast());
    crate::framewaits::reached(this as usize, value);
    waiters.retain(|(wanted, completion)| {
        if *wanted > value {
            return true;
        }
        match completion {
            Completion::Event(event) => {
                set_event(*event);
                #[cfg(feature = "diagnostics")]
                crate::copystat::fence_set(*event);
            }
            Completion::Threshold(reached) => {
                let _ = reached.set(());
            }
        }
        false
    });
}
pub(crate) extern "system" fn signal(this: This, value: u64) -> HRESULT {
    set(this, value);
    // A queue may have waited for it: what it held runs now.
    crate::queue::release_held(crate::queue::Releaser::Fence);
    S_OK
}

extern "system" fn creation_flags(this: This) -> u32 {
    fence(this).flags
}
/// Where the value lives (GPU addresses are CPU addresses).
extern "system" fn gpu_address(this: This) -> u64 {
    (&raw const fence(this).value) as u64
}

/// IUnknown 3, object 4, device child 1, fence 3, fence 1 (2, a console
/// one among them).
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<FENCE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = completed as *const (); // 0x40
    f[9] = set_event_on_completion as *const (); // 0x48
    f[10] = signal as *const (); // 0x50
    f[11] = creation_flags as *const (); // 0x58
    f[12] = gpu_address as *const (); // 0x60
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    #[test]
    fn address_wait_retries_only_timeouts_and_wakes() {
        use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, ERROR_TIMEOUT};
        assert_eq!(address_wait_result(1, || unreachable!()), Ok(true));
        assert_eq!(address_wait_result(0, || ERROR_TIMEOUT), Ok(false));
        assert_eq!(address_wait_result(0, || ERROR_INVALID_PARAMETER), Err(ERROR_INVALID_PARAMETER));
        assert_eq!(address_wait_result(0, || 0), Err(0));
    }

    struct TestFence(This);
    // SAFETY: `Fence` synchronizes all mutable fields via atomics, `Mutex`, and `Condvar`.
    unsafe impl Send for TestFence {}
    unsafe impl Sync for TestFence {}

    impl TestFence {
        fn new(initial: u64) -> Self {
            let mut out: This = std::ptr::null();
            let hr = create(std::ptr::null(), initial, 0, &FENCE_IIDS[0], &mut out);
            assert_eq!(hr, S_OK);
            assert!(!out.is_null());
            Self(out)
        }

        fn ptr(&self) -> This {
            self.0
        }

        /// Waits until exactly `count` null-event callers are blocked in the
        /// fence's wait. Read under `waiters`, which a caller holds from
        /// counting itself until the wait releases it, so each one counted
        /// is waiting on `changed`. The first such call makes the host
        /// device first (see [`HANG_GUARD`]).
        fn wait_until_blocked(&self, count: usize) {
            let fence = fence(self.0);
            let start = std::time::Instant::now();
            loop {
                let waiters = fence.waiters.lock().unwrap_or_else(|e| e.into_inner());
                let blocked = fence.blocked.load(Ordering::Relaxed);
                drop(waiters);
                if blocked == count {
                    return;
                }
                assert!(
                    start.elapsed() < HANG_GUARD,
                    "{blocked} waiters blocked after {HANG_GUARD:?}, wanted {count}"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    impl Drop for TestFence {
        fn drop(&mut self) {
            release(self.0);
        }
    }

    /// How long a waiter may take to return once its value is reached
    /// before the test calls it hung. Only a guard against a hang: the
    /// first null-event wait in the process makes the host device
    /// (`crate::host::settle_for_fence`), which a loaded runner has taken
    /// seconds for, so no test asserts how soon a waiter returns.
    const HANG_GUARD: Duration = Duration::from_secs(120);

    /// A thread blocked in `SetEventOnCompletion(target, NULL)`.
    struct Waiter {
        target: u64,
        returned: mpsc::Receiver<HRESULT>,
    }

    impl Waiter {
        fn spawn(f: &Arc<TestFence>, target: u64) -> Self {
            let f = Arc::clone(f);
            let (send, returned) = mpsc::channel();
            std::thread::spawn(move || {
                let hr = set_event_on_completion(f.ptr(), target, std::ptr::null_mut());
                let _ = send.send(hr);
            });
            Self { target, returned }
        }

        /// The call has not returned. Only meaningful once the waiter has
        /// blocked ([`TestFence::wait_until_blocked`]): before that it
        /// passes whatever the fence does. A fence that woke it early may
        /// not have returned yet; [`Self::short_while`] gives it the chance.
        fn assert_blocked(&self) {
            assert!(
                matches!(self.returned.try_recv(), Err(mpsc::TryRecvError::Empty)),
                "the waiter for {} returned before the fence reached it",
                self.target
            );
        }

        /// The call returns S_OK; waits for it.
        fn assert_returns_ok(&self) {
            match self.returned.recv_timeout(HANG_GUARD) {
                Ok(hr) => assert_eq!(hr, S_OK),
                Err(mpsc::RecvTimeoutError::Timeout) => panic!(
                    "the waiter for {} still blocked {HANG_GUARD:?} after the fence reached it",
                    self.target
                ),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("the waiter for {} panicked", self.target)
                }
            }
        }

        /// Time for a waiter woken too early to return, before
        /// [`Self::assert_blocked`]. A fence that wakes no one early never
        /// fails on it, however long a thread is held up.
        fn short_while() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn null_event_returns_immediately_when_value_already_reached() {
        let f = TestFence::new(5);
        assert_eq!(set_event_on_completion(f.ptr(), 5, std::ptr::null_mut()), S_OK);
        assert_eq!(set_event_on_completion(f.ptr(), 3, std::ptr::null_mut()), S_OK);
    }

    #[test]
    fn null_event_blocks_until_set_reaches_target_value() {
        let f = Arc::new(TestFence::new(0));
        let waiter = Waiter::spawn(&f, 5);
        f.wait_until_blocked(1);

        // Intermediate value below target must not unblock the waiter.
        set(f.ptr(), 3);
        Waiter::short_while();
        waiter.assert_blocked();

        set(f.ptr(), 5);
        waiter.assert_returns_ok();
    }

    #[test]
    fn null_event_wakes_multiple_waiters_at_their_respective_thresholds() {
        let f = Arc::new(TestFence::new(0));
        let w3 = Waiter::spawn(&f, 3);
        let w5a = Waiter::spawn(&f, 5);
        let w5b = Waiter::spawn(&f, 5);
        f.wait_until_blocked(3);

        set(f.ptr(), 3);
        w3.assert_returns_ok();
        Waiter::short_while();
        w5a.assert_blocked();
        w5b.assert_blocked();

        set(f.ptr(), 5);
        w5a.assert_returns_ok();
        w5b.assert_returns_ok();
    }

    #[test]
    fn null_event_does_not_lose_signal_between_initial_check_and_wait() {
        // Exercises the window between registration and entering
        // `Condvar::wait` (including confirming `settle` runs without holding
        // `waiters`, so calling `set` inside or concurrently with `settle`
        // cannot deadlock or lose the wakeup).
        let f = Arc::new(TestFence::new(0));
        let settle_calls = AtomicUsize::new(0);
        let ptr = f.ptr();
        let hr = wait_null_event_with(ptr, 7, || {
            settle_calls.fetch_add(1, Ordering::Relaxed);
            set(ptr, 7);
            false
        });
        assert_eq!(hr, S_OK);
        assert_eq!(settle_calls.load(Ordering::Relaxed), 1);

        // Repeated concurrent check-to-wait stress rounds: signaller races
        // directly against the waiter entering `wait_null_event_with`.
        for round in 1..=64u64 {
            let target = 10 + round;
            let f_s = Arc::clone(&f);
            let signaller = std::thread::spawn(move || {
                set(f_s.ptr(), target);
            });
            let hr = wait_null_event_with(f.ptr(), target, || {
                std::thread::yield_now();
                false
            });
            assert_eq!(hr, S_OK);
            signaller.join().unwrap();
        }
    }

    #[test]
    fn null_event_accepts_a_target_observed_during_settle_even_after_rewind() {
        let (done, result) = mpsc::channel();
        std::thread::spawn(move || {
            let f = TestFence::new(0);
            let target = 7;
            let hr = wait_null_event_with(f.ptr(), target, || {
                set(f.ptr(), target);
                let reached = value(f.ptr()) >= target;
                set(f.ptr(), 0);
                reached
            });
            done.send(hr).unwrap();
        });
        assert_eq!(result.recv_timeout(HANG_GUARD).unwrap(), S_OK);
    }

    #[test]
    fn null_event_remembers_a_threshold_reached_before_rewind() {
        let (send, returned) = mpsc::channel();
        std::thread::spawn(move || {
            let f = TestFence::new(0);
            let ptr = f.ptr();
            let hr = wait_null_event_with(ptr, 10, || {
                // Both deferred signals land before the waiter can check again.
                set(ptr, 10);
                set(ptr, 5);
                false
            });
            assert_eq!(hr, S_OK);
            assert_eq!(completed(ptr), 5);

            // A new wait for the same threshold must settle again.
            let mut settled = false;
            let hr = wait_null_event_with(ptr, 10, || {
                settled = true;
                set(ptr, 10);
                false
            });
            let _ = send.send((hr, settled));
        });
        assert_eq!(returned.recv_timeout(HANG_GUARD), Ok((S_OK, true)));
    }

    #[test]
    fn sleeping_null_event_remembers_a_threshold_reached_before_rewind() {
        let f = Arc::new(TestFence::new(0));
        let waiting = Arc::clone(&f);
        let (send, returned) = mpsc::channel();
        std::thread::spawn(move || {
            let hr = wait_null_event_with(waiting.ptr(), 10, || false);
            let _ = send.send(hr);
        });
        f.wait_until_blocked(1);

        let fence = fence(f.ptr());
        {
            // Hold the predicate lock across both publications so even a
            // spurious wake cannot let the waiter observe the transient 10.
            let mut waiters = fence.waiters.lock().unwrap();
            publish_locked(f.ptr(), 10, None, &mut waiters);
            publish_locked(f.ptr(), 5, None, &mut waiters);
        }
        fence.changed.notify_all();
        assert_eq!(returned.recv_timeout(HANG_GUARD), Ok(S_OK));
        assert_eq!(completed(f.ptr()), 5);
    }

    #[test]
    fn cancelling_a_wait_keeps_its_peer_and_direct_writes_still_count() {
        let f = TestFence::new(0);
        let register = |target| {
            FenceWait::register(f.ptr(), target, false).expect("fence below target")
        };
        let first = register(10);
        let peer = register(10);
        let higher = register(11);
        drop(first);
        let fence = fence(f.ptr());
        assert_eq!(fence.waiters.lock().unwrap().len(), 2);
        set(f.ptr(), 10);
        set(f.ptr(), 5);
        assert!(peer.met());
        assert!(!higher.met());
        // Simulate a list writing the exposed value without a call to set.
        // Release pairs with the Acquire load in value.
        fence.value.store(11, Ordering::Release);
        assert!(higher.met());
        drop(higher);
        assert!(fence.waiters.lock().unwrap().is_empty());
    }

    #[test]
    fn non_null_event_registration_and_signal_behavior_unchanged() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let f = TestFence::new(1);
        // SAFETY: creating an unnamed manual-reset Win32 event.
        let ev_already = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        let ev_later = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!ev_already.is_null() && !ev_later.is_null());

        assert_eq!(set_event_on_completion(f.ptr(), 1, ev_already), S_OK);
        assert_eq!(unsafe { WaitForSingleObject(ev_already, 0) }, WAIT_OBJECT_0);

        assert_eq!(set_event_on_completion(f.ptr(), 4, ev_later), S_OK);
        assert_eq!(unsafe { WaitForSingleObject(ev_later, 0) }, WAIT_TIMEOUT);

        set(f.ptr(), 4);
        set(f.ptr(), 1);
        assert_eq!(completed(f.ptr()), 1);
        assert_eq!(unsafe { WaitForSingleObject(ev_later, 1000) }, WAIT_OBJECT_0);

        unsafe {
            CloseHandle(ev_already);
            CloseHandle(ev_later);
        }
    }

    #[test]
    fn a_wait_for_a_signal_in_hand_returns_though_the_fence_is_wound_back() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "a_wait_for_a_signal_in_hand_returns_though_the_fence_is_wound_back",
            &[],
            || {
                use crate::host::{land_signal, set_line_landing, set_signals_in_hand, signal_pending};
                // A settle would stand for as long as the landing lasts: the
                // wait blocks on the fence only if it found the signal.
                set_line_landing(true);
                let f = Arc::new(TestFence::new(0));
                let at = f.ptr() as usize;
                set_signals_in_hand(vec![(at, 10), (at, 12)]);
                let waiter = Waiter::spawn(&f, 10);
                f.wait_until_blocked(1);
                land_signal(SignalFence::retain(at), 10, None);
                set(f.ptr(), 0);
                waiter.assert_returns_ok();

                // Published ones are counted on by nobody, though the landing
                // goes on.
                assert!(signal_pending(at, 10, true), "the signal of 12 is still to come");
                land_signal(SignalFence::retain(at), 12, None);
                set(f.ptr(), 0);
                assert!(!signal_pending(at, 10, true));
                set_line_landing(false);
            },
        );
    }

    /// The relay's steps and a wait's beside each other, in whatever order
    /// they fall: a wait that found the signal in hand has been reached by it
    /// once the relay is done, though the fence was wound back at once.
    #[test]
    fn a_wait_that_finds_a_signal_in_hand_is_always_reached_by_it() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "a_wait_that_finds_a_signal_in_hand_is_always_reached_by_it",
            &[],
            || {
                const ROUNDS: usize = 20_000;
                let f = Arc::new(TestFence::new(0));
                let step = Arc::new(std::sync::Barrier::new(2));
                let relay = {
                    let (f, step) = (Arc::clone(&f), Arc::clone(&step));
                    std::thread::spawn(move || {
                        let at = f.ptr() as usize;
                        for _ in 0..ROUNDS {
                            crate::host::set_signals_in_hand(vec![(at, 10)]);
                            step.wait();
                            crate::host::land_signal(SignalFence::retain(at), 10, None);
                            set(f.ptr(), 0);
                            step.wait();
                        }
                    })
                };
                for round in 0..ROUNDS {
                    step.wait();
                    let wait = FenceWait::register(f.ptr(), 10, false);
                    let found = crate::host::signal_pending(f.ptr() as usize, 10, true);
                    step.wait();
                    if let Some(wait) = &wait
                        && found
                    {
                        assert!(wait.met(), "round {round}: this wait would never end");
                    }
                }
                relay.join().unwrap();
            },
        );
    }

    #[test]
    fn wait_on_address_wakes_on_fence_set_without_lost_wakeups() {
        let f = Arc::new(TestFence::new(0));
        let addr = gpu_address(f.ptr()) as *const c_void;
        assert!(!addr.is_null() && (addr as usize) & 7 == 0);
        assert!(address_wait().wait.is_some() && address_wait().wake.is_some());

        // Value already differs from `stale`: returns immediately without sleeping.
        set(f.ptr(), 5);
        let stale: u64 = 0;
        // SAFETY: `addr` is `f`'s live aligned `AtomicU64`; `stale` is a local u64.
        let woken = unsafe { wait_on_address(addr, (&raw const stale).cast(), 8, 5_000) };
        assert_eq!(woken, Ok(true), "WaitOnAddress must return immediately when *addr != cmp");

        // Concurrent check-to-wait rounds: signaller advances via `set`, waking
        // `wait_on_address` via `WakeByAddressAll` without missed wake-ups.
        for round in 1..=64u64 {
            let expected = 5 + round;
            let f_s = Arc::clone(&f);
            let signaller = std::thread::spawn(move || {
                set(f_s.ptr(), expected);
            });
            loop {
                let observed = value(f.ptr());
                if observed >= expected {
                    break;
                }
                // SAFETY: `addr` is `f`'s live aligned `AtomicU64`; `observed` is a local u64.
                let _ = unsafe { wait_on_address(addr, (&raw const observed).cast(), 8, 5_000) };
            }
            signaller.join().unwrap();
        }
    }

    #[test]
    fn fence_wake_direct_bottom_of_pipe_write_wakes_all_waiter_kinds() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let f = Arc::new(TestFence::new(0));
        register_live_fence(f.ptr());
        let addr = gpu_address(f.ptr()) as usize;
        let before_writes = write_wakes();

        // 1. Non-null Win32 event waiter
        // SAFETY: creating an unnamed manual-reset Win32 event.
        let ev = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!ev.is_null());
        assert_eq!(set_event_on_completion(f.ptr(), 7, ev), S_OK);

        // 2. Null-event condvar waiter
        let null_waiter = Waiter::spawn(&f, 7);
        f.wait_until_blocked(1);

        // 3. WaitOnAddress waiter (long timeout proves wake came from notify_memory_write, not timeout)
        let f_addr = Arc::clone(&f);
        let (wa_tx, wa_rx) = mpsc::channel();
        let wa_thread = std::thread::spawn(move || {
            let _guard = register_address_waiter(addr);
            let mut observed = value(f_addr.ptr());
            let mut woke_without_timeout = true;
            while observed < 7 {
                // SAFETY: `addr` is `f_addr`'s live aligned `AtomicU64`.
                let woken = unsafe {
                    wait_on_address(addr as *const c_void, (&raw const observed).cast(), 8, 5_000)
                };
                if woken != Ok(true) {
                    woke_without_timeout = false;
                }
                observed = value(f_addr.ptr());
            }
            let _ = wa_tx.send(woke_without_timeout);
        });

        // Give the WaitOnAddress thread a moment to enter the kernel wait.
        std::thread::sleep(Duration::from_millis(10));

        // Simulate bottom-of-pipe 64-bit write into the fence's GPU address.
        // SAFETY: `addr` is the aligned `AtomicU64` owned by live `TestFence` `f`.
        unsafe {
            (&*(addr as *const AtomicU64)).store(7, Ordering::SeqCst);
        }
        notify_memory_write(addr, 8);

        assert!(
            wa_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "WaitOnAddress must be woken directly by bottom-of-pipe write"
        );
        wa_thread.join().unwrap();
        null_waiter.assert_returns_ok();
        assert_eq!(unsafe { WaitForSingleObject(ev, 2_000) }, WAIT_OBJECT_0);
        assert!(write_wakes() > before_writes);

        unsafe {
            CloseHandle(ev);
        }
        // Dedicated single-owner fence verifies `release` unregisters cleanly from `LIVE_FENCES`.
        let unreg = TestFence::new(0);
        register_live_fence(unreg.ptr());
        let unreg_addr = gpu_address(unreg.ptr()) as usize;
        assert!(live_fences().read().unwrap_or_else(|e| e.into_inner()).contains_key(&unreg_addr));
        drop(unreg);
        assert!(!live_fences().read().unwrap_or_else(|e| e.into_inner()).contains_key(&unreg_addr));
    }

    #[test]
    fn fence_wake_direct_active_waiter_wakes_non_fence_address_on_write() {
        let word = Arc::new(AtomicU64::new(0));
        let addr = (&raw const *word) as usize;
        let word_w = Arc::clone(&word);
        let (tx, rx) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let _guard = register_address_waiter(addr);
            let mut observed = word_w.load(Ordering::SeqCst);
            let mut all_woken = true;
            while observed < 42 {
                // SAFETY: `word_w` stays alive for the full duration of the wait.
                let woken = unsafe {
                    wait_on_address(addr as *const c_void, (&raw const observed).cast(), 8, 5_000)
                };
                if woken != Ok(true) {
                    all_woken = false;
                }
                observed = word_w.load(Ordering::Acquire);
            }
            let _ = tx.send(all_woken);
        });

        std::thread::sleep(Duration::from_millis(10));
        word.store(42, Ordering::SeqCst);
        notify_memory_write(addr, 8);

        assert!(rx.recv_timeout(Duration::from_secs(2)).unwrap());
        waiter.join().unwrap();
    }

    #[test]
    fn fence_wake_direct_publish_wakes_concurrent_waiters_without_timeout() {
        let f = Arc::new(TestFence::new(0));
        let addr = gpu_address(f.ptr()) as *const c_void;
        for round in 1..=64u64 {
            let f_s = Arc::clone(&f);
            let signaller = std::thread::spawn(move || {
                publish_with(f_s.ptr(), round, None, true);
            });
            loop {
                let observed = value(f.ptr());
                if observed >= round {
                    break;
                }
                // SAFETY: `addr` is `f`'s live aligned `AtomicU64`.
                let woken = unsafe { wait_on_address(addr, (&raw const observed).cast(), 8, 5_000) };
                assert_eq!(woken, Ok(true), "direct publish timed out on round {round}");
            }
            signaller.join().unwrap();
        }
    }
}
