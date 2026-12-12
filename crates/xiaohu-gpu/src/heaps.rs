//! Host buffers cut from heaps of ours, for the buffers a frame makes and
//! lets go.
//!
//! A committed buffer is an allocation of the graphics kernel's on
//! Microsoft's runtime (`crate::made`): made and freed every frame by the
//! hundred, they keep the card at paging work. A placed buffer is a piece of
//! a heap that stays: making one maps nothing, and letting it go gives its
//! piece back for the next. vkd3d-proton cuts its buffers so by itself.
//!
//! A piece is whole multiples of 64 KiB, the alignment D3D12 places a
//! buffer on; it is given back when the host destroys the buffer, by a
//! private-data object of the buffer's that the host releases then (as
//! `crate::host`'s `Gone`). The layer lets a buffer go only once the
//! submissions that name it have finished (`crate::host::retire`, a list's
//! reset), so a piece is never taken again while the card may use it.
//!
//! What a piece holds when it is taken again is what the buffer before it
//! held: a committed buffer starts zeroed, a placed one does not. So only
//! buffers whose taker writes every byte it reads later are cut here: upload
//! memory the CPU fills, read-back buffers a copy fills, ray tracing's
//! structures, scratch, decoded inputs, instance arrays and compacted sizes
//! (zeroed by their maker), and a list's indirect arguments. Host copies of
//! title memory, which are read where nothing was written, stay committed
//! (the fed graphics heap's is placed over a heap of its own, new and
//! zeroed: `Host::uav_buffer_in_heap`).
//!
//! A piece may also be taken with no buffer in it ([`Tiles`]): the memory
//! that tiles of a reserved buffer are mapped to, ray tracing's structure
//! memory and positions' pool (`crate::sparse`), whose takers write every
//! byte before it is read too.
//!
//! **Heaps go back.** A piece is taken from the fullest heap that has room
//! for it, so that pieces gather in few heaps and the others empty. A heap
//! with every piece free is released, but for one spare of each kind kept
//! empty for the next buffers: made and let go every frame, they would
//! otherwise make and release a heap at the boundary, also while the card's
//! use is past the layer's target, where it stays on a small card. So
//! memory the reserved buffers give back is the card's again, but for one
//! heap. A heap's number stays its own while it lives (pieces name it); a released
//! one's number is taken by the next heap made. Releasing is safe once every
//! piece is free: a buffer's piece is given back when the host destroys the
//! buffer, and a [`Tiles`] only once no tile is mapped to it and no
//! submission may use it.
//!
//! **The lock.** `POOLS` protects the table of heaps and their free pieces.
//! The driver call that makes a heap is made with no lock held; the heap is
//! installed under the lock afterwards, its number looked for again there
//! ([`take`]). A heap is released after the lock is let go ([`put_back`]).

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// A card heap's size, the smaller PC heap size on `< 20 GiB` RAM hosts, and
/// the largest buffer cut from one (larger ones are committed, as before).
const HEAP: u64 = 128 << 20;
const PC_HEAP_SMALL_RAM: u64 = 64 << 20;
const SMALL_RAM_THRESHOLD: u64 = 20 << 30;
const LOW_AVAIL_RAM: u64 = 2 << 30;
const SPARE_IDLE: Duration = Duration::from_secs(15);
const MOST: u64 = 32 << 20;
/// What a buffer is placed on (`D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT`).
const STEP: u64 = 64 << 10;

/// Total host physical RAM in bytes (`0` if unavailable), cached once.
fn total_physical_ram() -> u64 {
    static TOTAL: OnceLock<u64> = OnceLock::new();
    *TOTAL.get_or_init(|| {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: plain POD structure sized with `dwLength`.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: valid sized pointer.
        if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 {
            m.ullTotalPhys
        } else {
            0
        }
    })
}

/// Smaller card heap block size under the 12 GB Series X profile (`32 MiB` vs
/// `128 MiB`) to cut empty heap stranding and spare size in VRAM.
const CARD_HEAP_CARD12: u64 = 32 << 20;

/// Optional environment override (`XIAOHU_CARD_HEAP_MB` / `VICTORY_CARD_HEAP_MB`,
/// in MiB, 16..=512) for `Kind::Card` heap block size.
fn card_heap_override() -> Option<u64> {
    static OVERRIDE: OnceLock<Option<u64>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        let mb = std::env::var("XIAOHU_CARD_HEAP_MB")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_CARD_HEAP_MB")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            })
            .and_then(|v| v.trim().parse::<u64>().ok())?;
        let bytes = mb.clamp(16, 512) << 20;
        tracing::info!("heaps: card heap block size {} MiB (XIAOHU_CARD_HEAP_MB)", bytes >> 20);
        Some(bytes)
    })
}

fn card_heap_size_for_profile(len: u64, env_override: Option<u64>, card12: bool) -> u64 {
    let base = env_override.unwrap_or(if card12 { CARD_HEAP_CARD12 } else { HEAP });
    base.max(len)
}

/// Heap size for `kind`, ensuring at least `len` bytes fit even for oversized
/// single allocations: `64 MiB` for PC heaps (`Upload`/`ReadBack`/`Shared`) on
/// `< 20 GiB` RAM hosts, `128 MiB` otherwise (`32 MiB` for `Card` under the
/// 12 GB Series X profile, overridable via `XIAOHU_CARD_HEAP_MB`).
fn heap_size_for(kind: Kind, len: u64) -> u64 {
    if kind != Kind::Card {
        static PC_BLOCK: OnceLock<u64> = OnceLock::new();
        let base = *PC_BLOCK.get_or_init(|| {
            let small = std::env::var("XIAOHU_SMALL_PC_HEAPS").as_deref() == Ok("1");
            let total = total_physical_ram();
            let block = if small {
                32 << 20
            } else if total > 0 && total < SMALL_RAM_THRESHOLD {
                PC_HEAP_SMALL_RAM
            } else {
                HEAP
            };
            tracing::info!(small, mib = block >> 20, "PC heap block size (XIAOHU_SMALL_PC_HEAPS)");
            block
        });
        base.max(len)
    } else {
        card_heap_size_for_profile(len, card_heap_override(), crate::cardmem::card12_profile())
    }
}

/// Whether available host physical RAM is below [`LOW_AVAIL_RAM`] (2 GiB),
/// sampled at most once per second.
fn low_physical_ram() -> bool {
    static LAST_US: AtomicU64 = AtomicU64::new(0);
    static LOW: AtomicBool = AtomicBool::new(false);
    let now = crate::host::now_us();
    let prev = LAST_US.load(Ordering::Relaxed);
    if (prev == 0 || now.saturating_sub(prev) >= 1_000_000)
        && LAST_US
            .compare_exchange(prev, now.max(1), Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        let low = crate::host::available_physical_ram().is_some_and(|avail| avail < LOW_AVAIL_RAM);
        LOW.store(low, Ordering::Relaxed);
        return low;
    }
    LOW.load(Ordering::Relaxed)
}

