//! The title's write-combined heap, committed as it is used.
//!
//! The title commits the whole heap at start (`xmem_init_memtype_heaps`,
//! the console's size for it) and its allocator hands out ranges of it;
//! an allocation that finds no room stops the title at a break. The
//! allocator keeps its books beside the heap, not in it, and takes and
//! frees through two entries of its class (`xmem_extheap_alloc_vfn`,
//! `xmem_extheap_free_vfn`).
//! Nothing of the title's needs a byte of the heap
//! outside a live allocation, and none relies on an allocation's memory
//! being cleared.
//!
//! So the heap is only reserved here ([`on_demand`], asked by
//! `XMemVirtualAlloc`), at a size no quality option reaches, and the two
//! entries are detoured: an allocation's pages are committed when the
//! allocator hands it out ([`allocated`]), and when it is freed the pages
//! no neighbour shares are given back ([`freeing`]). The process then
//! holds what the title has allocated, not the console's worst case.
//!
//! The pages are given back before the allocator hears of the free: until
//! then no other allocation can be handed their range, and one handed a
//! neighbouring range meanwhile commits its own pages again before its
//! caller has the address.
//!
//! With `XIAOHU_WC_HEAP_APART` Windows commits and takes back with the live
//! allocations' lock free ([`apart`]): every thread of the title that allocates or frees here stood
//! behind a call of milliseconds. An allocation is tracked first and its pages
//! committed then, so a neighbour's free leaves the page they share. A free
//! lets the lock go only for the pages that lie in the allocation whole
//! ([`own_pages`]). Its first and last page can belong to a neighbour handed
//! out a moment later: given back after the lock, they would take that one's
//! first bytes along.
//!
//! On the console a freed range stays readable. A read or write of the
//! heap outside a live allocation (the title's after a free, or one of
//! ours of a buffer just released) faults here; the handler commits the
//! page and has the instruction run again, and the count is in the memory
//! line ([`figures`]).
//!
//! At the system's commit limit an allocation's commit is tried again a few
//! times, the live allocations' lock let go meanwhile so a free can give
//! pages back ([`COMMIT_RETRIES`]); still refused, the allocation stays
//! live and uncommitted, its pages committed one by one as they are touched,
//! and a page the handler cannot commit either, two seconds long
//! ([`commit_touched`]), is recorded
//! (`xiaohu_core::commit`) and left to the crash report.
//!
//! With `XIAOHU_TITLE_HEAPS_ON_TOUCH` the whole 64 KiB chunks of a large
//! allocation are not committed here either: they wait for their first touch
//! (`crate::ontouch`), which most never see, since what the GPU alone writes
//! lives in the card's memory. Only the head and the tail, which a
//! neighbour's pages may share, are committed when it is handed out.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::atomic::Ordering::Relaxed;

use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_DECOMMIT, VirtualAlloc, VirtualFree};

/// The host's page.
const PAGE: usize = 4096;

/// The title's allocator object for the heap, 0 until [`arm`].
static ALLOCATOR: AtomicUsize = AtomicUsize::new(0);
/// The heap's reservation and the protection its pages are committed with,
/// zeros until [`reserved`].
static RANGE: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static PROTECT: AtomicUsize = AtomicUsize::new(0);
/// A live allocation and the eager-commit bytes credited to it in `COUNTS[0]`.
/// Credits are per range, so a shared page can be counted more than once.
struct LiveRange {
    len: usize,
    eager_commit_credit: u64,
    /// Its eager commit was refused: its pages are committed as they are
    /// touched ([`install`]'s handler).
    commit_failed: bool,
    /// Bytes of it left to `crate::ontouch`: neither committed nor credited
    /// here.
    on_touch: u64,
}

/// Tries of a commit refused at the commit limit, again, after a yield
/// each: a free on another thread meanwhile gives commit back.
const COMMIT_RETRIES: usize = 3;
/// Naps of 10 ms ([`touch_nap`]) in which a page touched at the commit limit
/// is asked for again: Windows grows the page file meanwhile, or another
/// thread or program gives memory back. The other way out is the crash.
const TOUCH_NAPS: u32 = 200;
/// Refused commits said in full before only the powers of two are.
const SAID_REFUSALS: u64 = 8;

/// Live allocations by address.
static LIVE: Mutex<BTreeMap<usize, LiveRange>> = Mutex::new(BTreeMap::new());
/// Eager-commit credits for live ranges now and at most (a shared page may
/// count once per range), pages committed by the handler, and commits the
/// host refused; then, since [`figures`] last took them, the commits of
/// [`allocated`], nanoseconds in them, the decommits of [`freeing`] and
/// nanoseconds in them.
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
const COMMITS: usize = 4;
const COMMIT_NS: usize = 5;
const DECOMMITS: usize = 6;
const DECOMMIT_NS: usize = 7;
/// Frames presented when [`figures`] last took the per-frame counts.
static FIGURES_FRAME: AtomicU64 = AtomicU64::new(0);

/// The detours on the allocator's entries are in place for the allocator
/// object at `allocator`: from now on the heap's reservation is not
/// committed. Call before the title runs.
pub fn arm(allocator: usize) {
    ALLOCATOR.store(allocator, Relaxed);
}

/// Whether a reservation with these arguments of `XMemVirtualAlloc` is the
/// heap's and is to be made without its commit.
pub fn on_demand(kind: u32, flags: u64, protect: u32) -> bool {
    ALLOCATOR.load(Relaxed) != 0 && crate::regions::is_wc_heap(kind, flags, protect)
}

