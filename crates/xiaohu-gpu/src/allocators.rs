//! The host's command allocators, shared by the lists a thread records one
//! after another in a frame.
//!
//! D3D12's rules: an allocator backs any number of lists, but only one of
//! them may be recording at a time; it may be reset only once the card
//! runs no list recorded from it; a list may be reset onto any allocator of
//! its type once it is closed, its earlier submission still running or
//! not. Its memory grows with what is recorded and is reused, not given
//! back, at its reset.
//!
//! So an allocator is taken by a thread for the frame (`crate::queue`'s
//! presents) it is taken in, and every list that thread opens in that frame
//! records from it while no other list is recording from it (a second list
//! the thread has open at the same time takes a second allocator). Each
//! list opened on it holds a [`Lease`] until its recording is done with:
//! the list is opened again (its submission has finished by then), given
//! back once its flight has landed, or dropped. When the frame has moved on
//! and every lease is back, the allocator is reset and returned to the
//! thread that created it (or dropped if that thread has ended) when
//! `XIAOHU_ALLOCATOR_AFFINE` is on (the default). Keeping reset allocators
//! affine to their thread prevents a thread that records dozens of lists a
//! frame from rotating its allocators into lighter threads' pools and
//! inflating every pool's command-buffer high-water mark. The lists the card
//! may still run hold their leases, and only those: that is what keeps an
//! allocator from being reset under them, whichever thread recorded,
//! submitted or landed them.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, Once, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

/// Whether each opened host list takes its own dedicated allocator instead of
/// sharing one per thread/frame (`XIAOHU_ALLOCATOR_PER_LIST` / `VICTORY_ALLOCATOR_PER_LIST`;
/// on by default on an Intel card under Windows, `crate::host::is_intel`, off on every
/// other host, whose lists take their allocators as before).
///
/// On Intel Arc Battlemage (`32.0.101.9175`), sharing one allocator across many
/// lists grows its command memory past the first 64 KiB piece (`0x8000_xxxx_f000`),
/// triggering `DXGI_ERROR_DEVICE_HUNG` GPU page faults; paired with
/// `XIAOHU_LIST_CUT`, one allocator per list keeps every allocator within its
/// first piece and `FREE` keeps all allocators alive for reuse.
fn per_list() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_ALLOCATOR_PER_LIST")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var("VICTORY_ALLOCATOR_PER_LIST").ok());
        let on = match raw.as_deref().map(str::trim) {
            Some("0" | "off" | "false") => false,
            Some("1" | "on" | "true") => true,
            _ => crate::host::is_intel(),
        };
        if on {
            tracing::info!(
                "command allocators: one allocator per host list (XIAOHU_ALLOCATOR_PER_LIST=0: share per thread/frame)"
            );
        }
        on
    })
}

/// Parses `XIAOHU_ALLOCATOR_AFFINE` (with `VICTORY_ALLOCATOR_AFFINE` alias).
/// Default is on (`true`); `0`/`off`/`false`/`no` turn it off.
fn parse_affine(primary: Option<&OsStr>, alias: Option<&OsStr>) -> bool {
    let pick = |v: Option<&OsStr>| {
        v.and_then(|s| {
            let trimmed = s.to_string_lossy().trim().to_ascii_lowercase();
            (!trimmed.is_empty()).then_some(trimmed)
        })
    };
    let (name, val) = match pick(primary) {
        Some(v) => ("XIAOHU_ALLOCATOR_AFFINE", Some(v)),
        None => ("VICTORY_ALLOCATOR_AFFINE", pick(alias)),
    };
    match val.as_deref() {
        None => true,
        Some("0" | "off" | "false" | "no") => false,
        Some("1" | "on" | "true" | "yes") => true,
        Some(other) => {
            tracing::warn!("{name}: {other:?} is not a switch word, read as on; use 1 or 0");
            true
        }
    }
}

/// Whether reset command allocators stay affine to the thread that created
/// them (`XIAOHU_ALLOCATOR_AFFINE` / `VICTORY_ALLOCATOR_AFFINE`, default on).
/// `0` returns reset allocators to the shared global `FREE` pool instead.
fn affine() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_affine(
            std::env::var_os("XIAOHU_ALLOCATOR_AFFINE").as_deref(),
            std::env::var_os("VICTORY_ALLOCATOR_AFFINE").as_deref(),
        );
        if on {
            tracing::info!(
                "command allocators: thread-affine reset pool on (XIAOHU_ALLOCATOR_AFFINE=0: shared global pool)"
            );
        } else {
            tracing::info!(
                "command allocators: thread-affine reset pool off (XIAOHU_ALLOCATOR_AFFINE=0: shared global pool)"
            );
        }
        on
    })
}

