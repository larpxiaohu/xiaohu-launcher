//! Host copies of memory the GPU owns outside the title's alias pool
//! (`crate::shadow`'s owned copies), placed in heaps shared by many.
//!
//! Each such copy was a committed buffer of its own. Making one is a call
//! into the kernel, 1 to 3 ms on an RTX 5060, on the title's render thread
//! that binds the view asking for it. A frame reset made about 210 of them
//! in one frame (190 to 370 ms of the reset's stall), and the world's entry
//! 2,320 (640 ms). Placing a buffer in a heap made already takes
//! microseconds.
//!
//! A copy is placed at the next free offset of the heap made last, and a
//! range is never placed twice: a heap is zeroed when it is made, so a copy
//! starts with zeroed bytes, as a committed buffer did. When a copy does not
//! fit, a new heap is made and the last one is let go here: each placed copy
//! holds its heap (`crate::poolheap::hold`), so a heap goes with the last
//! copy in it, after the card is done with that copy. A copy larger than
//! [`LARGEST`] is committed as before, and so is one whose heap or placement
//! the host refuses.
//!
//! **What heaps keep.** A copy that lives on keeps its whole heap, with the
//! ranges of copies gone before it. So the bytes of the copies alive
//! (`Counts::live`) and of the heaps they keep (`Counts::kept`) are
//! counted, and a heap is made only while the heaps kept, with it, stay
//! within twice the copies alive and [`SLACK`] ([`may_grow`]). Past that a
//! copy is committed on its own until copies are let go. So the heaps
//! kept never pass twice the most bytes of copies alive at once, the slack
//! and the heap being filled; a committed buffer each kept the bytes alive.
//!
//! **Concurrent misses.** A miss reserves the candidate heap's bytes
//! (`Counts::reserved`) under the mutex, counted with `kept`, before releasing
//! it to call `make`. A burst of misses therefore cannot all pass [`may_grow`]
//! with nothing counted as in flight and commit 16 MiB heaps at once past the
//! budget; the bytes committed at once stay within it. The heap placed in now
//! stays in place across `make` while copies still hold it, so its tail can
//! serve smaller concurrent copies. A drained heap that cannot fit this request
//! is retired before the budget check.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, ID3D12Heap,
};

/// Legacy heap size (also the shared/mirrored heap size).
const HEAP: u64 = 16 << 20;
/// The largest copy placed: a legacy heap holds at least 16 of them.
const LARGEST: u64 = 1 << 20;
/// A buffer's placement alignment.
const ALIGN: u64 = 1 << 16;
const SMALL_CLASSES: usize = (LARGEST / ALIGN) as usize;
const SMALL_MAX: u64 = 2 << 20;

/// One fresh-only heap per aligned size class, with 2–8 equal placements.
fn small_layout(bytes: u64) -> (usize, u64) {
    debug_assert!(bytes != 0 && bytes <= LARGEST && bytes % ALIGN == 0);
    (
        (bytes / ALIGN - 1) as usize,
        bytes * (SMALL_MAX / bytes).min(8),
    )
}

/// Opt-in (`XIAOHU_OWNED_SLAB_SMALL_BINS` / `VICTORY_OWNED_SLAB_SMALL_BINS`,
/// default OFF): use exact 64 KiB device-local slab size classes (2–8 fresh
/// placements, at most 2 MiB per slab) sharing one aggregate budget.
fn small_bins_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        xiaohu_core::switch::on_either(
            "XIAOHU_OWNED_SLAB_SMALL_BINS",
            "VICTORY_OWNED_SLAB_SMALL_BINS",
        )
    })
}

/// What the heaps kept may hold past twice the copies alive.
const SLACK: u64 = 64 << 20;

/// The bytes of copies placed and alive, of the heaps that hold them (with
/// the one placed in now), and of the heaps being made now. A heap being made
/// has its bytes reserved under the slab mutex and counted alongside [`Self::kept`] in the budget check,
/// so a burst of concurrent misses cannot all pass [`may_grow_capacity`] with nothing
/// counted as in flight and commit heaps at once past the budget.
#[derive(Default)]
struct Counts {
    live: AtomicU64,
    kept: AtomicU64,
    reserved: AtomicU64,
}

static DEFAULT_COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
    reserved: AtomicU64::new(0),
};

static SHARED_COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
    reserved: AtomicU64::new(0),
};

/// Accounts for a heap being made outside the slab mutex, including unwinding.
struct Reservation(&'static Counts, u64);

impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.reserved.fetch_sub(self.1, Relaxed);
    }
}

/// A heap's share of `Counts::kept`, given back when the last copy in it
/// and the heap's turn as the one placed in are over.
struct Book {
    counts: &'static Counts,
    capacity: u64,
}

impl Drop for Book {
    fn drop(&mut self) {
        self.counts.kept.fetch_sub(self.capacity, Relaxed);
    }
}

/// A copy's place: kept with the copy, it counts the copy's bytes as alive
/// and its heap as kept until the copy is let go.
pub(crate) struct Placed {
    book: Arc<Book>,
    bytes: u64,
}

impl Drop for Placed {
    fn drop(&mut self) {
        self.book.counts.live.fetch_sub(self.bytes, Relaxed);
    }
}

/// Where in a heap whose next free offset is `next` a buffer of `size`
/// bytes goes (the offset, and the next free one after it); `None` if it
/// does not fit.
#[cfg(test)]
fn fit(next: u64, size: u64) -> Option<(u64, u64)> {
    fit_capacity(next, size, HEAP)
}

fn fit_capacity(next: u64, size: u64, capacity: u64) -> Option<(u64, u64)> {
    let at = next.checked_next_multiple_of(ALIGN)?;
    let end = at.checked_add(size.checked_next_multiple_of(ALIGN)?)?;
    (end <= capacity).then_some((at, end))
}

/// Whether one more heap may be made for a copy of `size` bytes, with
/// `live` bytes of copies alive and `kept` bytes of heaps kept.
fn may_grow(live: u64, kept: u64, size: u64) -> bool {
    may_grow_capacity(live, kept, size, HEAP)
}

fn may_grow_capacity(live: u64, kept: u64, size: u64, capacity: u64) -> bool {
    kept.saturating_add(capacity)
        <= live
            .saturating_add(size)
            .saturating_mul(2)
            .saturating_add(SLACK)
}

/// The heap placed in now, its next free offset, and whether a previous
/// idle sweep already saw it drained (hysteresis against 1 s churn).
struct Now<H> {
    heap: H,
    next: u64,
    book: Arc<Book>,
    drained_once: bool,
}

/// The heaps copies are placed in, of `H` (a host heap; a stand-in in the
/// tests).
struct Slabs<H> {
    counts: &'static Counts,
    now: Option<Now<H>>,
    /// Single pre-made empty 16 MiB spare heap prepared on `alloc_bg` when
    /// `XIAOHU_ALLOC_OFF_FRAME=1` (`0 MiB` RAM, at most `16 MiB` VRAM).
    spare: Option<H>,
    /// True while a background spare creation is queued or running.
    refill_in_flight: bool,
    /// Size-segregated fresh-only heaps when `XIAOHU_OWNED_SLAB_SMALL_BINS=1`.
    bins: [Option<Now<H>>; SMALL_CLASSES],
}

impl<H> Slabs<H> {
    fn slot(&mut self, bin: Option<usize>) -> &mut Option<Now<H>> {
        match bin {
            Some(i) => &mut self.bins[i],
            None => &mut self.now,
        }
    }
}

impl<H: Clone> Slabs<H> {
    /// Tries to place `bytes` (already aligned to [`ALIGN`]) in the current heap without making a
    /// new one.
    fn try_fit(&mut self, bytes: u64, bin: Option<usize>) -> Option<(H, u64, Placed)> {
        let counts = self.counts;
        let n = self.slot(bin).as_mut()?;
        let (at, end) = fit_capacity(n.next, bytes, n.book.capacity)?;
        n.next = end;
        n.drained_once = false;
        counts.live.fetch_add(bytes, Relaxed);
        let placed = Placed {
            book: n.book.clone(),
            bytes,
        };
        Some((n.heap.clone(), at, placed))
    }

    fn should_trigger_refill(&self, bg_on: bool) -> bool {
        bg_on
            && self.spare.is_none()
            && !self.refill_in_flight
            && self.now.as_ref().is_some_and(|n| n.next >= HEAP / 2)
    }
}

fn place_in<H: Clone>(
    slabs: &Mutex<Slabs<H>>,
    size: u64,
    make: impl FnOnce() -> Option<H>,
) -> Option<(H, u64, Placed)> {
    place_in_layout_with_bg(slabs, size, false, false, || true, |_| make(), || false, || {}, || {})
}

#[cfg(test)]
fn place_in_with<H: Clone>(
    slabs: &Mutex<Slabs<H>>,
    size: u64,
    allow_grow: impl FnOnce() -> bool,
    make: impl FnOnce() -> Option<H>,
) -> Option<(H, u64, Placed)> {
    place_in_layout_with_bg(slabs, size, false, false, allow_grow, |_| make(), || false, || {}, || {})
}