/// Where a buffer's memory is and how it is reached.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Kind {
    /// The card's memory; shaders may write it.
    Card = 0,
    /// Upload memory, mapped for writing.
    Upload = 1,
    /// Read-back memory.
    ReadBack = 2,
    /// System memory the CPU maps (write-back) and shaders read and write
    /// (`Host::shared_buffer`'s).
    Shared = 3,
}

impl Kind {
    /// Where its heaps lie, for `crate::hostmem`.
    fn place(self) -> crate::hostmem::Place {
        if self == Kind::Card { crate::hostmem::Place::Card } else { crate::hostmem::Place::Pc }
    }
}

/// A returned piece waiting for its retiring submission (`until`) to finish
/// before it may be handed out again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RetiredPiece {
    at: u64,
    len: u64,
    until: u64,
}

/// Pure free-block allocator for one heap of `size` bytes.
///
/// Tracks:
/// - `free`: coalesced free pieces (`offset -> len`), none touching another.
/// - `fresh_from`: monotonic high-water mark; bytes in `[fresh_from, size)`
///   have never been handed out since the heap was created (so D3D12's initial
///   zeros still hold there). Any allocation with `at >= fresh_from` is fresh
///   (guaranteed zeroed); any allocation with `at < fresh_from` is reused and
///   may contain previous-tenant bytes.
/// - `retired`: pieces whose retiring submission has not yet finished; they
///   are not counted in `free_bytes` and cannot be allocated or allow the heap
///   to become `empty()` until `reclaim(finished)` reaches `until`.
struct HeapSlots {
    size: u64,
    free: BTreeMap<u64, u64>,
    free_bytes: u64,
    fresh_from: u64,
    retired: Vec<RetiredPiece>,
}

impl HeapSlots {
    fn new(size: u64) -> Self {
        let mut free = BTreeMap::new();
        if size > 0 {
            free.insert(0, size);
        }
        Self { size, free, free_bytes: size, fresh_from: 0, retired: Vec::new() }
    }

    fn empty(&self) -> bool {
        self.free_bytes == self.size
    }

    fn has_retired(&self) -> bool {
        !self.retired.is_empty()
    }

    /// Moves pieces whose retiring submission has finished (`until <= finished`)
    /// back onto the free list, coalescing adjacent ranges.
    fn reclaim(&mut self, finished: u64) {
        if self.retired.is_empty() {
            return;
        }
        let mut i = 0;
        while i < self.retired.len() {
            if self.retired[i].until <= finished {
                let piece = self.retired.swap_remove(i);
                self.give(piece.at, piece.len);
            } else {
                i += 1;
            }
        }
    }

    fn find_fit(&self, len: u64) -> Option<(u64, u64)> {
        self.free.iter().find(|&(_, &n)| n >= len).map(|(&at, &n)| (at, n))
    }

    /// Cuts `len` bytes at `at` (which must be an existing free entry of length `n >= len`).
    /// Returns `fresh = true` iff `[at, at + len)` has never been allocated before.
    fn cut(&mut self, at: u64, n: u64, len: u64) -> bool {
        self.free.remove(&at);
        if n > len {
            self.free.insert(at + len, n - len);
        }
        self.free_bytes -= len;
        let fresh = at >= self.fresh_from;
        self.fresh_from = self.fresh_from.max(at + len);
        fresh
    }

    /// First-fit allocation of `len` bytes: returns `(offset, fresh)`.
    #[cfg(test)]
    fn take(&mut self, len: u64, finished: u64) -> Option<(u64, bool)> {
        self.reclaim(finished);
        let (at, n) = self.find_fit(len)?;
        let fresh = self.cut(at, n, len);
        Some((at, fresh))
    }

    /// Returns `[at, at + len)` immediately to the free list (coalescing neighbors).
    fn give(&mut self, mut at: u64, mut len: u64) {
        self.free_bytes += len;
        if let Some((&before, &n)) = self.free.range(..at).next_back()
            && before + n == at
        {
            self.free.remove(&before);
            at = before;
            len += n;
        }
        if let Some(&n) = self.free.get(&(at + len)) {
            self.free.remove(&(at + len));
            len += n;
        }
        self.free.insert(at, len);
    }

    /// Returns `[at, at + len)` once submission `until` has finished (`until <= finished`).
    fn retire(&mut self, at: u64, len: u64, until: u64, finished: u64) {
        if until <= finished {
            self.give(at, len);
        } else {
            self.retired.push(RetiredPiece { at, len, until });
        }
    }
}

struct Heap<T = ID3D12Heap> {
    heap: T,
    slots: HeapSlots,
    /// When this heap became completely empty (`None` while any piece is taken).
    empty_since: Option<Instant>,
}

impl<T> Heap<T> {
    fn empty(&self) -> bool {
        self.slots.empty()
    }
}

/// Give memory pressure time to ease before another 128 MiB allocation.
const HEAP_RETRY_DELAY: Duration = Duration::from_secs(1);

enum HeapCreation {
    Ready(u64),
    Cooling(u64, Instant),
    Retrying(u64),
    Refused,
}

#[derive(Debug, PartialEq, Eq)]
enum CreationNotice {
    OutOfMemory,
    Refused,
}

impl HeapCreation {
    /// Open one retry after the cooldown. The caller holds the pool lock.
    fn begin(&mut self, now: impl FnOnce() -> Instant) -> Option<u64> {
        match *self {
            Self::Ready(epoch) => Some(epoch),
            Self::Cooling(epoch, until) if now() >= until => {
                *self = Self::Retrying(epoch);
                Some(epoch)
            }
            _ => None,
        }
    }

    fn failed(
        &mut self,
        attempt: u64,
        error: Option<HRESULT>,
        now: impl FnOnce() -> Instant,
    ) -> Option<CreationNotice> {
        if matches!(self, Self::Refused) {
            return None;
        }
        if error != Some(HRESULT(crate::object::E_OUTOFMEMORY)) {
            *self = Self::Refused;
            return Some(CreationNotice::Refused);
        }
        let notice = match *self {
            Self::Ready(epoch) if epoch == attempt => Some(CreationNotice::OutOfMemory),
            Self::Retrying(epoch) if epoch == attempt => None,
            _ => return None,
        };
        // A new epoch leaves outstanding allocations unable to move the
        // deadline or reopen creation, whichever order they finish in.
        *self = Self::Cooling(attempt.wrapping_add(1), now() + HEAP_RETRY_DELAY);
        notice
    }

    fn succeeded(&mut self, attempt: u64) -> bool {
        if matches!(*self, Self::Retrying(epoch) if epoch == attempt) {
            *self = Self::Ready(attempt);
            true
        } else {
            false
        }
    }
}