/// The kinds of allocator: for direct lists (both host queues run them,
/// `crate::queues::COMPUTE_TYPE`) and for the copy queue's.
pub(crate) const DIRECT: usize = 0;
pub(crate) const COPY: usize = 1;
/// For compute lists: the lists of the title's compute queues where the
/// host queue for them is a compute queue (`crate::queues::compute_typed`).
pub(crate) const COMPUTE: usize = 2;
const KINDS: [D3D12_COMMAND_LIST_TYPE; 3] =
    [D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_LIST_TYPE_COPY, D3D12_COMMAND_LIST_TYPE_COMPUTE];

const PACKED_RECORDING: u32 = 1 << 30;
const PACKED_TAKEN: u32 = 1 << 31;

/// Lock-free lease/recording/taken state (`XIAOHU_ALLOCATORS_LOCKFREE`).
/// `packed` layout: bit 31 = `taken`, bit 30 = `recording`, bits 0..30 = `leases`.
struct AllocState {
    packed: AtomicU32,
    frame: AtomicU64,
}

impl AllocState {
    const fn new() -> Self {
        Self { packed: AtomicU32::new(0), frame: AtomicU64::new(0) }
    }

    #[inline]
    fn set_taken(&self, taken: bool) {
        self.packed.store(if taken { PACKED_TAKEN } else { 0 }, Ordering::Release);
    }

    /// Claims the allocator for recording if not already recording.
    /// Returns `Some(true)` if claimed in a new frame, `Some(false)` if same frame,
    /// or `None` if another list is currently recording on it.
    #[inline]
    fn claim(&self, frame: u64) -> Option<bool> {
        let mut cur = self.packed.load(Ordering::Acquire);
        loop {
            if cur & PACKED_RECORDING != 0 {
                return None;
            }
            let next = (cur + 1) | PACKED_RECORDING;
            match self.packed.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => {
                    let new_frame = self.frame.load(Relaxed) != frame;
                    if new_frame {
                        self.frame.store(frame, Relaxed);
                    }
                    return Some(new_frame);
                }
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    fn closed(&self) {
        self.packed.fetch_and(!PACKED_RECORDING, Ordering::Release);
    }

    /// Releases one lease (and clears `recording` if still set). Returns `true`
    /// iff this call dropped the final reference (`leases == 0 && !taken`).
    #[inline]
    fn drop_lease(&self, was_recording: bool) -> bool {
        let sub = 1u32 | if was_recording { PACKED_RECORDING } else { 0 };
        let prev = self.packed.fetch_sub(sub, Ordering::AcqRel);
        prev - sub == 0
    }

    /// Clears `taken`. Returns `true` iff no leases remain (`leases == 0`).
    #[inline]
    fn let_go_taken(&self) -> bool {
        let prev = self.packed.fetch_and(!PACKED_TAKEN, Ordering::AcqRel);
        (prev & !PACKED_TAKEN) == 0
    }
}

/// One thread's reset-and-free allocators, by kind (LIFO for hot reuse).
struct Home<T> {
    state: Mutex<([Vec<T>; 3], bool)>,
}

impl<T> Home<T> {
    fn new() -> Self {
        Self { state: Mutex::new(([Vec::new(), Vec::new(), Vec::new()], false)) }
    }

    fn push(&self, kind: usize, item: T, free_count: &AtomicUsize) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.1 {
            // Thread already ended and drained this pool; drop `item` without
            // leaking `free_count`.
            return;
        }
        guard.0[kind].push(item);
        free_count.fetch_add(1, Relaxed);
    }

    fn pop(&self, kind: usize, free_count: &AtomicUsize) -> Option<T> {
        let item = self.state.lock().unwrap_or_else(|e| e.into_inner()).0[kind].pop();
        if item.is_some() {
            free_count.fetch_sub(1, Relaxed);
        }
        item
    }

    fn drain_all(&self, free_count: &AtomicUsize) -> Vec<T> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.1 = true;
        let by_kind = &mut guard.0;
        let mut drained = Vec::with_capacity(by_kind.iter().map(Vec::len).sum());
        for q in by_kind.iter_mut() {
            free_count.fetch_sub(q.len(), Relaxed);
            drained.append(q);
        }
        drained
    }
}