/// The heap was reserved at `[base, base + len)`, its pages to be
/// committed with the host protection `protect`.
pub fn reserved(base: usize, len: usize, protect: u32) {
    PROTECT.store(protect as usize, Relaxed);
    RANGE[1].store(base + len, Relaxed);
    // Release: pairs with Acquire loads of `RANGE[0]` in `range()` / `snapshot()`,
    // publishing `RANGE[1]` before `RANGE[0]` becomes non-zero.
    RANGE[0].store(base, Ordering::Release);
    install();
    crate::ontouch::wc_heap(base, len, protect);
}

/// A test's heap is no longer the write-combined heap.
#[cfg(test)]
pub(crate) fn forget_for_test() {
    RANGE[0].store(0, Ordering::Release);
}

/// The reserved `[base, end)` range of the on-demand write-combined heap, or
/// `None` while the heap is the title's own commit.
pub(crate) fn range() -> Option<(usize, usize)> {
    // Acquire: pairs with Release store of `RANGE[0]` in `reserved()`.
    let base = RANGE[0].load(Ordering::Acquire);
    if base == 0 {
        return None;
    }
    let end = RANGE[1].load(Relaxed);
    (end > base).then_some((base, end))
}

fn in_range(at: usize) -> bool {
    let base = RANGE[0].load(Relaxed);
    base != 0 && base <= at && at < RANGE[1].load(Relaxed)
}

fn held(live: &Mutex<BTreeMap<usize, LiveRange>>) -> std::sync::MutexGuard<'_, BTreeMap<usize, LiveRange>> {
    live.lock().unwrap_or_else(|e| e.into_inner())
}

/// `XIAOHU_WC_HEAP_APART` (alias `VICTORY_WC_HEAP_APART`), off until its run: the
/// host's calls are made with the live allocations' lock free (module
/// comment). `0`: under it, as before the switch.
pub(crate) fn apart() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_WC_HEAP_APART", "VICTORY_WC_HEAP_APART").unwrap_or(false)
    })
}

/// The least a free gives back with the lock free: less takes microseconds,
/// and apart it is up to three calls where one does.
const APART_LEAST: usize = 64 << 10;

fn page_up(at: usize) -> Option<usize> {
    at.checked_add(PAGE - 1).map(|end| end & !(PAGE - 1))
}

fn page_span(at: usize, len: usize) -> Option<(usize, usize)> {
    let end = at.checked_add(len.max(1))?;
    Some((at & !(PAGE - 1), page_up(end)?))
}

/// Tracks `(at, len)` in `live` before committing `[from, to)`, so a failed
/// commit still protects the allocation's range from a neighbour's free.
#[cfg(test)]
fn commit_and_track(
    live: &mut BTreeMap<usize, LiveRange>,
    committed: &AtomicU64,
    peak: &AtomicU64,
    at: usize,
    len: usize,
    commit: impl FnOnce(usize, usize) -> bool,
) -> bool {
    commit_part_and_track(live, committed, peak, at, len, 0, commit)
}

/// [`commit_and_track`] for an allocation of whose pages `commit` leaves
/// `on_touch` bytes to `crate::ontouch`.
fn commit_part_and_track(
    live: &mut BTreeMap<usize, LiveRange>,
    committed: &AtomicU64,
    peak: &AtomicU64,
    at: usize,
    len: usize,
    on_touch: u64,
    commit: impl FnOnce(usize, usize) -> bool,
) -> bool {
    let len = len.max(1);
    let Some((from, to)) = track(live, committed, at, len, on_touch) else {
        return false;
    };
    let range = live.get_mut(&at).expect("the range was just inserted");
    if !commit(from, to - from) {
        range.commit_failed = true;
        return false;
    }
    credit(range, committed, peak, (to - from) as u64);
    true
}

/// [`commit_part_and_track`] with the lock let go for the commit: the range is
/// tracked before, so a neighbour's free leaves the page both share, and nobody
/// has the allocation's address before this returns.
fn track_and_commit_apart(
    live: &Mutex<BTreeMap<usize, LiveRange>>,
    committed: &AtomicU64,
    peak: &AtomicU64,
    at: usize,
    len: usize,
    on_touch: u64,
    commit: impl FnOnce(usize, usize) -> bool,
) -> bool {
    let len = len.max(1);
    let Some((from, to)) = track(&mut held(live), committed, at, len, on_touch) else {
        return false;
    };
    let done = commit(from, to - from);
    if let Some(range) = held(live).get_mut(&at).filter(|r| r.len == len) {
        if done {
            credit(range, committed, peak, (to - from) as u64);
        } else {
            range.commit_failed = true;
        }
    }
    done
}

/// Tracks `(at, len)` in `live`, nothing of it credited yet; the pages it
/// lies on. `None`, nothing tracked, where it overflows the address space.
fn track(
    live: &mut BTreeMap<usize, LiveRange>,
    committed: &AtomicU64,
    at: usize,
    len: usize,
    on_touch: u64,
) -> Option<(usize, usize)> {
    let span = page_span(at, len)?;
    if let Some(previous) = live.insert(
        at,
        LiveRange {
            len,
            eager_commit_credit: 0,
            commit_failed: false,
            on_touch,
        },
    ) && previous.eager_commit_credit > 0
    {
        committed.fetch_sub(previous.eager_commit_credit, Relaxed);
    }
    Some(span)
}