struct Pool<T = ID3D12Heap> {
    /// By number; `None`: released, the number free for the next heap made.
    heaps: Vec<Option<Heap<T>>>,
    creation: HeapCreation,
    /// True while a background heap refill is queued or running for this kind.
    refill_in_flight: bool,
}
// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Pool {}

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
enum HeapRequest<T> {
    /// The heap, its number, the offset, and whether the piece was never handed out before.
    Existing(T, usize, u64, bool),
    Grow(u64),
}

impl<T: Clone> Pool<T> {
    fn total_free_bytes(&self) -> u64 {
        self.heaps
            .iter()
            .flatten()
            .map(|h| h.slots.free_bytes)
            .fold(0u64, u64::saturating_add)
    }

    fn needs_refill(&self, kind: Kind, block_size: u64) -> bool {
        matches!(kind, Kind::Card | Kind::Upload)
            && !self.refill_in_flight
            && matches!(self.creation, HeapCreation::Ready(_))
            && self.total_free_bytes() < block_size
    }

    fn install_empty(&mut self, heap: T, heap_size: u64, now: Instant) -> usize {
        let made = Heap {
            heap,
            slots: HeapSlots::new(heap_size),
            empty_since: Some(now),
        };
        match self.heaps.iter().position(Option::is_none) {
            Some(i) => {
                self.heaps[i] = Some(made);
                i
            }
            None => {
                self.heaps.push(Some(made));
                self.heaps.len() - 1
            }
        }
    }

    /// Take an existing fit (pieces whose retiring submission finished are
    /// reclaimed first) before consulting the growth cooldown.
    fn request(&mut self, len: u64, now: impl FnOnce() -> Instant) -> Option<HeapRequest<T>> {
        let mut finished = None;
        for h in self.heaps.iter_mut().flatten() {
            if h.slots.has_retired() {
                let done = *finished.get_or_insert_with(crate::host::finished);
                h.slots.reclaim(done);
            }
        }
        let fullest = self
            .heaps
            .iter()
            .enumerate()
            .filter_map(|(i, h)| {
                let h = h.as_ref()?;
                let (at, n) = h.slots.find_fit(len)?;
                Some((h.slots.free_bytes, i, at, n))
            })
            .min_by_key(|&(free, ..)| free);
        if let Some((_, i, at, n)) = fullest
            && let Some(h) = self.heaps[i].as_mut()
        {
            let fresh = h.slots.cut(at, n, len);
            h.empty_since = None;
            return Some(HeapRequest::Existing(h.heap.clone(), i, at, fresh));
        }
        self.creation.begin(now).map(HeapRequest::Grow)
    }
}

static POOLS: Mutex<[Pool; 4]> = Mutex::new(
    [const { Pool { heaps: Vec::new(), creation: HeapCreation::Ready(0), refill_in_flight: false } }; 4],
);

/// Buffers placed, buffers given back, pieces lost (a buffer that took no
/// private data), heaps released.
static COUNT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn pools() -> std::sync::MutexGuard<'static, [Pool; 4]> {
    POOLS.lock().unwrap_or_else(|e| e.into_inner())
}

fn kind_from_index(idx: usize) -> Option<Kind> {
    match idx {
        0 => Some(Kind::Card),
        1 => Some(Kind::Upload),
        2 => Some(Kind::ReadBack),
        3 => Some(Kind::Shared),
        _ => None,
    }
}

#[track_caller]
fn create_heap_raw(
    device: &ID3D12Device,
    kind: Kind,
    heap_size: u64,
) -> windows::core::Result<Option<ID3D12Heap>> {
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: heap_size,
        Properties: match kind {
            Kind::Card => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Kind::Upload => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() },
            Kind::ReadBack => D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() },
            Kind::Shared => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            },
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    let _hitch = crate::hitch::alloc(crate::hitch::AllocKind::HeapGrow);
    let _call = xiaohu_core::host_call::enter(xiaohu_core::host_call::HostCall::CreateHeap);
    // SAFETY: plain creation.
    unsafe { device.CreateHeap(&desc, &mut heap) }.map(|()| heap)
}

fn dispatch_refill(device: &ID3D12Device, kind: Kind) {
    if !crate::alloc_bg::enqueue_heap_refill(device.clone(), kind as usize) {
        pools()[kind as usize].refill_in_flight = false;
    }
}

/// Schedules initial background pre-allocation of one `Card` and one `Upload`
/// heap when `XIAOHU_ALLOC_OFF_FRAME=1`.
pub(crate) fn prewarm(device: &ID3D12Device) {
    if !crate::perf_flags::alloc_off_frame() {
        return;
    }
    for kind in [Kind::Card, Kind::Upload] {
        let block = heap_size_for(kind, STEP);
        let trigger = {
            let mut p = pools();
            let pool = &mut p[kind as usize];
            if pool.needs_refill(kind, block) {
                pool.refill_in_flight = true;
                true
            } else {
                false
            }
        };
        if trigger {
            dispatch_refill(device, kind);
        }
    }
}

/// Called on the background allocation worker to create and install one fresh
/// empty spare heap ahead of pool exhaustion.
pub(crate) fn refill_from_bg(device: &ID3D12Device, kind_idx: usize) -> bool {
    let Some(kind) = kind_from_index(kind_idx) else {
        return false;
    };
    if !matches!(kind, Kind::Card | Kind::Upload) {
        pools()[kind_idx].refill_in_flight = false;
        return false;
    }
    let heap_size = heap_size_for(kind, STEP);
    let headroom_ok = match kind {
        Kind::Card => crate::cardmem::may_grow(heap_size) && crate::alloc_bg::vram_headroom_allows(heap_size),
        Kind::Upload => !low_physical_ram() && crate::alloc_bg::ram_headroom_allows(heap_size),
        _ => false,
    };
    if !headroom_ok {
        pools()[kind_idx].refill_in_flight = false;
        return false;
    }
    let attempt = {
        let mut p = pools();
        let pool = &mut p[kind_idx];
        if pool.total_free_bytes() >= heap_size || !matches!(pool.creation, HeapCreation::Ready(_)) {
            pool.refill_in_flight = false;
            return false;
        }
        match pool.creation.begin(Instant::now) {
            Some(attempt) => attempt,
            None => {
                pool.refill_in_flight = false;
                return false;
            }
        }
    };
    let made = create_heap_raw(device, kind, heap_size);
    let Some(heap) = made.as_ref().ok().and_then(|h| h.clone()) else {
        let error = made.err().map(|err| err.code());
        let notice = {
            let mut p = pools();
            let pool = &mut p[kind_idx];
            pool.refill_in_flight = false;
            pool.creation.failed(attempt, error, Instant::now)
        };
        match notice {
            Some(CreationNotice::OutOfMemory) => tracing::warn!(
                kind = kind_idx,
                cooldown = ?HEAP_RETRY_DELAY,
                "out of memory pre-allocating a heap for placed buffers; pausing heap creation of this kind"
            ),
            Some(CreationNotice::Refused) => tracing::warn!(
                kind = kind_idx,
                ?error,
                "no heap for placed buffers during pre-allocation; disabling heap creation of this kind"
            ),
            None => (),
        }
        return false;
    };
    crate::made::at("heap of placed buffers", heap_size);
    crate::hostmem::heap_of_pieces(kind.place(), heap_size);
    crate::residency::set_heap(
        device,
        &heap,
        if kind == Kind::Card { crate::residency::Priority::Critical } else { crate::residency::Priority::Low },
    );
    crate::host::name(&heap, || "a heap of placed buffers".into());
    let recovered = {
        let mut p = pools();
        let pool = &mut p[kind_idx];
        pool.install_empty(heap, heap_size, Instant::now());
        pool.refill_in_flight = false;
        pool.creation.succeeded(attempt)
    };
    if recovered {
        tracing::info!(kind = kind_idx, "heap creation for placed buffers resumed");
    }
    true
}