/// Reset allocators currently held across all threads' [`Home`] pools.
static FREE_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Where a reset allocator returns once every lease and thread lets go of it.
enum PoolTarget {
    /// Owned by a live thread's affine [`Home`] pool; dropped if that thread ended.
    Home(Weak<Home<Arc<Pooled>>>),
    /// Shared global [`FREE`] pool (`XIAOHU_ALLOCATOR_AFFINE=0` or `per_list()`).
    Global,
    /// One-shot allocator for a terminating thread: drop instead of pooling.
    DropOnFree,
}

/// One allocator and what it is used for.
struct Pooled {
    allocator: ID3D12CommandAllocator,
    kind: usize,
    atomic_state: AllocState,
    target: PoolTarget,
    state: Mutex<State>,
}

// SAFETY: D3D12 allocators may be used from any thread; every use of this
// one (a list opened on it, its reset) is claimed under `state` first, so
// two threads never use it at once.
unsafe impl Send for Pooled {}
// SAFETY: as above.
unsafe impl Sync for Pooled {}

#[derive(Default)]
struct State {
    /// Leases out: lists recorded from it since its reset whose recording
    /// is not done with.
    leases: u32,
    /// One of those lists is recording.
    recording: bool,
    /// In a thread's allocators for the frame ([`Taken`]): lists may still
    /// be opened on it.
    taken: bool,
    /// The last frame a list was opened on it, for the counts.
    frame: u64,
}

impl Drop for Pooled {
    fn drop(&mut self) {
        COUNTS[ALIVE].fetch_sub(1, Relaxed);
    }
}

/// What a list holds of the allocator it was opened on, until its recording
/// is done with: dropped, it gives the allocator back.
pub(crate) struct Lease {
    pooled: Option<Arc<Pooled>>,
    /// The list is recording (opened and not closed yet).
    recording: AtomicBool,
}

impl Lease {
    /// The list was closed: the allocator may take another list.
    #[inline]
    pub(crate) fn closed(&self) {
        if self.recording.swap(false, Relaxed) {
            let pooled = self.pooled.as_ref().expect("live lease");
            if crate::perf_flags::allocators_lockfree() {
                pooled.atomic_state.closed();
            } else {
                lock(pooled).recording = false;
            }
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let Some(pooled) = self.pooled.take() else {
            return;
        };
        let was_recording = *self.recording.get_mut();
        if crate::perf_flags::allocators_lockfree() {
            if pooled.atomic_state.drop_lease(was_recording) {
                free(pooled);
            }
        } else {
            let mut state = lock(&pooled);
            if was_recording {
                state.recording = false;
            }
            state.leases -= 1;
            if state.leases == 0 && !state.taken {
                drop(state);
                free(pooled);
            }
        }
    }
}

fn lock(pooled: &Pooled) -> std::sync::MutexGuard<'_, State> {
    pooled.state.lock().unwrap_or_else(|e| e.into_inner())
}

/// Allocators reset, with no list recorded from them, by kind.
static FREE: Mutex<[Vec<Arc<Pooled>>; 3]> = Mutex::new([Vec::new(), Vec::new(), Vec::new()]);

/// Allocators waiting for their off-thread `ID3D12CommandAllocator::Reset`, by kind.
static TO_RESET: (Mutex<[Vec<Arc<Pooled>>; 3]>, Condvar) =
    (Mutex::new([Vec::new(), Vec::new(), Vec::new()]), Condvar::new());
static RESET_STARTED: Once = Once::new();

/// Resets one allocator no lease and no thread holds.
fn reset_one(pooled: &Pooled) {
    // SAFETY: every list recorded from it since its reset gave its lease
    // back: none is recording, and none the card may still run.
    if let Err(e) = unsafe { pooled.allocator.Reset() } {
        crate::host::fail(format_args!("a command allocator did not reset ({e})"));
    }
    COUNTS[RESET].fetch_add(1, Relaxed);
}