/// Credits `bytes`, less what is left to `crate::ontouch`, to `range`.
fn credit(range: &mut LiveRange, committed: &AtomicU64, peak: &AtomicU64, bytes: u64) {
    let bytes = bytes.saturating_sub(range.on_touch);
    range.eager_commit_credit = bytes;
    range.commit_failed = false;
    let now = committed.fetch_add(bytes, Relaxed) + bytes;
    peak.fetch_max(now, Relaxed);
}

/// How a commit tried again for a live allocation ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recommit {
    /// The allocation `(at, len)` is no longer live with its commit
    /// refused (freed, or handed out again and committed): nothing tried.
    Gone,
    Committed,
    Refused,
}

/// Tries again the commit of `[at, at + len)`, if that is still a live
/// allocation whose commit was refused: a free while the lock was let go
/// may have given its pages back, and they must not be committed again.
fn recommit_if_still_failed(
    live: &mut BTreeMap<usize, LiveRange>,
    committed: &AtomicU64,
    peak: &AtomicU64,
    at: usize,
    len: usize,
    commit: impl FnOnce(usize, usize) -> bool,
) -> Recommit {
    let len = len.max(1);
    let Some(range) = live.get_mut(&at).filter(|r| r.len == len && r.commit_failed) else {
        return Recommit::Gone;
    };
    let Some((from, to)) = page_span(at, len) else {
        return Recommit::Gone;
    };
    if !commit(from, to - from) {
        return Recommit::Refused;
    }
    credit(range, committed, peak, (to - from) as u64);
    Recommit::Committed
}

/// [`recommit_if_still_failed`] with the lock let go for the commit. The
/// allocation is looked for again after it: only what is still live and
/// refused is credited.
fn recommit_apart(
    live: &Mutex<BTreeMap<usize, LiveRange>>,
    committed: &AtomicU64,
    peak: &AtomicU64,
    at: usize,
    len: usize,
    commit: impl FnOnce(usize, usize) -> bool,
) -> Recommit {
    let len = len.max(1);
    let waits = |r: &LiveRange| r.len == len && r.commit_failed;
    if !held(live).get(&at).is_some_and(waits) {
        return Recommit::Gone;
    }
    let Some((from, to)) = page_span(at, len) else {
        return Recommit::Gone;
    };
    if !commit(from, to - from) {
        return Recommit::Refused;
    }
    match held(live).get_mut(&at).filter(|r| waits(r)) {
        Some(range) => {
            credit(range, committed, peak, (to - from) as u64);
            Recommit::Committed
        }
        None => Recommit::Gone,
    }
}