/// A piece of `len` bytes of a heap of `kind`: the heap, its number and the
/// offset. Taken from the fullest heap with a free piece that long (module
/// comment, "Heaps go back"), first fit within it; a heap is made when none
/// has room.
///
/// `POOLS` protects the table only: the heap is made with no lock held, so
/// that a creation (a driver call of 128 MiB) never holds up the buffers the
/// host gives back ([`put_back`]) or another take that finds room. The made
/// heap is then installed under the lock, in a free number looked for again
/// (one may have been released meanwhile), with its first piece cut from it.
/// A heap is in `POOLS` only once installed, so nothing cuts from it or
/// releases it before. Two takes short of room at once can make a heap each.
/// Out of memory pauses growth of that kind and admits one retry at a time.
#[track_caller]
fn take(device: &ID3D12Device, kind: Kind, len: u64) -> Option<(ID3D12Heap, usize, u64, bool)> {
    let off_frame = crate::perf_flags::alloc_off_frame();
    let block = if off_frame && matches!(kind, Kind::Card | Kind::Upload) {
        heap_size_for(kind, STEP)
    } else {
        0
    };
    let attempt = {
        let mut p = pools();
        let pool = &mut p[kind as usize];
        match pool.request(len, Instant::now)? {
            HeapRequest::Existing(heap, number, at, fresh) => {
                let trigger = if off_frame && pool.needs_refill(kind, block) {
                    pool.refill_in_flight = true;
                    true
                } else {
                    false
                };
                drop(p);
                if trigger {
                    dispatch_refill(device, kind);
                }
                return Some((heap, number, at, fresh));
            }
            HeapRequest::Grow(attempt) => attempt,
        }
    };
    let heap_size = heap_size_for(kind, len);
    let made = create_heap_raw(device, kind, heap_size);
    let Some(heap) = made.as_ref().ok().and_then(|h| h.clone()) else {
        let error = made.err().map(|err| err.code());
        let notice = pools()[kind as usize].creation.failed(attempt, error, Instant::now);
        match notice {
            Some(CreationNotice::OutOfMemory) => tracing::warn!(
                kind = kind as usize,
                cooldown = ?HEAP_RETRY_DELAY,
                "out of memory creating a heap for placed buffers; pausing heap creation of this kind"
            ),
            Some(CreationNotice::Refused) => tracing::warn!(
                kind = kind as usize,
                ?error,
                "no heap for placed buffers; disabling heap creation of this kind"
            ),
            None => (),
        }
        return None;
    };
    crate::made::at("heap of placed buffers", heap_size);
    crate::hostmem::heap_of_pieces(kind.place(), heap_size);
    crate::residency::set_heap(
        device,
        &heap,
        if kind == Kind::Card { crate::residency::Priority::Critical } else { crate::residency::Priority::Low },
    );
    crate::host::name(&heap, || "a heap of placed buffers".into());
    let mut slots = HeapSlots::new(heap_size);
    let fresh = slots.cut(0, heap_size, len);
    let made = Heap {
        heap: heap.clone(),
        slots,
        empty_since: None,
    };
    let mut pools = pools();
    let pool = &mut pools[kind as usize];
    let number = match pool.heaps.iter().position(Option::is_none) {
        Some(i) => {
            pool.heaps[i] = Some(made);
            i
        }
        None => {
            pool.heaps.push(Some(made));
            pool.heaps.len() - 1
        }
    };
    let recovered = pool.creation.succeeded(attempt);
    let trigger_next = if off_frame && pool.needs_refill(kind, block) {
        pool.refill_in_flight = true;
        true
    } else {
        false
    };
    drop(pools);
    if recovered {
        tracing::info!(kind = kind as usize, "heap creation for placed buffers resumed");
    }
    if trigger_next {
        dispatch_refill(device, kind);
    }
    Some((heap, number, 0, fresh))
}

/// Gives a placed buffer's piece back ([`put_back`]), counted.
fn give(kind: usize, heap: usize, at: u64, len: u64) {
    put_back(kind, heap, at, len);
    COUNT[1].fetch_add(1, Ordering::Relaxed);
}

fn should_release_empty_spare(
    kind: usize,
    idle: Option<Duration>,
    low_ram: bool,
    off_frame: bool,
    kept_one: bool,
    vram_headroom_ok: bool,
    ram_headroom_ok: bool,
) -> bool {
    let pc_under_pressure = kind != Kind::Card as usize && low_ram;
    if !off_frame {
        return pc_under_pressure || idle.is_some_and(|d| d >= SPARE_IDLE);
    }
    if kept_one {
        return true;
    }
    match kind {
        k if k == Kind::Card as usize => !vram_headroom_ok,
        k if k == Kind::Upload as usize => low_ram || !ram_headroom_ok,
        _ => pc_under_pressure || idle.is_some_and(|d| d >= SPARE_IDLE),
    }
}