#[cfg(test)]
fn place_in_layout_with<H: Clone>(
    slabs: &Mutex<Slabs<H>>,
    size: u64,
    small: bool,
    allow_grow: impl FnOnce() -> bool,
    make: impl FnOnce(u64) -> Option<H>,
) -> Option<(H, u64, Placed)> {
    place_in_layout_with_bg(slabs, size, small, false, allow_grow, make, || false, || {}, || {})
}

/// Places a copy of `size` bytes in `slabs`, releasing the mutex across `make` (`device.CreateHeap`)
/// and across any retired/unused heap drop so concurrent recording threads are never stalled by a
/// kernel heap creation. On a miss, `allow_grow` is checked lazily outside the slab mutex
/// before calling `make`: when it returns `false` (for example under card memory pressure), an
/// existing current heap still serves fast-path hits without calling `allow_grow`, and no new
/// slab heap is created. When `bg_on` (`XIAOHU_ALLOC_OFF_FRAME=1` and `!small`) is true, takes a
/// pre-made 16 MiB spare heap when one is ready and triggers background replenishment ahead of
/// exhaustion; otherwise falls back to synchronous `make`, counted.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn place_in_with_bg<H: Clone>(
    slabs: &Mutex<Slabs<H>>,
    size: u64,
    bg_on: bool,
    allow_grow: impl FnOnce() -> bool,
    make: impl FnOnce() -> Option<H>,
    enqueue_refill: impl FnOnce() -> bool,
    on_spare_hit: impl FnOnce(),
    on_sync_fallback: impl FnOnce(),
) -> Option<(H, u64, Placed)> {
    place_in_layout_with_bg(slabs, size, false, bg_on, allow_grow, |_| make(), enqueue_refill, on_spare_hit, on_sync_fallback)
}

#[allow(clippy::too_many_arguments)]
fn place_in_layout_with_bg<H: Clone>(
    slabs: &Mutex<Slabs<H>>,
    size: u64,
    small: bool,
    bg_on: bool,
    allow_grow: impl FnOnce() -> bool,
    make: impl FnOnce(u64) -> Option<H>,
    enqueue_refill: impl FnOnce() -> bool,
    on_spare_hit: impl FnOnce(),
    on_sync_fallback: impl FnOnce(),
) -> Option<(H, u64, Placed)> {
    if size == 0 || size > LARGEST {
        return None;
    }
    let bytes = size.next_multiple_of(ALIGN);
    let bg_on = bg_on && !small;
    let (bin, capacity) = if small {
        let (i, cap) = small_layout(bytes);
        (Some(i), cap)
    } else {
        (None, HEAP)
    };
    // Retired heap objects are always dropped after the slab mutex is released.
    // Both retirement sites below can fire in one call (a drained current heap
    // before `make`, then another thread's installed heap after it), so they
    // accumulate here rather than overwrite: an overwrite would drop the first
    // retired heap at the assignment, under the mutex.
    let mut retired: Vec<H> = Vec::new();
    let (counts, reservation) = {
        let mut s = slabs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = s.try_fit(bytes, bin) {
            let trigger = s.should_trigger_refill(bg_on);
            if trigger {
                s.refill_in_flight = true;
            }
            drop(s);
            if trigger && !enqueue_refill() {
                slabs.lock().unwrap_or_else(|e| e.into_inner()).refill_in_flight = false;
            }
            return Some(hit);
        }
        // A drained current heap cannot serve this copy and must stop pinning its
        // budget before the pre-make check. Drop its Book under the lock so the
        // kept count reflects the freed heap, but defer the potentially expensive
        // heap drop until after the mutex is released.
        if s.slot(bin)
            .as_ref()
            .is_some_and(|n| Arc::strong_count(&n.book) == 1)
        {
            if let Some(now) = s.slot(bin).take() {
                let Now { heap, book, .. } = now;
                drop(book);
                retired.push(heap);
            }
        }
        // When `XIAOHU_ALLOC_OFF_FRAME=1` (default 16 MiB layout) and a pre-made
        // spare is ready, install it directly without any synchronous `CreateHeap`.
        if bg_on && s.spare.is_some() {
            let pressure = s
                .counts
                .kept
                .load(Relaxed)
                .saturating_add(s.counts.reserved.load(Relaxed));
            if may_grow_capacity(s.counts.live.load(Relaxed), pressure, bytes, HEAP) {
                let spare_heap = s.spare.take().unwrap();
                let counts = s.counts;
                counts.kept.fetch_add(HEAP, Relaxed);
                let replaced = s.now.replace(Now {
                    heap: spare_heap,
                    next: 0,
                    book: Arc::new(Book { counts, capacity: HEAP }),
                    drained_once: false,
                });
                let result = s.try_fit(bytes, None);
                let trigger = !s.refill_in_flight;
                if trigger {
                    s.refill_in_flight = true;
                }
                drop(s);
                if let Some(now) = replaced {
                    drop(now);
                }
                drop(retired);
                on_spare_hit();
                if trigger && !enqueue_refill() {
                    slabs.lock().unwrap_or_else(|e| e.into_inner()).refill_in_flight = false;
                }
                return result;
            }
        }
        // Reserve the candidate under the mutex so concurrent misses cannot all
        // pass the budget check with nothing counted as in flight.
        let pressure = s
            .counts
            .kept
            .load(Relaxed)
            .saturating_add(s.counts.reserved.load(Relaxed));
        if !may_grow_capacity(s.counts.live.load(Relaxed), pressure, bytes, capacity) {
            drop(s);
            drop(retired);
            return None;
        }
        s.counts.reserved.fetch_add(capacity, Relaxed);
        (s.counts, Reservation(s.counts, capacity))
    };
    if !allow_grow() {
        drop(reservation);
        drop(retired);
        return None;
    }
    // make runs unlocked; the reservation is released even if the factory panics.
    // In small-bin mode keep it until an unused candidate has actually dropped
    // (reverse declaration order), or convert to kept under the mutex.
    let mut reservation = Some(reservation);
    on_sync_fallback();
    let heap = make(capacity);
    let mut s = slabs.lock().unwrap_or_else(|e| e.into_inner());
    if !small {
        drop(reservation.take());
    }
    if let Some(hit) = s.try_fit(bytes, bin) {
        let trigger = s.should_trigger_refill(bg_on);
        if trigger {
            s.refill_in_flight = true;
        }
        drop(s);
        drop(retired);
        if trigger && !enqueue_refill() {
            slabs.lock().unwrap_or_else(|e| e.into_inner()).refill_in_flight = false;
        }
        return Some(hit);
    }
    // The heap placed in now does not fit this copy. If its copies are all gone, retire it: its book
    // goes now (an atomic, so `kept` drops at once and the budget below sees the truth, not a heap
    // pinning bytes that serve nothing); only the heap waits for the lock. It joins any heap the
    // pre-make check retired - both drop after the lock is let go, never under it.
    if s.slot(bin)
        .as_ref()
        .is_some_and(|n| Arc::strong_count(&n.book) == 1)
    {
        if let Some(now) = s.slot(bin).take() {
            retired.push(now.heap);
        }
    }
    // Retain the legacy publication check on the default path. All small
    // bins share this mutex and must include OTHER concurrent reservations.
    let pressure = counts.kept.load(Relaxed).saturating_add(if small {
        counts.reserved.load(Relaxed).saturating_sub(capacity)
    } else {
        0
    });
    if !may_grow_capacity(counts.live.load(Relaxed), pressure, bytes, capacity) {
        return None;
    }
    let Some(heap) = heap else {
        return None;
    };
    drop(reservation.take());
    counts.kept.fetch_add(capacity, Relaxed);
    // The replaced heap (if any) joins `retired` below: it is dropped after the lock
    // is let go, never under it.
    let replaced = s.slot(bin).replace(Now {
        heap,
        next: 0,
        book: Arc::new(Book { counts, capacity }),
        drained_once: false,
    });
    let result = s.try_fit(bytes, bin);
    let trigger = bg_on && s.spare.is_none() && !s.refill_in_flight;
    if trigger {
        s.refill_in_flight = true;
    }
    drop(s);
    if let Some(now) = replaced {
        drop(now);
    }
    drop(retired);
    if trigger && !enqueue_refill() {
        slabs.lock().unwrap_or_else(|e| e.into_inner()).refill_in_flight = false;
    }
    result
}

static DEFAULT_SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs {
    counts: &DEFAULT_COUNTS,
    now: None,
    spare: None,
    refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
});

static SHARED_SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs {
    counts: &SHARED_COUNTS,
    now: None,
    spare: None,
    refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
});

fn enabled_from(raw: Option<&str>) -> bool {
    raw.map(str::trim) != Some("0")
}