/// Commits `[from, from + bytes)` of the heap, timed and counted; the
/// host's error if it refused.
fn commit_pages(from: usize, bytes: usize) -> Result<(), std::io::Error> {
    let started = std::time::Instant::now();
    // SAFETY: pages of the heap's reservation; committing a committed page
    // leaves it as it is.
    let done = unsafe { VirtualAlloc(from as *const _, bytes, MEM_COMMIT, PROTECT.load(Relaxed) as u32) };
    // Read before anything else can set the thread's last error.
    let error = done.is_null().then(std::io::Error::last_os_error);
    COUNTS[COMMIT_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    COUNTS[COMMITS].fetch_add(1, Relaxed);
    error.map_or(Ok(()), Err)
}

/// [`commit_pages`] of `[from, from + bytes)` without `later`, the part of it
/// that waits for its first touch (`crate::ontouch::allocated`).
fn commit_around(from: usize, bytes: usize, later: Option<(usize, usize)>) -> Result<(), std::io::Error> {
    let Some((a, b)) = later else {
        return commit_pages(from, bytes);
    };
    if from < a {
        commit_pages(from, a - from)?;
    }
    if b < from + bytes {
        commit_pages(b, from + bytes - b)?;
    }
    Ok(())
}

/// Untracks `at` from `live`, subtracts its eager-committed bytes from
/// `committed`, and returns the `[from, to)` page range not shared by any
/// live neighbour.
fn untrack_and_decommit_range(
    live: &mut BTreeMap<usize, LiveRange>,
    committed: &AtomicU64,
    at: usize,
) -> Option<(usize, usize)> {
    let range = live.get(&at)?;
    let (span_from, span_to) = page_span(at, range.len)?;
    let below_end = live
        .range(..at)
        .next_back()
        .map_or(Some(0), |(&a, range)| a.checked_add(range.len))?;
    let below = page_up(below_end)?;
    let above = live
        .range((std::ops::Bound::Excluded(at), std::ops::Bound::Unbounded))
        .next()
        .map_or(usize::MAX, |(&a, _)| a);
    let from = span_from.max(below);
    let to = span_to.min(above & !(PAGE - 1));
    let range = live.remove(&at)?;
    if range.eager_commit_credit > 0 {
        committed.fetch_sub(range.eager_commit_credit, Relaxed);
    }
    Some((from, to))
}

/// The part of `[from, to)`, what a free of `[at, at + len)` gives back
/// ([`untrack_and_decommit_range`]), that no allocation handed out meanwhile
/// can reach: the pages that lie in the allocation whole, which its allocator
/// has not taken back yet. `None` where it is less than [`APART_LEAST`].
fn own_pages(at: usize, len: usize, (from, to): (usize, usize)) -> Option<(usize, usize)> {
    let a = page_up(at)?.max(from);
    let b = (at.checked_add(len)? & !(PAGE - 1)).min(to);
    (b.saturating_sub(a) >= APART_LEAST).then_some((a, b))
}

/// The allocation at `at` is about to be freed: untracks it and has `free`
/// give back (address, bytes) the pages no live neighbour shares. With
/// `apart` its own pages go after the lock, and only the pages at its ends
/// under it.
fn give_back(
    live: &Mutex<BTreeMap<usize, LiveRange>>,
    committed: &AtomicU64,
    at: usize,
    apart: bool,
    mut free: impl FnMut(usize, usize),
) {
    let own = {
        let mut live = held(live);
        let Some(range) = live.get(&at) else {
            return;
        };
        let len = range.len;
        if range.on_touch != 0 {
            crate::ontouch::freed(at, len);
        }
        let Some((from, to)) = untrack_and_decommit_range(&mut live, committed, at) else {
            return;
        };
        let own = if apart { own_pages(at, len, (from, to)) } else { None };
        let (a, b) = own.unwrap_or((to, to));
        for (from, to) in [(from, a), (b, to)] {
            if from < to {
                free(from, to - from);
            }
        }
        own
    };
    if let Some((a, b)) = own {
        free(a, b - a);
    }
}

/// Gives `[from, from + bytes)` of the heap back to the host, timed and
/// counted.
fn decommit_pages(from: usize, bytes: usize) {
    let started = std::time::Instant::now();
    // SAFETY: whole pages of the heap's reservation that no live allocation
    // reaches and none is handed meanwhile ([`give_back`]).
    unsafe { VirtualFree(from as *mut _, bytes, MEM_DECOMMIT) };
    COUNTS[DECOMMIT_NS].fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    COUNTS[DECOMMITS].fetch_add(1, Relaxed);
}

/// The allocator object `allocator` handed out `[at, at + len)`: its pages
/// are committed before the caller has the address.
pub fn allocated(allocator: usize, at: usize, len: usize) {
    if at == 0 || allocator != ALLOCATOR.load(Relaxed) || !in_range(at) {
        return;
    }
    let mut refused = None;
    // Told before the allocation is tracked: nobody has its address yet.
    let later = crate::ontouch::allocated(at, len);
    let on_touch = later.map_or(0, |(a, b)| (b - a) as u64);
    let commit = |from, bytes| commit_around(from, bytes, later).map_err(|e| refused = Some(e)).is_ok();
    let ok = if apart() {
        track_and_commit_apart(&LIVE, &COUNTS[0], &COUNTS[1], at, len, on_touch, commit)
    } else {
        commit_part_and_track(&mut held(&LIVE), &COUNTS[0], &COUNTS[1], at, len, on_touch, commit)
    };
    if ok {
        return;
    }
    // The range overflows the address space: nothing was tried.
    let Some(mut error) = refused else {
        refused_commit(at, len, None);
        return;
    };
    // At the commit limit, again after a yield, without the lock: a free on
    // another thread can give pages back meanwhile.
    for _ in 0..COMMIT_RETRIES {
        if !xiaohu_core::commit::is_commitment_limit(&error) {
            break;
        }
        std::thread::yield_now();
        let mut again = None;
        let commit = |from, bytes| commit_around(from, bytes, later).map_err(|e| again = Some(e)).is_ok();
        let outcome = if apart() {
            recommit_apart(&LIVE, &COUNTS[0], &COUNTS[1], at, len, commit)
        } else {
            recommit_if_still_failed(&mut held(&LIVE), &COUNTS[0], &COUNTS[1], at, len, commit)
        };
        match (outcome, again) {
            (Recommit::Refused, Some(e)) => error = e,
            // Committed, or no longer this allocation's to commit.
            _ => return,
        }
    }
    if xiaohu_core::commit::is_commitment_limit(&error) {
        xiaohu_core::commit::record_failure(
            xiaohu_core::commit::Subsystem::WriteCombinedHeap,
            at,
            len,
            xiaohu_core::commit::ERROR_COMMITMENT_LIMIT,
        );
    }
    refused_commit(at, len, Some(&error));
}

/// An allocation whose eager commit stays refused (`error`, `None` for a
/// range past the address space): counted, and said for the first
/// [`SAID_REFUSALS`] and then at each power of two.
fn refused_commit(at: usize, len: usize, error: Option<&std::io::Error>) {
    let n = COUNTS[3].fetch_add(1, Relaxed) + 1;
    if n > SAID_REFUSALS && !n.is_power_of_two() {
        return;
    }
    let error = error.map_or_else(|| "the range overflows the address space".to_owned(), ToString::to_string);
    let figures = xiaohu_core::commit::system_commit_mib();
    tracing::error!(
        at = format_args!("{at:#x}"),
        len,
        error,
        refused = n,
        committed_mib = figures.map(|f| f.committed_mib),
        limit_mib = figures.map(|f| f.limit_mib),
        "write-combined heap: an allocation's pages could not be committed; they are committed as they are \
         touched (said for the first {SAID_REFUSALS}, then at each power of two)"
    );
}

/// The allocator object `allocator` is about to free the allocation at
/// `at`: the pages no live neighbour shares are given back.
pub fn freeing(allocator: usize, at: usize) {
    if at == 0 || allocator != ALLOCATOR.load(Relaxed) || !in_range(at) {
        return;
    }
    give_back(&LIVE, &COUNTS[0], at, apart(), decommit_pages);
}

/// Non-destructive atomic snapshot of the on-demand write-combined heap's
/// state, for the once-a-minute memory report. Does not reset the per-frame
/// commit/decommit counters read by [`figures`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    /// Reserved span size in bytes (`end - base`).
    pub(crate) reserved: u64,
    /// Current live-range eager-commit credit in bytes (shared pages can be
    /// credited once per overlapping allocation).
    pub(crate) committed_credit: u64,
    /// Peak live-range eager-commit credit in bytes.
    pub(crate) peak_credit: u64,
    /// Pages committed by the vectored exception handler on access outside
    /// a live allocation (or of a refused allocation).
    pub(crate) fault_pages: u64,
    /// Eager commits refused by the host.
    pub(crate) refused: u64,
}