/// A piece free again: joined with the free pieces beside it. A heap it
/// leaves empty is released unless it is its kind's spare, and even an empty
/// spare is released once idle for [`SPARE_IDLE`] (15 s) or when available
/// physical RAM drops below [`LOW_AVAIL_RAM`] (2 GiB).
fn put_back(kind: usize, heap: usize, at: u64, len: u64) {
    let now = Instant::now();
    let low_ram = low_physical_ram();
    let off_frame = crate::perf_flags::alloc_off_frame();
    let safe_retire = crate::intelgen::intel_heap_retire();
    let (started, finished) = if safe_retire {
        crate::host::submissions()
    } else {
        (0, 0)
    };
    let do_sweep = {
        static LAST_SWEEP_US: AtomicU64 = AtomicU64::new(0);
        let now_us = crate::host::now_us();
        let prev = LAST_SWEEP_US.load(Ordering::Relaxed);
        (prev == 0 || now_us.saturating_sub(prev) >= 2_000_000)
            && LAST_SWEEP_US
                .compare_exchange(prev, now_us.max(1), Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
    };
    let (vram_headroom_ok, ram_headroom_ok) = if do_sweep && off_frame {
        (
            crate::alloc_bg::vram_headroom_allows(0),
            !low_ram && crate::alloc_bg::ram_headroom_allows(0),
        )
    } else {
        (true, !low_ram)
    };
    let released: Vec<(usize, Heap)> = {
        let mut pools = pools();
        let mut out = Vec::new();
        {
            let pool = &mut pools[kind];
            let became_empty = if let Some(Some(h)) = pool.heaps.get_mut(heap) {
                if safe_retire {
                    h.slots.retire(at, len, started, finished);
                } else {
                    h.slots.give(at, len);
                }
                if h.empty() {
                    h.empty_since = Some(now);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if became_empty {
                let other_empty = pool
                    .heaps
                    .iter()
                    .enumerate()
                    .any(|(i, slot)| i != heap && slot.as_ref().is_some_and(Heap::empty));
                let release_now = other_empty || (kind != Kind::Card as usize && low_ram);
                if release_now && let Some(h) = pool.heaps[heap].take() {
                    out.push((kind, h));
                }
            }
        }
        if do_sweep {
            for (k, pool) in pools.iter_mut().enumerate() {
                let mut kept_one = false;
                for slot in &mut pool.heaps {
                    if safe_retire
                        && let Some(h) = slot.as_mut()
                        && h.slots.has_retired()
                    {
                        h.slots.reclaim(finished);
                        if h.empty() && h.empty_since.is_none() {
                            h.empty_since = Some(now);
                        }
                    }
                    let should_release = slot.as_ref().is_some_and(|h| {
                        if !h.empty() {
                            return false;
                        }
                        let idle = h.empty_since.map(|t| now.saturating_duration_since(t));
                        let release = should_release_empty_spare(
                            k,
                            idle,
                            low_ram,
                            off_frame,
                            kept_one,
                            vram_headroom_ok,
                            ram_headroom_ok,
                        );
                        if !release {
                            kept_one = true;
                        }
                        release
                    });
                    if should_release && let Some(h) = slot.take() {
                        out.push((k, h));
                    }
                }
            }
        }
        out
    };
    // Dropped outside the lock: the host's release of each heap.
    for (k, h) in released {
        let place = if k == Kind::Card as usize {
            crate::hostmem::Place::Card
        } else {
            crate::hostmem::Place::Pc
        };
        crate::hostmem::heap_of_pieces_gone(place, h.slots.size);
        COUNT[3].fetch_add(1, Ordering::Relaxed);
        if safe_retire {
            // Never destroy the backing ID3D12Heap re-entrantly inside
            // Piece::release (~ID3D12Resource): wait for any in-flight
            // submissions, or hand off to the paced background drop thread.
            if started > finished {
                crate::host::retire(h);
            } else {
                crate::host::drop_later(h);
            }
        } else {
            drop(h);
        }
    }
}

/// The piece a placed buffer lies in, given back when the host destroys the
/// buffer: private data of the buffer, a minimal COM object (its first
/// field the table of `IUnknown`'s three methods). Its bytes are counted in
/// `pool` (`crate::hostmem`) while it is taken.
#[repr(C)]
struct Piece {
    methods: &'static Methods,
    refs: AtomicU32,
    pool: crate::hostmem::Pool,
    kind: Kind,
    heap: usize,
    at: u64,
    len: u64,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

static METHODS: Methods = Methods { query: Piece::query, add_ref: Piece::add_ref, release: Piece::release };

/// The key of a [`Piece`] in a buffer's private data.
const KEY: GUID = GUID::from_u128(0x8f3a_2c51_6d0b_4e7a_9c14_5b2e_71d8_a6f3);

impl Piece {
    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() {
            return windows::Win32::Foundation::E_POINTER;
        }
        // SAFETY: the caller's pointers; `this` is a live `Piece`.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Piece::add_ref(this);
                *out = this;
                return windows::Win32::Foundation::S_OK;
            }
            *out = std::ptr::null_mut();
        }
        windows::Win32::Foundation::E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        unsafe { &*this.cast::<Piece>() }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        // SAFETY: a live `Piece`.
        let left = unsafe { &*this.cast::<Piece>() }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `buffer`.
            let piece = unsafe { Box::from_raw(this.cast::<Piece>()) };
            crate::hostmem::piece_back(piece.pool, piece.kind.place(), piece.len);
            give(piece.kind as usize, piece.heap, piece.at, piece.len);
        }
        left
    }
}

/// A buffer of `size` bytes of `kind` for `pool`, placed in a heap of ours,
/// starting in `state` with `flags`; `None` where it is too large for one
/// or no heap can be made (the caller makes a committed one, as before).
/// Its bytes are not zeroed unless the caller uses [`buffer_tracked`] and sees
/// `fresh == true`.
#[track_caller]
pub(crate) fn buffer(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<ID3D12Resource> {
    buffer_tracked(device, kind, pool, size, state, flags).map(|(buffer, _)| buffer)
}

/// Like [`buffer`], also returning `fresh`: `true` iff the placed piece comes
/// from a never-previously-allocated region of its heap (so D3D12's initial
/// zeros still hold across the entire piece), `false` if the piece was reused
/// after a previous tenant and may contain non-zero bytes.
#[track_caller]
pub(crate) fn buffer_tracked(
    device: &ID3D12Device,
    kind: Kind,
    pool: crate::hostmem::Pool,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Option<(ID3D12Resource, bool)> {
    let len = size.max(1).next_multiple_of(STEP);
    if len > MOST {
        return None;
    }
    let (heap, number, at, fresh) = take(device, kind, len)?;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    let _hitch = crate::hitch::alloc(crate::hitch::AllocKind::BufPlace);
    let _call = xiaohu_core::host_call::enter(xiaohu_core::host_call::HostCall::CreateResource);
    // SAFETY: a heap of ours and a piece of it nothing else lies in.
    let placed = unsafe { device.CreatePlacedResource(&heap, at, &desc, state, None, &mut made) };
    let Some(buffer) = placed.as_ref().ok().and(made) else {
        give(kind as usize, number, at, len);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                error = ?placed.err(),
                size,
                kind = kind as usize,
                "a buffer could not be placed in a heap of ours: committed instead (said once)"
            );
        });
        return None;
    };
    let piece = Box::into_raw(Box::new(Piece {
        methods: &METHODS,
        refs: AtomicU32::new(1),
        pool,
        kind,
        heap: number,
        at,
        len,
    }));
    // SAFETY: a COM object of ours, its first field its method table; the
    // `IUnknown` made here owns the reference it was made with.
    let unknown = unsafe { IUnknown::from_raw(piece.cast()) };
    // SAFETY: a plain call on a live buffer; the host takes a reference of
    // its own, and releases it when it destroys the buffer.
    if unsafe { buffer.SetPrivateDataInterface(&KEY, &unknown) }.is_err() {
        // The piece is given back when `unknown` goes, right here: keep it
        // out of the heap instead, so that nothing else is placed in it
        // while this buffer lives.
        std::mem::forget(unknown);
        COUNT[2].fetch_add(1, Ordering::Relaxed);
    }
    // Counted while taken; a lost piece stays counted, as it stays taken.
    crate::hostmem::piece(pool, kind.place(), len);
    COUNT[0].fetch_add(1, Ordering::Relaxed);
    Some((buffer, fresh))
}