/// Whether small GPU-owned host copies are placed in shared 16 MiB heaps
/// (`XIAOHU_SMALL_COPIES_SHARED=0` or `VICTORY_SMALL_COPIES_SHARED=0`
/// commits each copy on its own as before; default on).
fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("XIAOHU_SMALL_COPIES_SHARED")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_SMALL_COPIES_SHARED")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        let on = enabled_from(raw.as_deref());
        tracing::info!(
            on,
            "host copies: small GPU-owned copies in shared 16 MiB heaps (XIAOHU_SMALL_COPIES_SHARED=0: committed)"
        );
        on
    })
}

/// Detaches the current heap of `slabs` once no live copy references it,
/// returning it so the caller can drop or retire it strictly outside the
/// mutex. A drained slab that still has room for at least one [`ALIGN`]
/// placement is retained for one grace sweep (detached on the second
/// consecutive idle sweep) to avoid creating and zeroing a fresh 16 MiB heap
/// on every ~1 s `host::sweep` when small copies come and go. An exhausted
/// slab (`fit(next, ALIGN).is_none()`) can never be reused and is detached on
/// the first idle sweep. Skips if the mutex is currently held by a recording
/// thread.
fn take_drained<H>(slabs: &Mutex<Slabs<H>>) -> Option<H> {
    let mut s = match slabs.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return None,
    };
    take_drained_slot(&mut s.now).map(|(heap, _)| heap)
}

fn take_drained_slot<H>(slot: &mut Option<Now<H>>) -> Option<(H, u64)> {
    let n = slot.as_mut()?;
    if Arc::strong_count(&n.book) != 1 {
        n.drained_once = false;
        return None;
    }
    if fit_capacity(n.next, ALIGN, n.book.capacity).is_some() && !n.drained_once {
        n.drained_once = true;
        return None;
    }
    slot.take().map(|Now { heap, book, .. }| {
        let capacity = book.capacity;
        drop(book);
        (heap, capacity)
    })
}

fn take_drained_bins<H>(slabs: &Mutex<Slabs<H>>) -> Vec<(H, u64)> {
    let mut s = match slabs.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return Vec::new(),
    };
    let retired = s.bins.iter_mut().filter_map(take_drained_slot).collect();
    drop(s);
    retired
}

/// Releases any drained current slab heap that is either exhausted or has
/// stayed idle across two consecutive sweeps, handing the COM heap release to
/// the background retirement thread so `host::sweep` never blocks submission
/// on kernel heap destruction.
pub(crate) fn trim_idle() {
    if small_bins_enabled() {
        for (heap, capacity) in take_drained_bins(&DEFAULT_SLABS) {
            crate::host::retire_release(capacity as usize, heap);
        }
    } else if let Some(heap) = take_drained(&DEFAULT_SLABS) {
        crate::host::retire_release(HEAP as usize, heap);
    }
    if let Some(heap) = take_drained(&SHARED_SLABS) {
        crate::host::retire_release(HEAP as usize, heap);
    }
}

/// A device-local heap and an offset in it, never placed before, for a buffer
/// of `size` bytes, and the place to keep with the copy; `None` for a copy to
/// commit on its own. Under card memory pressure (`is_over_target_cached()`),
/// copies that fit the current slab are still placed there without touching
/// `cardmem`, and no new device-local slab is created on a miss.
pub(crate) fn place(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    if !enabled() {
        return None;
    }
    let small = small_bins_enabled();
    let bg_on = !small && crate::perf_flags::alloc_off_frame();
    place_in_layout_with_bg(
        &DEFAULT_SLABS,
        size,
        small,
        bg_on,
        || !crate::cardmem::is_over_target_cached(),
        make_default,
        crate::alloc_bg::enqueue_ownedslab_refill,
        crate::alloc_bg::note_maker_spare_hit,
        || {
            if !crate::hitch::in_bg_alloc() {
                let bytes = if small && size != 0 && size <= LARGEST {
                    small_layout(size.next_multiple_of(ALIGN)).1
                } else {
                    HEAP
                };
                crate::alloc_bg::note_fg_heap_grow(crate::alloc_bg::HeapGrowKind::OwnedSlab, bytes);
            }
        },
    )
}

/// A CPU-visible `WRITE_BACK` L0 heap and an offset in it, never placed before,
/// for a mirrored buffer of `size` bytes (`XIAOHU_MIRRORED_L0_POOL`); `None` to
/// fall back to `Host::shared_buffer`.
pub(crate) fn place_shared(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    place_in(&SHARED_SLABS, size, make_shared)
}

/// Called on the background allocation worker (`xiaohu-alloc-0/1`) when
/// `XIAOHU_ALLOC_OFF_FRAME=1` to pre-create one 16 MiB `DEFAULT` spare slab
/// ahead of `DEFAULT_SLABS.now` filling up. Respects the 512 MiB VRAM reserve
/// and slab budget (`may_grow`). Holds at most `16 MiB` VRAM, `0 MiB` RAM.
pub(crate) fn refill_from_bg() -> bool {
    if !crate::perf_flags::alloc_off_frame() || !enabled() || small_bins_enabled() {
        DEFAULT_SLABS.lock().unwrap_or_else(|e| e.into_inner()).refill_in_flight = false;
        return false;
    }
    let headroom_ok = !crate::cardmem::low_reserve()
        && crate::cardmem::may_grow(HEAP)
        && crate::alloc_bg::vram_headroom_allows(HEAP);
    if !headroom_ok {
        DEFAULT_SLABS.lock().unwrap_or_else(|e| e.into_inner()).refill_in_flight = false;
        return false;
    }
    {
        let mut s = DEFAULT_SLABS.lock().unwrap_or_else(|e| e.into_inner());
        let pressure = s
            .counts
            .kept
            .load(Relaxed)
            .saturating_add(s.counts.reserved.load(Relaxed));
        if s.spare.is_some() || !may_grow(s.counts.live.load(Relaxed), pressure, ALIGN) {
            s.refill_in_flight = false;
            return false;
        }
    }
    let Some(heap) = make_default(HEAP) else {
        DEFAULT_SLABS.lock().unwrap_or_else(|e| e.into_inner()).refill_in_flight = false;
        return false;
    };
    let replaced = {
        let mut s = DEFAULT_SLABS.lock().unwrap_or_else(|e| e.into_inner());
        s.refill_in_flight = false;
        s.spare.replace(heap)
    };
    drop(replaced);
    true
}

/// Immediately drops any idle pre-made 16 MiB spare slab (under VRAM pressure).
/// Returns bytes released (`HEAP` or `0`).
pub(crate) fn release_spare() -> u64 {
    let released = DEFAULT_SLABS.lock().unwrap_or_else(|e| e.into_inner()).spare.take();
    match released {
        Some(heap) => {
            if crate::perf_flags::defer_empty_drops() {
                crate::host::release_later(crate::host::DeferredDropKind::Heap, vec![heap], HEAP);
            } else {
                drop(heap);
            }
            HEAP
        }
        None => 0,
    }
}

fn make_default(capacity: u64) -> Option<ID3D12Heap> {
    make_heap(
        capacity,
        D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        },
        None,
        &DEFAULT_COUNTS,
        &DEFAULT_SAID,
        "host copies of memory the GPU owns",
    )
}

fn make_shared() -> Option<ID3D12Heap> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_CPU_PAGE_PROPERTY_WRITE_BACK, D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L0,
    };
    let reservation = crate::admission::begin_committed_buffer(crate::hostmem::Place::Pc, HEAP)?;
    let heap = make_heap(
        HEAP,
        D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        },
        Some(crate::residency::Priority::Low),
        &SHARED_COUNTS,
        &SHARED_SAID,
        "host copies of mirrored buffers (shared)",
    )?;
    reservation.commit();
    Some(heap)
}

/// Per pool: whether a refused heap was logged already, so each pool says so once.
static DEFAULT_SAID: std::sync::Once = std::sync::Once::new();
static SHARED_SAID: std::sync::Once = std::sync::Once::new();