/// Reads [`Snapshot`] using only atomic loads (`None` while the heap is not
/// managed on demand).
pub(crate) fn snapshot() -> Option<Snapshot> {
    let (base, end) = range()?;
    Some(Snapshot {
        reserved: end.saturating_sub(base) as u64,
        committed_credit: COUNTS[0].load(Relaxed),
        peak_credit: COUNTS[1].load(Relaxed),
        fault_pages: COUNTS[2].load(Relaxed),
        refused: COUNTS[3].load(Relaxed),
    })
}

/// Per-range eager-commit credits for live allocations now and at most (a
/// page shared by allocations is counted once for each range), pages the
/// handler committed for an access outside a live allocation, and commits
/// the host refused; then per frame since the last call, commits, milliseconds
/// in them, decommits and milliseconds in them. These diagnostic credits are
/// not a unique-page total or a budget measurement. `None` while the heap is
/// the title's own commit.
pub(crate) fn figures() -> Option<([u64; 4], [f64; 4])> {
    if RANGE[0].load(Relaxed) == 0 {
        return None;
    }
    let now = crate::queue::presented();
    let frames = now.saturating_sub(FIGURES_FRAME.swap(now, Relaxed)).max(1) as f64;
    let per_frame = [COMMITS, COMMIT_NS, DECOMMITS, DECOMMIT_NS].map(|i| {
        let n = COUNTS[i].swap(0, Relaxed) as f64 / frames;
        if i == COMMIT_NS || i == DECOMMIT_NS {
            n / 1e6
        } else {
            n
        }
    });
    Some((std::array::from_fn(|i| COUNTS[i].load(Relaxed)), per_frame))
}

/// Whether `at` lies in a live allocation of `live` whose eager commit was
/// refused.
fn refused_live_at(live: &BTreeMap<usize, LiveRange>, at: usize) -> bool {
    live.range(..=at)
        .next_back()
        .is_some_and(|(&start, range)| range.commit_failed && at - start < range.len)
}

/// For a handler of a touched page, where a refusal ends the game: `ask`s for
/// its commit (the host's error code if refused), again after a few yields,
/// then after a `nap` each, [`TOUCH_NAPS`] at most, while the refusal is the
/// commit limit's. The naps it took, or the last error. Takes no lock and no
/// memory.
pub fn commit_touched(mut ask: impl FnMut() -> Result<(), i32>, mut nap: impl FnMut()) -> Result<u32, i32> {
    let mut asked = ask();
    for _ in 0..COMMIT_RETRIES {
        if asked.is_ok() {
            break;
        }
        std::thread::yield_now();
        asked = ask();
    }
    let mut naps = 0;
    while let Err(code) = asked {
        if naps == TOUCH_NAPS || !xiaohu_core::commit::is_commitment_limit_code(Some(code)) {
            return Err(code);
        }
        nap();
        naps += 1;
        asked = ask();
    }
    Ok(naps)
}

/// The nap of [`commit_touched`]: 10 ms.
pub fn touch_nap() {
    // SAFETY: takes a plain duration.
    unsafe { windows_sys::Win32::System::Threading::Sleep(10) };
}

