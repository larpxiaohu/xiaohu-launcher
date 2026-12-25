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
fn per_list_for(env: Option<&str>, intel: bool, xe_hpg: bool) -> bool {
    match env.map(str::trim) {
        Some("0" | "off" | "false") => false,
        Some("1" | "on" | "true") => true,
        _ => intel && !xe_hpg,
    }
}

#[cfg(test)]
#[test]
fn alchemist_shares_allocators_battlemage_does_not_and_the_switch_wins() {
    assert!(!per_list_for(None, true, true), "Alchemist: shared");
    assert!(per_list_for(None, true, false), "other Intel (Battlemage): one a list");
    assert!(!per_list_for(None, false, false), "not Intel: shared");
    assert!(per_list_for(Some("1"), true, true));
    assert!(!per_list_for(Some(" 0 "), true, false));
}

fn per_list() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_ALLOCATOR_PER_LIST")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var("VICTORY_ALLOCATOR_PER_LIST").ok());
        let on = per_list_for(
            raw.as_deref(),
            crate::host::is_intel(),
            crate::host::is_intel_xe_hpg(),
        );
        if on {
            tracing::info!(
                "command allocators: one allocator per host list (XIAOHU_ALLOCATOR_PER_LIST=0: share per thread/frame)"
            );
        }
        on
    })
}

/// `XIAOHU_INTEL_ALLOCATOR_HOMES=1` (off), for testers with an Arc B card: with one allocator a
/// list each recording thread keeps its own free ones too ([`Home`]) and takes from the pool
/// they all share only when it has none. No allocator is let go when a thread ends: releasing
/// command memory is what an Arc card lost its device over
/// ([`crate::list::keep_command_memory`]).
fn per_list_homes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        per_list()
            && crate::intelgen::parse_intel_bool(
                "XIAOHU_INTEL_ALLOCATOR_HOMES",
                "VICTORY_INTEL_ALLOCATOR_HOMES",
                false,
            )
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
/// Native types indexed by allocator pool.
pub(crate) const KINDS: [D3D12_COMMAND_LIST_TYPE; 3] =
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

/// Maximum reset allocators kept per kind per thread in [`Home`] (exempt when
/// `crate::list::keep_command_memory()` is set, e.g. Intel Arc).
const HOME_MOST: usize = 16;

/// Maximum reset allocators of one kind kept in the global [`FREE`] pool when
/// command memory is released (`!crate::list::keep_command_memory()`), matching
/// the idle host-list cap so a startup burst does not stay resident forever.
const SHARED_MOST: usize = 1024;

/// Keeps `item` in `pool` when `keep_all` is set or `pool` holds fewer than
/// [`SHARED_MOST`] items; otherwise returns `Some(item)` for the caller to drop
/// outside the lock.
fn push_global<T>(pool: &mut Vec<T>, item: T, keep_all: bool) -> Option<T> {
    if !keep_all && pool.len() >= SHARED_MOST {
        return Some(item);
    }
    pool.push(item);
    None
}

/// Whether allocators belonging to a retired thread's [`Home`] must be
/// forwarded to the global [`FREE`] pool instead of released: whenever command
/// memory is kept (`XIAOHU_COMMAND_MEMORY=keep`) or `XIAOHU_INTEL_ALLOCATOR_HOMES`
/// is active.
#[inline]
fn forward_to_global_on_home_end(per_list_homes: bool, keep_command_memory: bool) -> bool {
    per_list_homes || keep_command_memory
}

/// One thread's reset-and-free allocators, by kind (LIFO for hot reuse).
struct Home<T> {
    state: Mutex<([Vec<T>; 3], bool)>,
}

impl<T> Home<T> {
    fn new() -> Self {
        Self { state: Mutex::new(([Vec::new(), Vec::new(), Vec::new()], false)) }
    }