fn make_heap(
    capacity: u64,
    properties: D3D12_HEAP_PROPERTIES,
    priority: Option<crate::residency::Priority>,
    counts: &Counts,
    said: &'static std::sync::Once,
    label: &'static str,
) -> Option<ID3D12Heap> {
    let host = crate::host::host()?;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: capacity,
        Properties: properties,
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    let _hitch = crate::hitch::alloc(crate::hitch::AllocKind::HeapGrow);
    // SAFETY: plain creation.
    let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
    drop(_hitch);
    let Some(heap) = made.as_ref().ok().and(heap) else {
        said.call_once(|| {
            tracing::warn!(error = ?made.err(), "host copies: no heap to place them in ({label}): each is made on its own (said once)")
        });
        return None;
    };
    crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
    if let Some(priority) = priority {
        crate::residency::set_heap(&host.device, &heap, priority);
    }
    crate::host::name(&heap, || label.to_owned());
    tracing::debug!(
        live_mb = counts.live.load(Relaxed) >> 20,
        kept_mb = (counts.kept.load(Relaxed) + capacity) >> 20,
        heap_kib = capacity >> 10,
        "host copies: a heap made ({label})"
    );
    Some(heap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Weak;
    use std::sync::atomic::AtomicUsize;
    use std::thread;

    fn counts() -> &'static Counts {
        Box::leak(Box::default())
    }

    fn small_slabs(c: &'static Counts) -> Mutex<Slabs<u32>> {
        Mutex::new(Slabs {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
            bins: [const { None }; SMALL_CLASSES],
        })
    }

    #[test]
    fn small_classes_fit_fresh_only_and_reclaim_exact_capacity() {
        for k in 1..=SMALL_CLASSES {
            let c = counts();
            let slabs = small_slabs(c);
            let bytes = ALIGN * k as u64;
            let (class, capacity) = small_layout(bytes);
            assert_eq!(class, k - 1);
            assert!((2..=8).contains(&(capacity / bytes)));
            assert_eq!(capacity % bytes, 0);
            assert!(capacity <= SMALL_MAX);
            let mut placed = Vec::new();
            for index in 0..capacity / bytes {
                let (heap, at, token) = place_in_layout_with(
                    &slabs,
                    bytes,
                    true,
                    || true,
                    |cap| {
                        assert_eq!(cap, capacity);
                        assert_eq!(index, 0);
                        Some(1)
                    },
                )
                .unwrap();
                assert_eq!((heap, at), (1, index * bytes));
                placed.push(token);
            }
            // Even a released first slot must never be reused.
            drop(placed.remove(0));
            let (heap, at, token) =
                place_in_layout_with(&slabs, bytes, true, || true, |_| Some(2)).unwrap();
            assert_eq!((heap, at), (2, 0));
            assert_eq!(c.kept.load(Relaxed), 2 * capacity);
            assert_eq!(c.reserved.load(Relaxed), 0);
            assert!(take_drained_bins(&slabs).is_empty());
            drop(placed);
            assert_eq!(c.kept.load(Relaxed), capacity);
            drop(token);
            assert_eq!(c.live.load(Relaxed), 0);
            assert!(take_drained_bins(&slabs).is_empty());
            assert_eq!(take_drained_bins(&slabs), vec![(2, capacity)]);
            assert_eq!(c.kept.load(Relaxed), 0);
        }
    }

    #[test]
    fn small_bins_fail_cancel_and_unwind_reservations() {
        let c = counts();
        let slabs = small_slabs(c);
        let (_, cap) = small_layout(ALIGN);
        assert!(
            place_in_layout_with(&slabs, 0, true, || unreachable!(), |_| unreachable!()).is_none()
        );
        assert!(
            place_in_layout_with(
                &slabs,
                LARGEST + 1,
                true,
                || unreachable!(),
                |_| unreachable!()
            )
            .is_none()
        );
        assert!(place_in_layout_with(&slabs, ALIGN, true, || false, |_| unreachable!()).is_none());
        assert_eq!(c.reserved.load(Relaxed), 0);
        assert!(
            place_in_layout_with(
                &slabs,
                ALIGN,
                true,
                || true,
                |n| {
                    assert_eq!(n, cap);
                    assert_eq!(c.reserved.load(Relaxed), cap);
                    None
                }
            )
            .is_none()
        );
        assert_eq!(c.reserved.load(Relaxed), 0);
        let panic = std::panic::catch_unwind(|| {
            place_in_layout_with(
                &slabs,
                ALIGN,
                true,
                || true,
                |_| panic!("injected factory failure"),
            )
        });
        assert!(panic.is_err());
        assert_eq!(c.reserved.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    #[test]
    fn small_bins_share_one_budget_and_losing_factory_does_not_publish() {
        let c = counts();
        let slabs = small_slabs(c);
        let (_, cap) = small_layout(ALIGN);
        let other_bytes = LARGEST;
        let (_, other_cap) = small_layout(other_bytes);
        c.kept.store(SLACK - other_cap + 2 * ALIGN, Relaxed);
        assert!(
            place_in_layout_with(
                &slabs,
                other_bytes,
                true,
                || true,
                |n| {
                    assert_eq!(n, other_cap);
                    assert_eq!(c.reserved.load(Relaxed), other_cap);
                    assert_eq!(other_cap, 2 * LARGEST);
                    assert!(
                        place_in_layout_with(
                            &slabs,
                            ALIGN,
                            true,
                            || unreachable!(),
                            |_| unreachable!()
                        )
                        .is_none()
                    );
                    None
                }
            )
            .is_none()
        );
        assert_eq!(c.reserved.load(Relaxed), 0);
        c.kept.store(0, Relaxed);

        let mut inner = None;
        let outer = place_in_layout_with(
            &slabs,
            ALIGN,
            true,
            || true,
            |_| {
                inner = place_in_layout_with(
                    &slabs,
                    ALIGN,
                    true,
                    || true,
                    |n| {
                        assert_eq!(c.reserved.load(Relaxed), 2 * n);
                        Some(5)
                    },
                );
                assert_eq!(c.reserved.load(Relaxed), cap);
                Some(6)
            },
        )
        .unwrap();
        let inner = inner.unwrap();
        assert_eq!((inner.0, inner.1, outer.0, outer.1), (5, 0, 5, ALIGN));
        assert_eq!(c.kept.load(Relaxed), cap);
        assert_eq!(c.reserved.load(Relaxed), 0);
        drop((inner, outer));
        assert!(take_drained_bins(&slabs).is_empty());
        assert_eq!(take_drained_bins(&slabs), vec![(5, cap)]);
    }

    #[test]
    fn small_bins_pressure_keeps_existing_fresh_fit_and_separate_classes() {
        let c = counts();
        let slabs = small_slabs(c);
        let a = place_in_layout_with(&slabs, ALIGN, true, || true, |_| Some(1)).unwrap();
        let b = place_in_layout_with(&slabs, ALIGN, true, || false, |_| unreachable!()).unwrap();
        assert_eq!((a.0, a.1, b.0, b.1), (1, 0, 1, ALIGN));
        assert!(
            place_in_layout_with(&slabs, LARGEST, true, || false, |_| unreachable!()).is_none()
        );
        let big = place_in_layout_with(&slabs, LARGEST, true, || true, |_| Some(2)).unwrap();
        assert_eq!((big.0, big.1), (2, 0));
        let (_, cap1) = small_layout(ALIGN);
        let (_, cap2) = small_layout(LARGEST);
        assert_eq!(c.kept.load(Relaxed), cap1 + cap2);
        drop((a, b));
        assert!(take_drained_bins(&slabs).is_empty());
        assert_eq!(take_drained_bins(&slabs), vec![(1, cap1)]);
        assert_eq!(c.kept.load(Relaxed), cap2);
        drop(big);
        assert!(take_drained_bins(&slabs).is_empty());
        assert_eq!(take_drained_bins(&slabs), vec![(2, cap2)]);
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    #[test]
    fn small_bins_recheck_publication_after_live_credit_disappears() {
        let c = counts();
        let slabs = small_slabs(c);
        let (_, cap) = small_layout(LARGEST);
        c.kept.store(SLACK, Relaxed);
        c.live.store(ALIGN, Relaxed);
        c.reserved.store(2 * ALIGN, Relaxed);
        let result = place_in_layout_with(&slabs, LARGEST, true, || true, |n| {
            assert_eq!(n, cap);
            assert_eq!(c.reserved.load(Relaxed), cap + 2 * ALIGN);
            c.live.store(0, Relaxed);
            Some(9)
        });
        assert!(result.is_none());
        assert_eq!(c.kept.load(Relaxed), SLACK);
        assert_eq!(c.reserved.load(Relaxed), 2 * ALIGN);
        assert!(slabs.lock().unwrap().bins.iter().all(Option::is_none));
        c.kept.store(0, Relaxed);
        c.reserved.store(0, Relaxed);
    }

    #[test]
    fn copies_are_placed_one_after_another_on_64_kib() {
        assert_eq!(fit(0, 1), Some((0, ALIGN)));
        assert_eq!(fit(ALIGN, 3 * ALIGN), Some((ALIGN, 4 * ALIGN)));
        assert_eq!(fit(ALIGN + 1, ALIGN), Some((2 * ALIGN, 3 * ALIGN)));
    }

    #[test]
    fn a_copy_that_does_not_fit_asks_for_a_new_heap() {
        assert_eq!(fit(HEAP - ALIGN, ALIGN), Some((HEAP - ALIGN, HEAP)));
        assert_eq!(fit(HEAP - ALIGN, ALIGN + 1), None);
        assert_eq!(fit(HEAP, 1), None);
        assert_eq!(fit(u64::MAX - 1, ALIGN), None);
    }

    #[test]
    fn the_largest_copy_fits_a_fresh_heap_many_times() {
        const { assert!(LARGEST <= HEAP / 16) };
        assert_eq!(fit(0, LARGEST), Some((0, LARGEST)));
    }

    #[test]
    fn copies_and_heaps_are_counted_until_let_go() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        });
        let a = place_in(&slabs, 1, || Some(1)).unwrap();
        let b = place_in(&slabs, ALIGN + 1, || unreachable!()).unwrap();
        assert_eq!((a.0, a.1, b.0, b.1), (1, 0, 1, ALIGN));
        assert_eq!(
            (c.live.load(Relaxed), c.kept.load(Relaxed)),
            (3 * ALIGN, HEAP)
        );
        assert!(place_in(&slabs, LARGEST + 1, || unreachable!()).is_none());
        drop((a, b));
        assert_eq!(c.live.load(Relaxed), 0);
        // The heap placed in now is still kept.
        assert_eq!(c.kept.load(Relaxed), HEAP);
        slabs.lock().unwrap().now = None;
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    /// Places 200,000 copies of 64 KiB, the `n`th let go `life(n)` copies
    /// later (never for `None`), and checks after each that the heaps kept
    /// stay within twice the most copies alive so far, the slack and the
    /// heap being filled. Returns the copies placed, those left to commit,
    /// and the bytes of copies alive and of heaps kept at the end.
    fn churn(life: impl Fn(u32) -> Option<u32>) -> (u32, u32, u64, u64) {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        });
        let mut alive: std::collections::BTreeMap<u32, Vec<Placed>> = Default::default();
        let mut forever = Vec::new();
        let (mut placed, mut committed, mut most) = (0, 0, 0);
        for n in 0..200_000u32 {
            alive.remove(&n);
            match place_in(&slabs, ALIGN, || Some(n)) {
                Some((_, _, p)) => {
                    placed += 1;
                    match life(n) {
                        Some(l) => alive.entry(n + l.max(1)).or_default().push(p),
                        None => forever.push(p),
                    }
                }
                None => committed += 1,
            }
            let (live, kept) = (c.live.load(Relaxed), c.kept.load(Relaxed));
            most = most.max(live);
            assert!(
                kept <= 2 * most + SLACK + HEAP,
                "kept {kept} most alive {most} at {n}"
            );
        }
        (
            placed,
            committed,
            c.live.load(Relaxed),
            c.kept.load(Relaxed),
        )
    }

    /// Copies let go after a few hundred others, as a frame's are: all are
    /// placed.
    #[test]
    fn short_lived_copies_are_all_placed() {
        let (placed, committed, _, kept) = churn(|n| Some(200 + n % 300));
        assert_eq!((placed, committed), (200_000, 0));
        // The copies of about two heaps alive at the end.
        assert!(kept <= 3 * HEAP, "kept {kept}");
    }

    /// Lifetimes from one copy to about 100,000, spread: the heaps kept stay
    /// within the bound, and every copy is placed or committed.
    #[test]
    fn staggered_lifetimes_stay_within_the_bound() {
        let (placed, committed, _, _) = churn(|n| Some(n.wrapping_mul(2_654_435_761) % 100_000));
        assert_eq!(placed + committed, 200_000);
    }

    /// One copy in seven kept for good pins every heap: past the bound the
    /// rest are committed on their own, and the heaps kept stay within it.
    #[test]
    fn copies_kept_for_good_fall_back_to_their_own_buffers() {
        let (placed, committed, _, _) = churn(|n| (n % 7 != 0).then_some(300));
        assert!(
            placed > 0 && committed > 0,
            "placed {placed} committed {committed}"
        );
    }
    #[test]
    fn shared_heap_switch_defaults_on_and_zero_disables() {
        assert!(enabled_from(None));
        assert!(enabled_from(Some("")));
        assert!(enabled_from(Some("1")));
        assert!(!enabled_from(Some("0")));
        assert!(!enabled_from(Some(" 0 ")));
    }

    #[test]
    fn slabs_mutex_is_released_across_heap_creation() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        });
        let placed = place_in(&slabs, ALIGN, || {
            assert!(
                slabs.try_lock().is_ok(),
                "SLABS mutex must not be held during CreateHeap"
            );
            Some(42)
        })
        .unwrap();
        assert_eq!((placed.0, placed.1), (42, 0));
        assert_eq!(c.live.load(Relaxed), ALIGN);
        assert_eq!(c.kept.load(Relaxed), HEAP);
        drop(placed);
        slabs.lock().unwrap().now = None;
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    #[test]
    fn failed_creation_can_still_use_a_concurrent_placement() {
        let c = counts();
        let slabs = Mutex::new(Slabs {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        });
        let second = place_in(&slabs, ALIGN, || {
            let first = place_in(&slabs, ALIGN, || Some(7)).expect("other heap");
            assert_eq!((first.0, first.1), (7, 0));
            None
        })
        .expect("reuse the installed heap");
        assert_eq!((second.0, second.1), (7, ALIGN));
        assert_eq!(c.kept.load(Relaxed), HEAP);
        assert_eq!(c.live.load(Relaxed), ALIGN);
    }

    #[test]
    fn concurrent_heap_creation_reuses_winner_without_double_counting_kept() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        });
        let mut winner_placed = None;
        let loser_placed = place_in(&slabs, ALIGN, || {
            // Simulate a second thread racing to create and install heap #100 while
            // this thread is unlocked inside CreateHeap.
            winner_placed = place_in(&slabs, ALIGN, || Some(100));
            Some(200)
        })
        .unwrap();
        let winner_placed = winner_placed.unwrap();
        // Both placements land in heap #100 at disjoint 64 KiB offsets, and heap #200
        // is dropped without adding to `kept`.
        assert_eq!((winner_placed.0, winner_placed.1), (100, 0));
        assert_eq!((loser_placed.0, loser_placed.1), (100, ALIGN));
        assert_eq!(c.live.load(Relaxed), 2 * ALIGN);
        assert_eq!(c.kept.load(Relaxed), HEAP);
    }

    /// A heap stand-in whose every clone counts its drops under its own heap id,
    /// so a test can say which heap dropped. Its `try_lock` probe asserts a drop
    /// never runs with the SLABS mutex held.
    #[derive(Clone)]
    struct DropProbe {
        id: usize,
        drops: Arc<Mutex<Vec<usize>>>,
        slabs: Weak<Mutex<Slabs<DropProbe>>>,
    }

    impl Drop for DropProbe {
        fn drop(&mut self) {
            if let Some(slabs) = self.slabs.upgrade() {
                assert!(
                    slabs.try_lock().is_ok(),
                    "a retired heap must be dropped after releasing the SLABS mutex"
                );
            }
            let mut drops = self.drops.lock().unwrap_or_else(|e| e.into_inner());
            if drops.len() <= self.id {
                drops.resize(self.id + 1, 0);
            }
            drops[self.id] += 1;
        }
    }

    #[test]
    fn retired_heap_is_dropped_after_slabs_mutex_is_released() {
        let c = counts();
        let drops = Arc::new(Mutex::new(Vec::new()));
        let slabs = Arc::new(Mutex::new(Slabs::<DropProbe> {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        }));

        // Install heap #0, then let its copy go: the heap is then claimed only by
        // the slab itself, so a miss retires it.
        let first = place_in(&slabs, LARGEST, || {
            Some(DropProbe {
                id: 0,
                drops: Arc::clone(&drops),
                slabs: Arc::downgrade(&slabs),
            })
        })
        .unwrap();
        drop(first);
        // Fill the heap so the next copy misses.
        slabs.lock().unwrap().now.as_mut().unwrap().next = HEAP;
        let before = drops.lock().unwrap()[0];

        let next = place_in(&slabs, LARGEST, || {
            Some(DropProbe {
                id: 1,
                drops: Arc::clone(&drops),
                slabs: Arc::downgrade(&slabs),
            })
        })
        .unwrap();
        // Heap #0 is retired (no copies left): it is dropped, and the drop ran
        // after the SLABS mutex was let go (the probe's `try_lock` asserted that).
        // Heap #1 is the one installed, so it has not dropped.
        assert_eq!(
            drops.lock().unwrap()[0],
            before + 1,
            "the retired heap is dropped"
        );
        assert_eq!(c.kept.load(Relaxed), HEAP);

        drop(next);
        let old = slabs.lock().unwrap().now.take();
        drop(old);
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    /// The heap a new installation replaces, and a candidate left unused when a
    /// concurrent placement wins the tail, are both dropped after the SLABS mutex
    /// is released (each probe's `try_lock` asserts that at its drop). The unused
    /// candidate goes on the early return after `make`, so both drop paths are
    /// covered here, not only the retired-heap one.
    #[test]
    fn replaced_and_unused_heaps_are_dropped_after_slabs_mutex_is_released() {
        let c = counts();
        let drops = Arc::new(Mutex::new(Vec::new()));
        let slabs = Arc::new(Mutex::new(Slabs::<DropProbe> {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        }));
        let next = AtomicUsize::new(0);
        let probe = || DropProbe {
            id: next.fetch_add(1, Relaxed),
            drops: Arc::clone(&drops),
            slabs: Arc::downgrade(&slabs),
        };

        // Install heap #0 with a live copy, then fill it so the next copy misses.
        let first = place_in(&slabs, LARGEST, || Some(probe())).unwrap();
        slabs.lock().unwrap().now.as_mut().unwrap().next = HEAP;

        // A miss installs heap #1: heap #0 is replaced. Its copy is still alive, so
        // its book stays, but the heap itself is dropped after the lock is let go.
        let second = place_in(&slabs, LARGEST, || Some(probe())).unwrap();
        assert_eq!(drops.lock().unwrap()[0], 1, "heap #0 is the replaced one");
        assert_eq!(c.kept.load(Relaxed), 2 * HEAP);

        // Fill heap #1, then miss again. A concurrent placement inside this call's
        // factory installs heap #2 (replacing heap #1), so this call's own candidate
        // (heap #3) is unused and drops on the early return after `make`. Both drop
        // after the lock is let go; heap #2 stays in place.
        slabs.lock().unwrap().now.as_mut().unwrap().next = HEAP;
        let mut inner = None;
        let third = place_in(&slabs, LARGEST, || {
            inner = Some(place_in(&slabs, ALIGN, || Some(probe())).unwrap());
            Some(probe()) // unused: the inner placement already took the tail
        })
        .unwrap();
        {
            let d = drops.lock().unwrap();
            assert_eq!(d[1], 1, "heap #1 is the replaced one");
            assert_eq!(d[2], 0, "heap #2 is installed, not dropped");
            assert_eq!(d[3], 1, "the unused candidate (heap #3) is dropped");
        }
        assert_eq!(slabs.lock().unwrap().now.as_ref().unwrap().heap.id, 2);
        assert_eq!(c.kept.load(Relaxed), 3 * HEAP);

        drop((first, second, third, inner.unwrap()));
        let old = slabs.lock().unwrap().now.take();
        drop(old);
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    /// One `place_in` call can retire twice: its pre-make check retires a drained
    /// current heap, then while the call runs unlocked in `make` another placement
    /// installs a heap that the post-make check retires too. Both retired heaps
    /// must drop after the mutex is released - the post-make site must not
    /// overwrite (and so drop under the lock) the pre-make retirement. Every
    /// DropProbe drop asserts via `try_lock` that it ran with the mutex free, so
    /// a drop under the lock (the overwrite) panics here whatever the counts say.
    ///
    /// A heap's value is cloned into the returned tuple, and each copy counts its
    /// own drop, so a heap fully released counts twice: its tuple copy when the
    /// tuple is let go, and the slab's own copy when it is retired.
    #[test]
    fn both_retirement_sites_drop_their_heaps_after_the_mutex_is_released() {
        let c = counts();
        let drops = Arc::new(Mutex::new(Vec::new()));
        let slabs = Arc::new(Mutex::new(Slabs::<DropProbe> {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        }));
        let probe = |id: usize| DropProbe {
            id,
            drops: Arc::clone(&drops),
            slabs: Arc::downgrade(&slabs),
        };

        // Install heap #0 and let the whole tuple go: its copy counts its drop,
        // and the slab's own copy is left as the one a miss retires. Fill the heap
        // so the miss cannot fit its tail.
        let first = place_in(&slabs, LARGEST, || Some(probe(0))).unwrap();
        drop(first);
        assert_eq!(drops.lock().unwrap()[0], 1, "heap #0's tuple copy is dropped");
        slabs.lock().unwrap().now.as_mut().unwrap().next = HEAP;

        // A miss retires heap #0's slab copy before `make`. Inside the unlocked
        // `make`, a nested placement installs heap #1; its whole tuple is let go
        // and the heap is filled, so the outer call's post-make check retires
        // heap #1's slab copy too. Heap #2 is the outer candidate, installed.
        let placed = place_in(&slabs, LARGEST, || {
            let inner_copy = place_in(&slabs, ALIGN, || Some(probe(1))).unwrap();
            drop(inner_copy);
            slabs.lock().unwrap().now.as_mut().unwrap().next = HEAP;
            Some(probe(2))
        })
        .unwrap();
        {
            let d = drops.lock().unwrap();
            // Each retired heap counted both copies: its tuple's (let go above)
            // and the slab's (retired, dropped after the mutex - the probe
            // asserted that at each drop). Heap #2 is installed, not dropped.
            assert_eq!(d.len(), 2, "heaps #0 and #1 released, #2 installed: {:?}", d);
            assert_eq!(d[0], 2, "heap #0's copies are both dropped");
            assert_eq!(d[1], 2, "heap #1's copies are both dropped");
        }
        assert_eq!(slabs.lock().unwrap().now.as_ref().unwrap().heap.id, 2);
        assert_eq!(c.kept.load(Relaxed), HEAP);
        assert_eq!(c.live.load(Relaxed), LARGEST);

        drop(placed);
        assert_eq!(drops.lock().unwrap()[2], 1, "heap #2's tuple copy is dropped");
        let old = slabs.lock().unwrap().now.take();
        drop(old);
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
        assert_eq!(drops.lock().unwrap()[2], 2, "heap #2's slab copy is dropped");
    }

    /// Five threads miss together from a fresh slab. No wall-clock deadline: a
    /// barrier starts them together and the joins wait as long as scheduling
    /// needs, so a loaded runner cannot fail this spuriously (the earlier
    /// `recv_timeout(1 s)` could). A regression that calls `make` under SLABS is
    /// caught immediately and deterministically by
    /// `slabs_mutex_is_released_across_heap_creation`'s `try_lock` probe.
    #[test]
    fn concurrent_misses_coalesce_on_one_heap_without_a_deadline() {
        const THREADS: usize = 5;
        let c = counts();
        let slabs = Arc::new(Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        }));
        let barrier = Arc::new(std::sync::Barrier::new(THREADS));
        let mut handles = Vec::with_capacity(THREADS);

        for id in 0..THREADS {
            let slabs = Arc::clone(&slabs);
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                barrier.wait();
                place_in(&slabs, ALIGN, || Some(id as u32 + 1))
            }));
        }
        let results: Vec<Option<(u32, u64, Placed)>> =
            handles.into_iter().map(|h| h.join().unwrap()).collect();

        // The first miss always creates and installs; the rest coalesce on it or
        // reserve alongside it. How many land depends only on scheduling, so the
        // assertions are on the invariants, not the counts.
        let placed: Vec<(u32, u64)> = results
            .iter()
            .filter_map(|r| r.as_ref().map(|(heap, offset, _)| (*heap, *offset)))
            .collect();
        assert!(!placed.is_empty(), "at least one copy is placed");
        let winner = placed[0].0;
        assert!(
            placed.iter().all(|(heap, _)| *heap == winner),
            "every placed copy shares the one heap"
        );
        let mut offsets: Vec<u64> = placed.iter().map(|(_, offset)| *offset).collect();
        offsets.sort_unstable();
        offsets.dedup();
        assert_eq!(offsets.len(), placed.len(), "offsets are distinct");
        // Exactly one heap is kept, whatever the interleaving: a second install
        // would need a post-make miss, and the installed heap's tail fits all of
        // them. Nothing is left reserved.
        assert_eq!(c.kept.load(Relaxed), HEAP);
        assert_eq!(c.reserved.load(Relaxed), 0);
        assert_eq!(c.live.load(Relaxed), placed.len() as u64 * ALIGN);

        drop(results);
        let old = slabs.lock().unwrap().now.take();
        drop(old);
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    /// Near the budget (48 MiB kept of the 64 MiB slack), a burst of five
    /// concurrent misses reserves under SLABS: only the headroom for one heap is
    /// in flight, the rest fall back to their own buffers, and the committed
    /// bytes never pass the cap. Without the reservation all five would pass
    /// `may_grow` with nothing counted and commit 16 MiB heaps at once (a 128 MiB
    /// peak, twice the cap).
    #[test]
    fn concurrent_misses_near_the_budget_create_at_most_one_heap() {
        const THREADS: usize = 5;
        let c = counts();
        c.kept.store(3 * HEAP, Relaxed);
        let slabs = Arc::new(Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        }));
        let creators = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(std::sync::Barrier::new(THREADS));
        let mut handles = Vec::with_capacity(THREADS);

        for id in 0..THREADS {
            let slabs = Arc::clone(&slabs);
            let creators = Arc::clone(&creators);
            let peak = Arc::clone(&peak);
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                barrier.wait();
                place_in(&slabs, ALIGN, || {
                    creators.fetch_add(1, Relaxed);
                    let in_flight = (c.kept.load(Relaxed) + c.reserved.load(Relaxed)) as usize;
                    peak.fetch_max(in_flight, Relaxed);
                    Some(id as u32 + 1)
                })
            }));
        }
        let results: Vec<Option<(u32, u64, Placed)>> =
            handles.into_iter().map(|h| h.join().unwrap()).collect();

        // The headroom is one heap: the first miss reserves it, every other miss
        // is refused at the budget check or placed in the installed heap. At most
        // one `CreateHeap` runs per burst.
        assert!(
            creators.load(Relaxed) <= 1,
            "creators {}",
            creators.load(Relaxed)
        );
        // Kept plus reserved, as seen inside a factory, never passes four heaps:
        // a stampede of five would show 48 + 80 MiB here.
        assert!(
            peak.load(Relaxed) <= 4 * HEAP as usize,
            "peak {}",
            peak.load(Relaxed)
        );
        // Every miss is placed or falls back to its own buffer; nothing stranded.
        let placed = results.iter().filter(|r| r.is_some()).count();
        assert!(placed >= 1, "the creating miss is placed");
        assert_eq!(c.reserved.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 4 * HEAP);
        assert_eq!(c.live.load(Relaxed), placed as u64 * ALIGN);

        drop(results);
        let old = slabs.lock().unwrap().now.take();
        drop(old);
    }

    /// A full current heap with no live copies must be retired before the
    /// pre-make budget check. Three older heaps remain pinned by one copy each.
    /// The fourth heap is drained through ordinary placements, so this reaches
    /// the production state without injecting internal state from the factory.
    #[test]
    fn a_drained_full_current_heap_is_retired_before_the_budget_check() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        });
        let mut pinned = Vec::new();

        for heap_id in 0..4 {
            let mut copies = Vec::with_capacity((HEAP / ALIGN) as usize);
            for _ in 0..(HEAP / ALIGN) {
                let (heap, _, placed) =
                    place_in(&slabs, ALIGN, || Some(heap_id)).expect("each heap fits");
                assert_eq!(heap, heap_id);
                copies.push(placed);
            }
            if heap_id < 3 {
                pinned.push(copies.pop().expect("keep one copy in each older heap"));
            }
            drop(copies);
        }

        {
            let s = slabs.lock().unwrap();
            let now = s.now.as_ref().expect("the fourth heap remains current");
            assert_eq!(now.next, HEAP);
            assert_eq!(Arc::strong_count(&now.book), 1);
        }
        assert_eq!(c.live.load(Relaxed), 3 * ALIGN);
        assert_eq!(c.kept.load(Relaxed), 4 * HEAP);
        assert_eq!(c.reserved.load(Relaxed), 0);

        let placed = place_in(&slabs, ALIGN, || Some(4))
            .expect("retiring the drained current heap frees one heap of budget");
        assert_eq!((placed.0, placed.1), (4, 0));
        assert_eq!(c.live.load(Relaxed), 4 * ALIGN);
        assert_eq!(c.kept.load(Relaxed), 4 * HEAP);
        assert_eq!(c.reserved.load(Relaxed), 0);

        drop(placed);
        drop(pinned);
        let now = slabs.lock().unwrap().now.take();
        drop(now);
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    #[test]
    fn a_panicking_heap_factory_releases_its_reservation() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = place_in(&slabs, ALIGN, || -> Option<u32> {
                panic!("simulated heap creation panic");
            });
        }));
        assert!(result.is_err());
        assert_eq!(c.reserved.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
        assert_eq!(c.live.load(Relaxed), 0);
    }

    #[test]
    fn bg_spare_is_taken_without_calling_sync_make_and_triggers_refill() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            spare: Some(99),
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        });
        let refill_calls = AtomicUsize::new(0);
        let spare_hits = AtomicUsize::new(0);
        let sync_fallbacks = AtomicUsize::new(0);

        // First placement takes pre-made spare 99 without invoking synchronous `make`.
        let first = place_in_with_bg(
            &slabs,
            LARGEST,
            true,
            || true,
            || panic!("sync make must not run when spare is ready"),
            || {
                refill_calls.fetch_add(1, Relaxed);
                true
            },
            || {
                spare_hits.fetch_add(1, Relaxed);
            },
            || {
                sync_fallbacks.fetch_add(1, Relaxed);
            },
        )
        .unwrap();
        assert_eq!((first.0, first.1), (99, 0));
        assert_eq!(spare_hits.load(Relaxed), 1);
        assert_eq!(sync_fallbacks.load(Relaxed), 0);
        assert_eq!(refill_calls.load(Relaxed), 1);

        // Simulate bg refill finishing and installing spare 100.
        {
            let mut s = slabs.lock().unwrap();
            s.spare = Some(100);
            s.refill_in_flight = false;
        }
        // Fill the rest of slab 99 (15 more 1 MiB slices) -> stays in slab 99.
        let mut hold = vec![first];
        for _ in 0..15 {
            let p = place_in_with_bg(&slabs, LARGEST, true, || true, || panic!("unexpected sync"), || false, || {}, || {}).unwrap();
            assert_eq!(p.0, 99);
            hold.push(p);
        }
        // Next placement rolls into pre-made spare 100, still zero sync fallbacks.
        let rolled = place_in_with_bg(
            &slabs,
            LARGEST,
            true,
            || true,
            || panic!("sync make must not run when spare 100 is ready"),
            || {
                refill_calls.fetch_add(1, Relaxed);
                true
            },
            || {
                spare_hits.fetch_add(1, Relaxed);
            },
            || {
                sync_fallbacks.fetch_add(1, Relaxed);
            },
        )
        .unwrap();
        assert_eq!((rolled.0, rolled.1), (100, 0));
        assert_eq!(spare_hits.load(Relaxed), 2);
        assert_eq!(sync_fallbacks.load(Relaxed), 0);

        // When no spare is ready, falls back to synchronous make and counts it.
        let mut hold2 = vec![rolled];
        for _ in 0..15 {
            hold2.push(place_in_with_bg(&slabs, LARGEST, true, || true, || panic!("unexpected"), || false, || {}, || {}).unwrap());
        }
        let synced = place_in_with_bg(
            &slabs,
            LARGEST,
            true,
            || true,
            || Some(101),
            || false,
            || {
                spare_hits.fetch_add(1, Relaxed);
            },
            || {
                sync_fallbacks.fetch_add(1, Relaxed);
            },
        )
        .unwrap();
        assert_eq!((synced.0, synced.1), (101, 0));
        assert_eq!(spare_hits.load(Relaxed), 2);
        assert_eq!(sync_fallbacks.load(Relaxed), 1);

        drop((hold, hold2, synced));
        slabs.lock().unwrap().now = None;
    }

    #[test]
    fn bg_off_ignores_spare_and_never_triggers_refill() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        });
        let refill_calls = AtomicUsize::new(0);
        let sync_fallbacks = AtomicUsize::new(0);

        let mut hold = Vec::new();
        for _ in 0..10 {
            let p = place_in_with_bg(
                &slabs,
                LARGEST,
                false,
                || true,
                || Some(7),
                || {
                    refill_calls.fetch_add(1, Relaxed);
                    true
                },
                || panic!("no spare hit when bg_on is false"),
                || {
                    sync_fallbacks.fetch_add(1, Relaxed);
                },
            )
            .unwrap();
            assert_eq!(p.0, 7);
            hold.push(p);
        }
        // Past HEAP / 2 (10 MiB >= 8 MiB) with bg_on=false: still zero refills triggered.
        assert_eq!(refill_calls.load(Relaxed), 0);
        assert_eq!(sync_fallbacks.load(Relaxed), 1);
        drop(hold);
        slabs.lock().unwrap().now = None;
    }

    #[test]
    fn default_and_shared_pool_accounting_is_independent() {
        let default_wired = DEFAULT_SLABS.lock().unwrap().counts;
        let shared_wired = SHARED_SLABS.lock().unwrap().counts;
        assert!(std::ptr::eq(default_wired, &DEFAULT_COUNTS));
        assert!(std::ptr::eq(shared_wired, &SHARED_COUNTS));
        assert!(!std::ptr::eq(default_wired, shared_wired));

        let default_counts = counts();
        let shared_counts = counts();
        assert!(!std::ptr::eq(default_counts, shared_counts));
        let default_slabs = Mutex::new(Slabs::<u32> {
            counts: default_counts,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        });
        let shared_slabs = Mutex::new(Slabs::<u32> {
            counts: shared_counts,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        });

        let default_a = place_in(&default_slabs, ALIGN, || Some(11)).unwrap();
        let default_b = place_in(&default_slabs, ALIGN, || Some(11)).unwrap();
        let shared_a = place_in(&shared_slabs, ALIGN, || Some(77)).unwrap();
        assert_eq!((default_a.0, default_a.1), (11, 0));
        assert_eq!((default_b.0, default_b.1), (11, ALIGN));
        assert_eq!((shared_a.0, shared_a.1), (77, 0));
        assert_eq!(default_counts.live.load(Relaxed), 2 * ALIGN);
        assert_eq!(shared_counts.live.load(Relaxed), ALIGN);
        assert_eq!(default_counts.kept.load(Relaxed), HEAP);
        assert_eq!(shared_counts.kept.load(Relaxed), HEAP);
        assert_eq!(default_counts.reserved.load(Relaxed), 0);
        assert_eq!(shared_counts.reserved.load(Relaxed), 0);

        drop((default_a, default_b, shared_a));
        let default_now = default_slabs.lock().unwrap().now.take();
        let shared_now = shared_slabs.lock().unwrap().now.take();
        drop((default_now, shared_now));
        assert_eq!(default_counts.live.load(Relaxed), 0);
        assert_eq!(shared_counts.live.load(Relaxed), 0);
        assert_eq!(default_counts.kept.load(Relaxed), 0);
        assert_eq!(shared_counts.kept.load(Relaxed), 0);
    }

    #[test]
    fn pressure_blocks_new_slab_creation_but_reuses_room_in_current_slab() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        });
        let made = AtomicUsize::new(0);
        let checked = AtomicUsize::new(0);
        // Oversized or empty requests must reject before touching the pressure predicate.
        assert!(
            place_in_with(&slabs, 0, || { checked.fetch_add(1, Relaxed); true }, || unreachable!())
                .is_none()
        );
        assert!(
            place_in_with(&slabs, LARGEST + 1, || { checked.fetch_add(1, Relaxed); true }, || unreachable!())
                .is_none()
        );
        assert_eq!(checked.load(Relaxed), 0);

        // Under pressure with no current slab: must check lazily and refuse to allocate a new 16 MiB heap.
        assert!(
            place_in_with(&slabs, ALIGN, || { checked.fetch_add(1, Relaxed); false }, || {
                made.fetch_add(1, Relaxed);
                Some(1)
            })
            .is_none()
        );
        assert_eq!(checked.load(Relaxed), 1);
        assert_eq!(made.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), 0);
        assert_eq!(c.reserved.load(Relaxed), 0);

        // Normal allocation creates one slab.
        let a = place_in_with(&slabs, LARGEST, || { checked.fetch_add(1, Relaxed); true }, || {
            made.fetch_add(1, Relaxed);
            Some(10)
        })
        .unwrap();
        assert_eq!(checked.load(Relaxed), 2);
        assert_eq!(made.load(Relaxed), 1);
        assert_eq!(c.kept.load(Relaxed), HEAP);

        // Fast-path hits in the current slab must NOT call the pressure predicate or make.
        let b = place_in_with(&slabs, LARGEST, || { checked.fetch_add(1, Relaxed); false }, || {
            made.fetch_add(1, Relaxed);
            Some(11)
        })
        .unwrap();
        assert_eq!((b.0, b.1), (10, LARGEST));
        assert_eq!(checked.load(Relaxed), 2);
        assert_eq!(made.load(Relaxed), 1);

        // Fill the rest of the 16 MiB slab.
        let mut rest = Vec::new();
        for _ in 0..14 {
            rest.push(place_in_with(&slabs, LARGEST, || unreachable!(), || unreachable!()).unwrap());
        }
        // Now full: under pressure, must check lazily and refuse to grow instead of calling make.
        assert!(
            place_in_with(&slabs, ALIGN, || { checked.fetch_add(1, Relaxed); false }, || {
                made.fetch_add(1, Relaxed);
                Some(12)
            })
            .is_none()
        );
        assert_eq!(checked.load(Relaxed), 3);
        assert_eq!(made.load(Relaxed), 1);
        assert_eq!(c.reserved.load(Relaxed), 0);

        // Once every copy in the full slab is dropped, a pressured miss still retires the drained slab.
        drop((a, b, rest));
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), HEAP);
        assert!(place_in_with(&slabs, ALIGN, || false, || unreachable!()).is_none());
        assert_eq!(c.kept.load(Relaxed), 0);
        assert_eq!(c.reserved.load(Relaxed), 0);
    }

    #[test]
    fn take_drained_releases_drained_heap_outside_mutex_and_keeps_live_heap() {
        #[derive(Clone)]
        struct DropCheck {
            dropped: Arc<AtomicUsize>,
            unlocked_on_drop: Arc<AtomicUsize>,
            slabs: Weak<Mutex<Slabs<DropCheck>>>,
        }
        impl Drop for DropCheck {
            fn drop(&mut self) {
                self.dropped.fetch_add(1, Relaxed);
                if let Some(slabs) = self.slabs.upgrade() {
                    if slabs.try_lock().is_ok() {
                        self.unlocked_on_drop.fetch_add(1, Relaxed);
                    }
                }
            }
        }

        let c = counts();
        let slabs = Arc::new(Mutex::new(Slabs::<DropCheck> {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        }));
        let dropped = Arc::new(AtomicUsize::new(0));
        let unlocked = Arc::new(AtomicUsize::new(0));
        let weak_slabs = Arc::downgrade(&slabs);

        let placed = place_in(&slabs, ALIGN, || {
            Some(DropCheck {
                dropped: Arc::clone(&dropped),
                unlocked_on_drop: Arc::clone(&unlocked),
                slabs: weak_slabs.clone(),
            })
        })
        .unwrap();
        assert_eq!(c.kept.load(Relaxed), HEAP);

        // Live copy still pins the slab: take_drained must keep it.
        assert!(take_drained(&slabs).is_none());
        assert_eq!(c.kept.load(Relaxed), HEAP);

        // Drop the only live copy; the slab is now drained.
        drop(placed);
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), HEAP);

        // While the mutex is held, take_drained skips without blocking.
        {
            let _busy = slabs.lock().unwrap();
            assert!(take_drained(&slabs).is_none());
        }

        // First uncontended drained sweep retains the slab (one-sweep hysteresis).
        assert!(take_drained(&slabs).is_none());
        assert_eq!(c.kept.load(Relaxed), HEAP);

        // Second consecutive drained sweep detaches the slab so the caller drops it off-lock.
        let detached = take_drained(&slabs);
        assert!(detached.is_some());
        assert_eq!(c.kept.load(Relaxed), 0);
        drop(detached);
        assert!(dropped.load(Relaxed) >= 1);
        assert_eq!(unlocked.load(Relaxed), dropped.load(Relaxed));
        assert!(take_drained(&slabs).is_none());
    }

    #[test]
    fn take_drained_retains_for_one_sweep_and_resets_hysteresis_on_reuse() {
        let c = counts();
        let slabs = Mutex::new(Slabs::<u32> {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        });
        let made = AtomicUsize::new(0);

        let a = place_in(&slabs, ALIGN, || {
            made.fetch_add(1, Relaxed);
            Some(1)
        })
        .unwrap();
        assert_eq!(made.load(Relaxed), 1);
        drop(a);
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), HEAP);

        // First drained sweep marks the slab idle once and retains it.
        assert!(take_drained(&slabs).is_none());
        assert_eq!(c.kept.load(Relaxed), HEAP);

        // Reusing the retained slab (even if released before the next sweep)
        // resets the idle hysteresis without creating a replacement heap.
        let b = place_in(&slabs, ALIGN, || {
            made.fetch_add(1, Relaxed);
            Some(2)
        })
        .unwrap();
        assert_eq!((b.0, b.1), (1, ALIGN));
        assert_eq!(made.load(Relaxed), 1);
        drop(b);

        // The next drained sweep sees a freshly drained slab, so it retains again.
        assert!(take_drained(&slabs).is_none());
        assert_eq!(c.kept.load(Relaxed), HEAP);

        // Only a second consecutive drained sweep without intervening reuse detaches it.
        assert_eq!(take_drained(&slabs), Some(1));
        assert_eq!(c.kept.load(Relaxed), 0);
        assert!(take_drained(&slabs).is_none());
    }

    #[test]
    fn take_drained_detaches_exhausted_slab_on_first_sweep() {
        const ONE_MIB: u64 = 1024 * 1024;
        let c = counts();
        let drops = Arc::new(Mutex::new(Vec::new()));
        let slabs = Arc::new(Mutex::new(Slabs::<DropProbe> {
            counts: c,
            now: None,
            spare: None,
            refill_in_flight: false,
    bins: [const { None }; SMALL_CLASSES],
        }));
        let made = AtomicUsize::new(0);

        for i in 0..16 {
            let placed = place_in(&slabs, ONE_MIB, || {
                let id = made.fetch_add(1, Relaxed);
                Some(DropProbe {
                    id,
                    drops: Arc::clone(&drops),
                    slabs: Arc::downgrade(&slabs),
                })
            })
            .unwrap();
            assert_eq!(placed.0.id, 0);
            assert_eq!(placed.1, i * ONE_MIB);
            drop(placed);
        }

        assert_eq!(made.load(Relaxed), 1);
        assert_eq!(c.live.load(Relaxed), 0);
        assert_eq!(c.kept.load(Relaxed), HEAP);
        assert_eq!(slabs.lock().unwrap().now.as_ref().unwrap().next, HEAP);

        // Exhausted slab (`next == HEAP`, `fit(next, ALIGN).is_none()`) cannot
        // serve any future placement and must detach on the first idle sweep.
        let detached = take_drained(&slabs);
        assert!(detached.is_some());
        assert_eq!(c.kept.load(Relaxed), 0);
        let drops_before = drops.lock().unwrap()[0];
        drop(detached);
        assert_eq!(drops.lock().unwrap()[0], drops_before + 1);
        assert!(take_drained(&slabs).is_none());
    }
}