/// Installs the handler for an access of the heap outside a live
/// allocation, once. (`crate::ontouch` has it installed before its own, which
/// must be asked first.)
pub(crate) fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn outside(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let (what, at) = (r.ExceptionInformation[0], r.ExceptionInformation[1]);
        if what > 1 || !in_range(at) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let page = at & !(PAGE - 1);
        // SAFETY: a page of the heap's reservation. No lock is taken: a
        // free giving the same page back at this moment leaves it to fault
        // once more.
        let commit = || {
            let done = unsafe { VirtualAlloc(page as *const _, PAGE, MEM_COMMIT, PROTECT.load(Relaxed) as u32) };
            if done.is_null() {
                // `raw_os_error` of the last error: a plain code, no allocation.
                Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
            } else {
                Ok(())
            }
        };
        // Refused (the commit limit): again, for a while, with no lock taken
        // and nothing allocated; then recorded for the crash report, which
        // this fault, passed on, ends in.
        let naps = match commit_touched(commit, touch_nap) {
            Ok(naps) => naps,
            Err(code) => {
                xiaohu_core::commit::record_failure(xiaohu_core::commit::Subsystem::WriteCombinedFault, page, PAGE, code);
                return EXCEPTION_CONTINUE_SEARCH;
            }
        };
        if naps != 0 {
            tracing::warn!(
                at = format_args!("{at:#x}"),
                waited_ms = naps * 10,
                "write-combined heap: Windows refused a page at its commit limit and gave it after a wait"
            );
        }
        if COUNTS[2].fetch_add(1, Relaxed) < 8 {
            // A page of a live allocation whose eager commit was refused is
            // that allocation's, not an access outside it. Only looked up if
            // the lock is free: a handler never waits for it.
            let of_refused = match LIVE.try_lock() {
                Ok(live) => refused_live_at(&live, at),
                Err(std::sync::TryLockError::Poisoned(e)) => refused_live_at(&e.into_inner(), at),
                Err(std::sync::TryLockError::WouldBlock) => false,
            };
            if of_refused {
                tracing::warn!(
                    at = format_args!("{at:#x}"),
                    code = format_args!("{:#x}", r.ExceptionAddress as usize),
                    write = what == 1,
                    "write-combined heap: a page of an uncommitted live allocation was committed on fault"
                );
            } else {
                tracing::warn!(
                    at = format_args!("{at:#x}"),
                    code = format_args!("{:#x}", r.ExceptionAddress as usize),
                    write = what == 1,
                    "write-combined heap: an access outside a live allocation, its page committed"
                );
            }
        }
        EXCEPTION_CONTINUE_EXECUTION
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: a handler that reads the record it is given and commits
    // memory of ours.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(outside));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_touched_page_waits_out_the_commit_limit_and_nothing_else() {
        const LIMIT: i32 = xiaohu_core::commit::ERROR_COMMITMENT_LIMIT;
        // How the host answers while `until` naps have not passed.
        let run = |until: u32, code: i32| {
            let naps = std::cell::Cell::new(0);
            let mut asks = 0;
            let got = commit_touched(
                || {
                    asks += 1;
                    if naps.get() < until { Err(code) } else { Ok(()) }
                },
                || naps.set(naps.get() + 1),
            );
            (got, naps.get(), asks)
        };
        assert_eq!(run(0, LIMIT), (Ok(0), 0, 1), "given at once: asked once");
        // 300 ms at the limit, then a page: the crash of before.
        let yields = COMMIT_RETRIES as u32;
        assert_eq!(run(30, LIMIT), (Ok(30), 30, 1 + yields + 30));
        assert_eq!(run(TOUCH_NAPS, LIMIT).0, Ok(TOUCH_NAPS));
        assert_eq!(run(u32::MAX, LIMIT), (Err(LIMIT), TOUCH_NAPS, 1 + yields + TOUCH_NAPS), "not for ever");
        // Another refusal (no such address) will not pass: no nap.
        assert_eq!(run(u32::MAX, 487), (Err(487), 0, 1 + yields));
    }

    #[test]
    fn failed_commit_then_first_touch_preserves_shared_page_until_a_frees() {
        let mut live = BTreeMap::new();
        let committed = AtomicU64::new(0);
        let peak = AtomicU64::new(0);
        let mut pages = BTreeMap::new();

        let a = 0x10000;
        let b = 0x10100;
        assert!(!commit_and_track(
            &mut live,
            &committed,
            &peak,
            a,
            64,
            |_, _| false
        ));
        assert_eq!(live.get(&a).unwrap().eager_commit_credit, 0);
        assert_eq!(committed.load(Relaxed), 0);

        assert!(commit_and_track(
            &mut live,
            &committed,
            &peak,
            b,
            64,
            |from, bytes| {
                pages.insert(from, vec![0; bytes]);
                true
            }
        ));
        assert_eq!(committed.load(Relaxed), PAGE as u64);
        assert_eq!(peak.load(Relaxed), PAGE as u64);

        // Lock-free first-touch handler (`outside`) commits page 0x10000
        // without touching `live` or `committed`, and A writes to it.
        pages.entry(0x10000).or_insert_with(|| vec![0; PAGE]);
        let marker = [0x5a; 8];
        pages.get_mut(&0x10000).unwrap()[..marker.len()].copy_from_slice(&marker);

        let decommit_b = untrack_and_decommit_range(&mut live, &committed, b).unwrap();
        assert!(decommit_b.0 >= decommit_b.1);
        assert_eq!(committed.load(Relaxed), 0);
        assert_eq!(&pages[&0x10000][..marker.len()], marker);
        assert!(live.contains_key(&a));

        let (from_a, to_a) = untrack_and_decommit_range(&mut live, &committed, a).unwrap();
        assert_eq!((from_a, to_a), (0x10000, 0x11000));
        for page in (from_a..to_a).step_by(PAGE) {
            pages.remove(&page);
        }
        assert!(pages.is_empty());
        assert_eq!(committed.load(Relaxed), 0);
    }

    #[test]
    fn failed_commit_alone_and_duplicate_address_keep_committed_exact() {
        let mut live = BTreeMap::new();
        let committed = AtomicU64::new(0);
        let peak = AtomicU64::new(0);

        assert!(!commit_and_track(
            &mut live,
            &committed,
            &peak,
            0x20000,
            64,
            |_, _| false
        ));
        assert_eq!(committed.load(Relaxed), 0);
        assert_eq!(
            untrack_and_decommit_range(&mut live, &committed, 0x20000),
            Some((0x20000, 0x21000))
        );
        assert_eq!(committed.load(Relaxed), 0);

        assert!(commit_and_track(
            &mut live,
            &committed,
            &peak,
            0x30000,
            64,
            |_, _| true
        ));
        assert_eq!(committed.load(Relaxed), PAGE as u64);

        // Re-allocating the same address without a free drops the previous credit.
        assert!(!commit_and_track(
            &mut live,
            &committed,
            &peak,
            0x30000,
            64,
            |_, _| false
        ));
        assert_eq!(committed.load(Relaxed), 0);
        assert_eq!(
            untrack_and_decommit_range(&mut live, &committed, 0x30000),
            Some((0x30000, 0x31000))
        );
        assert_eq!(committed.load(Relaxed), 0);
    }

    #[test]
    fn successful_overlapping_ranges_credit_shared_page_until_both_are_freed() {
        for free_first in [0x10000, 0x10100] {
            let mut live = BTreeMap::new();
            let committed = AtomicU64::new(0);
            let peak = AtomicU64::new(0);
            let a = 0x10000;
            let b = 0x10100;

            assert!(commit_and_track(
                &mut live,
                &committed,
                &peak,
                a,
                64,
                |_, _| true
            ));
            assert!(commit_and_track(
                &mut live,
                &committed,
                &peak,
                b,
                64,
                |_, _| true
            ));
            assert_eq!(committed.load(Relaxed), (2 * PAGE) as u64);
            assert_eq!(peak.load(Relaxed), (2 * PAGE) as u64);

            let free_second = if free_first == a { b } else { a };
            let first_span = untrack_and_decommit_range(&mut live, &committed, free_first).unwrap();
            assert!(first_span.0 >= first_span.1);
            assert_eq!(committed.load(Relaxed), PAGE as u64);

            let last_span = untrack_and_decommit_range(&mut live, &committed, free_second).unwrap();
            assert_eq!(last_span, (0x10000, 0x11000));
            assert_eq!(committed.load(Relaxed), 0);
        }
    }

    #[test]
    fn a_refused_commit_marks_the_range_and_a_retry_commits_only_a_still_refused_range() {
        let mut live = BTreeMap::new();
        let committed = AtomicU64::new(0);
        let peak = AtomicU64::new(0);
        let a = 0x40000;

        assert!(!commit_and_track(&mut live, &committed, &peak, a, 64, |_, _| false));
        assert!(live[&a].commit_failed);
        // Refused again: still marked, nothing credited.
        let refused = recommit_if_still_failed(&mut live, &committed, &peak, a, 64, |_, _| false);
        assert_eq!(refused, Recommit::Refused);
        assert!(live[&a].commit_failed);
        assert_eq!(committed.load(Relaxed), 0);
        // Committed on a retry: credited and no longer marked.
        let mut asked = None;
        let retried = recommit_if_still_failed(&mut live, &committed, &peak, a, 64, |from, bytes| {
            asked = Some((from, bytes));
            true
        });
        assert_eq!(retried, Recommit::Committed);
        assert_eq!(asked, Some((0x40000, PAGE)));
        assert!(!live[&a].commit_failed);
        assert_eq!(committed.load(Relaxed), PAGE as u64);
        assert_eq!(peak.load(Relaxed), PAGE as u64);
        // Committed now: a later retry touches nothing.
        let again = recommit_if_still_failed(&mut live, &committed, &peak, a, 64, |_, _| {
            panic!("a committed range is not committed again")
        });
        assert_eq!(again, Recommit::Gone);
        assert_eq!(untrack_and_decommit_range(&mut live, &committed, a), Some((0x40000, 0x41000)));
        assert_eq!(committed.load(Relaxed), 0);
    }

    #[test]
    fn a_retry_never_commits_a_range_freed_or_handed_out_again_meanwhile() {
        let mut live = BTreeMap::new();
        let committed = AtomicU64::new(0);
        let peak = AtomicU64::new(0);
        let a = 0x50000;
        let never = |_: usize, _: usize| -> bool { panic!("a range no longer refused is not committed") };

        // Freed while the lock was let go: its pages went back.
        assert!(!commit_and_track(&mut live, &committed, &peak, a, 64, |_, _| false));
        untrack_and_decommit_range(&mut live, &committed, a).unwrap();
        assert_eq!(recommit_if_still_failed(&mut live, &committed, &peak, a, 64, never), Recommit::Gone);
        assert!(live.is_empty());

        // Handed out again at the same address with another size.
        assert!(!commit_and_track(&mut live, &committed, &peak, a, 64, |_, _| false));
        untrack_and_decommit_range(&mut live, &committed, a).unwrap();
        assert!(!commit_and_track(&mut live, &committed, &peak, a, 0x2000, |_, _| false));
        assert_eq!(recommit_if_still_failed(&mut live, &committed, &peak, a, 64, never), Recommit::Gone);
        assert!(live[&a].commit_failed, "the new allocation's own mark is kept");

        // Handed out again with the same size and committed by its own call.
        untrack_and_decommit_range(&mut live, &committed, a).unwrap();
        assert!(commit_and_track(&mut live, &committed, &peak, a, 64, |_, _| true));
        assert_eq!(recommit_if_still_failed(&mut live, &committed, &peak, a, 64, never), Recommit::Gone);
        assert_eq!(committed.load(Relaxed), PAGE as u64, "credited once");
    }

    #[test]
    fn a_fault_is_told_as_a_refused_allocations_only_inside_one() {
        let mut live = BTreeMap::new();
        let committed = AtomicU64::new(0);
        let peak = AtomicU64::new(0);
        let (refused, fine) = (0x60000, 0x70000);
        assert!(!commit_and_track(&mut live, &committed, &peak, refused, 0x1800, |_, _| false));
        assert!(commit_and_track(&mut live, &committed, &peak, fine, 0x1800, |_, _| true));

        assert!(refused_live_at(&live, refused));
        assert!(refused_live_at(&live, refused + 0x17ff));
        // Past its end (the rest of its last page), a committed allocation,
        // below every allocation and above the last.
        assert!(!refused_live_at(&live, refused + 0x1800));
        assert!(!refused_live_at(&live, fine + 0x10));
        assert!(!refused_live_at(&live, refused - 1));
        assert!(!refused_live_at(&live, fine + 0x10_0000));
    }

    /// The order that would lose a neighbour's bytes: A is freed and its pages
    /// go back with the lock free; before they are gone the allocator hands out
    /// B, which begins on A's last page, and B's owner writes there.
    #[test]
    fn a_neighbour_handed_out_while_a_free_gives_pages_back_keeps_its_first_bytes() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE};
        const SIZE: usize = 1 << 20;
        // SAFETY: a reservation of our own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), SIZE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        let commit = |from: usize, bytes: usize| {
            // SAFETY: pages of the reservation above.
            !unsafe { VirtualAlloc(from as *const _, bytes, MEM_COMMIT, PAGE_READWRITE) }.is_null()
        };
        let live = Mutex::new(BTreeMap::new());
        let (committed, peak) = (AtomicU64::new(0), AtomicU64::new(0));
        // A begins and ends inside a page.
        let (a, len) = (base + 0x100, (512 << 10) + 0x40);
        let b = a + len;
        assert!(track_and_commit_apart(&live, &committed, &peak, a, len, 0, commit));
        let mut calls = Vec::new();
        give_back(&live, &committed, a, true, |from, bytes| {
            let open = live.try_lock().is_ok();
            calls.push((from - base, bytes, open));
            if open {
                // Another thread of the title, before the host has the pages.
                std::thread::scope(|s| {
                    s.spawn(|| {
                        assert!(track_and_commit_apart(&live, &committed, &peak, b, 64, 0, commit));
                        // SAFETY: B's memory, committed a moment ago.
                        unsafe { (b as *mut u64).write_unaligned(0x5a5a) };
                    });
                });
            }
            // SAFETY: pages of the reservation above.
            assert_ne!(unsafe { VirtualFree(from as *mut _, bytes, MEM_DECOMMIT) }, 0);
        });
        assert_eq!(
            calls,
            [(0, PAGE, false), (512 << 10, PAGE, false), (PAGE, (512 << 10) - PAGE, true)],
            "the pages at its ends under the lock, its own after it"
        );
        // SAFETY: B is live; its page would fault if it had gone back with A's.
        assert_eq!(unsafe { (b as *const u64).read_unaligned() }, 0x5a5a);
        assert_eq!(committed.load(Relaxed), PAGE as u64);
        // Off, or small: one call, under the lock.
        assert!(track_and_commit_apart(&live, &committed, &peak, a, len, 0, commit));
        let mut calls = Vec::new();
        give_back(&live, &committed, a, false, |from, bytes| calls.push((from - base, bytes, live.try_lock().is_ok())));
        assert_eq!(calls, [(0, 512 << 10, false)], "B holds the last page now");
        assert_eq!(own_pages(a, 0x4000, (base, base + 0x5000)), None);
        // SAFETY: nothing uses the range after this.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// A commit runs with the lock free, and a neighbour freed meanwhile leaves
    /// the page both lie on; a refusal is marked, and tried again apart too.
    #[test]
    fn an_allocation_is_tracked_while_its_pages_are_committed_with_the_lock_free() {
        let live = Mutex::new(BTreeMap::new());
        let (committed, peak) = (AtomicU64::new(0), AtomicU64::new(0));
        let (a, b) = (0x10_0000, 0x10_0100);
        assert!(track_and_commit_apart(&live, &committed, &peak, a, 64, 0, |_, _| true));
        let mut given = Vec::new();
        assert!(!track_and_commit_apart(&live, &committed, &peak, b, 64, 0, |from, bytes| {
            assert_eq!((from, bytes), (0x10_0000, PAGE));
            assert!(live.try_lock().is_ok(), "committed with the lock free");
            give_back(&live, &committed, a, true, |from, bytes| given.push((from, bytes)));
            false
        }));
        assert!(given.is_empty(), "the page is B's too");
        assert!(held(&live)[&b].commit_failed);
        assert_eq!(recommit_apart(&live, &committed, &peak, b, 64, |_, _| false), Recommit::Refused);
        assert_eq!(recommit_apart(&live, &committed, &peak, b, 64, |_, _| live.try_lock().is_ok()), Recommit::Committed);
        assert_eq!((committed.load(Relaxed), held(&live)[&b].commit_failed), (PAGE as u64, false));
        assert_eq!(recommit_apart(&live, &committed, &peak, b, 64, |_, _| panic!("it has its pages")), Recommit::Gone);
    }

    /// What is left to a first touch is neither credited nor taken back, and
    /// the range is given back whole.
    #[test]
    fn a_part_left_to_its_first_touch_is_not_credited() {
        let mut live = BTreeMap::new();
        let committed = AtomicU64::new(0);
        let peak = AtomicU64::new(0);
        let (at, len) = (0x90010, 0x30000);
        let left = 0x20000u64;
        assert!(commit_part_and_track(&mut live, &committed, &peak, at, len, left, |from, bytes| {
            assert_eq!((from, bytes), (0x90000, 0x31000));
            true
        }));
        assert_eq!(committed.load(Relaxed), 0x11000);
        assert_eq!(untrack_and_decommit_range(&mut live, &committed, at), Some((0x90000, 0xc1000)));
        assert_eq!(committed.load(Relaxed), 0);
        assert_eq!(peak.load(Relaxed), 0x11000);
    }

    #[test]
    fn overflowing_page_spans_are_rejected_before_tracking_or_committing() {
        let mut live = BTreeMap::new();
        let committed = AtomicU64::new(0);
        let peak = AtomicU64::new(0);

        for (at, len) in [(usize::MAX - 7, 16), (usize::MAX - PAGE + 1, 1)] {
            assert!(!commit_and_track(
                &mut live,
                &committed,
                &peak,
                at,
                len,
                |_, _| panic!("an overflowing span must not be committed")
            ));
        }

        assert!(live.is_empty());
        assert_eq!(committed.load(Relaxed), 0);
        assert_eq!(peak.load(Relaxed), 0);
    }
}