/// A piece of a heap of ours with no buffer placed in it: memory that tiles of a reserved
/// resource are mapped to (`crate::sparse`). Counted in its pool (`crate::hostmem`) while it is
/// held, and given back when it is dropped: its holder drops it only once no tile is mapped to
/// it and no submission that may use it is running, so a piece is never another buffer's while
/// the card may reach it through a mapping.
/// A piece that was one buffer's is another's only in a later submission: D3D12 needs no
/// aliasing barrier there ("the synchronization definition of ExecuteCommandLists is equivalent
/// to an aliasing barrier", `CreatePlacedResource`), and a buffer needs no initialization.
pub(crate) struct Tiles {
    heap: ID3D12Heap,
    number: usize,
    at: u64,
    len: u64,
    kind: Kind,
    pool: crate::hostmem::Pool,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Tiles {}
// SAFETY: as above.
unsafe impl Sync for Tiles {}

impl Tiles {
    /// The heap it lies in.
    pub(crate) fn heap(&self) -> &ID3D12Heap {
        &self.heap
    }

    /// Its offset in the heap, in bytes (on 64 KiB, a tile's size).
    pub(crate) fn at(&self) -> u64 {
        self.at
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        crate::hostmem::piece_back(self.pool, self.kind.place(), self.len);
        put_back(self.kind as usize, self.number, self.at, self.len);
    }
}

/// A piece of `len` bytes (whole 64 KiB tiles, at most the largest piece a buffer is cut from)
/// of a heap of `kind` for `pool`, with no buffer in it; `None` where it is larger or no heap
/// has room and none can be made.
pub(crate) fn tiles(device: &ID3D12Device, kind: Kind, pool: crate::hostmem::Pool, len: u64) -> Option<Tiles> {
    if len == 0 || !len.is_multiple_of(STEP) || len > MOST {
        return None;
    }
    let (heap, number, at, _) = take(device, kind, len)?;
    crate::hostmem::piece(pool, kind.place(), len);
    Some(Tiles { heap, number, at, len, kind, pool })
}

/// For the line of `crate::made`: buffers placed and given back since the
/// start, pieces lost, heaps held, heaps released since the start.
pub(crate) fn counts() -> [u64; 5] {
    let heaps = pools().iter().map(|p| p.heaps.iter().flatten().count() as u64).sum();
    [
        COUNT[0].load(Ordering::Relaxed),
        COUNT[1].load(Ordering::Relaxed),
        COUNT[2].load(Ordering::Relaxed),
        heaps,
        COUNT[3].load(Ordering::Relaxed),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const OOM: Option<HRESULT> = Some(HRESULT(crate::object::E_OUTOFMEMORY));

    fn unexpected_clock() -> Instant {
        panic!("this creation state should not need the clock");
    }

    #[test]
    fn out_of_memory_allows_one_retry_per_cooldown_until_recovered() {
        let start = Instant::now();
        let mut creation = HeapCreation::Ready(0);
        let attempt = creation.begin(unexpected_clock).unwrap();
        assert_eq!(creation.begin(unexpected_clock), Some(attempt));
        assert_eq!(
            creation.failed(attempt, OOM, || start),
            Some(CreationNotice::OutOfMemory)
        );

        let due = start + HEAP_RETRY_DELAY;
        assert_eq!(creation.begin(|| due - Duration::from_millis(1)), None);
        let retry = creation.begin(|| due).unwrap();
        assert_eq!(creation.begin(unexpected_clock), None);

        let failed_at = due + HEAP_RETRY_DELAY;
        assert_eq!(creation.failed(retry, OOM, || failed_at), None);
        let next_due = failed_at + HEAP_RETRY_DELAY;
        assert_eq!(creation.begin(|| next_due - Duration::from_millis(1)), None);
        let retry = creation.begin(|| next_due).unwrap();
        assert_eq!(creation.begin(unexpected_clock), None);
        assert!(creation.succeeded(retry));

        let successful = creation.begin(unexpected_clock).unwrap();
        let attempt = creation.begin(unexpected_clock).unwrap();
        assert_eq!(successful, attempt);
        assert!(!creation.succeeded(successful));
        assert_eq!(
            creation.failed(attempt, OOM, || next_due),
            Some(CreationNotice::OutOfMemory)
        );
    }

    #[test]
    fn outstanding_creations_cannot_change_a_newer_retry_epoch() {
        let start = Instant::now();
        let mut creation = HeapCreation::Ready(0);
        let attempt = creation.begin(unexpected_clock).unwrap();
        let early_oom = creation.begin(unexpected_clock).unwrap();
        let early_ok = creation.begin(unexpected_clock).unwrap();
        let late_ok = creation.begin(unexpected_clock).unwrap();
        let late_oom = creation.begin(unexpected_clock).unwrap();
        let after_recovery_oom = creation.begin(unexpected_clock).unwrap();
        assert_eq!(
            creation.failed(attempt, OOM, || start),
            Some(CreationNotice::OutOfMemory)
        );
        assert_eq!(creation.failed(early_oom, OOM, unexpected_clock), None);
        assert!(!creation.succeeded(early_ok));

        let retry = creation.begin(|| start + HEAP_RETRY_DELAY).unwrap();
        assert!(!creation.succeeded(late_ok));
        assert_eq!(creation.failed(late_oom, OOM, unexpected_clock), None);
        assert_eq!(creation.begin(unexpected_clock), None);
        assert!(creation.succeeded(retry));
        assert_eq!(creation.failed(after_recovery_oom, OOM, unexpected_clock), None);
        assert_eq!(creation.begin(unexpected_clock), Some(retry));
    }

    #[test]
    fn a_freed_range_bypasses_growth_during_cooldown_and_retry() {
        let start = Instant::now();
        let mut pool = Pool {
            heaps: vec![Some(Heap {
                heap: 17u8,
                slots: {
                    let mut slots = HeapSlots::new(HEAP);
                    slots.cut(0, HEAP, HEAP);
                    slots
                },
                empty_since: None,
            })],
            creation: HeapCreation::Ready(0),
            refill_in_flight: false,
        };
        let growth = |pool: &mut Pool<u8>, now| match pool.request(STEP, || now) {
            Some(HeapRequest::Grow(epoch)) => epoch,
            _ => panic!("expected to begin a heap creation"),
        };
        let initial_oom = growth(&mut pool, start);
        let old_oom = growth(&mut pool, start);
        let old_success = growth(&mut pool, start);
        assert_eq!(pool.creation.failed(initial_oom, OOM, || start), Some(CreationNotice::OutOfMemory));

        let first_due = start + HEAP_RETRY_DELAY;
        let failed_retry = growth(&mut pool, first_due);
        assert_eq!(pool.creation.failed(failed_retry, OOM, || first_due), None);
        assert_eq!(pool.creation.failed(old_oom, OOM, unexpected_clock), None);

        let reuse = |pool: &mut Pool<u8>| {
            pool.heaps[0].as_mut().unwrap().slots.give(STEP, STEP);
            assert_eq!(pool.request(STEP, unexpected_clock), Some(HeapRequest::Existing(17, 0, STEP, false)));
        };
        reuse(&mut pool);
        let next_due = first_due + HEAP_RETRY_DELAY;
        assert_eq!(pool.request(STEP, || next_due - Duration::from_millis(1)), None);
        let active = growth(&mut pool, next_due);
        assert!(!pool.creation.succeeded(old_success));
        reuse(&mut pool);
        assert_eq!(pool.request(STEP, unexpected_clock), None);
        assert!(pool.creation.succeeded(active));
        assert_eq!(pool.request(STEP, unexpected_clock), Some(HeapRequest::Grow(active)));
    }

    #[test]
    fn a_permanent_failure_wins_over_an_outstanding_retry_for_its_kind() {
        let start = Instant::now();
        let invalid = Some(HRESULT(crate::object::E_INVALIDARG));
        for failure in [invalid, None] {
            let [mut creation, mut other_kind] = [HeapCreation::Ready(0), HeapCreation::Ready(0)];
            let attempt = creation.begin(unexpected_clock).unwrap();
            let will_refuse = creation.begin(unexpected_clock).unwrap();
            let second_refusal = creation.begin(unexpected_clock).unwrap();
            assert_eq!(
                creation.failed(attempt, OOM, || start),
                Some(CreationNotice::OutOfMemory)
            );
            let retry = creation.begin(|| start + HEAP_RETRY_DELAY).unwrap();
            assert_eq!(
                creation.failed(will_refuse, failure, unexpected_clock),
                Some(CreationNotice::Refused)
            );
            assert!(!creation.succeeded(retry));
            assert_eq!(creation.failed(second_refusal, failure, unexpected_clock), None);
            assert_eq!(creation.begin(unexpected_clock), None);
            assert_eq!(other_kind.begin(unexpected_clock), Some(0));
        }
    }

    /// A reused block reports `fresh == false`; applying the pooled-copy zero
    /// range guarantees every exposed byte past the uploaded length (and the
    /// whole block on staging OOM) reads as zero even when the previous tenant
    /// filled the entire block with non-zero bytes.
    #[test]
    fn reused_block_reads_zero_beyond_uploaded_len_and_on_oom() {
        let heap_size = 2 * STEP;
        let mut slots = HeapSlots::new(heap_size);
        // Simulate a newly created D3D12 heap (zero-initialized).
        let mut backing = vec![0u8; heap_size as usize];

        // First allocation is fresh (already zeroed by D3D12).
        let (at1, fresh1) = slots.take(STEP, 0).unwrap();
        assert_eq!(at1, 0);
        assert!(fresh1);
        assert!(backing[0..STEP as usize].iter().all(|&b| b == 0));

        // Previous tenant fills all 64 KiB with non-zero data and retires at submission 4.
        backing[0..STEP as usize].fill(0xA5);
        slots.retire(at1, STEP, 4, 4);

        // Second allocation gets the same block, marked not fresh (dirty).
        let (at2, fresh2) = slots.take(STEP, 4).unwrap();
        assert_eq!(at2, 0);
        assert!(!fresh2);

        // Normal first upload of 300 bytes + GPU tail zero from `first_zero_range_for`:
        let upload_len = 300usize;
        let payload: Vec<u8> = (0..upload_len).map(|i| (i as u8).wrapping_add(1)).collect();
        backing[at2 as usize..at2 as usize + upload_len].copy_from_slice(&payload);
        let (zero_at, zero_len) =
            crate::shadow::first_zero_range_for(upload_len as u64, !fresh2, true);
        assert_eq!((zero_at, zero_len), (upload_len as u64, STEP - upload_len as u64));
        backing[(at2 + zero_at) as usize..(at2 + zero_at + zero_len) as usize].fill(0);

        // Uploaded bytes match payload; every exposed byte past `upload_len` reads zero.
        assert_eq!(&backing[0..upload_len], payload.as_slice());
        assert!(backing[upload_len..STEP as usize].iter().all(|&b| b == 0));

        // Free and reuse again, simulating staging OOM (no upload): full exposed size is zeroed.
        backing[0..STEP as usize].fill(0x5A);
        slots.retire(at2, STEP, 5, 5);
        let (at3, fresh3) = slots.take(STEP, 5).unwrap();
        assert_eq!(at3, 0);
        assert!(!fresh3);
        let (oom_at, oom_len) = crate::shadow::first_zero_range_for(upload_len as u64, !fresh3, false);
        assert_eq!((oom_at, oom_len), (0, STEP));
        backing[(at3 + oom_at) as usize..(at3 + oom_at + oom_len) as usize].fill(0);
        assert!(backing[0..STEP as usize].iter().all(|&b| b == 0));

        // Allocating from the untouched upper half of the heap is still fresh.
        let (at4, fresh4) = slots.take(STEP, 5).unwrap();
        assert_eq!(at4, STEP);
        assert!(fresh4);
    }

    /// A retired block is never handed out (nor does its heap report empty)
    /// before `finished` reaches its retire submission point; once reached, it
    /// is reclaimed, coalesced, and available for reuse (marked not fresh).
    #[test]
    fn block_is_not_handed_out_before_its_retire_point() {
        let heap_size = 2 * STEP;
        let mut slots = HeapSlots::new(heap_size);

        let (a, fresh_a) = slots.take(STEP, 0).unwrap();
        let (b, fresh_b) = slots.take(STEP, 0).unwrap();
        assert_eq!((a, fresh_a), (0, true));
        assert_eq!((b, fresh_b), (STEP, true));
        assert_eq!(slots.take(STEP, 0), None);

        // Retire `a` at submission 10 and `b` at submission 15 while finished == 9.
        slots.retire(a, STEP, 10, 9);
        slots.retire(b, STEP, 15, 9);

        // Before submission 10 finishes: neither block may be handed out, heap not empty.
        assert_eq!(slots.take(STEP, 9), None);
        assert!(!slots.empty());

        // At submission 10: only `a` is reclaimed; a 2*STEP request still fails.
        assert_eq!(slots.take(2 * STEP, 10), None);
        assert_eq!(slots.take(STEP, 10), Some((0, false)));
        assert_eq!(slots.take(STEP, 14), None);

        // Retire `a` again at submission 15; once submission 15 finishes, both coalesce
        // so the full 2*STEP heap is empty and can satisfy a 2*STEP request (marked dirty).
        slots.retire(0, STEP, 15, 14);
        assert_eq!(slots.take(STEP, 14), None);
        slots.reclaim(15);
        assert!(slots.empty());
        assert_eq!(slots.take(2 * STEP, 15), Some((0, false)));
    }

    /// Coalescing a freed dirty block with the untouched fresh tail must NOT
    /// treat an allocation spanning the boundary as fresh.
    #[test]
    fn coalesced_dirty_and_fresh_boundary_is_marked_not_fresh() {
        let mut slots = HeapSlots::new(3 * STEP);
        let (a, fresh_a) = slots.take(STEP, 0).unwrap();
        assert_eq!((a, fresh_a), (0, true));
        // Free `a`; it coalesces with untouched `[STEP, 3*STEP)` into `[0, 3*STEP)`.
        slots.give(a, STEP);
        let (b, fresh_b) = slots.take(2 * STEP, 0).unwrap();
        assert_eq!(b, 0);
        assert!(!fresh_b);
        // The remaining `[2*STEP, 3*STEP)` has never been allocated, so it is fresh.
        let (c, fresh_c) = slots.take(STEP, 0).unwrap();
        assert_eq!((c, fresh_c), (2 * STEP, true));
    }

    /// Retiring the last live slice while submissions are still in flight keeps
    /// the heap non-empty until `reclaim` observes `finished >= until`, after
    /// which the sweep can observe `empty() == true` and coalesce the full heap.
    #[test]
    fn retired_last_slice_keeps_heap_non_empty_until_sweep_reclaim() {
        let mut slots = HeapSlots::new(2 * STEP);
        let (a, _) = slots.take(2 * STEP, 0).unwrap();
        assert_eq!(a, 0);
        assert!(!slots.empty());

        // Submission 42 is still in flight (finished == 40): slice stays retired.
        slots.retire(a, 2 * STEP, 42, 40);
        assert!(slots.has_retired());
        assert!(!slots.empty(), "heap must not become empty while retired slice is in flight");
        assert_eq!(slots.take(STEP, 41), None);

        // Once finished reaches 42, sweep reclaim makes the heap empty again.
        slots.reclaim(42);
        assert!(!slots.has_retired());
        assert!(slots.empty());
    }
}

#[cfg(test)]
mod card12_tests {
    use super::*;

    #[test]
    fn card12_uses_smaller_card_heap_block_and_respects_override() {
        assert_eq!(card_heap_size_for_profile(4 << 20, None, false), HEAP);
        assert_eq!(card_heap_size_for_profile(4 << 20, None, true), CARD_HEAP_CARD12);
        assert_eq!(card_heap_size_for_profile(64 << 20, None, true), 64 << 20);
        assert_eq!(card_heap_size_for_profile(4 << 20, Some(64 << 20), true), 64 << 20);
        assert_eq!(card_heap_size_for_profile(4 << 20, Some(64 << 20), false), 64 << 20);
    }

    #[test]
    fn pool_refill_triggers_when_free_drops_below_one_block_and_stops_once_spare_installed() {
        let now = Instant::now();
        let mut pool = Pool::<u8> {
            heaps: Vec::new(),
            creation: HeapCreation::Ready(0),
            refill_in_flight: false,
        };
        assert!(pool.needs_refill(Kind::Card, HEAP));
        assert!(pool.needs_refill(Kind::Upload, HEAP));
        assert!(!pool.needs_refill(Kind::ReadBack, HEAP));
        assert!(!pool.needs_refill(Kind::Shared, HEAP));

        pool.refill_in_flight = true;
        assert!(!pool.needs_refill(Kind::Card, HEAP));
        pool.refill_in_flight = false;

        let idx = pool.install_empty(1, HEAP, now);
        assert_eq!(idx, 0);
        assert_eq!(pool.total_free_bytes(), HEAP);
        assert!(!pool.needs_refill(Kind::Card, HEAP));

        // Cutting one 64 KiB piece drops total free below one block -> refill due.
        assert_eq!(pool.request(STEP, || now), Some(HeapRequest::Existing(1, 0, 0, true)));
        assert_eq!(pool.total_free_bytes(), HEAP - STEP);
        assert!(pool.needs_refill(Kind::Card, HEAP));

        // Installing the background spare restores free bytes >= 1 block.
        let spare = pool.install_empty(2, HEAP, now);
        assert_eq!(spare, 1);
        assert_eq!(pool.total_free_bytes(), 2 * HEAP - STEP);
        assert!(!pool.needs_refill(Kind::Card, HEAP));
    }

    #[test]
    fn empty_spare_retention_respects_switch_headroom_and_single_spare_cap() {
        let long_idle = Some(SPARE_IDLE + Duration::from_secs(5));
        let fresh = Some(Duration::from_secs(1));

        // Switch OFF: exact old behavior (release after SPARE_IDLE or low RAM).
        assert!(should_release_empty_spare(Kind::Card as usize, long_idle, false, false, false, true, true));
        assert!(!should_release_empty_spare(Kind::Card as usize, fresh, false, false, false, true, true));

        // Switch ON with ample headroom: keep 1 Card and 1 Upload spare past SPARE_IDLE.
        assert!(!should_release_empty_spare(Kind::Card as usize, long_idle, false, true, false, true, true));
        assert!(!should_release_empty_spare(Kind::Upload as usize, long_idle, false, true, false, true, true));
        // Second empty spare is always released.
        assert!(should_release_empty_spare(Kind::Card as usize, fresh, false, true, true, true, true));
        assert!(should_release_empty_spare(Kind::Upload as usize, fresh, false, true, true, true, true));
        // Tight VRAM or RAM immediately evicts the spare even before SPARE_IDLE.
        assert!(should_release_empty_spare(Kind::Card as usize, fresh, false, true, false, false, true));
        assert!(should_release_empty_spare(Kind::Upload as usize, fresh, false, true, false, true, false));
        assert!(should_release_empty_spare(Kind::Upload as usize, fresh, true, true, false, true, true));
        // Non-hot kinds keep old SPARE_IDLE rule.
        assert!(should_release_empty_spare(Kind::ReadBack as usize, long_idle, false, true, false, true, true));
    }
}