fn ensure_reset_worker() {
    RESET_STARTED.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("xiaohu-alloc-reset".into())
            .spawn(|| {
                let (lock, cv) = &TO_RESET;
                let reuse_bufs = crate::perf_flags::allocators_lockfree();
                let mut batches: [Vec<Arc<Pooled>>; 3] = [Vec::new(), Vec::new(), Vec::new()];
                let mut global_ready: [Vec<Arc<Pooled>>; 3] = [Vec::new(), Vec::new(), Vec::new()];
                loop {
                    {
                        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while q.iter().all(Vec::is_empty) {
                            q = cv.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                        if reuse_bufs {
                            std::mem::swap(&mut batches[DIRECT], &mut q[DIRECT]);
                            std::mem::swap(&mut batches[COPY], &mut q[COPY]);
                            std::mem::swap(&mut batches[COMPUTE], &mut q[COMPUTE]);
                        } else {
                            batches = [
                                std::mem::take(&mut q[DIRECT]),
                                std::mem::take(&mut q[COPY]),
                                std::mem::take(&mut q[COMPUTE]),
                            ];
                        }
                    }
                    let _zone = xiaohu_tracy::zone!("allocators: background reset");
                    for kind in 0..3 {
                        for pooled in batches[kind].drain(..) {
                            match &pooled.target {
                                PoolTarget::Home(weak) => {
                                    let Some(home) = weak.upgrade() else {
                                        continue;
                                    };
                                    reset_one(&pooled);
                                    home.push(kind, pooled, &FREE_COUNT);
                                }
                                PoolTarget::Global => {
                                    reset_one(&pooled);
                                    global_ready[kind].push(pooled);
                                }
                                PoolTarget::DropOnFree => {}
                            }
                        }
                    }
                    if global_ready.iter().any(|r| !r.is_empty()) {
                        let mut free = crate::lockzone::lock_zone!(&FREE, "wait: alloc FREE", "hold: alloc FREE");
                        free[DIRECT].extend(global_ready[DIRECT].drain(..));
                        free[COPY].extend(global_ready[COPY].drain(..));
                        free[COMPUTE].extend(global_ready[COMPUTE].drain(..));
                    }
                }
            });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "allocators: could not start xiaohu-alloc-reset thread");
        }
    });
}

/// Queues an allocator no lease and no thread holds for off-thread reset and
/// return to its [`PoolTarget`], or drops it immediately if its owning thread
/// has already ended.
/// (Nothing else can reach it: no thread takes it, no list is on it.)
fn free(pooled: Arc<Pooled>) {
    match &pooled.target {
        PoolTarget::Home(weak) if weak.strong_count() == 0 => return,
        PoolTarget::DropOnFree => return,
        _ => {}
    }
    ensure_reset_worker();
    let kind = pooled.kind;
    let (lock, cv) = &TO_RESET;
    crate::lockzone::lock_zone!(lock, "wait: alloc TO_RESET", "hold: alloc TO_RESET")[kind].push(pooled);
    cv.notify_one();
}

/// A thread's allocators for the frame, by kind, and its affine free pool.
struct Taken {
    frame: u64,
    by_kind: [Vec<Arc<Pooled>>; 3],
    home: Option<Arc<Home<Arc<Pooled>>>>,
}