    /// Keeps `item` in this thread's pool unless the thread ended or the pool
    /// already holds [`HOME_MOST`] of `kind` (when `!keep_all`), returning
    /// `Some(item)` for the caller to drop outside the pool lock.
    fn keep(&self, kind: usize, item: T, keep_all: bool, free_count: &AtomicUsize) -> Option<T> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.1 || (!keep_all && guard.0[kind].len() >= HOME_MOST) {
            return Some(item);
        }
        guard.0[kind].push(item);
        free_count.fetch_add(1, Relaxed);
        None
    }

    #[cfg(test)]
    fn push(&self, kind: usize, item: T, free_count: &AtomicUsize) {
        let _ = self.keep(kind, item, false, free_count);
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
    /// The list opened on it has not been closed yet.
    pub(crate) fn recording(&self) -> bool {
        self.recording.load(Relaxed)
    }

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
                    let keep = crate::list::keep_command_memory();
                    let forward_home = forward_to_global_on_home_end(per_list_homes(), keep);
                    for kind in 0..3 {
                        for pooled in batches[kind].drain(..) {
                            match &pooled.target {
                                PoolTarget::Home(weak) => {
                                    let Some(home) = weak.upgrade() else {
                                        if forward_home {
                                            reset_one(&pooled);
                                            global_ready[kind].push(pooled);
                                        }
                                        continue;
                                    };
                                    reset_one(&pooled);
                                    if let Some(excess) = home.keep(kind, pooled, keep, &FREE_COUNT) {
                                        if forward_home {
                                            // (Its thread ended meanwhile.)
                                            global_ready[kind].push(excess);
                                        } else {
                                            drop(excess);
                                            COUNTS[DROPPED].fetch_add(1, Relaxed);
                                        }
                                    }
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
                        let mut excess = Vec::new();
                        {
                            let mut free = crate::lockzone::lock_zone!(&FREE, "wait: alloc FREE", "hold: alloc FREE");
                            for kind in 0..3 {
                                for pooled in global_ready[kind].drain(..) {
                                    if let Some(over) = push_global(&mut free[kind], pooled, keep) {
                                        excess.push(over);
                                    }
                                }
                            }
                        }
                        if !excess.is_empty() {
                            COUNTS[DROPPED].fetch_add(excess.len() as u64, Relaxed);
                            drop(excess);
                        }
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
    let keep = crate::list::keep_command_memory();
    match &pooled.target {
        PoolTarget::Home(weak)
            if weak.strong_count() == 0 && !forward_to_global_on_home_end(per_list_homes(), keep) =>
        {
            return;
        }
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

    use super::{COPY, DIRECT, HOME_MOST, Home, drain_preserving_capacity, parse_affine};

    #[test]
    fn compute_allocators_have_their_own_pool() {
        assert_eq!(super::KINDS[super::COMPUTE], super::D3D12_COMMAND_LIST_TYPE_COMPUTE);
        let count = AtomicUsize::new(0);
        let home = Home::new();
        assert_eq!(home.keep(super::COMPUTE, 42, false, &count), None);
        assert_eq!(home.pop(DIRECT, &count), None);
        assert_eq!(home.pop(COPY, &count), None);
        assert_eq!(home.drain_all(&count), [42]);
        assert_eq!(count.load(Relaxed), 0);
    }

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
    fn home_caps_kept_allocators_and_returns_excess_for_drop() {
        let free_count = AtomicUsize::new(0);
        let home = Home::new();
        for i in 0..HOME_MOST {
            assert!(home.keep(DIRECT, i, false, &free_count).is_none());
        }
        assert_eq!(free_count.load(Relaxed), HOME_MOST);
        assert_eq!(home.keep(DIRECT, 1000, false, &free_count), Some(1000));
        assert_eq!(home.keep(DIRECT, 1001, false, &free_count), Some(1001));
        assert_eq!(free_count.load(Relaxed), HOME_MOST);
        assert!(home.keep(COPY, 2000, false, &free_count).is_none());
        assert_eq!(free_count.load(Relaxed), HOME_MOST + 1);
        assert_eq!(home.pop(DIRECT, &free_count), Some(HOME_MOST - 1));
        let mut rest = Vec::new();
        while let Some(item) = home.pop(DIRECT, &free_count) {
            rest.push(item);
        }
        assert_eq!(rest.len(), HOME_MOST - 1);
        assert!(rest.iter().all(|&item| item < HOME_MOST));
        assert!(home.keep(DIRECT, 3000, false, &free_count).is_none());
        assert_eq!(home.pop(COPY, &free_count), Some(2000));
        assert_eq!(home.pop(DIRECT, &free_count), Some(3000));
        assert_eq!(free_count.load(Relaxed), 0);
    }

    #[test]
    fn home_keeps_every_allocator_where_command_memory_is_never_released() {
        let free_count = AtomicUsize::new(0);
        let home = Home::new();
        let burst = HOME_MOST * 4;
        for i in 0..burst {
            assert!(home.keep(DIRECT, i, true, &free_count).is_none());
        }
        assert_eq!(free_count.load(Relaxed), burst);
        assert_eq!(home.drain_all(&free_count).len(), burst);
        assert_eq!(free_count.load(Relaxed), 0);
    }

    #[test]
    fn shared_pool_caps_unless_command_memory_is_kept() {
        use super::{SHARED_MOST, push_global};
        let mut released = Vec::new();
        for i in 0..SHARED_MOST {
            assert_eq!(push_global(&mut released, i, false), None);
        }
        assert_eq!(push_global(&mut released, SHARED_MOST, false), Some(SHARED_MOST));
        assert_eq!(released.len(), SHARED_MOST);

        let mut kept = Vec::new();
        for i in 0..(SHARED_MOST + 3) {
            assert_eq!(push_global(&mut kept, i, true), None);
        }
        assert_eq!(kept.len(), SHARED_MOST + 3);
    }

    #[test]
    fn retired_home_rejects_late_returns_and_forwards_when_command_memory_is_kept() {
        use super::forward_to_global_on_home_end;
        assert!(!forward_to_global_on_home_end(false, false));
        assert!(forward_to_global_on_home_end(true, false));
        assert!(forward_to_global_on_home_end(false, true));
        assert!(forward_to_global_on_home_end(true, true));

        for keep in [false, true] {
            let count = AtomicUsize::new(0);
            let owner = Arc::new(Home::new());
            let weak = Arc::downgrade(&owner);
            let returning = weak.upgrade().expect("home alive when return began");
            assert!(owner.keep(DIRECT, 11u32, keep, &count).is_none());
            assert_eq!(owner.drain_all(&count), [11]);
            drop(owner);
            // A late return after drain_all must come back as `Some` so keep mode forwards
            // it to the global pool rather than dropping it with the retired Home.
            assert_eq!(returning.keep(DIRECT, 12u32, keep, &count), Some(12));
            assert_eq!(returning.pop(DIRECT, &count), None);
            assert_eq!(count.load(Relaxed), 0);
        }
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

    #[test]
    fn spare_pool_take_refill_fallback_and_cap() {
        use super::{COMPUTE, COPY, DIRECT, SparePool, spare_target_for_kind};

        // Target calculation: direct_target=4 -> DIRECT=4, COPY=2, COMPUTE=2; capped at 8/4/4.
        assert_eq!(spare_target_for_kind(0, DIRECT), 0);
        assert_eq!(spare_target_for_kind(4, DIRECT), 4);
        assert_eq!(spare_target_for_kind(4, COPY), 2);
        assert_eq!(spare_target_for_kind(4, COMPUTE), 2);
        assert_eq!(spare_target_for_kind(99, DIRECT), 8);
        assert_eq!(spare_target_for_kind(99, COPY), 4);

        let mut pool = SparePool::<u32>::new();

        // Fallback when empty: take returns None and requests one background refill.
        assert_eq!(pool.take(DIRECT, 4, 1_000), (None, true));
        // Second miss while refill is already in flight does not double-enqueue.
        assert_eq!(pool.take(DIRECT, 4, 1_001), (None, false));
        assert_eq!(pool.deficit(DIRECT, 4), 4);

        // Background refill installs up to cap (4); 5th item is rejected cleanly.
        for id in 1..=4 {
            assert_eq!(pool.install(DIRECT, 4, id), Ok(()));
        }
        assert_eq!(pool.install(DIRECT, 4, 5), Err(5));
        pool.clear_in_flight(DIRECT);
        assert_eq!(pool.ready_counts(), [4, 0, 0]);
        assert!(!pool.request_refill(DIRECT, 4), "already full");

        // Take hits LIFO and triggers refill once below target; subsequent takes do not double-enqueue.
        assert_eq!(pool.take(DIRECT, 4, 2_000), (Some(4), true));
        assert_eq!(pool.take(DIRECT, 4, 2_001), (Some(3), false));
        assert_eq!(pool.ready_counts(), [2, 0, 0]);
        assert_eq!(pool.deficit(DIRECT, 4), 2);

        // Refill completes the deficit and stops at target.
        assert_eq!(pool.install(DIRECT, 4, 10), Ok(()));
        assert_eq!(pool.install(DIRECT, 4, 11), Ok(()));
        assert_eq!(pool.install(DIRECT, 4, 12), Err(12));
        pool.clear_in_flight(DIRECT);
        assert_eq!(pool.ready_counts(), [4, 0, 0]);
    }

    #[test]
    fn spare_pool_trims_on_idle_and_pressure() {
        use super::{COMPUTE, COPY, DIRECT, SPARE_IDLE_MS, SparePool};

        let mut pool = SparePool::<u32>::new();
        for id in 1..=4 {
            assert_eq!(pool.install(DIRECT, 4, id), Ok(()));
        }
        for id in 10..=11 {
            assert_eq!(pool.install(COPY, 4, id), Ok(()));
        }
        assert_eq!(pool.install(COMPUTE, 4, 20), Ok(()));
        // Touch DIRECT at t=10_000; COPY/COMPUTE untouched (last_take_ms = 0).
        let _ = pool.take(DIRECT, 4, 10_000);
        assert_eq!(pool.install(DIRECT, 4, 99), Ok(()));
        pool.clear_in_flight(DIRECT);

        // At t=65_000: DIRECT idle 55s (<60s -> kept), COPY/COMPUTE idle 65s (>=60s -> trimmed to 0).
        let removed_idle_aux = pool.trim(65_000, false);
        assert_eq!(removed_idle_aux.len(), 3);
        assert_eq!(pool.ready_counts(), [4, 0, 0]);

        // At t=10_000 + SPARE_IDLE_MS: DIRECT trims down to 1 warm spare.
        let removed_idle_direct = pool.trim(10_000 + SPARE_IDLE_MS, false);
        assert_eq!(removed_idle_direct.len(), 3);
        assert_eq!(pool.ready_counts(), [1, 0, 0]);

        // Under memory pressure: even the last warm spare is released immediately.
        let removed_pressure = pool.trim(10_000 + SPARE_IDLE_MS + 100, true);
        assert_eq!(removed_pressure.len(), 1);
        assert_eq!(pool.ready_counts(), [0, 0, 0]);
    }

    #[test]
    fn spare_status_line_formats_counters() {
        use super::format_spare_status_line;

        let line = format_spare_status_line(4, 3, 1, 15, 2, 18, 4, [4, 2, 1]);
        assert!(line.contains("XIAOHU_CMD_ALLOC_SPARE=4"));
        assert!(line.contains("+3 hits (+1 fallbacks)"));
        assert!(line.contains("total 15 hits, 2 fallbacks, 18 refilled, 4 trimmed"));
        assert!(line.contains("ready [direct=4, copy=2, compute=1]"));
    }

    #[test]
    fn prewarmed_pool_installs_takes_survives_load_and_trims_on_idle_or_pressure() {
        use super::{COMPUTE, COPY, DIRECT, PREWARM_IDLE_MS, PrewarmedPool};

        let mut pool = PrewarmedPool::<u32>::new();
        for id in 1..=3 {
            assert_eq!(pool.install(DIRECT, 3, id, 10_000), Ok(()));
        }
        assert_eq!(pool.install(DIRECT, 3, 4, 10_000), Err(4));
        assert_eq!(pool.install(COPY, 2, 10, 10_000), Ok(()));
        assert_eq!(pool.install(COMPUTE, 1, 20, 10_000), Ok(()));
        assert_eq!(pool.ready_counts(), [3, 1, 1]);

        // Must survive a 60 s loading screen without trimming!
        assert!(pool.trim(70_000, false).is_empty());
        assert_eq!(pool.ready_counts(), [3, 1, 1]);

        // LIFO pop updates last_take_ms for DIRECT.
        assert_eq!(pool.take(DIRECT, 55_000), Some(3));
        assert_eq!(pool.ready_counts(), [2, 1, 1]);

        // At t = 10_000 + PREWARM_IDLE_MS: COPY and COMPUTE expire, DIRECT kept
        // because DIRECT was taken at 55_000.
        let idle_aux = pool.trim(10_000 + PREWARM_IDLE_MS, false);
        assert_eq!(idle_aux.len(), 2);
        assert_eq!(pool.ready_counts(), [2, 0, 0]);

        // Under memory pressure: remaining DIRECT spares evict immediately.
        let pressure = pool.trim(10_000 + PREWARM_IDLE_MS + 1, true);
        assert_eq!(pressure.len(), 2);
        assert_eq!(pool.ready_counts(), [0, 0, 0]);
    }

    #[test]
    fn prime_closed_list_on_warp_allows_clean_reuse_across_allocators() {
        use super::{COMPUTE, COPY, DIRECT, KINDS, closed_list, prime_closed_list_on};
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12CreateDevice, ID3D12CommandAllocator, ID3D12Device,
        };
        use windows::Win32::Graphics::Dxgi::{
            CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4,
        };

        let _warp_lock = crate::warp_test_lock();
        unsafe {
            let factory: IDXGIFactory4 =
                CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("CreateDXGIFactory2");
            let adapter: IDXGIAdapter1 = factory.EnumWarpAdapter().expect("EnumWarpAdapter");
            let mut device = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)
                .expect("D3D12CreateDevice(WARP)");
            let device: ID3D12Device = device.expect("WARP device");

            for kind in [DIRECT, COPY, COMPUTE] {
                let primed_alloc: ID3D12CommandAllocator =
                    device.CreateCommandAllocator(KINDS[kind]).expect("primed alloc");
                let primed_list = closed_list(kind, &device).expect("primed closed list");
                assert!(
                    prime_closed_list_on(&primed_alloc, &primed_list, kind),
                    "priming kind {kind} must succeed"
                );

                // Reuse the primed allocator with a fresh closed list, and reuse
                // the primed closed list with a different allocator after dropping
                // the priming allocator.
                let second_list = closed_list(kind, &device).expect("second closed list");
                second_list.Reset(&primed_alloc, None).expect("reset second list onto primed alloc");
                second_list.Close().expect("close second list");
                primed_alloc.Reset().expect("reset primed alloc");
                drop(primed_alloc);

                let other_alloc: ID3D12CommandAllocator =
                    device.CreateCommandAllocator(KINDS[kind]).expect("other alloc");
                primed_list.Reset(&other_alloc, None).expect("reset primed list onto other alloc");
                primed_list.Close().expect("close primed list");
            }
        }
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
            let free_ones = home.drain_all(&FREE_COUNT);
            let keep = crate::list::keep_command_memory();
            if forward_to_global_on_home_end(per_list_homes(), keep) {
                let mut excess = Vec::new();
                {
                    let mut free = FREE.lock().unwrap_or_else(|e| e.into_inner());
                    for pooled in free_ones {
                        let kind = pooled.kind;
                        if let Some(over) = push_global(&mut free[kind], pooled, keep) {
                            excess.push(over);
                        }
                    }
                }
                if !excess.is_empty() {
                    COUNTS[DROPPED].fetch_add(excess.len() as u64, Relaxed);
                    drop(excess);
                }
            }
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
        // (No home for a thread that ends: the shared pool.)
        let home = per_list_homes()
            .then(|| {
                TAKEN
                    .try_with(|taken| taken.borrow_mut().home.get_or_insert_with(|| Arc::new(Home::new())).clone())
                    .ok()
            })
            .flatten();
        let p = take(kind, false, home.as_ref(), true)?;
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
                            take(kind, true, Some(&home), crate::list::keep_command_memory())?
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
                let p = take(kind, false, None, !use_affine || crate::list::keep_command_memory())?;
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
    // (Both are given with `XIAOHU_INTEL_ALLOCATOR_HOMES` alone.)
    let own = home.and_then(|h| h.pop(kind, &FREE_COUNT));
    let kept = if own.is_some() {
        own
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
                let Some(host) = crate::host::host() else {
                    return Err(windows::core::Error::empty());
                };
                let spare_target = crate::perf_flags::cmd_alloc_spare();
                let allocator = if crate::perf_flags::cmd_prewarm()
                    && let Some(primed) = take_prewarmed_alloc(kind)
                {
                    primed
                } else if spare_target > 0
                    && let Some(ready) = take_spare(kind, &host.device, spare_target)
                {
                    ready
                } else {
                    let _z = xiaohu_tracy::zone!("alloc: CreateCommandAllocator");
                    let _hitch = crate::hitch::Kind::CmdAlloc.enter();
                    crate::made::at(if kind == COPY { "copy command allocator" } else { "command allocator" }, 0);
                    // SAFETY: plain object creation.
                    let allocator: ID3D12CommandAllocator = unsafe { host.device.CreateCommandAllocator(KINDS[kind]) }?;
                    drop(_hitch);
                    allocator
                };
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
const DROPPED: usize = 5;
/// Since the last report: allocators a list was opened on in a frame
/// (counted once a frame each), allocator resets, lists opened on them,
/// host lists a submission did not send as they held nothing
/// ([`skipped`]), reset allocators dropped as their thread's pool kept
/// [`HOME_MOST`] of their kind; and allocators alive.
static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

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

/// For the once-a-minute memory line: allocators alive, and of them those
/// reset and free. An allocator keeps the most memory a recording ever took.
pub(crate) fn alive() -> [u64; 2] {
    let free = FREE_COUNT.load(Relaxed) + FREE.lock().unwrap_or_else(|e| e.into_inner()).iter().map(Vec::len).sum::<usize>();
    [COUNTS[ALIVE].load(Relaxed), free as u64]
}

/// The report's line, per frame (every build, beside the host objects
/// made).
pub(crate) fn log(frames: f64) {
    let [used, reset, lists, skipped, dropped] =
        [USED, RESET, LISTS, SKIPPED, DROPPED].map(|i| COUNTS[i].swap(0, Relaxed));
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
         {} alive, {free} of them reset and free, {:.1} reset and dropped as their thread kept {HOME_MOST} of their \
         kind; host lists not sent as they held nothing {:.1}{untouched}",
        used as f64 / frames,
        lists as f64 / frames,
        lists as f64 / used.max(1) as f64,
        reset as f64 / frames,
        COUNTS[ALIVE].load(Relaxed),
        dropped as f64 / frames,
        skipped as f64 / frames,
    );
}

// ============================================================================
// Background command-allocator spare pool (`XIAOHU_CMD_ALLOC_SPARE`)
// ============================================================================

/// How long a kind may go without taking a spare before idle trimming reduces
/// its held spares (60 seconds).
const SPARE_IDLE_MS: u64 = 60_000;
/// Approximate initial backing memory of one fresh never-recorded-into D3D12
/// command allocator (~64 KiB, 0 VRAM), used for RAM headroom checks.
const SPARE_APPROX_BYTES: u64 = 64 << 10;

/// Per-kind spare target given the configured `DIRECT` target (`0` = off).
#[inline]
const fn spare_target_for_kind(direct_target: usize, kind: usize) -> usize {
    if direct_target == 0 || kind >= 3 {
        return 0;
    }
    let clamped = if direct_target > crate::perf_flags::CMD_ALLOC_SPARE_MAX {
        crate::perf_flags::CMD_ALLOC_SPARE_MAX
    } else {
        direct_target
    };
    if kind == DIRECT {
        clamped
    } else {
        let half = clamped / 2;
        if half == 0 { 1 } else { half }
    }
}

/// Bounded spare pool of fresh, never-recorded-into command allocators, generic
/// over the allocator type `T` so unit tests verify take/refill/fallback/trim
/// without a live D3D12 device.
struct SparePool<T> {
    ready: [Vec<T>; 3],
    refill_in_flight: [bool; 3],
    last_take_ms: [u64; 3],
}

impl<T> SparePool<T> {
    const fn new() -> Self {
        Self {
            ready: [Vec::new(), Vec::new(), Vec::new()],
            refill_in_flight: [false; 3],
            last_take_ms: [0; 3],
        }
    }

    /// Takes one ready spare of `kind` if available and returns
    /// `(taken, should_enqueue_refill)`.
    fn take(&mut self, kind: usize, direct_target: usize, now_ms: u64) -> (Option<T>, bool) {
        let target = spare_target_for_kind(direct_target, kind);
        if target == 0 {
            return (None, false);
        }
        let taken = self.ready[kind].pop();
        self.last_take_ms[kind] = now_ms;
        let enqueue = if self.ready[kind].len() < target && !self.refill_in_flight[kind] {
            self.refill_in_flight[kind] = true;
            true
        } else {
            false
        };
        (taken, enqueue)
    }

    /// Requests a background refill for `kind` if currently below `target` and
    /// no refill is already in flight.
    fn request_refill(&mut self, kind: usize, direct_target: usize) -> bool {
        let target = spare_target_for_kind(direct_target, kind);
        if target == 0 || self.ready[kind].len() >= target || self.refill_in_flight[kind] {
            return false;
        }
        self.refill_in_flight[kind] = true;
        true
    }

    /// Clears `refill_in_flight` if enqueueing failed or a refill finished.
    fn clear_in_flight(&mut self, kind: usize) {
        if kind < 3 {
            self.refill_in_flight[kind] = false;
        }
    }

    /// How many spares of `kind` are still needed to reach `target`.
    fn deficit(&self, kind: usize, direct_target: usize) -> usize {
        let target = spare_target_for_kind(direct_target, kind);
        target.saturating_sub(self.ready[kind].len())
    }

    /// Installs one freshly created spare of `kind`, capping strictly at
    /// `target`. Returns `Err(item)` if the pool is already full so the caller
    /// drops `item` outside the lock.
    fn install(&mut self, kind: usize, direct_target: usize, item: T) -> Result<(), T> {
        let target = spare_target_for_kind(direct_target, kind);
        if target == 0 || self.ready[kind].len() >= target {
            return Err(item);
        }
        self.ready[kind].push(item);
        Ok(())
    }

    /// Trims unused spares on pressure (drains everything) or after
    /// `SPARE_IDLE_MS` without a take (`DIRECT` trimmed to at most 1; `COPY`
    /// and `COMPUTE` trimmed to 0). Returns removed spares for the caller to
    /// drop outside the lock.
    fn trim(&mut self, now_ms: u64, under_pressure: bool) -> Vec<T> {
        let mut removed = Vec::new();
        for kind in 0..3 {
            if self.ready[kind].is_empty() {
                continue;
            }
            let keep = if under_pressure {
                0
            } else if now_ms.saturating_sub(self.last_take_ms[kind]) >= SPARE_IDLE_MS {
                if kind == DIRECT { 1 } else { 0 }
            } else {
                continue;
            };
            while self.ready[kind].len() > keep {
                if let Some(item) = self.ready[kind].pop() {
                    removed.push(item);
                }
            }
        }
        removed
    }

    fn ready_counts(&self) -> [usize; 3] {
        [self.ready[DIRECT].len(), self.ready[COPY].len(), self.ready[COMPUTE].len()]
    }
}

// SAFETY: `ID3D12CommandAllocator` is free-threaded; each spare is owned
// exclusively by `LiveSparePool` until popped exclusively by one thread.
struct LiveSparePool(Mutex<SparePool<ID3D12CommandAllocator>>);
unsafe impl Send for LiveSparePool {}
unsafe impl Sync for LiveSparePool {}

static SPARE_POOL: LiveSparePool = LiveSparePool(Mutex::new(SparePool::new()));
static SPARE_PREWARMED: Once = Once::new();

/// Counters for `XIAOHU_CMD_ALLOC_SPARE`:
/// `[0]` hits, `[1]` fallbacks (missed spare, fell back to inline create),
/// `[2]` refilled on bg workers, `[3]` trimmed (idle or pressure).
static SPARE_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
const SC_HITS: usize = 0;
const SC_FALLBACKS: usize = 1;
const SC_REFILLED: usize = 2;
const SC_TRIMMED: usize = 3;

/// Takes a ready background-created command allocator of `kind` if available,
/// and kicks the background allocation workers to refill when below target.
fn take_spare(kind: usize, device: &ID3D12Device, direct_target: usize) -> Option<ID3D12CommandAllocator> {
    let now = crate::host::now_ms();
    let (taken, should_refill) = {
        let mut pool = SPARE_POOL.0.lock().unwrap_or_else(|e| e.into_inner());
        pool.take(kind, direct_target, now)
    };
    if should_refill && !crate::alloc_bg::enqueue_cmd_alloc_refill(device.clone(), kind) {
        SPARE_POOL.0.lock().unwrap_or_else(|e| e.into_inner()).clear_in_flight(kind);
    }
    if taken.is_some() {
        SPARE_COUNTS[SC_HITS].fetch_add(1, Relaxed);
    } else {
        SPARE_COUNTS[SC_FALLBACKS].fetch_add(1, Relaxed);
    }
    taken
}

/// Idempotent one-time prewarm at device creation when `XIAOHU_CMD_ALLOC_SPARE`
/// is enabled: queues background creation of bounded fresh allocators on
/// `xiaohu-alloc-0/1`.
pub(crate) fn prewarm_spares_once(device: &ID3D12Device) {
    let direct_target = crate::perf_flags::cmd_alloc_spare();
    if direct_target == 0 {
        return;
    }
    SPARE_PREWARMED.call_once(|| {
        for kind in [DIRECT, COPY, COMPUTE] {
            let requested = {
                let mut pool = SPARE_POOL.0.lock().unwrap_or_else(|e| e.into_inner());
                pool.request_refill(kind, direct_target)
            };
            if requested && !crate::alloc_bg::enqueue_cmd_alloc_refill(device.clone(), kind) {
                SPARE_POOL.0.lock().unwrap_or_else(|e| e.into_inner()).clear_in_flight(kind);
            }
        }
    });
}

/// Creates fresh command allocators of `kind` on a background allocation worker
/// (`alloc_bg.rs`) up to the configured per-kind cap, outside `SPARE_POOL`'s
/// lock. Never enters `hitch::Kind::CmdAlloc`.
pub(crate) fn refill_spare_from_bg(device: &ID3D12Device, kind: usize) -> usize {
    let direct_target = crate::perf_flags::cmd_alloc_spare();
    if direct_target == 0 || kind >= 3 {
        SPARE_POOL.0.lock().unwrap_or_else(|e| e.into_inner()).clear_in_flight(kind);
        return 0;
    }
    let mut created = 0usize;
    loop {
        let deficit = {
            let pool = SPARE_POOL.0.lock().unwrap_or_else(|e| e.into_inner());
            pool.deficit(kind, direct_target)
        };
        if deficit == 0 {
            break;
        }
        if !crate::alloc_bg::ram_headroom_allows(SPARE_APPROX_BYTES) {
            break;
        }
        // SAFETY: free-threaded D3D12 device object creation on background worker.
        let alloc = match unsafe { device.CreateCommandAllocator(KINDS[kind]) } {
            Ok(a) => a,
            Err(e) => {
                tracing::debug!(kind, error = %e, "allocators: background spare CreateCommandAllocator failed");
                break;
            }
        };
        let overflow = {
            let mut pool = SPARE_POOL.0.lock().unwrap_or_else(|e| e.into_inner());
            pool.install(kind, direct_target, alloc).err()
        };
        if let Some(extra) = overflow {
            drop(extra);
            break;
        }
        created += 1;
        SPARE_COUNTS[SC_REFILLED].fetch_add(1, Relaxed);
    }
    SPARE_POOL.0.lock().unwrap_or_else(|e| e.into_inner()).clear_in_flight(kind);
    created
}

/// Trims idle or pressure-evicted command-allocator spares, offloading COM
/// teardown to `xiaohu-drop`. Called from `Host::sweep` at 1 Hz when
/// `XIAOHU_CMD_ALLOC_SPARE` or `XIAOHU_CMD_PREWARM` is enabled.
pub(crate) fn trim_spares(now_ms: u64, under_pressure: bool) -> usize {
    let mut total = 0usize;
    let pressure = under_pressure || !crate::alloc_bg::ram_headroom_allows(SPARE_APPROX_BYTES);
    if crate::perf_flags::cmd_alloc_spare() > 0 {
        let removed = {
            let mut pool = SPARE_POOL.0.lock().unwrap_or_else(|e| e.into_inner());
            pool.trim(now_ms, pressure)
        };
        let n = removed.len();
        if n > 0 {
            SPARE_COUNTS[SC_TRIMMED].fetch_add(n as u64, Relaxed);
            crate::host::drop_later(removed);
            total += n;
        }
    }
    if crate::perf_flags::cmd_prewarm() {
        total += trim_prewarmed(now_ms, pressure);
    }
    total
}

fn format_spare_status_line(
    direct_target: usize,
    d_hits: u64,
    d_fallbacks: u64,
    total_hits: u64,
    total_fallbacks: u64,
    total_refilled: u64,
    total_trimmed: u64,
    ready: [usize; 3],
) -> String {
    format!(
        "  cmd allocator spare (XIAOHU_CMD_ALLOC_SPARE={direct_target}): +{d_hits} hits (+{d_fallbacks} fallbacks) \
         since last line; total {total_hits} hits, {total_fallbacks} fallbacks, {total_refilled} refilled, \
         {total_trimmed} trimmed; ready [direct={}, copy={}, compute={}]",
        ready[DIRECT], ready[COPY], ready[COMPUTE],
    )
}

/// Emits one 5-second status line when `XIAOHU_CMD_ALLOC_SPARE` is active.
pub(crate) fn spare_status_line() {
    let direct_target = crate::perf_flags::cmd_alloc_spare();
    if direct_target == 0 {
        return;
    }
    static PREV: Mutex<[u64; 2]> = Mutex::new([0; 2]);
    let hits = SPARE_COUNTS[SC_HITS].load(Relaxed);
    let fallbacks = SPARE_COUNTS[SC_FALLBACKS].load(Relaxed);
    let refilled = SPARE_COUNTS[SC_REFILLED].load(Relaxed);
    let trimmed = SPARE_COUNTS[SC_TRIMMED].load(Relaxed);
    let ready = SPARE_POOL.0.lock().unwrap_or_else(|e| e.into_inner()).ready_counts();
    let (d_hits, d_fallbacks) = {
        let mut p = PREV.lock().unwrap_or_else(|e| e.into_inner());
        let dh = hits.saturating_sub(p[0]);
        let df = fallbacks.saturating_sub(p[1]);
        *p = [hits, fallbacks];
        (dh, df)
    };
    tracing::info!(
        "{}",
        format_spare_status_line(
            direct_target,
            d_hits,
            d_fallbacks,
            hits,
            fallbacks,
            refilled,
            trimmed,
            ready,
        )
    );
}

// ============================================================================
// Load-time primed command allocator & list pre-warming (`XIAOHU_CMD_PREWARM`)
// ============================================================================

/// Pre-created & driver-primed command allocator counts per kind (`DIRECT`,
/// `COPY`, `COMPUTE`). Matches the first-3D-frame burst across 8 subrender
/// recorders + render + submit + copy (~40-55 allocators) so zero allocators
/// pay cold `CreateCommandAllocator` or cold first `list.Reset` on frame 1.
const PREWARM_ALLOC_TARGETS: [usize; 3] = [48, 8, 4];

/// Pre-created & driver-primed closed side command list counts per kind
/// (`Host::closed_list`: `prelude_list`, `behind`, `small_list`, `copy_list`).
const PREWARM_CLOSED_LIST_TARGETS: [usize; 3] = [64, 8, 4];

/// Pre-created & driver-primed closed `DIRECT` `HostList`s seeded into
/// `crate::list::IDLE` (`IDLE_MOST = 1024`) ahead of the first 3D frame's
/// ~150-200 list burst.
const PREWARM_IDLE_LIST_TARGET: usize = 128;

/// Idle retention window before unused pre-warmed command objects are trimmed
/// (180 s: outlasts any 45-90 s loading screen while still releasing spares in
/// steady play; memory pressure trims immediately).
const PREWARM_IDLE_MS: u64 = 180_000;

/// Approximate system RAM footprint of one primed command list (~32 KiB, 0 VRAM).
const PREWARM_LIST_APPROX_BYTES: u64 = 32 << 10;

/// Bounded one-shot pre-warmed pool of primed D3D12 command objects, generic
/// over `T` for deterministic unit testing without a live device.
struct PrewarmedPool<T> {
    ready: [Vec<T>; 3],
    created_ms: u64,
    last_take_ms: [u64; 3],
}

impl<T> PrewarmedPool<T> {
    const fn new() -> Self {
        Self {
            ready: [Vec::new(), Vec::new(), Vec::new()],
            created_ms: 0,
            last_take_ms: [0; 3],
        }
    }

    fn install(&mut self, kind: usize, cap: usize, item: T, now_ms: u64) -> Result<(), T> {
        if kind >= 3 || self.ready[kind].len() >= cap {
            return Err(item);
        }
        if self.created_ms == 0 {
            self.created_ms = now_ms;
        }
        self.ready[kind].push(item);
        Ok(())
    }

    fn take(&mut self, kind: usize, now_ms: u64) -> Option<T> {
        if kind >= 3 {
            return None;
        }
        let item = self.ready[kind].pop()?;
        self.last_take_ms[kind] = now_ms;
        Some(item)
    }

    fn trim(&mut self, now_ms: u64, under_pressure: bool) -> Vec<T> {
        let mut removed = Vec::new();
        for kind in 0..3 {
            if self.ready[kind].is_empty() {
                continue;
            }
            let reference = self.last_take_ms[kind].max(self.created_ms);
            let idle_expired = reference > 0 && now_ms.saturating_sub(reference) >= PREWARM_IDLE_MS;
            if under_pressure || idle_expired {
                removed.append(&mut self.ready[kind]);
            }
        }
        removed
    }

    #[cfg(test)]
    fn ready_counts(&self) -> [usize; 3] {
        [self.ready[DIRECT].len(), self.ready[COPY].len(), self.ready[COMPUTE].len()]
    }
}

// SAFETY: D3D12 command allocators and closed command lists are free-threaded;
// each pre-warmed COM object is owned exclusively by its pool until popped.
struct LivePrewarmedAllocs(Mutex<PrewarmedPool<ID3D12CommandAllocator>>);
unsafe impl Send for LivePrewarmedAllocs {}
unsafe impl Sync for LivePrewarmedAllocs {}

struct LivePrewarmedLists(Mutex<PrewarmedPool<ID3D12GraphicsCommandList>>);
unsafe impl Send for LivePrewarmedLists {}
unsafe impl Sync for LivePrewarmedLists {}

static PREWARMED_ALLOCS: LivePrewarmedAllocs = LivePrewarmedAllocs(Mutex::new(PrewarmedPool::new()));
static PREWARMED_CLOSED_LISTS: LivePrewarmedLists = LivePrewarmedLists(Mutex::new(PrewarmedPool::new()));
static CMD_PREWARM_ONCE: Once = Once::new();

static CMD_PREWARM_CREATED_ALLOCS: AtomicU64 = AtomicU64::new(0);
static CMD_PREWARM_CREATED_IDLE_LISTS: AtomicU64 = AtomicU64::new(0);
static CMD_PREWARM_CREATED_CLOSED_LISTS: AtomicU64 = AtomicU64::new(0);
static CMD_PREWARM_ALLOC_HITS: AtomicU64 = AtomicU64::new(0);
static CMD_PREWARM_CLOSED_LIST_HITS: AtomicU64 = AtomicU64::new(0);
static CMD_PREWARM_FIRST_CONSUMED_LOGGED: AtomicBool = AtomicBool::new(false);

/// Primes a closed `ID3D12GraphicsCommandList` onto `allocator` once off-frame
/// without ever submitting it to any GPU queue:
/// `list.Reset(allocator, None)` -> trivial topology state on `DIRECT` ->
/// `list.Close()` -> `allocator.Reset()`.
///
/// Forces the driver to allocate & map the allocator's initial command-buffer
/// memory and initialize the list's recording context ahead of the first 3D
/// frame while leaving `list` closed (no lease) and `allocator` cleanly reset.
pub(crate) fn prime_closed_list_on(
    allocator: &ID3D12CommandAllocator,
    list: &ID3D12GraphicsCommandList,
    kind: usize,
) -> bool {
    use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
    // SAFETY: `list` is closed and exclusively owned by this thread; neither
    // `list` nor `allocator` is ever submitted to any queue, so resetting
    // `allocator` immediately after `list.Close()` is strictly valid in D3D12.
    unsafe {
        if list.Reset(allocator, None).is_err() {
            return false;
        }
        if kind == DIRECT {
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        }
        if list.Close().is_err() {
            return false;
        }
        allocator.Reset().is_ok()
    }
}

fn note_cmd_prewarm_consumed(what: &'static str) {
    if !CMD_PREWARM_FIRST_CONSUMED_LOGGED.swap(true, Relaxed) {
        tracing::info!(
            first_kind = what,
            alloc_hits = CMD_PREWARM_ALLOC_HITS.load(Relaxed),
            closed_list_hits = CMD_PREWARM_CLOSED_LIST_HITS.load(Relaxed),
            precreated_allocs = CMD_PREWARM_CREATED_ALLOCS.load(Relaxed),
            precreated_idle_lists = CMD_PREWARM_CREATED_IDLE_LISTS.load(Relaxed),
            precreated_closed_lists = CMD_PREWARM_CREATED_CLOSED_LISTS.load(Relaxed),
            "cmd_prewarm (XIAOHU_CMD_PREWARM): first pre-warmed command object consumed by title"
        );
    }
}

fn take_prewarmed_alloc(kind: usize) -> Option<ID3D12CommandAllocator> {
    let now = crate::host::now_ms();
    let taken = PREWARMED_ALLOCS
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take(kind, now);
    if taken.is_some() {
        CMD_PREWARM_ALLOC_HITS.fetch_add(1, Relaxed);
        note_cmd_prewarm_consumed("allocator");
    }
    taken
}

/// Pops a pre-created, driver-primed closed `ID3D12GraphicsCommandList` of
/// `kind` if available (`XIAOHU_CMD_PREWARM=1`).
pub(crate) fn take_prewarmed_closed_list(kind: usize) -> Option<ID3D12GraphicsCommandList> {
    let now = crate::host::now_ms();
    let taken = PREWARMED_CLOSED_LISTS
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take(kind, now);
    if taken.is_some() {
        CMD_PREWARM_CLOSED_LIST_HITS.fetch_add(1, Relaxed);
        note_cmd_prewarm_consumed("closed_list");
    }
    taken
}

fn trim_prewarmed(now_ms: u64, under_pressure: bool) -> usize {
    let removed_allocs = PREWARMED_ALLOCS
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .trim(now_ms, under_pressure);
    let removed_lists = PREWARMED_CLOSED_LISTS
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .trim(now_ms, under_pressure);
    let n = removed_allocs.len() + removed_lists.len();
    if !removed_allocs.is_empty() {
        crate::host::drop_later(removed_allocs);
    }
    if !removed_lists.is_empty() {
        crate::host::drop_later(removed_lists);
    }
    n
}

/// Runs once on `alloc_bg` (`BELOW_NORMAL`, inside `hitch::bg_alloc_scope()`)
/// during loading when `XIAOHU_CMD_PREWARM=1`:
/// 1. Pre-creates and primes `48 DIRECT + 8 COPY + 4 COMPUTE` command
///    allocators into `PREWARMED_ALLOCS`.
/// 2. Pre-creates and primes `64 DIRECT + 8 COPY + 4 COMPUTE` closed side
///    command lists into `PREWARMED_CLOSED_LISTS`.
/// 3. Pre-creates and primes `128` closed `DIRECT` `HostList`s directly into
///    `crate::list::IDLE`.
///
/// Never enters `hitch::Kind::CmdAlloc` and checks RAM headroom before every
/// creation.
pub(crate) fn prewarm_cmd_objects_from_bg() {
    if !crate::perf_flags::cmd_prewarm() {
        return;
    }
    CMD_PREWARM_ONCE.call_once(|| {
        let Some(host) = crate::host::host() else {
            return;
        };
        let started = std::time::Instant::now();
        let now_ms = crate::host::now_ms().max(1);
        let mut alloc_counts = [0usize; 3];
        let mut closed_counts = [0usize; 3];
        let mut idle_lists = 0usize;
        let mut stopped_for_headroom = false;

        // 1. Pre-create and prime command allocators using one temporary
        //    closed command list per kind (dropped immediately after).
        for kind in [DIRECT, COPY, COMPUTE] {
            let target = PREWARM_ALLOC_TARGETS[kind];
            if target == 0 {
                continue;
            }
            let Ok(tmp_list) = closed_list(kind, &host.device) else {
                continue;
            };
            for _ in 0..target {
                if !crate::alloc_bg::ram_headroom_allows(SPARE_APPROX_BYTES) {
                    stopped_for_headroom = true;
                    break;
                }
                // SAFETY: free-threaded D3D12 object creation on alloc_bg.
                let Ok(alloc) = (unsafe { host.device.CreateCommandAllocator(KINDS[kind]) }) else {
                    break;
                };
                if !prime_closed_list_on(&alloc, &tmp_list, kind) {
                    drop(alloc);
                    break;
                }
                let overflow = PREWARMED_ALLOCS
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .install(kind, target, alloc, now_ms)
                    .err();
                if let Some(extra) = overflow {
                    drop(extra);
                    break;
                }
                alloc_counts[kind] += 1;
            }
            if stopped_for_headroom {
                break;
            }
        }

        // 2. Pre-create and prime closed side command lists (`prelude`,
        //    `behind`, `small_list`, `copy_list`) using one temporary allocator
        //    per kind (dropped immediately after).
        if !stopped_for_headroom {
            for kind in [DIRECT, COPY, COMPUTE] {
                let target = PREWARM_CLOSED_LIST_TARGETS[kind];
                if target == 0 {
                    continue;
                }
                // SAFETY: free-threaded D3D12 object creation on alloc_bg.
                let Ok(tmp_alloc) = (unsafe { host.device.CreateCommandAllocator(KINDS[kind]) }) else {
                    continue;
                };
                for _ in 0..target {
                    if !crate::alloc_bg::ram_headroom_allows(PREWARM_LIST_APPROX_BYTES) {
                        stopped_for_headroom = true;
                        break;
                    }
                    let Ok(list) = closed_list(kind, &host.device) else {
                        break;
                    };
                    if !prime_closed_list_on(&tmp_alloc, &list, kind) {
                        drop(list);
                        break;
                    }
                    let overflow = PREWARMED_CLOSED_LISTS
                        .0
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .install(kind, target, list, now_ms)
                        .err();
                    if let Some(extra) = overflow {
                        drop(extra);
                        break;
                    }
                    closed_counts[kind] += 1;
                }
                if stopped_for_headroom {
                    break;
                }
            }
        }

        // 3. Pre-create and prime closed DIRECT HostLists directly into
        //    `list::IDLE` using one temporary DIRECT allocator (dropped right after).
        if !stopped_for_headroom {
            // SAFETY: free-threaded D3D12 object creation on alloc_bg.
            if let Ok(tmp_alloc) = unsafe { host.device.CreateCommandAllocator(KINDS[DIRECT]) } {
                for _ in 0..PREWARM_IDLE_LIST_TARGET {
                    if !crate::alloc_bg::ram_headroom_allows(PREWARM_LIST_APPROX_BYTES) {
                        stopped_for_headroom = true;
                        break;
                    }
                    let Ok(mut hl) = host.new_list_of(false, false) else {
                        break;
                    };
                    hl.mark_title();
                    if !hl.prime_closed_on(&tmp_alloc) {
                        drop(hl);
                        break;
                    }
                    if !crate::list::push_prewarmed_idle_list(Box::new(hl)) {
                        break;
                    }
                    idle_lists += 1;
                }
            }
        }

        let total_allocs = (alloc_counts[DIRECT] + alloc_counts[COPY] + alloc_counts[COMPUTE]) as u64;
        let total_closed = (closed_counts[DIRECT] + closed_counts[COPY] + closed_counts[COMPUTE]) as u64;
        CMD_PREWARM_CREATED_ALLOCS.store(total_allocs, Relaxed);
        CMD_PREWARM_CREATED_IDLE_LISTS.store(idle_lists as u64, Relaxed);
        CMD_PREWARM_CREATED_CLOSED_LISTS.store(total_closed, Relaxed);

        tracing::info!(
            allocs_direct = alloc_counts[DIRECT],
            allocs_copy = alloc_counts[COPY],
            allocs_compute = alloc_counts[COMPUTE],
            idle_lists,
            closed_direct = closed_counts[DIRECT],
            closed_copy = closed_counts[COPY],
            closed_compute = closed_counts[COMPUTE],
            ms = started.elapsed().as_millis() as u64,
            stopped_for_headroom,
            "cmd_prewarm (XIAOHU_CMD_PREWARM): pre-created and primed command allocators and lists on alloc_bg"
        );
    });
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