fn drain_preserving_capacity<T>(items: &mut Vec<T>, mut consume: impl FnMut(T)) {
    for item in items.drain(..) {
        consume(item);
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    use super::{COPY, DIRECT, Home, drain_preserving_capacity, parse_affine};

    #[test]
    fn draining_allocators_keeps_the_per_kind_vector_allocation() {
        let mut allocators = Vec::with_capacity(8);
        allocators.extend([1, 2, 3]);
        let allocation = allocators.as_ptr();
        let capacity = allocators.capacity();
        let mut released = Vec::new();

        drain_preserving_capacity(&mut allocators, |allocator| released.push(allocator));

        assert_eq!(released, [1, 2, 3]);
        assert!(allocators.is_empty());
        assert_eq!(allocators.as_ptr(), allocation);
        assert_eq!(allocators.capacity(), capacity);
    }

    #[test]
    fn home_keeps_allocators_affine_per_thread_and_tracks_free_count() {
        let free_count = AtomicUsize::new(0);
        let heavy = Arc::new(Home::new());
        let light = Arc::new(Home::new());

        heavy.push(DIRECT, "heavy-1", &free_count);
        heavy.push(DIRECT, "heavy-2", &free_count);
        light.push(DIRECT, "light-1", &free_count);
        light.push(COPY, "light-copy", &free_count);
        assert_eq!(free_count.load(Relaxed), 4);

        assert_eq!(light.pop(DIRECT, &free_count), Some("light-1"));
        assert_eq!(light.pop(DIRECT, &free_count), None);
        assert_eq!(heavy.pop(DIRECT, &free_count), Some("heavy-2"));
        assert_eq!(heavy.pop(DIRECT, &free_count), Some("heavy-1"));
        assert_eq!(light.pop(COPY, &free_count), Some("light-copy"));
        assert_eq!(free_count.load(Relaxed), 0);
    }

    #[test]
    fn dropping_home_drains_buffered_items_and_invalidates_weak_return() {
        let free_count = AtomicUsize::new(0);
        let home = Arc::new(Home::new());
        let weak = Arc::downgrade(&home);

        home.push(DIRECT, 10u32, &free_count);
        home.push(COPY, 20u32, &free_count);
        assert_eq!(free_count.load(Relaxed), 2);

        let drained = home.drain_all(&free_count);
        assert_eq!(drained, [10, 20]);
        assert_eq!(free_count.load(Relaxed), 0);

        // Late push after drain_all must drop the item without inflating free_count.
        home.push(DIRECT, 30u32, &free_count);
        assert_eq!(free_count.load(Relaxed), 0);

        drop(home);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn parse_affine_defaults_on_and_honours_off_words_and_alias() {
        assert!(parse_affine(None, None));
        assert!(parse_affine(Some(OsStr::new("")), None));
        assert!(parse_affine(Some(OsStr::new("1")), None));
        assert!(parse_affine(Some(OsStr::new(" on ")), None));
        assert!(!parse_affine(Some(OsStr::new("0")), None));
        assert!(!parse_affine(Some(OsStr::new("off")), None));
        assert!(!parse_affine(Some(OsStr::new("FALSE")), None));
        assert!(!parse_affine(Some(OsStr::new("no")), None));
        assert!(!parse_affine(None, Some(OsStr::new("0"))));
        assert!(parse_affine(Some(OsStr::new("1")), Some(OsStr::new("0"))));
    }
}

impl Taken {
    /// The frame moved on (or the thread ends): its allocators take no
    /// more lists, and those with no lease out are reset.
    fn let_go(&mut self) {
        if crate::perf_flags::allocators_lockfree() {
            let (q_lock, cv) = &TO_RESET;
            let mut q_guard = None;
            for kind in &mut self.by_kind {
                drain_preserving_capacity(kind, |pooled| {
                    if pooled.atomic_state.let_go_taken() {
                        let q = q_guard.get_or_insert_with(|| {
                            ensure_reset_worker();
                            crate::lockzone::lock_zone!(q_lock, "wait: alloc TO_RESET", "hold: alloc TO_RESET")
                        });
                        let k = pooled.kind;
                        q[k].push(pooled);
                    }
                });
            }
            if q_guard.is_some() {
                drop(q_guard);
                cv.notify_one();
            }
        } else {
            for kind in &mut self.by_kind {
                drain_preserving_capacity(kind, |pooled| {
                    let mut state = lock(&pooled);
                    state.taken = false;
                    if state.leases == 0 {
                        drop(state);
                        free(pooled);
                    }
                });
            }
        }
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        if let Some(home) = self.home.take() {
            drop(home.drain_all(&FREE_COUNT));
        }
        self.let_go();
    }
}

thread_local! {
    static TAKEN: RefCell<Taken> = const {
        RefCell::new(Taken { frame: 0, by_kind: [Vec::new(), Vec::new(), Vec::new()], home: None })
    };
}

/// Opens a list on an allocator of `kind` of this thread's (`with` resets a
/// list onto it, or makes one on it): the lease it holds, and what `with`
/// gave.
fn open_with<T>(
    kind: usize,
    with: impl FnOnce(&ID3D12CommandAllocator) -> windows::core::Result<T>,
) -> windows::core::Result<(Lease, T)> {
    let frame = crate::queue::presented();
    let is_per_list = per_list();
    let use_affine = affine();
    let pooled = if is_per_list {
        let p = take(kind, false, None, true)?;
        claim(&p, frame);
        p
    } else {
        TAKEN
            .try_with(|taken| -> windows::core::Result<Arc<Pooled>> {
                let mut taken = taken.borrow_mut();
                if taken.frame != frame {
                    taken.let_go();
                    taken.frame = frame;
                }
                let found = taken.by_kind[kind].iter().find(|p| claim(p, frame)).cloned();
                match found {
                    Some(p) => Ok(p),
                    None => {
                        let p = if use_affine {
                            let home = taken.home.get_or_insert_with(|| Arc::new(Home::new())).clone();
                            take(kind, true, Some(&home), false)?
                        } else {
                            take(kind, true, None, true)?
                        };
                        claim(&p, frame);
                        taken.by_kind[kind].push(p.clone());
                        Ok(p)
                    }
                }
            })
            .unwrap_or_else(|_| {
                // The thread is ending: one allocator for this list alone.
                let p = take(kind, false, None, !use_affine)?;
                claim(&p, frame);
                Ok(p)
            })?
    };
    let lease = Lease { pooled: Some(pooled), recording: AtomicBool::new(true) };
    COUNTS[LISTS].fetch_add(1, Relaxed);
    let made = with(&lease.pooled.as_ref().expect("live lease").allocator)?;
    Ok((lease, made))
}

/// Claims `pooled` for a list to record on, if none is recording on it.
#[inline]
fn claim(pooled: &Pooled, frame: u64) -> bool {
    if crate::perf_flags::allocators_lockfree() {
        let Some(new_frame) = pooled.atomic_state.claim(frame) else {
            return false;
        };
        if new_frame {
            COUNTS[USED].fetch_add(1, Relaxed);
        }
        return true;
    }
    let mut state = lock(pooled);
    if state.recording {
        return false;
    }
    state.recording = true;
    state.leases += 1;
    if state.frame != frame {
        state.frame = frame;
        COUNTS[USED].fetch_add(1, Relaxed);
    }
    true
}

/// A reset allocator of `kind`, kept in this thread's [`Home`] pool (or global
/// [`FREE`] when `use_global` is set) or made, taken by a thread (`taken`) or
/// by one list alone.
fn take(
    kind: usize,
    taken: bool,
    home: Option<&Arc<Home<Arc<Pooled>>>>,
    use_global: bool,
) -> windows::core::Result<Arc<Pooled>> {
    let kept = if let Some(h) = home {
        h.pop(kind, &FREE_COUNT)
    } else if use_global {
        crate::lockzone::lock_zone!(&FREE, "wait: alloc FREE", "hold: alloc FREE")[kind].pop()
    } else {
        None
    };
    let pooled = match kept {
        Some(p) => p,
        None => {
            // Reclaim one matching allocator waiting in the background reset
            // queue before allocating a fresh D3D12 command allocator during a
            // sudden burst (never stealing another thread's affine allocator).
            let pending = if let Some(h) = home {
                let home_ptr = Arc::as_ptr(h);
                let mut q = crate::lockzone::lock_zone!(&TO_RESET.0, "wait: alloc TO_RESET", "hold: alloc TO_RESET");
                q[kind]
                    .iter()
                    .rposition(|p| matches!(&p.target, PoolTarget::Home(w) if std::ptr::eq(w.as_ptr(), home_ptr)))
                    .map(|idx| q[kind].swap_remove(idx))
            } else if use_global {
                let mut q = crate::lockzone::lock_zone!(&TO_RESET.0, "wait: alloc TO_RESET", "hold: alloc TO_RESET");
                q[kind]
                    .iter()
                    .rposition(|p| matches!(p.target, PoolTarget::Global))
                    .map(|idx| q[kind].swap_remove(idx))
            } else {
                None
            };
            if let Some(p) = pending {
                let _z = xiaohu_tracy::zone!("alloc: inline Reset");
                let _hitch = crate::hitch::Kind::CmdAlloc.enter();
                reset_one(&p);
                p
            } else {
                let _z = xiaohu_tracy::zone!("alloc: CreateCommandAllocator");
                let _hitch = crate::hitch::Kind::CmdAlloc.enter();
                let Some(host) = crate::host::host() else {
                    return Err(windows::core::Error::empty());
                };
                crate::made::at(if kind == COPY { "copy command allocator" } else { "command allocator" }, 0);
                // SAFETY: plain object creation.
                let allocator: ID3D12CommandAllocator = unsafe { host.device.CreateCommandAllocator(KINDS[kind]) }?;
                drop(_hitch);
                COUNTS[ALIVE].fetch_add(1, Relaxed);
                let target = if let Some(h) = home {
                    PoolTarget::Home(Arc::downgrade(h))
                } else if use_global {
                    PoolTarget::Global
                } else {
                    PoolTarget::DropOnFree
                };
                Arc::new(Pooled { allocator, kind, atomic_state: AllocState::new(), target, state: Mutex::default() })
            }
        }
    };
    if crate::perf_flags::allocators_lockfree() {
        pooled.atomic_state.set_taken(taken);
    } else {
        lock(&pooled).taken = taken;
    }
    Ok(pooled)
}

/// Opens the closed list `list`, of `kind`, for recording on one of this
/// thread's allocators: the lease it holds until its recording is done
/// with. The list's earlier submission need not have finished.
pub(crate) fn open(kind: usize, list: &ID3D12GraphicsCommandList) -> windows::core::Result<Lease> {
    // SAFETY: a closed list of ours, onto an allocator of its type no other
    // list is recording on.
    open_with(kind, |allocator| {
        let _hitch = crate::hitch::Kind::CmdAlloc.enter();
        unsafe { list.Reset(allocator, None) }
    })
    .map(|(lease, ())| lease)
}

/// A new list of `kind`, open for recording on one of this thread's
/// allocators, and its lease.
pub(crate) fn create(kind: usize, device: &ID3D12Device) -> windows::core::Result<(Lease, ID3D12GraphicsCommandList)> {
    // SAFETY: plain object creation, on an allocator of its type no other
    // list is recording on.
    open_with(kind, |allocator| {
        let _hitch = crate::hitch::Kind::CmdAlloc.enter();
        unsafe { device.CreateCommandList(0, KINDS[kind], allocator, None) }
    })
}

/// A new list of `kind`, closed, on no allocator ([`open`] opens it).
pub(crate) fn closed_list(kind: usize, device: &ID3D12Device) -> windows::core::Result<ID3D12GraphicsCommandList> {
    use windows::core::Interface;
    // SAFETY: plain object creation.
    unsafe { device.cast::<ID3D12Device4>()?.CreateCommandList1(0, KINDS[kind], D3D12_COMMAND_LIST_FLAG_NONE) }
}

const USED: usize = 0;
const RESET: usize = 1;
const LISTS: usize = 2;
const SKIPPED: usize = 3;
const ALIVE: usize = 4;
/// Since the last report: allocators a list was opened on in a frame
/// (counted once a frame each), allocator resets, lists opened on them,
/// host lists a submission did not send as they held nothing
/// ([`skipped`]); and allocators alive.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// A submission did not send a host list: it was given back with nothing
/// recorded since (a title list submitted again with no reset).
pub(crate) fn skipped() {
    COUNTS[SKIPPED].fetch_add(1, Relaxed);
}

/// Since the last report (diagnostics): untouched host lists skipped without
/// submission (`crate::host::HostList::untouched`: no draw, dispatch, copy,
/// clear, texture state, barrier, or bottom-of-pipe write).
#[cfg(feature = "diagnostics")]
static UNTOUCHED: AtomicU64 = AtomicU64::new(0);

/// An untouched host list with no work was skipped without submission (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn skipped_untouched() {
    UNTOUCHED.fetch_add(1, Relaxed);
}

/// The report's line, per frame (every build, beside the host objects
/// made).
pub(crate) fn log(frames: f64) {
    let [used, reset, lists, skipped] = [USED, RESET, LISTS, SKIPPED].map(|i| COUNTS[i].swap(0, Relaxed));
    let free = FREE_COUNT.load(Relaxed)
        + FREE.lock().unwrap_or_else(|e| e.into_inner()).iter().map(Vec::len).sum::<usize>();
    #[cfg(feature = "diagnostics")]
    let untouched = format!(
        "; host lists skipped as untouched (no work or barriers) {:.1}",
        UNTOUCHED.swap(0, Relaxed) as f64 / frames
    );
    #[cfg(not(feature = "diagnostics"))]
    let untouched = "";
    tracing::debug!(
        "command allocators a frame: {:.1} recorded into, {:.1} lists opened on them ({:.1} an allocator), {:.1} reset; \
         {} alive, {free} of them reset and free; host lists not sent as they held nothing {:.1}{untouched}",
        used as f64 / frames,
        lists as f64 / frames,
        lists as f64 / used.max(1) as f64,
        reset as f64 / frames,
        COUNTS[ALIVE].load(Relaxed),
        skipped as f64 / frames,
    );
}

#[cfg(test)]
mod cpuf_tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn cpuf_alloc_state_lockfree_matches_mutex_and_bench() {
        // Basic state transitions: claim, double-claim rejected, closed, drop_lease, let_go_taken.
        let s = AllocState::new();
        s.set_taken(true);
        assert_eq!(s.claim(1), Some(true));
        assert_eq!(s.claim(1), None);
        s.closed();
        assert_eq!(s.claim(1), Some(false));
        assert_eq!(s.claim(2), None);
        // Drop still-recording lease while taken=true and leases=2 -> leases=1, not freed.
        assert!(!s.drop_lease(true));
        // Now recording is false, can claim again.
        assert_eq!(s.claim(2), Some(true));
        s.closed();
        // Drop both leases while taken=true -> still not freed.
        assert!(!s.drop_lease(false));
        assert!(!s.drop_lease(false));
        // let_go_taken with leases=0 -> freed!
        assert!(s.let_go_taken());

        // Per-list (taken=false): drop_lease frees immediately.
        s.set_taken(false);
        assert_eq!(s.claim(3), Some(true));
        assert!(s.drop_lease(true));

        // Concurrent race: Lease::drop vs Taken::let_go across 50,000 cycles.
        // Exactly ONE side must observe free==true on every cycle.
        let cycles = 50_000usize;
        let state = Arc::new(AllocState::new());
        let frees = Arc::new(AtomicUsize::new(0));
        let ready = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicUsize::new(0));
        std::thread::scope(|sc| {
            let s2 = Arc::clone(&state);
            let f2 = Arc::clone(&frees);
            let r2 = Arc::clone(&ready);
            let d2 = Arc::clone(&done);
            sc.spawn(move || {
                for c in 1..=cycles {
                    while r2.load(Ordering::Acquire) < c {
                        std::hint::spin_loop();
                    }
                    if s2.drop_lease(false) {
                        f2.fetch_add(1, Ordering::Relaxed);
                    }
                    d2.store(c, Ordering::Release);
                }
            });
            for c in 1..=cycles {
                state.set_taken(true);
                assert!(state.claim(c as u64).is_some());
                state.closed();
                ready.store(c, Ordering::Release);
                if state.let_go_taken() {
                    frees.fetch_add(1, Ordering::Relaxed);
                }
                while done.load(Ordering::Acquire) < c {
                    std::hint::spin_loop();
                }
            }
        });
        assert_eq!(frees.load(Ordering::Relaxed), cycles, "each cycle must free exactly once");

        // Microbenchmark: Mutex<State> vs lock-free AllocState (claim + closed + drop_lease).
        let iters = 400_000u64;
        let mu = Mutex::new(State { taken: true, ..State::default() });
        let t0 = std::time::Instant::now();
        let mut old_acc = 0u64;
        for f in 1..=iters {
            {
                let mut st = mu.lock().unwrap();
                if !st.recording {
                    st.recording = true;
                    st.leases += 1;
                    if st.frame != f {
                        st.frame = f;
                        old_acc += 1;
                    }
                }
            }
            {
                let mut st = mu.lock().unwrap();
                st.recording = false;
            }
            {
                let mut st = mu.lock().unwrap();
                st.leases -= 1;
                if st.leases == 0 && !st.taken {
                    old_acc += 1;
                }
            }
        }
        let dt_old = t0.elapsed();

        let lf = AllocState::new();
        lf.set_taken(true);
        let t1 = std::time::Instant::now();
        let mut new_acc = 0u64;
        for f in 1..=iters {
            if let Some(nf) = lf.claim(std::hint::black_box(f)) {
                new_acc += u64::from(nf);
            }
            lf.closed();
            if lf.drop_lease(false) {
                new_acc += 1;
            }
        }
        let dt_new = t1.elapsed();
        assert_eq!(old_acc, new_acc);
        eprintln!(
            "BENCH_CPUF allocators::claim+closed+drop ({iters} cycles): old={:.2} ns/cycle new={:.2} ns/cycle speedup={:.2}x",
            dt_old.as_nanos() as f64 / iters as f64,
            dt_new.as_nanos() as f64 / iters as f64,
            dt_old.as_secs_f64() / dt_new.as_secs_f64().max(1e-9),
        );
    }
}
